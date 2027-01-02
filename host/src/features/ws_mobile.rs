use crate::core::security::{error_response, extract_token};
use crate::core::state::AppState;
use crate::features::discovery::generate_server_id;
use crate::features::media::execute_media_command;
use axum::{
    extract::{
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Request, State,
    },
    http::StatusCode,
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

const AUTH_CHECK_INTERVAL: Duration = Duration::from_secs(30);

pub async fn ws_mobile_handler(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let headers = req.headers();
    let query = req.uri().query().unwrap_or("");
    let is_wan = headers.contains_key("cf-ray") || headers.contains_key("cf-connecting-ip");

    let Some(token) = extract_token(headers, query) else {
        return error_response(StatusCode::FORBIDDEN, "MISSING_TOKEN", None);
    };
    let Some(device) = state
        .device_store
        .get_device_by_api_key(&token)
        .filter(|d| d.is_approved)
    else {
        tracing::warn!("BLOCKED: Revoked or invalid device attempted /ws upgrade");
        return error_response(StatusCode::FORBIDDEN, "INVALID_OR_REVOKED_TOKEN", None);
    };

    let client_ip = peer.ip().to_string();
    let device_id = device.device_id;
    let permissions = device.permissions;

    ws.on_upgrade(move |socket| {
        handle_mobile_socket(socket, state, device_id, permissions, client_ip, is_wan)
    })
}

async fn handle_mobile_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    device_id: String,
    mut permissions: HashSet<String>,
    client_ip: String,
    is_relay: bool,
) {
    let (mut tx, mut rx) = socket.split();

    let db_state = state.clone();
    let db_dev_id = device_id.clone();
    let db_ip = client_ip.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = db_state.device_store.update_device_ip(&db_dev_id, &db_ip);
        let _ = db_state.device_store.update_device_last_seen(&db_dev_id);
    })
    .await;

    let (guard, disconnect, mut inject_rx) = state.ws_hub.register_mobile(&device_id, is_relay);
    state
        .ws_hub
        .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
    tracing::info!("Native /ws connected: device={device_id} ip={client_ip} relay={is_relay}");

    let mut services = state.config_store.get_services_map();
    let sync_msg = serde_json::json!({
        "type": "SYNC_STATE",
        "services": services,
        "permissions": permissions.iter().cloned().collect::<Vec<_>>(),
        "server_id": generate_server_id(),
        "remote_access_url": state.config_store.get_string("remote_access_url", ""),
        "safe_mode": false,
    });
    if let Ok(text) = serde_json::to_string(&sync_msg) {
        if tx.send(Message::Text(text)).await.is_err() {
            drop(guard);
            state
                .ws_hub
                .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
            return;
        }
    }

    let mut last_auth_check = Instant::now();

    loop {
        tokio::select! {
            _ = disconnect.notified() => {
                let _ = tx.send(Message::Close(Some(CloseFrame {
                    code: 4003,
                    reason: "DEVICE_REVOKED".into(),
                }))).await;
                break;
            }
            injected = inject_rx.recv() => {
                match injected {
                    Some(text) => {
                        if tx.send(Message::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            msg = rx.next() => {
                let Some(Ok(message)) = msg else {
                    break;
                };

                if last_auth_check.elapsed() > AUTH_CHECK_INTERVAL {
                    let current = state.device_store.get_device_by_id(&device_id);
                    match current {
                        Some(dev) if dev.is_approved => {
                            permissions = dev.permissions.into_iter().collect();
                            services = state.config_store.get_services_map();
                            last_auth_check = Instant::now();
                        }
                        _ => {
                            tracing::warn!("Closing /ws for revoked device {device_id}");
                            let _ = tx.send(Message::Close(Some(CloseFrame {
                                code: 4003,
                                reason: "DEVICE_REVOKED".into(),
                            }))).await;
                            break;
                        }
                    }
                }

                match message {
                    Message::Binary(raw) => {
                        let input_enabled = services
                            .get("input")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        if input_enabled && permissions.contains("input") {
                            dispatch_binary_input(&state, &raw);
                        }
                    }
                    Message::Text(text) => {
                        if let Ok(data) = serde_json::from_str::<serde_json::Value>(&text) {
                            let msg_type = data.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            if msg_type == "ping" {
                                let _ = tx.send(Message::Text("{\"type\":\"pong\"}".to_string())).await;
                                continue;
                            }
                            if let Some(required_svc) = ws_service_for_type(msg_type) {
                                let enabled = services
                                    .get(required_svc)
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(true);
                                if !enabled {
                                    continue;
                                }
                            }
                            handle_text_message(&state, msg_type, &data, &permissions).await;
                        }
                    }
                    Message::Ping(p) => {
                        let _ = tx.send(Message::Pong(p)).await;
                    }
                    Message::Close(_) => break,
                    Message::Pong(_) => {}
                }
            }
        }
    }

    state.input.release_all();
    drop(guard);
    state
        .ws_hub
        .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));

    if !state.ws_hub.has_mobile_clients() {
        let stop_state = state.clone();
        tokio::spawn(async move {
            stop_state.streaming.stop_engine().await;
        });
    }
    tracing::info!("Native /ws disconnected: device={device_id}");
}

fn ws_service_for_type(msg_type: &str) -> Option<&'static str> {
    match msg_type {
        "mouse_control" | "keyboard_control" => Some("input"),
        "media_control" => Some("media"),
        "file_operation" => Some("files_read"),
        "macros" => Some("macros"),
        "apps" => Some("apps"),
        _ => None,
    }
}

fn dispatch_binary_input(state: &AppState, raw: &[u8]) {
    let Some(&cmd_type) = raw.first() else {
        return;
    };
    match cmd_type {
        0x01 if raw.len() >= 5 => {
            let dx = i16::from_be_bytes([raw[1], raw[2]]) as i32;
            let dy = i16::from_be_bytes([raw[3], raw[4]]) as i32;
            state.input.mouse_move(dx, dy);
        }
        0x02 if raw.len() >= 5 => {
            let dx = i16::from_be_bytes([raw[1], raw[2]]) as i32;
            let dy = i16::from_be_bytes([raw[3], raw[4]]) as i32;
            state.input.mouse_scroll(dx, dy);
        }
        0x03 if raw.len() >= 3 => {
            let btn_name = match raw[1] {
                2 => "right",
                3 => "middle",
                _ => "left",
            };
            match raw[2] {
                1 => state.input.mouse_down(btn_name),
                0 => state.input.mouse_up(btn_name),
                2 => state.input.mouse_click(btn_name, 1),
                _ => {}
            }
        }
        0x04 if raw.len() >= 4 => {
            let scan_code = u16::from_be_bytes([raw[1], raw[2]]);
            let is_down = raw[3] == 1;
            state.input.raw_key(scan_code, is_down);
        }
        _ => {}
    }
}

async fn handle_text_message(
    state: &Arc<AppState>,
    msg_type: &str,
    data: &serde_json::Value,
    permissions: &HashSet<String>,
) {
    match msg_type {
        "mouse_control" if permissions.contains("input") => {
            let action = data.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let dx = data.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i32;
            let dy = data.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i32;
            let button = data
                .get("button")
                .and_then(|v| v.as_str())
                .unwrap_or("left");
            match action {
                "move" => state.input.mouse_move(dx, dy),
                "scroll" => state.input.mouse_scroll(dx, dy),
                "click" => {
                    let clicks = data.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                    state.input.mouse_click(button, clicks);
                }
                "double_click" => state.input.mouse_click(button, 2),
                "down" | "button_down" => state.input.mouse_down(button),
                "up" | "button_up" => state.input.mouse_up(button),
                _ => {}
            }
        }
        "keyboard_control" if permissions.contains("input") => {
            let action = data.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(scan_code) = data.get("scan_code").and_then(|v| v.as_u64()) {
                state.input.raw_key(scan_code as u16, action == "down");
                return;
            }
            let modifiers: Vec<String> = data
                .get("modifiers")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let key = data.get("key").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            if let (Some(k), "down") = (key, action) {
                state.input.key_down(k, modifiers);
            } else if let (Some(k), "up") = (key, action) {
                state.input.key_up(k, modifiers);
            } else if let Some(text) = data.get("text").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                state.input.type_text(text);
            } else if let Some(k) = key {
                state.input.press_key(k, modifiers);
            }
        }
        "media_control" if permissions.contains("media") => {
            let action = match data.get("action").and_then(|v| v.as_str()).unwrap_or("") {
                "play_pause" => "play_pause",
                "next" => "next",
                "previous" => "previous",
                "volume_up" => "volume_up",
                "volume_down" => "volume_down",
                _ => return,
            }
            .to_string();
            let s = state.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = execute_media_command(&s.media, &action);
                s.media.apply_optimistic_toggle(&action);
            })
            .await;
        }
        "FORCE_KEYFRAME" => {
            let _ = state
                .streaming
                .send_command(serde_json::json!({ "type": "FORCE_KEYFRAME" }))
                .await;
        }
        _ => {}
    }
}
