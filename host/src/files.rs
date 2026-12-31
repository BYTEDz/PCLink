use crate::security::{error_response, extract_token, has_web_session_token, query_param};
use crate::state::AppState;
use axum::{
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use tracing::{debug, warn};

const DOWNLOAD_CHUNK_BYTES: usize = 262_144;

#[derive(Deserialize)]
struct AuthorizeDownloadResp {
    allowed: bool,
    resolved_path: String,
    name: String,
    size: u64,
}

pub async fn native_heartbeat() -> impl IntoResponse {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    Json(serde_json::json!({
        "status": "alive",
        "timestamp": ts,
    }))
}

pub async fn native_download(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let query = req.uri().query().unwrap_or("");
    let raw_path = match query_param(query, "path") {
        Some(p) if !p.is_empty() => p,
        _ => return error_response(StatusCode::BAD_REQUEST, "Path cannot be empty", None),
    };

    let (resolved_path, file_name, file_size) = if has_web_session_token(req.headers()) {
        match authorize_via_python(&state, req.headers(), query, peer).await {
            Ok(info) => (PathBuf::from(info.resolved_path), info.name, info.size),
            Err(resp) => return resp,
        }
    } else {
        let token = extract_token(req.headers(), query);
        let is_share = token
            .as_deref()
            .map(|tk| state.stores.validate_share_token(tk, &raw_path))
            .unwrap_or(false);
        if !is_share {
            let authorized_device = token
                .as_deref()
                .and_then(|tk| state.stores.get_device_by_api_key(tk))
                .filter(|d| d.is_approved && d.permissions.contains("files_read"));
            if authorized_device.is_none() {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Invalid or missing access token",
                    None,
                );
            }
        }
        match validate_local_file_path(&raw_path) {
            Ok((p, name, size)) => (p, name, size),
            Err(resp) => return resp,
        }
    };

    let mut file = match tokio::fs::File::open(&resolved_path).await {
        Ok(f) => f,
        Err(e) => {
            warn!("Failed opening {}: {e}", resolved_path.display());
            return error_response(StatusCode::NOT_FOUND, "File or directory not found", None);
        }
    };
    let file_size = file.metadata().await.map(|m| m.len()).unwrap_or(file_size);
    let quoted_name = encode_rfc5987(&file_name);
    let disposition = format!("attachment; filename*=UTF-8''{quoted_name}");
    let range_header = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());

    if let Some(range_str) = range_header.filter(|r| r.starts_with("bytes=") && file_size > 0) {
        let (start, end) = match parse_byte_range(range_str, file_size) {
            Some(pair) => pair,
            None => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{file_size}"))
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::RANGE_NOT_SATISFIABLE.into_response());
            }
        };
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let chunk_len = (end - start) + 1;
        let stream = ReaderStream::with_capacity(file.take(chunk_len), DOWNLOAD_CHUNK_BYTES);
        debug!(
            "Native Rust 206 stream: {} ({start}-{end}/{file_size})",
            file_name
        );
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{file_size}"),
            )
            .header(header::CONTENT_LENGTH, chunk_len.to_string())
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, disposition)
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let stream = ReaderStream::with_capacity(file, DOWNLOAD_CHUNK_BYTES);
    debug!("Native Rust 200 stream: {} ({file_size} bytes)", file_name);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, file_size.to_string())
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, disposition)
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn parse_byte_range(header_val: &str, file_size: u64) -> Option<(u64, u64)> {
    let spec = header_val.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix_len: u64 = end_s.parse().ok()?;
        if suffix_len == 0 {
            return None;
        }
        let start = file_size.saturating_sub(suffix_len);
        return Some((start, file_size - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= file_size {
        return None;
    }
    let end = if end_s.is_empty() {
        file_size - 1
    } else {
        let parsed_end: u64 = end_s.parse().ok()?;
        if parsed_end < start {
            return None;
        }
        parsed_end.min(file_size - 1)
    };
    Some((start, end))
}

async fn authorize_via_python(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    query: &str,
    peer: SocketAddr,
) -> Result<AuthorizeDownloadResp, Response> {
    let auth_url = if query.is_empty() {
        format!(
            "{}/_internal/authorize-download",
            state.config.upstream_http_base()
        )
    } else {
        format!(
            "{}/_internal/authorize-download?{}",
            state.config.upstream_http_base(),
            query
        )
    };
    let is_wan = headers.contains_key("cf-ray") || headers.contains_key("cf-connecting-ip");
    let mut auth_req = state
        .http_client
        .get(&auth_url)
        .header("x-internal-gateway-secret", &state.config.internal_secret)
        .header("x-forwarded-for", peer.ip().to_string())
        .header("x-pclink-wan-relay", if is_wan { "1" } else { "0" });
    for name in ["x-api-key", "cookie", "x-session-token"] {
        if let Some(val) = headers.get(name) {
            auth_req = auth_req.header(name, val);
        }
    }
    let auth_resp = auth_req.send().await.map_err(|e| {
        warn!("Download auth check failed: {e}");
        error_response(
            StatusCode::BAD_GATEWAY,
            "PCLink Python backend is starting or restarting.",
            None,
        )
    })?;
    let status = auth_resp.status();
    if !status.is_success() {
        let content_type = auth_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("application/json"));
        let err_bytes = auth_resp.bytes().await.unwrap_or_default();
        return Err(Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(err_bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()));
    }
    let parsed: AuthorizeDownloadResp = auth_resp
        .bytes()
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| StatusCode::BAD_GATEWAY.into_response())?;
    if !parsed.allowed {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    Ok(parsed)
}

fn validate_local_file_path(raw_path: &str) -> Result<(PathBuf, String, u64), Response> {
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
        .any(|c| matches!(c, Component::ParentDir))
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
    let resolved = std::fs::canonicalize(&candidate).map_err(|_| {
        error_response(
            StatusCode::NOT_FOUND,
            &format!("Path not found: {raw_path}"),
            None,
        )
    })?;
    if !resolved.starts_with(&home) && !is_under_system_root(&resolved) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            &format!("Access to path denied: {raw_path}"),
            None,
        ));
    }
    let meta = std::fs::metadata(&resolved)
        .map_err(|_| error_response(StatusCode::NOT_FOUND, "File or directory not found", None))?;
    if !meta.is_file() {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "Requested path is not a file",
            None,
        ));
    }
    let name = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .to_string();
    Ok((resolved, name, meta.len()))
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

fn encode_rfc5987(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
