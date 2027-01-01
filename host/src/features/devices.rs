use crate::core::device_store::normalize_permissions_list;
use crate::core::security::{error_response, query_param};
use crate::core::state::AppState;
use crate::features::discovery::generate_server_id;
use axum::{
    extract::{Path as AxumPath, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::sync::Arc;
use tracing::{error, info};

#[derive(Deserialize)]
struct SinglePermPayload {
    permission: String,
    #[serde(default)]
    enabled: bool,
}

#[derive(Deserialize)]
struct BulkPermPayload {
    #[serde(default)]
    permissions: Vec<String>,
}

#[derive(Deserialize)]
struct ServiceTogglePayload {
    name: String,
    enabled: bool,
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

pub async fn get_connected_devices(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let include_unapproved = query_param(req.uri().query().unwrap_or(""), "include_unapproved")
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");

    let mut devices = Vec::new();
    for dev in state.device_store.get_all_devices() {
        if !dev.is_approved && !include_unapproved {
            continue;
        }
        let (is_online, ws_relay) = state.ws_hub.device_online_status(&dev.device_id);
        let is_relay = is_online && (ws_relay || !is_private_ip_str(&dev.current_ip));
        let connection_type = if is_relay {
            "relay"
        } else if is_online {
            "lan"
        } else {
            "offline"
        };
        devices.push(serde_json::json!({
            "id": dev.device_id,
            "name": dev.device_name,
            "ip": dev.current_ip,
            "platform": dev.platform,
            "client_version": dev.client_version,
            "last_seen": dev.last_seen,
            "permissions": dev.permissions.join(","),
            "is_approved": dev.is_approved,
            "is_online": is_online,
            "is_relay": is_relay,
            "connection_type": connection_type,
        }));
    }

    Json(serde_json::json!({ "devices": devices })).into_response()
}

pub async fn remove_all_devices(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let mut removed_count = 0u64;
    for dev in state.device_store.get_all_devices() {
        if dev.is_approved && state.device_store.revoke_device(&dev.device_id).unwrap_or(false) {
            state.ws_hub.disconnect_device(&dev.device_id);
            removed_count += 1;
        }
    }
    state
        .ws_hub
        .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
    info!("Removed {removed_count} devices via native Rust handler");
    Json(serde_json::json!({ "status": "success", "removed_count": removed_count })).into_response()
}

pub async fn revoke_single_device(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let Some(device_id) =
        query_param(req.uri().query().unwrap_or(""), "device_id").filter(|s| !s.is_empty())
    else {
        return error_response(StatusCode::UNPROCESSABLE_ENTITY, "Missing device_id", None);
    };
    match state.device_store.revoke_device(&device_id) {
        Ok(true) => {
            state.ws_hub.disconnect_device(&device_id);
            state
                .ws_hub
                .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
            info!("Revoked device {device_id}");
            Json(serde_json::json!({ "status": "success", "message": "Device access revoked" }))
                .into_response()
        }
        Ok(false) => error_response(StatusCode::NOT_FOUND, "Device not found", None),
        Err(e) => {
            error!("Failed to revoke device {device_id}: {e}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None)
        }
    }
}

pub async fn ban_device(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let query = req.uri().query().unwrap_or("");
    let Some(device_id) = query_param(query, "device_id").filter(|s| !s.is_empty()) else {
        return error_response(StatusCode::UNPROCESSABLE_ENTITY, "Missing device_id", None);
    };
    let reason = query_param(query, "reason").unwrap_or_else(|| "Manual ban".to_string());
    let Some(device) = state.device_store.get_device_by_id(&device_id) else {
        return error_response(StatusCode::NOT_FOUND, "Device not found", None);
    };

    if device.hardware_id.is_empty() {
        let _ = state.device_store.revoke_device(&device_id);
        state.ws_hub.disconnect_device(&device_id);
        state
            .ws_hub
            .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
        return Json(serde_json::json!({
            "status": "success",
            "message": "Device revoked; HW ban skipped (no ID)."
        }))
        .into_response();
    }

    match state
        .device_store
        .ban_hardware(&device.hardware_id, &reason)
    {
        Ok(revoked_ids) => {
            for id in revoked_ids {
                state.ws_hub.disconnect_device(&id);
            }
            state.ws_hub.disconnect_device(&device_id);
            state
                .ws_hub
                .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
            Json(serde_json::json!({
                "status": "success",
                "message": format!("Device {} (HW: {}) banned.", device.device_name, device.hardware_id),
            }))
            .into_response()
        }
        Err(e) => {
            error!("Failed to ban device {device_id}: {e}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None)
        }
    }
}

pub async fn unban_hardware(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let Some(hardware_id) =
        query_param(req.uri().query().unwrap_or(""), "hardware_id").filter(|s| !s.is_empty())
    else {
        return error_response(StatusCode::UNPROCESSABLE_ENTITY, "Missing hardware_id", None);
    };
    match state.device_store.unban_hardware(&hardware_id) {
        Ok(true) => Json(serde_json::json!({
            "status": "success",
            "message": format!("Hardware ID {hardware_id} unbanned."),
        }))
        .into_response(),
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "Hardware ID not found in blacklist.",
            None,
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None),
    }
}

pub async fn update_default_permissions(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: BulkPermPayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid payload: {e}"),
                None,
            )
        }
    };
    let normalized = normalize_permissions_list(&payload.permissions);
    if let Err(e) = state.config_store.set_default_permissions(&normalized) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None);
    }
    Json(serde_json::json!({ "status": "success" })).into_response()
}

pub async fn update_device_permission(
    AxumPath(device_id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: SinglePermPayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid payload: {e}"),
                None,
            )
        }
    };
    let Some(device) = state.device_store.get_device_by_id(&device_id) else {
        return error_response(StatusCode::NOT_FOUND, "Device not found", None);
    };
    let mut perms = device.permissions;
    if payload.enabled {
        perms.push(payload.permission);
    } else {
        perms.retain(|p| p != &payload.permission);
    }
    let normalized = normalize_permissions_list(&perms);
    if let Err(e) = state
        .device_store
        .update_device_permissions(&device_id, &normalized)
    {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None);
    }
    let services = state.config_store.get_services_map();
    state.ws_hub.send_to_device(
        &device_id,
        &serde_json::json!({
            "type": "UPDATE_STATE",
            "services": services,
            "permissions": normalized,
        }),
    );
    Json(serde_json::json!({ "status": "success", "permissions": normalized })).into_response()
}

pub async fn update_device_permissions_bulk(
    AxumPath(device_id): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: BulkPermPayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid payload: {e}"),
                None,
            )
        }
    };
    if state.device_store.get_device_by_id(&device_id).is_none() {
        return error_response(StatusCode::NOT_FOUND, "Device not found", None);
    }
    let normalized = normalize_permissions_list(&payload.permissions);
    if let Err(e) = state
        .device_store
        .update_device_permissions(&device_id, &normalized)
    {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e, None);
    }
    let services = state.config_store.get_services_map();
    state.ws_hub.send_to_device(
        &device_id,
        &serde_json::json!({
            "type": "UPDATE_STATE",
            "services": services,
            "permissions": normalized,
        }),
    );
    Json(serde_json::json!({ "status": "success", "permissions": normalized })).into_response()
}

pub async fn toggle_service(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: ServiceTogglePayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid payload: {e}"),
                None,
            )
        }
    };
    let services = match state
        .config_store
        .set_service_enabled(&payload.name, payload.enabled)
    {
        Ok(map) => map,
        Err(msg) => return error_response(StatusCode::NOT_FOUND, &msg, None),
    };

    state.ws_hub.broadcast_mobile(&serde_json::json!({
        "type": "UPDATE_STATE",
        "services": services,
        "server_id": generate_server_id(),
    }));

    // Notify Python for subsystems still living inside Python until Phases 5-6
    let needs_python_hook = payload.name == "extensions"
        || (!payload.enabled
            && matches!(
                payload.name.as_str(),
                "desktop_streaming" | "terminal" | "input"
            ));
    if needs_python_hook {
        let state_clone = state.clone();
        let name = payload.name.clone();
        let enabled = payload.enabled;
        tokio::spawn(async move {
            let url = format!("{}/ui/services/toggle", state_clone.config.upstream_http_base());
            let body = serde_json::json!({ "name": name, "enabled": enabled }).to_string();
            let _ = state_clone
                .http_client
                .post(url)
                .header("content-type", "application/json")
                .header("x-internal-verified-admin", "1")
                .header(
                    "x-internal-gateway-secret",
                    &state_clone.config.internal_secret,
                )
                .body(body)
                .send()
                .await;
        });
    }

    info!(
        "Service '{}' {} via native Rust handler",
        payload.name,
        if payload.enabled { "enabled" } else { "disabled" }
    );
    Json(serde_json::json!({
        "status": "success",
        "service": payload.name,
        "enabled": payload.enabled,
    }))
    .into_response()
}

fn is_private_ip_str(ip: &str) -> bool {
    let ip = ip.trim();
    ip.is_empty()
        || ip.starts_with("192.168.")
        || ip.starts_with("10.")
        || ip.starts_with("172.")
        || matches!(ip, "127.0.0.1" | "localhost" | "::1")
}
