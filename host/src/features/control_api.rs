use crate::core::state::AppState;
use crate::features::discovery::{available_ips, cert_fingerprint, generate_server_id};
use crate::features::files::{encode_rfc5987, validate_user_path};
use axum::{
    extract::State,
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rand::RngCore;
use serde_json::Value;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::TcpListener;
use walkdir::WalkDir;

const CONTROL_PORT: u16 = 9876;
const PUSH_BATCH_SIZE: usize = 100;
const SHARE_TTL_SECS: i64 = 86_400;

pub fn spawn_control_api(state: Arc<AppState>) {
    tokio::spawn(async move {
        let addr = SocketAddr::from(([127, 0, 0, 1], CONTROL_PORT));
        let listener = match TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!("Could not bind native control API on {addr}: {e}");
                return;
            }
        };
        tracing::info!("Native Rust CLI control API active on http://{addr}");

        let app = Router::new()
            .route("/status", get(get_status))
            .route("/crash-info", get(get_crash_info))
            .route("/stop", post(stop_server))
            .route("/restart", post(restart_server))
            .route("/web-url", get(get_web_url))
            .route("/qr-data", get(get_qr_data))
            .route("/relay-status", get(get_relay_status))
            .route("/active-phone", get(get_active_phone))
            .route("/push-to-phone", post(push_to_phone))
            .with_state(state.clone());

        let shutdown_state = state.clone();
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            shutdown_state.shutdown_notify.notified().await;
        });
        if let Err(e) = server.await {
            tracing::warn!("Control API server stopped with error: {e}");
        }
    });
}

async fn get_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let raw_url = state.config_store.get_string("remote_access_url", "");
    let has_token = !state
        .config_store
        .get_string("remote_access_token", "")
        .is_empty();
    let masked_host = if raw_url.is_empty() {
        Value::Null
    } else {
        let clean = raw_url
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/');
        let masked = if clean.len() > 20 {
            format!("{}...{}", &clean[..14], &clean[clean.len() - 10..])
        } else {
            clean.to_string()
        };
        Value::String(masked)
    };

    let relay_state = if !has_token {
        "unlinked"
    } else {
        "active"
    };

    let tombstone_exists = state.config.app_data_dir.join(".last_crash.json").exists();
    Json(serde_json::json!({
        "status": "running",
        "port": state.config.public_port,
        "mobile_api_enabled": true,
        "remote_access_state": relay_state,
        "remote_access_host": masked_host,
        "crashed": false,
        "error": null,
        "has_tombstone": tombstone_exists,
    }))
}

async fn get_crash_info(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let path = state.config.app_data_dir.join(".last_crash.json");
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            return Json(serde_json::json!({
                "crashed": false,
                "active_crash": false,
                "historical_crash": true,
                "error": val.get("error"),
                "traceback": val.get("traceback"),
                "timestamp": val.get("timestamp"),
                "timestamp_iso": val.get("timestamp_iso"),
            }));
        }
    }
    Json(serde_json::json!({
        "crashed": false,
        "active_crash": false,
        "historical_crash": false,
    }))
}

async fn stop_server(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let notify_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        notify_state.shutdown_notify.notify_waiters();
    });
    Json(serde_json::json!({ "message": "PCLink is shutting down." }))
}

async fn restart_server(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    state.restart_notify.notify_one();
    Json(serde_json::json!({ "message": "PCLink is restarting." }))
}

async fn get_web_url(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "url": format!("https://localhost:{}/", state.config.public_port)
    }))
}

async fn get_qr_data(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let ips = available_ips();
    let primary_ip = ips.first().cloned().unwrap_or_else(|| "127.0.0.1".to_string());
    let fingerprint = cert_fingerprint(&state.config.cert_file);
    let mut secret_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut secret_bytes);
    let claim_secret: String = secret_bytes.iter().map(|b| format!("{b:02x}")).collect();

    let payload = serde_json::json!({
        "protocol": "https",
        "ip": primary_ip,
        "port": state.config.public_port,
        "certFingerprint": fingerprint,
        "availableIps": ips,
        "serverId": generate_server_id(),
        "claimSecret": claim_secret,
        "relayUrl": state.config_store.get_string("remote_access_url", ""),
    });
    match serde_json::to_string(&payload) {
        Ok(qr_data) => Json(serde_json::json!({ "qr_data": qr_data })),
        Err(_) => Json(serde_json::json!({ "error": "QR data not available" })),
    }
}

async fn get_relay_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let url = format!("{}/ui/relay/status", state.config.upstream_http_base());
    if let Ok(resp) = state
        .http_client
        .get(&url)
        .header("x-internal-verified-admin", "1")
        .header("x-internal-gateway-secret", &state.config.internal_secret)
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
    {
        if let Ok(bytes) = resp.bytes().await {
            if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                return Json(val);
            }
        }
    }
    let has_token = !state
        .config_store
        .get_string("remote_access_token", "")
        .is_empty();
    Json(serde_json::json!({
        "status": if has_token { "offline" } else { "unlinked" },
        "relay_url": state.config_store.get_string("remote_access_url", ""),
    }))
}

async fn get_active_phone(State(state): State<Arc<AppState>>, uri: Uri) -> impl IntoResponse {
    let target_filter = crate::core::security::query_param(uri.query().unwrap_or(""), "device_id")
        .filter(|s| !s.is_empty());

    let online_devices: Vec<_> = state
        .device_store
        .get_all_devices()
        .into_iter()
        .filter(|d| d.is_approved && state.ws_hub.device_online_status(&d.device_id).0)
        .collect();

    let target = match target_filter {
        Some(ref q) => online_devices.iter().find(|d| {
            d.device_id == *q || d.device_name.eq_ignore_ascii_case(q)
        }),
        None => online_devices.first(),
    };

    let online_list: Vec<Value> = online_devices
        .iter()
        .map(|d| {
            serde_json::json!({
                "device_id": d.device_id,
                "device_name": if d.device_name.is_empty() { &d.device_id } else { &d.device_name },
                "ip": d.current_ip,
            })
        })
        .collect();

    match target {
        Some(d) => Json(serde_json::json!({
            "connected": true,
            "device_id": d.device_id,
            "device_name": if d.device_name.is_empty() { &d.device_id } else { &d.device_name },
            "ip": d.current_ip,
            "devices": online_list,
        })),
        None => Json(serde_json::json!({
            "connected": false,
            "devices": online_list,
        })),
    }
}

async fn push_to_phone(State(state): State<Arc<AppState>>, Json(payload): Json<Value>) -> Response {
    let raw_files = payload
        .get("files")
        .or_else(|| payload.get("paths"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if raw_files.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "detail": "No files specified" })),
        )
            .into_response();
    }

    let target_filter = payload
        .get("device_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());

    let online_devices: Vec<_> = state
        .device_store
        .get_all_devices()
        .into_iter()
        .filter(|d| d.is_approved && state.ws_hub.device_online_status(&d.device_id).0)
        .collect();

    let Some(target) = (match target_filter {
        Some(q) => online_devices
            .iter()
            .find(|d| d.device_id == q || d.device_name.eq_ignore_ascii_case(q)),
        None => online_devices.first(),
    }) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "detail": "No active phone connected" })),
        )
            .into_response();
    };

    let mut prepared_files: Vec<Value> = Vec::new();
    let mut file_errors: Vec<String> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in raw_files {
        let (raw_path, custom_name) = match entry {
            Value::String(s) => (s, None),
            Value::Object(ref map) => (
                map.get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                map.get("name").and_then(|v| v.as_str()).map(ToOwned::to_owned),
            ),
            _ => continue,
        };
        if raw_path.is_empty() {
            continue;
        }

        let resolved = match validate_user_path(&raw_path, true) {
            Ok(p) => p,
            Err(_) => {
                file_errors.push(format!("{raw_path}: Invalid or inaccessible path"));
                continue;
            }
        };

        let candidates: Vec<(PathBuf, String)> = if resolved.is_file() {
            let fallback = resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let rel = sanitize_rel_name(custom_name.as_deref().unwrap_or(&fallback), &fallback);
            vec![(resolved, rel)]
        } else if resolved.is_dir() {
            let parent = resolved.parent().unwrap_or_else(|| Path::new(""));
            let mut list = Vec::new();
            for item in WalkDir::new(&resolved).into_iter().flatten() {
                if item.file_type().is_file() {
                    let full = item.path().to_path_buf();
                    let rel_raw = full
                        .strip_prefix(parent)
                        .unwrap_or(&full)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let fallback = item.file_name().to_string_lossy().to_string();
                    list.push((full, sanitize_rel_name(&rel_raw, &fallback)));
                }
            }
            list
        } else {
            file_errors.push(format!("{raw_path}: Not a valid file"));
            continue;
        };

        for (file_path, rel_name) in candidates {
            let size = std::fs::metadata(&file_path).map(|m| m.len()).unwrap_or(0);
            let path_str = file_path.to_string_lossy().to_string();
            match state
                .share_store
                .create_share(&path_str, &target.device_id, Some(SHARE_TTL_SECS))
            {
                Ok(token) => {
                    let encoded = encode_rfc5987(&path_str);
                    let url = format!("/files/download?path={encoded}&token={token}");
                    prepared_files.push(serde_json::json!({
                        "name": rel_name,
                        "url": url,
                        "size": size,
                    }));
                    total_bytes = total_bytes.saturating_add(size);
                }
                Err(e) => file_errors.push(format!("{path_str}: {e}")),
            }
        }
    }

    if prepared_files.is_empty() {
        let detail = file_errors
            .first()
            .cloned()
            .unwrap_or_else(|| "No valid files found".to_string());
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "detail": detail })),
        )
            .into_response();
    }

    if !state.ws_hub.device_online_status(&target.device_id).0 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "detail": "Target phone is not connected via WebSocket" })),
        )
            .into_response();
    }

    for chunk in prepared_files.chunks(PUSH_BATCH_SIZE) {
        state.ws_hub.send_to_device(
            &target.device_id,
            &serde_json::json!({
                "type": "RECEIVE_FILES",
                "files": chunk,
            }),
        );
    }

    Json(serde_json::json!({
        "ok": true,
        "device_id": target.device_id,
        "device_name": if target.device_name.is_empty() { &target.device_id } else { &target.device_name },
        "count": prepared_files.len(),
        "total_bytes": total_bytes,
        "errors": file_errors,
    }))
    .into_response()
}

fn sanitize_rel_name(raw_name: &str, fallback: &str) -> String {
    let normalized = raw_name.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect();
    if parts.is_empty() {
        fallback.to_string()
    } else {
        parts.join("/")
    }
}
