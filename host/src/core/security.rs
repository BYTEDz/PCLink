use crate::core::state::AppState;
use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::{error, warn};

const MAX_E2EE_BODY_BYTES: usize = 32 * 1024 * 1024;

const SERVICE_PERMISSION_MAP: &[(&str, &str)] = &[
    ("/files/upload", "files_write"),
    ("/files/delete", "files_write"),
    ("/files/compress", "files_write"),
    ("/files/extract", "files_write"),
    ("/files/create-folder", "files_write"),
    ("/files/rename", "files_write"),
    ("/files/batch-rename", "files_write"),
    ("/files/paste", "files_write"),
    ("/files/browse", "files_read"),
    ("/files/thumbnail", "files_read"),
    ("/files/download", "files_read"),
    ("/files/media-info", "files_read"),
    ("/files/stream", "files_read"),
    ("/files", "files_read"),
    ("/phone/files", "files_read"),
    ("/system/processes", "processes"),
    ("/system/power", "power"),
    ("/system/volume", "media"),
    ("/system", "power"),
    ("/info", "info"),
    ("/input", "input"),
    ("/media", "media"),
    ("/terminal", "terminal"),
    ("/macro", "macros"),
    ("/applications", "apps"),
    ("/api/applications", "apps"),
    ("/utils/clipboard", "input"),
    ("/utils/screenshot", "screenshot"),
    ("/utils/command", "terminal"),
    ("/utils", "input"),
    ("/api/extensions", "extensions"),
    ("/extensions", "extensions"),
    ("/desktop-streaming", "desktop_streaming"),
];

const WAN_BLOCKED_PREFIXES: &[&str] = &[
    "/_host",
    "/pairing",
    "/ui/pairing",
    "/relay/activate",
    "/qr-payload",
    "/docs",
    "/redoc",
    "/openapi.json",
    "/auth/factory-reset",
    "/open-data-dir",
    "/desktop-streaming",
    "/audio",
    "/system/wake-on-lan",
];

const WAN_PLAINTEXT_WHITELIST: &[&str] = &[
    "/heartbeat",
    "/status",
    "/files/download/chunk/",
    "/terminal",
    "/static",
    "/favicon.ico",
];

const SERVICE_WHITELIST: &[&str] = &[
    "/heartbeat",
    "/auth/check",
    "/auth/login",
    "/status",
    "/qr-payload",
    "/system/wake-on-lan",
    "/favicon.ico",
    "/extensions/sdk",
    "/extensions/theme",
];

pub async fn security_middleware(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    req.headers_mut().remove("x-internal-verified-admin");
    req.headers_mut().remove("x-internal-gateway-secret");

    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let query = req.uri().query().unwrap_or("").to_string();
    let is_wan_relay =
        req.headers().contains_key("cf-ray") || req.headers().contains_key("cf-connecting-ip");

    if is_wan_relay
        && WAN_BLOCKED_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
    {
        warn!("BLOCKED: LAN-only endpoint accessed over WAN relay: {path}");
        return error_response(StatusCode::FORBIDDEN, "ENDPOINT_FORBIDDEN_OVER_WAN", None);
    }
    if path.starts_with("/_host/") {
        return next.run(req).await;
    }

    let has_e2ee = req
        .headers()
        .get("x-pclink-e2ee")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("gcm-v1"))
        .unwrap_or(false);

    if is_wan_relay && !has_e2ee && !is_wan_plaintext_allowed(&method, &path) {
        let req_path = query_param(&query, "path");
        let req_token = query_param(&query, "token");
        let valid_share = method == Method::GET
            && path == "/files/download"
            && req_path
                .as_deref()
                .zip(req_token.as_deref())
                .map(|(p, t)| state.share_store.validate_share_token(t, p))
                .unwrap_or(false);
        if !valid_share {
            warn!("BLOCKED: Plaintext WAN request without E2EE: {method} {path}");
            return error_response(StatusCode::FORBIDDEN, "E2EE_REQUIRED_OVER_WAN", None);
        }
    }

    let token = extract_token(req.headers(), &query);
    let peer_ip = peer.ip().to_string();
    let is_internal_cli = !is_wan_relay
        && peer.ip().is_loopback()
        && req
            .headers()
            .get("x-internal-auth")
            .and_then(|v| v.to_str().ok())
            == Some("true");
    let is_admin = is_internal_cli
        || extract_web_session_token(req.headers())
            .map(|session_token| {
                state
                    .web_auth
                    .validate_session(&session_token, Some(&peer_ip))
            })
            .unwrap_or(false);
    if is_admin {
        req.headers_mut()
            .insert("x-internal-verified-admin", HeaderValue::from_static("1"));
    }
    req.headers_mut().insert(
        "x-internal-gateway-secret",
        HeaderValue::from_str(&state.config.internal_secret)
            .unwrap_or_else(|_| HeaderValue::from_static("")),
    );

    let mut e2ee_aes_key: Option<[u8; 32]> = None;
    if has_e2ee {
        if let Some(ref tk) = token {
            if let Some(device) = state.device_store.get_device_by_api_key(tk) {
                if let Ok(aes_key) = state.e2ee.derive_key(&device.api_key) {
                    let (mut parts, body) = req.into_parts();
                    let body_bytes = match to_bytes(body, MAX_E2EE_BODY_BYTES).await {
                        Ok(b) => b,
                        Err(e) => {
                            error!("Failed reading E2EE request body on {path}: {e}");
                            return error_response(
                                StatusCode::BAD_REQUEST,
                                "E2EE_DECRYPTION_FAILED",
                                None,
                            );
                        }
                    };
                    let final_body = if !body_bytes.is_empty() {
                        match state.e2ee.decrypt(&body_bytes, &aes_key) {
                            Ok(decrypted) => {
                                let trimmed = trim_ascii(&decrypted);
                                let is_json = !trimmed.is_empty()
                                    && (matches!(trimmed[0], b'{' | b'[') || trimmed == b"null");
                                parts.headers.insert(
                                    header::CONTENT_TYPE,
                                    HeaderValue::from_static(if is_json {
                                        "application/json; charset=utf-8"
                                    } else {
                                        "application/octet-stream"
                                    }),
                                );
                                if let Ok(len_val) =
                                    HeaderValue::from_str(&decrypted.len().to_string())
                                {
                                    parts.headers.insert(header::CONTENT_LENGTH, len_val);
                                }
                                Body::from(decrypted)
                            }
                            Err(e) => {
                                error!("E2EE decryption failure on {path}: {e}");
                                return error_response(
                                    StatusCode::BAD_REQUEST,
                                    "E2EE_DECRYPTION_FAILED",
                                    None,
                                );
                            }
                        }
                    } else {
                        Body::empty()
                    };
                    parts.headers.remove("x-pclink-e2ee");
                    req = Request::from_parts(parts, final_body);
                    e2ee_aes_key = Some(aes_key);
                }
            }
        }
    }

    let is_service_whitelisted = SERVICE_WHITELIST.iter().any(|p| path.starts_with(p))
        || (path.starts_with("/ui") && !path.starts_with("/ui/services"))
        || path.starts_with("/static");

    if !is_service_whitelisted {
        if let Some(target_service) = SERVICE_PERMISSION_MAP
            .iter()
            .find(|(prefix, _)| path.starts_with(prefix))
            .map(|(_, svc)| *svc)
        {
            if !state.config_store.is_service_enabled(target_service, true) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    &format!("The '{target_service}' service is currently disabled globally."),
                    Some(serde_json::json!({
                        "service": target_service,
                        "action": "ENABLE_SERVICE_IN_UI",
                    })),
                );
            }

            if !is_admin {
                let mut authorized = false;
                if path.starts_with("/files/download") {
                    if let (Some(req_path), Some(tk)) =
                        (query_param(&query, "path"), token.as_deref())
                    {
                        authorized = state.share_store.validate_share_token(tk, &req_path);
                    }
                }
                if !authorized {
                    match token.as_deref() {
                        Some(tk) => {
                            if let Some(device) = state.device_store.get_device_by_api_key(tk) {
                                if !device.is_approved {
                                    return error_response(
                                        StatusCode::FORBIDDEN,
                                        "DEVICE_REVOKED",
                                        None,
                                    );
                                }
                                if !device.permissions.contains(target_service) {
                                    return error_response(
                                        StatusCode::FORBIDDEN,
                                        "PERMISSION_DENIED",
                                        Some(serde_json::json!({ "required": target_service })),
                                    );
                                }
                                authorized = true;
                            }
                        }
                        None => {}
                    }
                }
                if !authorized {
                    return error_response(
                        StatusCode::FORBIDDEN,
                        "AUTHENTICATION_REQUIRED",
                        Some(serde_json::json!({ "service": target_service })),
                    );
                }
            }
        }
    }

    let response = next.run(req).await;
    let is_sse = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"));
    let is_streaming_download = is_sse
        || path == "/files/download"
        || path.starts_with("/files/download/chunk/")
        || path.starts_with("/files/stream");
    if let Some(aes_key) = e2ee_aes_key {
        if response.status().as_u16() < 400 && !is_streaming_download {
            let (mut parts, body) = response.into_parts();
            let plain = match to_bytes(body, MAX_E2EE_BODY_BYTES).await {
                Ok(plain) => plain,
                Err(e) => {
                    error!("Failed buffering E2EE response on {path}: {e}");
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "E2EE_RESPONSE_FAILED",
                        None,
                    );
                }
            };
            if plain.is_empty() {
                return Response::from_parts(parts, Body::empty());
            }
            if let Ok(encrypted) = state.e2ee.encrypt(&plain, &aes_key) {
                parts
                    .headers
                    .insert("x-pclink-e2ee", HeaderValue::from_static("gcm-v1"));
                parts.headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                if let Ok(len_val) = HeaderValue::from_str(&encrypted.len().to_string()) {
                    parts.headers.insert(header::CONTENT_LENGTH, len_val);
                }
                return Response::from_parts(parts, Body::from(encrypted));
            }
            return Response::from_parts(parts, Body::from(plain));
        }
    }
    response
}

pub fn extract_token(headers: &HeaderMap, query: &str) -> Option<String> {
    for key in ["token", "x-api-key", "api_key"] {
        if let Some(v) = query_param(query, key) {
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    if let Some(v) = headers.get("x-api-key").and_then(|h| h.to_str().ok()) {
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    if let Some(v) = cookie_value(headers, "pclink_device_token") {
        if !v.is_empty() {
            return Some(v);
        }
    }
    None
}

pub fn extract_web_session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = cookie_value(headers, "pclink_session") {
        if !value.is_empty() {
            return Some(value);
        }
    }
    headers
        .get("x-session-token")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

pub fn require_admin(req: &Request) -> Result<(), Response> {
    if req
        .headers()
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        == Some("1")
    {
        Ok(())
    } else {
        Err(error_response(
            StatusCode::UNAUTHORIZED,
            "No session token",
            None,
        ))
    }
}

pub fn query_param(query: &str, name: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (percent_decode_query(k), percent_decode_query(v)),
            None => (percent_decode_query(pair), String::new()),
        };
        if k == name {
            return Some(v);
        }
    }
    None
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie_str = headers.get(header::COOKIE)?.to_str().ok()?;
    for item in cookie_str.split(';') {
        let (k, v) = item.trim().split_once('=')?;
        if k.trim() == name {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn is_wan_plaintext_allowed(method: &Method, path: &str) -> bool {
    if WAN_PLAINTEXT_WHITELIST.iter().any(|w| path.starts_with(w)) {
        return true;
    }
    if *method == Method::GET || *method == Method::OPTIONS {
        if path.starts_with("/api/applications/icon") || path.starts_with("/applications/icon") {
            return true;
        }
        if path.contains("/broker/") || path.starts_with("/extensions/broker") {
            return false;
        }
        if path.starts_with("/extensions/") {
            return true;
        }
    }
    false
}

pub fn error_response(
    status: StatusCode,
    message: &str,
    details: Option<serde_json::Value>,
) -> Response {
    let code = match status {
        StatusCode::BAD_REQUEST => "BAD_REQUEST",
        StatusCode::UNAUTHORIZED => "UNAUTHORIZED",
        StatusCode::FORBIDDEN => "FORBIDDEN",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::CONFLICT => "CONFLICT",
        StatusCode::SERVICE_UNAVAILABLE => "SERVICE_UNAVAILABLE",
        _ => "INTERNAL_ERROR",
    };
    let retryable = matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    );
    let body = serde_json::json!({
        "code": code,
        "message": message,
        "retryable": retryable,
        "details": details,
        "detail": message,
    });
    (status, Json(body)).into_response()
}

fn percent_decode_query(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(0);
    if start >= end {
        &[]
    } else {
        &bytes[start..end]
    }
}
