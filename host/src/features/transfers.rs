use crate::core::security::{error_response, extract_token, query_param};
use crate::core::state::AppState;
use crate::features::files::{
    encode_rfc5987, move_path, parse_byte_range, unique_path, validate_filename, validate_user_path,
};
use axum::{
    body::Body,
    extract::{Path as AxumPath, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::StreamExt;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_util::io::ReaderStream;

const UPLOAD_CHUNK_SIZE: usize = 1024 * 1024;
const MAX_CHUNK_SIZE: usize = UPLOAD_CHUNK_SIZE * 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadMeta {
    pub client_id: String,
    pub final_path: String,
    pub file_name: String,
    pub created_at: f64,
    pub file_size: u64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadMeta {
    pub client_id: String,
    pub file_path: String,
    pub file_name: String,
    pub file_size: u64,
    pub bytes_downloaded: u64,
    pub status: String,
    pub created_at: f64,
}

struct TransferInner {
    active_uploads: HashMap<String, HashMap<String, String>>,
    active_downloads: HashMap<String, HashMap<String, DownloadMeta>>,
    upload_locks: HashMap<String, Arc<Mutex<()>>>,
}

pub struct TransferStore {
    uploads_dir: PathBuf,
    downloads_dir: PathBuf,
    inner: std::sync::Mutex<TransferInner>,
}

impl TransferStore {
    pub fn new(app_data_dir: &Path) -> Self {
        let transfers = app_data_dir.join("transfers");
        let uploads_dir = transfers.join("uploads");
        let downloads_dir = transfers.join("downloads");
        let _ = std::fs::create_dir_all(&uploads_dir);
        let _ = std::fs::create_dir_all(&downloads_dir);
        let mut active_uploads = HashMap::new();
        let mut active_downloads = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(&uploads_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("meta") {
                    if let Ok(raw) = std::fs::read_to_string(&path) {
                        if let Ok(meta) = serde_json::from_str::<UploadMeta>(&raw) {
                            if meta.status == "active" {
                                if let Some(id) = path.file_stem().and_then(|v| v.to_str()) {
                                    active_uploads
                                        .entry(meta.client_id)
                                        .or_insert_with(HashMap::new)
                                        .insert(meta.final_path, id.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir(&downloads_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("meta") {
                    if let Ok(raw) = std::fs::read_to_string(&path) {
                        if let Ok(meta) = serde_json::from_str::<DownloadMeta>(&raw) {
                            if meta.status == "active" {
                                if let Some(id) = path.file_stem().and_then(|v| v.to_str()) {
                                    active_downloads
                                        .entry(meta.client_id.clone())
                                        .or_insert_with(HashMap::new)
                                        .insert(id.to_string(), meta);
                                }
                            }
                        }
                    }
                }
            }
        }
        Self {
            uploads_dir,
            downloads_dir,
            inner: std::sync::Mutex::new(TransferInner {
                active_uploads,
                active_downloads,
                upload_locks: HashMap::new(),
            }),
        }
    }

    pub fn spawn_stale_cleanup(state: Arc<AppState>) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                let days = state.config_store.get_transfer_cleanup_days();
                let _ = state.transfers.execute_cleanup(days).await;
            }
        });
    }

    pub async fn cleanup_stats(&self, days: u64) -> (u64, u64) {
        let cutoff = days.saturating_mul(24 * 60 * 60);
        let now = unix_now() as u64;
        let stale_up = count_stale_meta(&self.uploads_dir, &["meta"], now, cutoff).await;
        let stale_dn = count_stale_meta(&self.downloads_dir, &["meta", "json"], now, cutoff).await;
        (stale_up, stale_dn)
    }

    pub async fn execute_cleanup(&self, days: u64) -> u64 {
        let cutoff = days.saturating_mul(24 * 60 * 60);
        let now = unix_now() as u64;
        let mut cleaned = 0u64;
        for directory in [&self.uploads_dir, &self.downloads_dir] {
            let mut entries = match tokio::fs::read_dir(directory).await {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let modified = entry
                    .metadata()
                    .await
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0);
                if modified == 0 || now <= modified.saturating_add(cutoff) {
                    continue;
                }
                if tokio::fs::remove_file(entry.path()).await.is_ok() {
                    cleaned += 1;
                }
            }
        }
        cleaned
    }

    fn upload_paths(&self, id: &str) -> Result<(PathBuf, PathBuf), &'static str> {
        validate_transfer_id(id)?;
        Ok((
            self.uploads_dir.join(format!("{id}.meta")),
            self.uploads_dir.join(format!("{id}.part")),
        ))
    }

    fn download_meta_path(&self, id: &str) -> Result<PathBuf, &'static str> {
        validate_transfer_id(id)?;
        Ok(self.downloads_dir.join(format!("{id}.meta")))
    }

    fn read_upload_meta(&self, id: &str) -> Option<UploadMeta> {
        let (path, _) = self.upload_paths(id).ok()?;
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    fn save_upload_meta(&self, id: &str, meta: &UploadMeta) -> Result<(), String> {
        let (path, _) = self.upload_paths(id).map_err(|error| error.to_string())?;
        std::fs::write(
            path,
            serde_json::to_string(meta).map_err(|e| e.to_string())?,
        )
        .map_err(|error| error.to_string())
    }

    fn read_download_meta(&self, client_id: &str, id: &str) -> Option<DownloadMeta> {
        {
            let inner = self.inner.lock().unwrap();
            if let Some(meta) = inner
                .active_downloads
                .get(client_id)
                .and_then(|m| m.get(id))
            {
                return Some(meta.clone());
            }
        }
        let meta: DownloadMeta =
            serde_json::from_str(&std::fs::read_to_string(self.download_meta_path(id).ok()?).ok()?)
                .ok()?;
        if meta.client_id != client_id {
            return None;
        }
        self.inner
            .lock()
            .unwrap()
            .active_downloads
            .entry(client_id.to_string())
            .or_insert_with(HashMap::new)
            .insert(id.to_string(), meta.clone());
        Some(meta)
    }

    fn upload_lock(&self, id: &str) -> Arc<Mutex<()>> {
        self.inner
            .lock()
            .unwrap()
            .upload_locks
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

#[derive(Deserialize)]
pub struct UploadInitiatePayload {
    pub file_name: String,
    pub destination_path: String,
    pub file_size: Option<u64>,
    #[serde(default = "abort")]
    pub conflict_resolution: String,
}
fn abort() -> String {
    "abort".to_string()
}

#[derive(Deserialize)]
pub struct DownloadInitiatePayload {
    pub file_path: String,
}

pub async fn get_upload_config() -> impl IntoResponse {
    Json(serde_json::json!({
        "recommended_chunk_size": UPLOAD_CHUNK_SIZE,
        "max_chunk_size": MAX_CHUNK_SIZE,
        "supports_resume": true
    }))
}

pub async fn get_download_config() -> impl IntoResponse {
    Json(serde_json::json!({
        "recommended_chunk_size": UPLOAD_CHUNK_SIZE,
        "supports_resume": true
    }))
}

pub async fn initiate_upload(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let payload: UploadInitiatePayload = match parse_json(req, 256 * 1024).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    if !matches!(
        payload.conflict_resolution.as_str(),
        "abort" | "overwrite" | "keep_both"
    ) {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid conflict_resolution",
            None,
        );
    }
    let destination = match validate_user_path(&payload.destination_path, true) {
        Ok(path) => path,
        Err(response) => return response,
    };
    let name = match validate_filename(&payload.file_name) {
        Ok(name) => name,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, error, None),
    };
    let mut final_path = destination.join(name);
    if final_path.exists() {
        match payload.conflict_resolution.as_str() {
            "abort" => return error_response(StatusCode::CONFLICT, "File exists", None),
            "keep_both" => final_path = unique_path(&final_path),
            _ => {}
        }
    }
    let id = generate_uuid();
    let meta = UploadMeta {
        client_id: client_id.clone(),
        final_path: final_path.to_string_lossy().to_string(),
        file_name: final_path
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("upload")
            .to_string(),
        created_at: unix_now(),
        file_size: payload.file_size.unwrap_or(0),
        status: "active".to_string(),
    };
    if let Err(error) = state.transfers.save_upload_meta(&id, &meta) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error, None);
    }
    let (_, part) = match state.transfers.upload_paths(&id) {
        Ok(paths) => paths,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Invalid transfer ID",
                None,
            )
        }
    };
    if let Err(error) = tokio::fs::write(&part, []).await {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string(), None);
    }
    state
        .transfers
        .inner
        .lock()
        .unwrap()
        .active_uploads
        .entry(client_id)
        .or_insert_with(HashMap::new)
        .insert(meta.final_path, id.clone());
    Json(serde_json::json!({"upload_id": id, "final_file_name": meta.file_name})).into_response()
}

pub async fn get_upload_status(
    AxumPath(id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let meta = match state.transfers.read_upload_meta(&id) {
        Some(meta) if meta.client_id == client_id => meta,
        _ => return error_response(StatusCode::NOT_FOUND, "Upload not found", None),
    };
    let bytes_received = state
        .transfers
        .upload_paths(&id)
        .ok()
        .and_then(|(_, path)| std::fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    Json(serde_json::json!({
        "upload_id": id,
        "bytes_received": bytes_received,
        "status": meta.status,
        "expected_size": meta.file_size
    }))
    .into_response()
}

pub async fn upload_chunk(
    AxumPath(id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let offset = match query_param(req.uri().query().unwrap_or(""), "offset")
        .and_then(|value| value.parse::<u64>().ok())
    {
        Some(offset) => offset,
        None => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Missing or invalid offset",
                None,
            )
        }
    };
    match state.transfers.read_upload_meta(&id) {
        Some(meta) if meta.client_id == client_id => meta,
        _ => return error_response(StatusCode::NOT_FOUND, "Upload not found", None),
    };
    let mut data = Vec::new();
    let mut stream = req.into_body().into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "Interrupted upload", None),
        };
        if data.len().saturating_add(chunk.len()) > MAX_CHUNK_SIZE {
            return error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Chunk payload too large",
                None,
            );
        }
        data.extend_from_slice(&chunk);
    }
    let lock = state.transfers.upload_lock(&id);
    let _guard = lock.lock().await;
    let (_, part) = match state.transfers.upload_paths(&id) {
        Ok(paths) => paths,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid upload ID", None),
    };
    let mut file = match tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&part)
        .await
    {
        Ok(file) => file,
        Err(error) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string(), None)
        }
    };
    let disk_size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    if offset != disk_size {
        return Json(serde_json::json!({"status":"ignored","next_offset":disk_size}))
            .into_response();
    }
    if let Err(error) = file.write_all(&data).await {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string(), None);
    }
    Json(serde_json::json!({
        "status": "received",
        "bytes_written": data.len(),
        "next_offset": offset + data.len() as u64
    }))
    .into_response()
}

pub async fn complete_upload(
    AxumPath(id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let meta = match state.transfers.read_upload_meta(&id) {
        Some(meta) if meta.client_id == client_id => meta,
        _ => return error_response(StatusCode::NOT_FOUND, "Upload not found", None),
    };
    let (meta_path, part) = match state.transfers.upload_paths(&id) {
        Ok(paths) => paths,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid upload ID", None),
    };
    if meta.file_size > 0 {
        let size = tokio::fs::metadata(&part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if size != meta.file_size {
            return error_response(StatusCode::BAD_REQUEST, "Final size mismatch", None);
        }
    }
    let target = PathBuf::from(&meta.final_path);
    if let Some(parent) = target.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    if let Err(error) = move_path(&part, &target).await {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error, None);
    }
    let _ = tokio::fs::remove_file(meta_path).await;
    let mut inner = state.transfers.inner.lock().unwrap();
    if let Some(map) = inner.active_uploads.get_mut(&client_id) {
        map.remove(&meta.final_path);
    }
    inner.upload_locks.remove(&id);
    Json(serde_json::json!({"status":"completed","path":meta.final_path})).into_response()
}

pub async fn cancel_upload(
    AxumPath(id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let meta = match state.transfers.read_upload_meta(&id) {
        Some(meta) if meta.client_id == client_id => meta,
        _ => return error_response(StatusCode::NOT_FOUND, "Upload not found", None),
    };
    if let Ok((meta_path, part)) = state.transfers.upload_paths(&id) {
        let _ = tokio::fs::remove_file(meta_path).await;
        let _ = tokio::fs::remove_file(part).await;
    }
    let mut inner = state.transfers.inner.lock().unwrap();
    if let Some(map) = inner.active_uploads.get_mut(&client_id) {
        map.remove(&meta.final_path);
    }
    inner.upload_locks.remove(&id);
    Json(serde_json::json!({"status":"cancelled"})).into_response()
}

pub async fn initiate_download(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let payload: DownloadInitiatePayload = match parse_json(req, 256 * 1024).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let path = match validate_user_path(&payload.file_path, true) {
        Ok(path) => path,
        Err(response) => return response,
    };
    let metadata = match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return error_response(StatusCode::NOT_FOUND, "File not found", None),
    };
    let id = generate_uuid();
    let meta = DownloadMeta {
        client_id: client_id.clone(),
        file_path: path.to_string_lossy().to_string(),
        file_name: path
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("download")
            .to_string(),
        file_size: metadata.len(),
        bytes_downloaded: 0,
        status: "active".to_string(),
        created_at: unix_now(),
    };
    if let Ok(meta_path) = state.transfers.download_meta_path(&id) {
        let _ = tokio::fs::write(meta_path, serde_json::to_string(&meta).unwrap_or_default()).await;
    }
    state
        .transfers
        .inner
        .lock()
        .unwrap()
        .active_downloads
        .entry(client_id)
        .or_insert_with(HashMap::new)
        .insert(id.clone(), meta.clone());
    Json(serde_json::json!({
        "download_id": id,
        "file_size": meta.file_size,
        "file_name": meta.file_name
    }))
    .into_response()
}

pub async fn get_download_status(
    AxumPath(id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let meta = match state.transfers.read_download_meta(&client_id, &id) {
        Some(meta) => meta,
        None => return error_response(StatusCode::NOT_FOUND, "Transfer session not found", None),
    };
    let progress = if meta.file_size > 0 {
        meta.bytes_downloaded as f64 / meta.file_size as f64 * 100.0
    } else {
        0.0
    };
    Json(serde_json::json!({
        "download_id": id,
        "file_size": meta.file_size,
        "bytes_downloaded": meta.bytes_downloaded,
        "progress_percent": progress,
        "status": meta.status
    }))
    .into_response()
}

pub async fn download_chunk(
    AxumPath(id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let meta = match state.transfers.read_download_meta(&client_id, &id) {
        Some(meta) => meta,
        None => return error_response(StatusCode::NOT_FOUND, "Transfer session not found", None),
    };
    let (start, end) = match req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.starts_with("bytes="))
    {
        Some(range) => match parse_byte_range(range, meta.file_size) {
            Some(range) => range,
            None => {
                return error_response(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    "Invalid Range format",
                    None,
                )
            }
        },
        None => (0, meta.file_size.saturating_sub(1)),
    };
    let mut file = match tokio::fs::File::open(&meta.file_path).await {
        Ok(file) => file,
        Err(_) => return error_response(StatusCode::NOT_FOUND, "File not found", None),
    };
    if file.seek(SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let length = end.saturating_sub(start).saturating_add(1);
    let stream = ReaderStream::with_capacity(file.take(length), UPLOAD_CHUNK_SIZE);
    Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", meta.file_size),
        )
        .header(header::CONTENT_LENGTH, length)
        .header(
            header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename*=UTF-8''{}",
                encode_rfc5987(&meta.file_name)
            ),
        )
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn cancel_download(
    AxumPath(id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let client_id = match require_device_id(&state, &req) {
        Ok(id) => id,
        Err(response) => return response,
    };
    if state
        .transfers
        .read_download_meta(&client_id, &id)
        .is_none()
    {
        return error_response(StatusCode::NOT_FOUND, "Transfer session not found", None);
    }
    if let Ok(path) = state.transfers.download_meta_path(&id) {
        let _ = tokio::fs::remove_file(path).await;
    }
    state
        .transfers
        .inner
        .lock()
        .unwrap()
        .active_downloads
        .get_mut(&client_id)
        .map(|downloads| downloads.remove(&id));
    Json(serde_json::json!({"status":"cancelled"})).into_response()
}

async fn parse_json<T: for<'de> Deserialize<'de>>(
    req: Request,
    limit: usize,
) -> Result<T, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), limit)
        .await
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "Invalid request body", None))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| error_response(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string(), None))
}

fn require_device_id(state: &AppState, req: &Request) -> Result<String, Response> {
    let token = extract_token(req.headers(), req.uri().query().unwrap_or(""))
        .ok_or_else(|| error_response(StatusCode::UNAUTHORIZED, "Missing API Key", None))?;
    let device = state
        .device_store
        .get_device_by_api_key(&token)
        .ok_or_else(|| error_response(StatusCode::FORBIDDEN, "DEVICE_REVOKED", None))?;
    if !device.is_approved {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "DEVICE_REVOKED",
            None,
        ));
    }
    Ok(device.device_id)
}

fn validate_transfer_id(id: &str) -> Result<(), &'static str> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Err("Invalid transfer ID")
    } else {
        Ok(())
    }
}

fn generate_uuid() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],bytes[1],bytes[2],bytes[3],bytes[4],bytes[5],bytes[6],bytes[7],
        bytes[8],bytes[9],bytes[10],bytes[11],bytes[12],bytes[13],bytes[14],bytes[15]
    )
}

async fn count_stale_meta(dir: &Path, exts: &[&str], now: u64, cutoff: u64) -> u64 {
    let mut count = 0u64;
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let matches_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| exts.contains(&e));
        if !matches_ext {
            continue;
        }
        let modified = entry
            .metadata()
            .await
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if modified > 0 && now > modified.saturating_add(cutoff) {
            count += 1;
        }
    }
    count
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
