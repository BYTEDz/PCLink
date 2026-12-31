use crate::proxy::proxy_http;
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
    let has_e2ee = req
        .headers()
        .get("x-pclink-e2ee")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("gcm-v1"))
        .unwrap_or(false);

    if has_e2ee {
        return proxy_http(state, req, peer).await;
    }

    let query = req.uri().query().unwrap_or("");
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

    let is_wan =
        req.headers().contains_key("cf-ray") || req.headers().contains_key("cf-connecting-ip");

    let mut auth_req = state
        .http_client
        .get(&auth_url)
        .header("x-internal-gateway-secret", &state.config.internal_secret)
        .header("x-forwarded-for", peer.ip().to_string())
        .header("x-pclink-wan-relay", if is_wan { "1" } else { "0" });

    for name in ["x-api-key", "cookie", "x-session-token"] {
        if let Some(val) = req.headers().get(name) {
            auth_req = auth_req.header(name, val);
        }
    }

    let auth_resp = match auth_req.send().await {
        Ok(r) => r,
        Err(e) => {
            warn!("Download auth check failed: {e}");
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({
                    "code": "BACKEND_UNAVAILABLE",
                    "message": "PCLink Python backend is starting or restarting.",
                    "retryable": true,
                })),
            )
                .into_response();
        }
    };

    let auth_status = auth_resp.status();
    if !auth_status.is_success() {
        let content_type = auth_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("application/json"));
        let err_bytes = auth_resp.bytes().await.unwrap_or_default();
        return Response::builder()
            .status(auth_status)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(err_bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let auth_info: AuthorizeDownloadResp = match auth_resp.bytes().await {
        Ok(b) => match serde_json::from_slice(&b) {
            Ok(parsed) => parsed,
            Err(e) => {
                warn!("Invalid authorize-download response: {e}");
                return StatusCode::BAD_GATEWAY.into_response();
            }
        },
        Err(e) => {
            warn!("Failed reading authorize-download body: {e}");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };

    if !auth_info.allowed {
        return StatusCode::FORBIDDEN.into_response();
    }

    let mut file = match tokio::fs::File::open(&auth_info.resolved_path).await {
        Ok(f) => f,
        Err(e) => {
            warn!("Failed opening {}: {e}", auth_info.resolved_path);
            return StatusCode::NOT_FOUND.into_response();
        }
    };

    let file_size = match file.metadata().await {
        Ok(m) => m.len(),
        Err(_) => auth_info.size,
    };

    let quoted_name = encode_rfc5987(&auth_info.name);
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
            auth_info.name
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
    debug!(
        "Native Rust 200 stream: {} ({file_size} bytes)",
        auth_info.name
    );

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
