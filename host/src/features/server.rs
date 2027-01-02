use crate::core::security::{error_response, require_admin};
use crate::core::state::AppState;
use crate::features::discovery::{available_ips, cert_fingerprint, generate_server_id};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SERVER_VERSION: &str = "5.2.2";
const CLAIM_TTL: Duration = Duration::from_secs(180);

struct ClaimSession {
    secret: String,
    expires_at: Instant,
}

pub struct ServerMeta {
    started_at_unix: f64,
    claim_session: Mutex<Option<ClaimSession>>,
    announced: Mutex<HashMap<String, Value>>,
}

impl ServerMeta {
    pub fn new() -> Self {
        let started_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        Self {
            started_at_unix,
            claim_session: Mutex::new(None),
            announced: Mutex::new(HashMap::new()),
        }
    }

    pub fn issue_claim_secret(&self) -> String {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        *self.claim_session.lock().unwrap() = Some(ClaimSession {
            secret: secret.clone(),
            expires_at: Instant::now() + CLAIM_TTL,
        });
        secret
    }

    #[allow(dead_code)]
    pub fn consume_claim_secret(&self, candidate: &str) -> bool {
        let mut guard = self.claim_session.lock().unwrap();
        let valid = guard.as_ref().is_some_and(|s| {
            Instant::now() <= s.expires_at
                && s.secret.len() == candidate.len()
                && s.secret
                    .bytes()
                    .zip(candidate.bytes())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0
        });
        if valid {
            *guard = None;
        }
        valid
    }
}

pub async fn server_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let caps = resolve_capabilities(&state);
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        _ => "linux",
    };
    Json(serde_json::json!({
        "status": "running",
        "server_running": true,
        "web_ui_running": true,
        "mobile_api_enabled": true,
        "version": SERVER_VERSION,
        "safe_mode": false,
        "capabilities": caps,
        "ai": {
            "control_base": "/ai",
            "inference_base": "/ai/v1",
        },
        "server_id": generate_server_id(),
        "port": state.config.public_port,
        "platform": platform,
        "start_time": state.server_meta.started_at_unix,
    }))
}

fn resolve_capabilities(state: &AppState) -> Vec<&'static str> {
    let mut caps = vec![
        "input",
        "smart_clipboard",
        "power_control",
        "macros",
        "wake_on_lan",
        "ai_local",
    ];
    if state.config_store.is_service_enabled("files_read", true) {
        caps.push("file_browser");
    }
    if state.config_store.get_bool("enable_remote_access", true) {
        caps.push("remote_access");
        caps.push("e2ee_wan");
    }
    if state.config_store.is_service_enabled("terminal", false)
        && state.config_store.get_bool("allow_terminal_access", false)
    {
        caps.push("terminal");
    }
    if state.config_store.is_service_enabled("extensions", true)
        && state.config_store.get_bool("allow_extensions", false)
    {
        caps.push("extensions");
    }
    if state
        .config_store
        .is_service_enabled("desktop_streaming", true)
    {
        caps.push("desktop_streaming");
    }
    caps
}

pub async fn get_qr_payload(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let ips = available_ips();
    let primary_ip = ips.first().cloned().unwrap_or_else(|| "127.0.0.1".to_string());
    let fingerprint = cert_fingerprint(&state.config.cert_file);
    let claim_secret = state.server_meta.issue_claim_secret();
    let relay_url = state.config_store.get_string("remote_access_url", "");

    Json(serde_json::json!({
        "protocol": "https",
        "ip": primary_ip,
        "port": state.config.public_port,
        "certFingerprint": fingerprint,
        "availableIps": ips,
        "serverId": generate_server_id(),
        "claimSecret": claim_secret,
        "remoteAccessUrl": if relay_url.is_empty() { Value::Null } else { Value::String(relay_url.clone()) },
        "relayUrl": relay_url,
    }))
}

#[derive(Deserialize)]
pub struct AnnouncePayload {
    pub name: String,
    pub local_ip: Option<String>,
    pub platform: Option<String>,
    pub client_version: Option<String>,
    pub device_id: Option<String>,
}

pub async fn announce_device(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<AnnouncePayload>,
) -> impl IntoResponse {
    let client_ip = peer.ip().to_string();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);

    let is_new = {
        let mut map = state.server_meta.announced.lock().unwrap();
        let entry = serde_json::json!({
            "last_seen": now,
            "name": payload.name,
            "ip": client_ip,
            "local_ip": payload.local_ip,
            "platform": payload.platform,
            "client_version": payload.client_version,
            "device_id": payload.device_id,
        });
        map.insert(client_ip.clone(), entry).is_none()
    };

    if is_new {
        tracing::info!("Device announced: {} ({})", payload.name, client_ip);
    }
    Json(serde_json::json!({ "status": "announced" }))
}

pub async fn load_server_settings(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let notifications = state
        .config_store
        .get_value("notifications")
        .unwrap_or_else(|| serde_json::json!({}));

    Json(serde_json::json!({
        "auto_start": state.config_store.get_bool("auto_start", false),
        "allow_terminal_access": state.config_store.get_bool("allow_terminal_access", false),
        "allow_extensions": state.config_store.get_bool("allow_extensions", false),
        "allow_insecure_shell": state.config_store.get_bool("allow_insecure_shell", false),
        "notifications": notifications,
        "server_port": state.config_store.get_u64("server_port", state.config.public_port as u64),
        "theme": state.config_store.get_string("theme", "system"),
        "enable_remote_access": state.config_store.get_bool("enable_remote_access", true),
        "remote_access_url": state.config_store.get_string("remote_access_url", ""),
    }))
    .into_response()
}

pub async fn save_server_settings(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 256 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let Ok(Value::Object(data)) = serde_json::from_slice::<Value>(&bytes) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid settings payload", None);
    };

    let keys: Vec<String> = data.keys().cloned().collect();
    let needs_python_sync = data.contains_key("auto_start") || data.contains_key("allow_extensions");

    for (key, val) in &data {
        if key == "notifications" {
            let mut merged = match state.config_store.get_value("notifications") {
                Some(Value::Object(m)) => m,
                _ => serde_json::Map::new(),
            };
            if let Value::Object(patch) = val {
                for (nk, nv) in patch {
                    merged.insert(nk.clone(), nv.clone());
                }
            }
            if let Err(e) = state
                .config_store
                .set_value("notifications", Value::Object(merged))
            {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None);
            }
            continue;
        }
        if matches!(
            key.as_str(),
            "auto_start"
                | "allow_terminal_access"
                | "allow_extensions"
                | "allow_insecure_shell"
                | "theme"
                | "server_port"
                | "bridge_enabled"
                | "enable_remote_access"
        ) {
            if let Err(e) = state.config_store.set_value(key, val.clone()) {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None);
            }
        }
    }

    // Forward OS autostart / extension reload side-effects to Python while it still owns them
    if needs_python_sync {
        let url = format!("{}/settings/save", state.config.upstream_http_base());
        let _ = state
            .http_client
            .post(&url)
            .header("x-internal-verified-admin", "1")
            .header("x-internal-gateway-secret", &state.config.internal_secret)
            .header("content-type", "application/json")
            .body(bytes)
            .send()
            .await;
    }

    tracing::info!("Server settings updated: {keys:?}");
    Json(serde_json::json!({
        "status": "success",
        "message": "Settings saved successfully",
    }))
    .into_response()
}

pub async fn open_data_dir(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let is_wan =
        req.headers().contains_key("cf-ray") || req.headers().contains_key("cf-connecting-ip");
    if is_wan || !peer.ip().is_loopback() {
        return error_response(
            StatusCode::FORBIDDEN,
            "WAN access denied: endpoint is restricted to local host",
            None,
        );
    }

    let dir = state.config.app_data_dir.clone();
    let dir_str = dir.to_string_lossy().to_string();
    let _ = tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        let _ = Command::new("explorer")
            .arg(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        #[cfg(target_os = "macos")]
        let _ = Command::new("open").arg(&dir).spawn();
        #[cfg(target_os = "linux")]
        let _ = Command::new("xdg-open")
            .arg(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    })
    .await;

    Json(serde_json::json!({ "status": "success", "path": dir_str })).into_response()
}

pub async fn check_for_updates() -> impl IntoResponse {
    let Ok(client) = reqwest::Client::builder()
        .user_agent("PCLink-Server")
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return Json(serde_json::json!({
            "update_available": false,
            "offline": true,
            "error": "HTTP client error",
        }));
    };

    let Ok(resp) = client
        .get("https://api.github.com/repos/BYTEDz/pclink/releases/latest")
        .send()
        .await
    else {
        return Json(serde_json::json!({
            "update_available": false,
            "offline": true,
            "error": "Unreachable",
        }));
    };

    if !resp.status().is_success() {
        return Json(serde_json::json!({
            "update_available": false,
            "error": "Failed to check for updates",
        }));
    }

    let Ok(bytes) = resp.bytes().await else {
        return Json(serde_json::json!({
            "update_available": false,
            "error": "Failed reading update response",
        }));
    };
    let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
        return Json(serde_json::json!({
            "update_available": false,
            "error": "Invalid update response",
        }));
    };

    let latest = data
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim_start_matches('v');
    let update_available = parse_semver(latest) > parse_semver(SERVER_VERSION);
    let body: String = data
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(500)
        .collect();

    Json(serde_json::json!({
        "update_available": update_available,
        "current_version": SERVER_VERSION,
        "latest_version": latest,
        "download_url": data.get("html_url"),
        "release_notes": body,
    }))
}

fn parse_semver(v: &str) -> Vec<u32> {
    v.split('.')
        .filter_map(|p| p.parse::<u32>().ok())
        .collect()
}
