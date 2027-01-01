use crate::core::security::error_response;
use crate::core::state::AppState;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Request, State,
    },
    http::{HeaderName, HeaderValue, StatusCode},
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as TungMsg};
use tracing::{debug, info};

pub async fn ws_ui_handler(
    State(state): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
    req: Request,
) -> Response {
    if req
        .headers()
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        != Some("1")
    {
        return error_response(StatusCode::UNAUTHORIZED, "AUTH_FAILED", None);
    }

    ws.on_upgrade(move |socket| handle_ui_socket(socket, state))
}

async fn handle_ui_socket(socket: WebSocket, state: Arc<AppState>) {
    let (mut tx, mut rx) = socket.split();
    let (mut hub_rx, _guard) = state.ws_hub.subscribe_ui();

    let status_msg = serde_json::json!({
        "type": "server_status",
        "status": if state.web_auth.is_setup_completed() { "running" } else { "stopped" },
    });
    if tx.send(Message::Text(status_msg.to_string())).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            msg = hub_rx.recv() => {
                match msg {
                    Ok(text) => {
                        if tx.send(Message::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                            let msg_type = val.get("type").and_then(|v| v.as_str());
                            let pid = val.get("pairing_id").and_then(|v| v.as_str());
                            if let (Some(t), Some(pairing_id)) = (msg_type, pid) {
                                if t == "approve_pair" {
                                    state.pairing.decide(pairing_id, true);
                                } else if t == "deny_pair" {
                                    state.pairing.decide(pairing_id, false);
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if tx.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    debug!("Native /ws/ui client disconnected");
}

/// Maintains a single loopback subscriber to Python's /ws/ui so Python's
/// background telemetry, tunnel progress, and extension broadcasts reach
/// browsers connected to Rust's native /ws/ui endpoint.
pub fn spawn_python_ui_bridge(state: Arc<AppState>) {
    tokio::spawn(async move {
        let target = format!("{}/ws/ui", state.config.upstream_ws_base());
        loop {
            tokio::select! {
                _ = state.shutdown_notify.notified() => return,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }

            let Ok(mut req) = target.as_str().into_client_request() else {
                continue;
            };
            let headers = req.headers_mut();
            headers.insert(
                HeaderName::from_static("x-internal-verified-admin"),
                HeaderValue::from_static("1"),
            );
            if let Ok(secret) = HeaderValue::from_str(&state.config.internal_secret) {
                headers.insert(HeaderName::from_static("x-internal-gateway-secret"), secret);
            }

            let Ok((ws_stream, _)) = tokio_tungstenite::connect_async(req).await else {
                continue;
            };
            info!("UI event bridge connected to Python /ws/ui");
            let (_, mut py_rx) = ws_stream.split();

            loop {
                tokio::select! {
                    _ = state.shutdown_notify.notified() => return,
                    msg = py_rx.next() => {
                        match msg {
                            Some(Ok(TungMsg::Text(text))) => {
                                state.ws_hub.broadcast_ui_raw(text);
                            }
                            Some(Ok(TungMsg::Close(_))) | None | Some(Err(_)) => break,
                            _ => {}
                        }
                    }
                }
            }
            debug!("UI event bridge disconnected from Python; reconnecting...");
        }
    });
}
