use crate::core::security::{error_response, query_param};
use crate::core::state::AppState;
use crate::features::discovery::cert_fingerprint;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tracing::{info, warn};
use uuid::Uuid;

struct PendingPairing {
    device_name: String,
    ip: String,
    platform: String,
    tx: Option<oneshot::Sender<bool>>,
}

pub struct PairingStore {
    pending: Mutex<HashMap<String, PendingPairing>>,
}

impl PairingStore {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
        }
    }

    pub fn list_pending(&self) -> Vec<serde_json::Value> {
        let guard = self.pending.lock().unwrap();
        guard
            .iter()
            .map(|(pid, entry)| {
                serde_json::json!({
                    "pairing_id": pid,
                    "device_name": entry.device_name,
                    "ip": entry.ip,
                    "platform": entry.platform,
                })
            })
            .collect()
    }

    pub fn insert(&self, pairing_id: String, device_name: String, ip: String, platform: String) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(
            pairing_id,
            PendingPairing {
                device_name,
                ip,
                platform,
                tx: Some(tx),
            },
        );
        rx
    }

    pub fn decide(&self, pairing_id: &str, approved: bool) -> bool {
        let mut guard = self.pending.lock().unwrap();
        if let Some(entry) = guard.get_mut(pairing_id) {
            if let Some(tx) = entry.tx.take() {
                let _ = tx.send(approved);
                return true;
            }
        }
        false
    }

    pub fn remove(&self, pairing_id: &str) {
        self.pending.lock().unwrap().remove(pairing_id);
    }
}

#[derive(Deserialize)]
pub struct PairingRequestPayload {
    pub device_name: String,
    pub device_id: Option<String>,
    pub device_fingerprint: Option<String>,
    pub client_version: Option<String>,
    pub platform: Option<String>,
    pub hardware_id: Option<String>,
}

#[derive(Deserialize)]
pub struct IpChangePayload {
    #[allow(dead_code)]
    pub device_id: String,
    pub old_ip: String,
    pub new_ip: String,
}

#[derive(Deserialize)]
struct PairingDecisionPayload {
    pairing_id: Option<String>,
}

fn require_admin(req: &Request) -> Result<(), Response> {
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

pub async fn pairing_request(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<PairingRequestPayload>,
) -> Response {
    let client_ip = peer.ip().to_string();
    let hw_id = payload.hardware_id.clone().unwrap_or_default();
    if !hw_id.is_empty() && state.device_store.is_hardware_banned(&hw_id) {
        warn!("Blocked pairing request from banned hardware ID: {hw_id}");
        return error_response(
            StatusCode::FORBIDDEN,
            &format!("This device ({hw_id}) has been permanently banned from this server."),
            None,
        );
    }

    let resolved_device_id = payload
        .device_id
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| payload.hardware_id.clone().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let platform = payload.platform.clone().unwrap_or_default();
    let pairing_id = Uuid::new_v4().to_string();

    let rx = state.pairing.insert(
        pairing_id.clone(),
        payload.device_name.clone(),
        client_ip.clone(),
        platform.clone(),
    );

    state.ws_hub.broadcast_ui(&serde_json::json!({
        "type": "pairing_request",
        "data": {
            "pairing_id": pairing_id,
            "device_name": payload.device_name,
            "ip": client_ip,
            "platform": platform,
            "hardware_id": payload.hardware_id,
        }
    }));

    let decision = tokio::time::timeout(Duration::from_secs(30), rx).await;
    state.pairing.remove(&pairing_id);

    match decision {
        Ok(Ok(true)) => {
            let is_existing = state
                .device_store
                .get_device_by_id(&resolved_device_id)
                .is_some();
            let default_perms = state.config_store.get_default_permissions();
            let device = match state.device_store.register_device(
                &resolved_device_id,
                &payload.device_name,
                payload.device_fingerprint.as_deref().unwrap_or(""),
                &platform,
                payload.client_version.as_deref().unwrap_or(""),
                &client_ip,
                &hw_id,
                &default_perms,
            ) {
                Ok(d) => d,
                Err(e) => return error_response(StatusCode::FORBIDDEN, &e, None),
            };
            let api_key = if is_existing {
                state
                    .device_store
                    .rotate_api_key(&resolved_device_id)
                    .ok()
                    .flatten()
                    .unwrap_or(device.api_key)
            } else {
                device.api_key
            };
            let _ = state.device_store.approve_device(&resolved_device_id);
            state
                .ws_hub
                .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
            info!(
                "Pairing approved natively for '{}' ({resolved_device_id})",
                payload.device_name
            );
            Json(serde_json::json!({
                "status": "approved",
                "api_key": api_key,
                "cert_fingerprint": cert_fingerprint(&state.config.cert_file),
            }))
            .into_response()
        }
        Ok(Ok(false)) => error_response(StatusCode::FORBIDDEN, "PAIRING_DENIED", None),
        Ok(Err(_)) => error_response(StatusCode::FORBIDDEN, "PAIRING_FAILED", None),
        Err(_) => error_response(StatusCode::REQUEST_TIMEOUT, "PAIRING_TIMEOUT", None),
    }
}

pub async fn list_pending_pairings(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    Json(serde_json::json!({ "requests": state.pairing.list_pending() })).into_response()
}

pub async fn approve_pairing(State(state): State<Arc<AppState>>, req: Request) -> Response {
    handle_pairing_decision(state, req, true).await
}

pub async fn deny_pairing(State(state): State<Arc<AppState>>, req: Request) -> Response {
    handle_pairing_decision(state, req, false).await
}

async fn handle_pairing_decision(state: Arc<AppState>, req: Request, approved: bool) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let query_id = query_param(req.uri().query().unwrap_or(""), "pairing_id");
    let body_id = axum::body::to_bytes(req.into_body(), 16 * 1024)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<PairingDecisionPayload>(&b).ok())
        .and_then(|p| p.pairing_id);
    let Some(pairing_id) = body_id.or(query_id).filter(|s| !s.is_empty()) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "Request not found or ID missing",
            None,
        );
    };
    if state.pairing.decide(&pairing_id, approved) {
        Json(serde_json::json!({ "status": "success" })).into_response()
    } else {
        error_response(
            StatusCode::NOT_FOUND,
            "Request not found or ID missing",
            None,
        )
    }
}

pub async fn pairing_reconnect(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let api_key = req
        .headers()
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let Some(api_key) = api_key.filter(|k| !k.is_empty()) else {
        return error_response(StatusCode::UNAUTHORIZED, "MISSING_API_KEY", None);
    };
    let Some(device) = state.device_store.get_device_by_api_key(&api_key) else {
        return error_response(StatusCode::UNAUTHORIZED, "INVALID_API_KEY", None);
    };
    if !device.is_approved {
        return error_response(StatusCode::FORBIDDEN, "DEVICE_NOT_APPROVED", None);
    }

    let _ = axum::body::to_bytes(req.into_body(), 64 * 1024).await;
    let client_ip = peer.ip().to_string();
    let _ = state
        .device_store
        .update_device_ip(&device.device_id, &client_ip);
    let _ = state
        .device_store
        .update_device_last_seen(&device.device_id);

    info!(
        "Silent reconnect: device '{}' from {}",
        device.device_name, client_ip
    );
    Json(serde_json::json!({
        "status": "ok",
        "device_id": device.device_id,
        "cert_fingerprint": cert_fingerprint(&state.config.cert_file),
    }))
    .into_response()
}

pub async fn notify_ip_change(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let api_key = req
        .headers()
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let Some(api_key) = api_key.filter(|k| !k.is_empty()) else {
        return error_response(StatusCode::UNAUTHORIZED, "MISSING_API_KEY", None);
    };
    let Some(device) = state.device_store.get_device_by_api_key(&api_key) else {
        return error_response(StatusCode::FORBIDDEN, "UNAUTHORIZED", None);
    };
    if !device.is_approved {
        return error_response(StatusCode::FORBIDDEN, "UNAUTHORIZED", None);
    }

    let bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: IpChangePayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid payload: {e}"),
                None,
            )
        }
    };

    let new_ip = if peer.ip().is_unspecified() {
        payload.new_ip
    } else {
        peer.ip().to_string()
    };
    let _ = state
        .device_store
        .update_device_ip(&device.device_id, &new_ip);
    info!(
        "IP change logged for '{}': {} -> {}",
        device.device_name, payload.old_ip, new_ip
    );
    Json(serde_json::json!({ "status": "ok" })).into_response()
}
