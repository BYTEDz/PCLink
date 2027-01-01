use crate::core::security::{error_response, extract_token, query_param};
use crate::core::state::AppState;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::SeekFrom;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use tracing::debug;

const DOWNLOAD_CHUNK_BYTES: usize = 262_144;
const ROOT_IDENTIFIER: &str = "_ROOT_";

#[derive(Deserialize)]
pub struct CreateFolderPayload {
    parent_path: String,
    folder_name: String,
}
#[derive(Deserialize)]
pub struct RenamePayload {
    path: String,
    new_name: String,
}
#[derive(Deserialize)]
struct DeletePayload {
    paths: Vec<String>,
    #[serde(default)]
    use_trash: bool,
}
#[derive(Deserialize)]
pub struct PastePayload {
    source_paths: Vec<String>,
    destination_path: String,
    action: String,
    #[serde(default = "default_conflict")]
    conflict_resolution: String,
}

#[derive(Deserialize, Clone)]
pub struct BatchRenameItem {
    pub path: String,
    pub new_name: Option<String>,
    pub target_path: Option<String>,
}

#[derive(Deserialize)]
pub struct BatchRenamePayload {
    pub items: Vec<BatchRenameItem>,
}

fn default_conflict() -> String {
    "skip".to_string()
}

pub async fn native_heartbeat() -> impl IntoResponse {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    Json(serde_json::json!({"status": "alive", "timestamp": timestamp}))
}

pub async fn native_browse(req: Request) -> Response {
    let path = query_param(req.uri().query().unwrap_or(""), "path").unwrap_or_default();
    if path.is_empty() || path == ROOT_IDENTIFIER {
        let mut items: Vec<_> = system_roots()
            .into_iter()
            .map(|root| {
                let value = root.to_string_lossy().to_string();
                serde_json::json!({
                    "name": value,
                    "path": value,
                    "is_dir": true,
                    "size": 0,
                    "modified_at": 0.0_f64,
                    "item_type": "drive",
                    "duration": null
                })
            })
            .collect();
        if let Some(home) = dirs::home_dir().filter(|p| p.exists()) {
            let (size, modified_at) = std::fs::metadata(&home)
                .map(|m| (m.len(), modified_seconds(&m)))
                .unwrap_or((0, 0.0));
            items.push(serde_json::json!({
                "name": "Home",
                "path": home.to_string_lossy(),
                "is_dir": true,
                "size": size,
                "modified_at": modified_at,
                "item_type": "home",
                "duration": null
            }));
        }
        return Json(serde_json::json!({
            "current_path": ROOT_IDENTIFIER,
            "parent_path": null,
            "items": items
        }))
        .into_response();
    }
    let resolved = match validate_user_path(&path, true) {
        Ok(path) => path,
        Err(response) => return response,
    };
    match tokio::task::spawn_blocking(move || scan_directory(&resolved)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed scanning directory",
            None,
        ),
    }
}

pub async fn native_download(State(state): State<Arc<AppState>>, req: Request) -> Response {
    serve_file(state, req, false).await
}

pub async fn native_stream(State(state): State<Arc<AppState>>, req: Request) -> Response {
    serve_file(state, req, true).await
}

async fn serve_file(state: Arc<AppState>, req: Request, inline: bool) -> Response {
    let query = req.uri().query().unwrap_or("");
    let raw_path = match query_param(query, "path") {
        Some(path) if !path.is_empty() => path,
        _ => return error_response(StatusCode::BAD_REQUEST, "Path cannot be empty", None),
    };
    let is_admin = req
        .headers()
        .get("x-internal-verified-admin")
        .and_then(|value| value.to_str().ok())
        == Some("1");
    if !is_admin {
        let token = extract_token(req.headers(), query);
        let is_share = token
            .as_deref()
            .filter(|_| !inline)
            .map(|token| state.share_store.validate_share_token(token, &raw_path))
            .unwrap_or(false);
        let authorized = token
            .as_deref()
            .and_then(|token| state.device_store.get_device_by_api_key(token))
            .is_some_and(|device| device.is_approved && device.permissions.contains("files_read"));
        if !is_share && !authorized {
            return error_response(
                StatusCode::FORBIDDEN,
                "Invalid or missing access token",
                None,
            );
        }
    }
    let resolved = match validate_user_path(&raw_path, true) {
        Ok(path) => path,
        Err(response) => return response,
    };
    let mut file = match tokio::fs::File::open(&resolved).await {
        Ok(file) => file,
        Err(_) => {
            return error_response(StatusCode::NOT_FOUND, "File or directory not found", None)
        }
    };
    let metadata = match file.metadata().await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Requested path is not a file",
                None,
            )
        }
    };
    let file_size = metadata.len();
    let name = resolved
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    let content_type = if inline {
        guess_mime(name)
    } else {
        "application/octet-stream"
    };
    let disposition = if inline {
        format!("inline; filename*=UTF-8''{}", encode_rfc5987(name))
    } else {
        format!("attachment; filename*=UTF-8''{}", encode_rfc5987(name))
    };
    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    if let Some(range) = range.filter(|range| range.starts_with("bytes=") && file_size > 0) {
        let (start, end) = match parse_byte_range(range, file_size) {
            Some(range) => range,
            None => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{file_size}"))
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::RANGE_NOT_SATISFIABLE.into_response())
            }
        };
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let length = end - start + 1;
        let stream = ReaderStream::with_capacity(file.take(length), DOWNLOAD_CHUNK_BYTES);
        debug!("Native Rust 206 stream: {name} ({start}-{end}/{file_size})");
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{file_size}"),
            )
            .header(header::CONTENT_LENGTH, length)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_DISPOSITION, disposition)
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let stream = ReaderStream::with_capacity(file, DOWNLOAD_CHUNK_BYTES);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, file_size)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_DISPOSITION, disposition)
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn native_create_folder(Json(payload): Json<CreateFolderPayload>) -> Response {
    let parent = match validate_user_path(&payload.parent_path, true) {
        Ok(path) => path,
        Err(response) => return response,
    };
    if !parent.is_dir() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Parent path is not a directory",
            None,
        );
    }
    let name = match validate_filename(&payload.folder_name) {
        Ok(name) => name,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, message, None),
    };
    let target = parent.join(name);
    match tokio::fs::create_dir(&target).await {
        Ok(()) => Json(serde_json::json!({"status": "success"})).into_response(),
        Err(error) => error_response(StatusCode::CONFLICT, &error.to_string(), None),
    }
}

pub async fn native_rename(Json(payload): Json<RenamePayload>) -> Response {
    let source = match validate_user_path(&payload.path, true) {
        Ok(path) => path,
        Err(response) => return response,
    };
    let target = if payload.new_name.contains('/') || payload.new_name.contains('\\') {
        match validate_user_path(&payload.new_name, false) {
            Ok(path) => path,
            Err(response) => return response,
        }
    } else {
        let name = match validate_filename(&payload.new_name) {
            Ok(name) => name,
            Err(message) => return error_response(StatusCode::BAD_REQUEST, message, None),
        };
        match source.parent() {
            Some(parent) => parent.join(name),
            None => {
                return error_response(StatusCode::BAD_REQUEST, "Cannot rename root path", None)
            }
        }
    };
    if source == target {
        return Json(serde_json::json!({"status": "success"})).into_response();
    }
    if target.exists() {
        return error_response(StatusCode::CONFLICT, "Target already exists", None);
    }
    match tokio::fs::rename(&source, &target).await {
        Ok(()) => Json(serde_json::json!({"status": "success"})).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string(), None),
    }
}

pub async fn native_delete(req: Request) -> Response {
    let bytes = match axum::body::to_bytes(req.into_body(), 4 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: DeletePayload = match serde_json::from_slice::<DeletePayload>(&bytes) {
        Ok(payload) if !payload.paths.is_empty() && payload.paths.len() <= 5000 => payload,
        _ => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid paths payload",
                None,
            )
        }
    };
    let use_trash = payload.use_trash;
    let mut succeeded = Vec::new();
    let mut failed = Vec::new();
    for path in payload.paths {
        let resolved = match validate_user_path(&path, true) {
            Ok(resolved) => resolved,
            Err(_) => {
                failed.push(serde_json::json!({
                    "path": path,
                    "success": false,
                    "reason": "Invalid or inaccessible path"
                }));
                continue;
            }
        };
        let result: Result<(), String> = if use_trash {
            tokio::task::spawn_blocking(move || trash::delete(&resolved))
                .await
                .map_err(|e| e.to_string())
                .and_then(|res| res.map_err(|e| e.to_string()))
        } else if resolved.is_dir() {
            tokio::fs::remove_dir_all(resolved)
                .await
                .map_err(|e| e.to_string())
        } else {
            tokio::fs::remove_file(resolved)
                .await
                .map_err(|e| e.to_string())
        };
        match result {
            Ok(()) => succeeded.push(serde_json::json!({"path": path, "success": true})),
            Err(reason) => failed.push(serde_json::json!({
                "path": path,
                "success": false,
                "reason": reason
            })),
        }
    }
    Json(serde_json::json!({"succeeded": succeeded, "failed": failed})).into_response()
}

pub async fn native_paste(Json(payload): Json<PastePayload>) -> Response {
    if payload.source_paths.is_empty()
        || payload.source_paths.len() > 5000
        || !matches!(payload.action.as_str(), "cut" | "copy")
        || !matches!(
            payload.conflict_resolution.as_str(),
            "skip" | "overwrite" | "rename"
        )
    {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid paste parameters",
            None,
        );
    }

    let destination = match validate_user_path(&payload.destination_path, true) {
        Ok(path) => path,
        Err(response) => return response,
    };
    if !destination.is_dir() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Destination path must be a directory",
            None,
        );
    }
    let mut succeeded = Vec::new();
    let mut failed = Vec::new();
    let mut conflicts = Vec::new();
    for source_text in payload.source_paths {
        let source = match validate_user_path(&source_text, true) {
            Ok(path) => path,
            Err(_) => {
                failed.push(
                    serde_json::json!({"path": source_text, "reason": "Path not found or denied"}),
                );
                continue;
            }
        };
        if source.is_dir() && (destination == source || destination.starts_with(&source)) {
            failed.push(serde_json::json!({"path": source_text, "reason": "Cannot copy or move a directory into itself"}));
            continue;
        }
        let name = match source.file_name() {
            Some(name) => name,
            None => {
                failed.push(
                    serde_json::json!({"path": source_text, "reason": "Invalid source name"}),
                );
                continue;
            }
        };
        let mut target = destination.join(name);
        if target.exists() {
            match payload.conflict_resolution.as_str() {
                "skip" => {
                    conflicts.push(name.to_string_lossy().to_string());
                    continue;
                }
                "rename" => target = unique_path(&target),
                "overwrite" => {
                    let result = if target.is_dir() {
                        tokio::fs::remove_dir_all(&target).await
                    } else {
                        tokio::fs::remove_file(&target).await
                    };
                    if let Err(error) = result {
                        failed.push(
                            serde_json::json!({"path": source_text, "reason": error.to_string()}),
                        );
                        continue;
                    }
                }
                _ => {}
            }
        }
        let result: Result<(), String> = if payload.action == "cut" {
            tokio::fs::rename(&source, &target)
                .await
                .map_err(|error| error.to_string())
        } else {
            let source = source.clone();
            let target = target.clone();
            tokio::task::spawn_blocking(move || copy_recursive(&source, &target))
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result)
        };
        match result {
            Ok(()) => succeeded.push(source_text),
            Err(error) => {
                failed.push(serde_json::json!({"path": source_text, "reason": error.to_string()}))
            }
        }
    }
    if !conflicts.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "code": "CONFLICT",
                "message": "Conflicts",
                "retryable": false,
                "details": { "conflicting_items": conflicts },
                "detail": {
                    "message": "Conflicts",
                    "conflicting_items": conflicts
                },
                "succeeded": succeeded,
                "failed": failed,
                "conflicts": conflicts
            })),
        )
            .into_response();
    }
    Json(serde_json::json!({
        "succeeded": succeeded,
        "failed": failed,
        "conflicts": conflicts
    }))
    .into_response()
}

pub async fn native_batch_rename(Json(payload): Json<BatchRenamePayload>) -> Response {
    if payload.items.is_empty() || payload.items.len() > 10_000 {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid items payload",
            None,
        );
    }
    let mut results = Vec::with_capacity(payload.items.len());
    let mut retries = Vec::new();
    let mut success_count = 0;
    for item in &payload.items {
        let (status, result) = execute_batch_rename(item, false).await;
        if status == "conflict" {
            retries.push(item.clone());
        } else {
            if matches!(status, "success" | "duplicate_deleted") {
                success_count += 1;
            }
            results.push(result);
        }
    }
    for item in &retries {
        let (status, result) = execute_batch_rename(item, true).await;
        if matches!(status, "success" | "duplicate_deleted") {
            success_count += 1;
        }
        results.push(result);
    }
    Json(serde_json::json!({
        "success_count": success_count,
        "error_count": payload.items.len() - success_count,
        "results": results,
    }))
    .into_response()
}

async fn execute_batch_rename(
    item: &BatchRenameItem,
    retry: bool,
) -> (&'static str, serde_json::Value) {
    let source = match validate_user_path(&item.path, true) {
        Ok(path) => path,
        Err(_) => {
            return (
                "error",
                serde_json::json!({"path": item.path, "status": "error", "error": "Path not found"}),
            )
        }
    };
    let target = if let Some(path) = &item.target_path {
        match validate_user_path(path, false) {
            Ok(path) => path,
            Err(_) => {
                return (
                    "error",
                    serde_json::json!({"path": item.path, "status": "error", "error": "UNSAFE_PATH"}),
                )
            }
        }
    } else if let Some(name) = &item.new_name {
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return (
                "error",
                serde_json::json!({"path": item.path, "status": "error", "error": "UNSAFE_PATH"}),
            );
        }
        match source.parent() {
            Some(parent) => parent.join(name),
            None => {
                return (
                    "error",
                    serde_json::json!({"path": item.path, "status": "error", "error": "UNSAFE_PATH"}),
                )
            }
        }
    } else {
        return (
            "error",
            serde_json::json!({"path": item.path, "status": "error", "error": "MISSING_DESTINATION"}),
        );
    };
    if source == target {
        return (
            "success",
            serde_json::json!({"path": item.path, "status": "success", "new_path": target}),
        );
    }
    if target.exists() {
        if !retry {
            return (
                "conflict",
                serde_json::json!({"path": item.path, "status": "conflict"}),
            );
        }
        if let (Ok(source_meta), Ok(target_meta)) =
            (std::fs::metadata(&source), std::fs::metadata(&target))
        {
            if source_meta.is_file()
                && target_meta.is_file()
                && source_meta.len() == target_meta.len()
            {
                let source_copy = source.clone();
                let target_copy = target.clone();
                let same = tokio::task::spawn_blocking(move || {
                    md5_file(&source_copy)
                        .zip(md5_file(&target_copy))
                        .is_some_and(|(a, b)| a == b)
                })
                .await
                .unwrap_or(false);
                if same && tokio::fs::remove_file(&source).await.is_ok() {
                    return (
                        "duplicate_deleted",
                        serde_json::json!({"path": item.path, "status": "duplicate_deleted", "new_path": target}),
                    );
                }
            }
        }
        return (
            "error",
            serde_json::json!({"path": item.path, "status": "error", "error": "TARGET_EXISTS"}),
        );
    }
    match tokio::fs::rename(&source, &target).await {
        Ok(()) => (
            "success",
            serde_json::json!({"path": item.path, "status": "success", "new_path": target}),
        ),
        Err(error) => (
            "error",
            serde_json::json!({"path": item.path, "status": "error", "error": error.to_string()}),
        ),
    }
}

fn md5_file(path: &Path) -> Option<[u8; 16]> {
    use md5::{Digest, Md5};
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Md5::new();
    let mut buffer = [0u8; 131_072];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(hasher.finalize().into())
}

fn scan_directory(directory: &Path) -> Result<serde_json::Value, Response> {
    let entries = std::fs::read_dir(directory).map_err(|error| {
        error_response(
            StatusCode::FORBIDDEN,
            &format!("Read access denied: {} ({error})", directory.display()),
            None,
        )
    })?;
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_string();
        items.push(serde_json::json!({
            "name": name,
            "path": entry.path().to_string_lossy(),
            "is_dir": metadata.is_dir(),
            "size": metadata.len(),
            "modified_at": modified_seconds(&metadata),
            "item_type": classify_item(&entry.file_name().to_string_lossy(), metadata.is_dir()),
            "duration": 0
        }));
    }
    items.sort_by(|left, right| {
        right["is_dir"]
            .as_bool()
            .cmp(&left["is_dir"].as_bool())
            .then_with(|| {
                left["name"]
                    .as_str()
                    .unwrap_or("")
                    .to_lowercase()
                    .cmp(&right["name"].as_str().unwrap_or("").to_lowercase())
            })
    });
    let roots: HashSet<PathBuf> = system_roots().into_iter().collect();
    let home = dirs::home_dir().and_then(|h| std::fs::canonicalize(h).ok());
    let is_home = home.as_ref().is_some_and(|h| h == directory);
    let parent = if roots.contains(directory) || is_home {
        Some(ROOT_IDENTIFIER.to_string())
    } else {
        directory
            .parent()
            .map(|path| path.to_string_lossy().to_string())
    };
    Ok(serde_json::json!({
        "current_path": directory.to_string_lossy(),
        "parent_path": parent,
        "items": items
    }))
}

pub(crate) fn validate_user_path(
    raw_path: &str,
    check_existence: bool,
) -> Result<PathBuf, Response> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let expanded = if let Some(rest) = raw_path.strip_prefix("~/") {
        home.join(rest)
    } else if raw_path == "~" {
        home.clone()
    } else {
        PathBuf::from(raw_path)
    };
    if expanded
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "Relative pathing ('..') is rejected",
            None,
        ));
    }
    let candidate = if expanded.is_absolute() {
        expanded
    } else {
        home.join(expanded)
    };
    let resolved = if check_existence {
        std::fs::canonicalize(candidate).map_err(|_| {
            error_response(
                StatusCode::NOT_FOUND,
                &format!("Path not found: {raw_path}"),
                None,
            )
        })?
    } else {
        candidate
    };
    if !resolved.starts_with(&home) && !is_under_system_root(&resolved) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            &format!("Access to path denied: {raw_path}"),
            None,
        ));
    }
    Ok(resolved)
}

pub(crate) fn validate_filename(name: &str) -> Result<String, &'static str> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        Err("Invalid filename")
    } else {
        Ok(name.to_string())
    }
}

fn copy_recursive(source: &Path, target: &Path) -> Result<(), String> {
    if source.is_dir() {
        std::fs::create_dir_all(target).map_err(|error| error.to_string())?;
        for entry in std::fs::read_dir(source).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            copy_recursive(&entry.path(), &target.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(source, target)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

pub(crate) async fn move_path(source: &Path, target: &Path) -> Result<(), String> {
    if tokio::fs::rename(source, target).await.is_ok() {
        return Ok(());
    }
    let source = source.to_path_buf();
    let target = target.to_path_buf();
    tokio::task::spawn_blocking(move || {
        copy_recursive(&source, &target)?;
        if source.is_dir() {
            std::fs::remove_dir_all(&source).map_err(|error| error.to_string())
        } else {
            std::fs::remove_file(&source).map_err(|error| error.to_string())
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) fn unique_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("item");
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 1usize.. {
        let name = match extension {
            Some(extension) if !extension.is_empty() => format!("{stem} ({index}).{extension}"),
            _ => format!("{stem} ({index})"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

fn system_roots() -> Vec<PathBuf> {
    #[cfg(not(target_os = "windows"))]
    {
        vec![PathBuf::from("/")]
    }
    #[cfg(target_os = "windows")]
    {
        ('A'..='Z')
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .filter(|path| path.exists())
            .collect()
    }
}

fn is_under_system_root(path: &Path) -> bool {
    #[cfg(not(target_os = "windows"))]
    {
        path.starts_with("/")
    }
    #[cfg(target_os = "windows")]
    {
        path.components().next().is_some()
    }
}

fn classify_item(name: &str, directory: bool) -> &'static str {
    if directory {
        return "folder";
    }
    match Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "mp4" | "mkv" | "avi" | "webm" | "mov" => "video",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" => "image",
        "mp3" | "wav" | "ogg" | "flac" | "m4a" => "audio",
        "zip" | "rar" | "7z" | "tar" | "gz" => "archive",
        _ => "file",
    }
}

fn guess_mime(name: &str) -> &'static str {
    match Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub(crate) fn modified_seconds(metadata: &std::fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

pub(crate) fn parse_byte_range(value: &str, file_size: u64) -> Option<(u64, u64)> {
    let spec = value.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start_text, end_text) = spec.split_once('-')?;
    if start_text.is_empty() {
        let length: u64 = end_text.parse().ok()?;
        if length == 0 {
            return None;
        }
        return Some((file_size.saturating_sub(length), file_size - 1));
    }
    let start: u64 = start_text.parse().ok()?;
    if start >= file_size {
        return None;
    }
    let end = if end_text.is_empty() {
        file_size - 1
    } else {
        let end: u64 = end_text.parse().ok()?;
        end.min(file_size - 1)
    };
    (end >= start).then_some((start, end))
}

pub(crate) fn encode_rfc5987(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            output.push(*byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}
