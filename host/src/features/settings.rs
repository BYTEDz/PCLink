use crate::core::device_store::normalize_permissions_list;
use crate::core::security::error_response;
use crate::core::state::AppState;
use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
pub struct CleanupThresholdPayload {
    threshold: Option<u64>,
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

pub async fn get_services(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    Json(serde_json::json!({
        "services": state.config_store.get_services_detailed()
    }))
    .into_response()
}

pub async fn list_services_states(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    Json(serde_json::json!({
        "services": state.config_store.get_services_map()
    }))
    .into_response()
}

pub async fn get_banned_list(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    Json(serde_json::json!({
        "blacklist": state.device_store.get_blacklist()
    }))
    .into_response()
}

pub async fn get_default_permissions(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let defaults = state.config_store.get_default_permissions();
    Json(serde_json::json!({
        "permissions": normalize_permissions_list(&defaults)
    }))
    .into_response()
}

pub async fn get_transfer_cleanup_status(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let threshold = state.config_store.get_transfer_cleanup_days();
    let (stale_uploads, stale_downloads) = state.transfers.cleanup_stats(threshold).await;
    Json(serde_json::json!({
        "threshold_days": threshold,
        "stale_uploads": stale_uploads,
        "stale_downloads": stale_downloads,
        "total_stale": stale_uploads + stale_downloads,
    }))
    .into_response()
}

pub async fn execute_transfer_cleanup(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let threshold = state.config_store.get_transfer_cleanup_days();
    let cleaned = state.transfers.execute_cleanup(threshold).await;
    Json(serde_json::json!({
        "status": "success",
        "cleaned": cleaned,
    }))
    .into_response()
}

pub async fn update_transfer_cleanup_config(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: CleanupThresholdPayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid threshold", None),
    };
    let Some(threshold) = payload.threshold else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid threshold", None);
    };
    if let Err(err) = state.config_store.set_transfer_cleanup_days(threshold) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &err, None);
    }
    Json(serde_json::json!({
        "status": "success",
        "threshold": threshold,
    }))
    .into_response()
}
