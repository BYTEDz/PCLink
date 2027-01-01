use crate::core::security::{error_response, extract_token};
use crate::core::state::AppState;
use crate::core::ws_hub::MobileConnGuard;
use axum::{
    body::Body,
    extract::{
        ws::{CloseFrame as AxumCloseFrame, Message as AxumMsg, WebSocket, WebSocketUpgrade},
        ConnectInfo, FromRequestParts, Request, State,
    },
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    Json,
};
use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    protocol::{frame::coding::CloseCode, CloseFrame as TungCloseFrame, Message as TungMsg},
};
use tracing::{debug, warn};

const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "host",
];

pub async fn host_health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let snap = state.snapshot().await;
    let code = if snap.python_healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(snap))
}

pub async fn host_restart(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let is_wan = headers.contains_key("cf-ray") || headers.contains_key("cf-connecting-ip");
    if is_wan || !peer.ip().is_loopback() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "LOOPBACK_ONLY" })),
        );
    }

    state.restart_notify.notify_one();
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "status": "restarting" })),
    )
}

pub async fn proxy_handler(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    if is_websocket_upgrade(req.headers()) {
        let (mut parts, _body) = req.into_parts();
        let path_and_query = parts
            .uri
            .path_and_query()
            .map(|pq| pq.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());

        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws) => proxy_websocket(ws, state, path_and_query, parts.headers, peer).await,
            Err(rej) => rej.into_response(),
        };
    }

    proxy_http(state, req, peer).await
}

pub async fn proxy_http(state: Arc<AppState>, req: Request, peer: SocketAddr) -> Response {
    let (parts, body) = req.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let target_url = format!("{}{}", state.config.upstream_http_base(), path_and_query);

    let method = match reqwest::Method::from_bytes(parts.method.as_str().as_bytes()) {
        Ok(m) => m,
        Err(_) => return (StatusCode::BAD_REQUEST, "Invalid HTTP method").into_response(),
    };

    let wants_html = parts
        .headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("text/html"))
        .unwrap_or(false);

    let mut upstream_req = state.http_client.request(method, &target_url);

    for (name, value) in &parts.headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop(&lower)
            || matches!(
                lower.as_str(),
                "x-forwarded-for"
                    | "x-forwarded-proto"
                    | "x-pclink-host"
                    | "x-internal-gateway-secret"
            )
        {
            continue;
        }
        upstream_req = upstream_req.header(name, value);
    }

    // Preserve real client IP and identify gateway hop
    let forwarded_for = match parts
        .headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
    {
        Some(existing) if !existing.is_empty() => format!("{}, {}", existing, peer.ip()),
        _ => peer.ip().to_string(),
    };
    upstream_req = upstream_req
        .header("x-forwarded-for", forwarded_for)
        .header("x-forwarded-proto", "https")
        .header("x-pclink-host", "1")
        .header("x-internal-gateway-secret", &state.config.internal_secret);

    let stream_body = reqwest::Body::wrap_stream(body.into_data_stream());
    let upstream_resp = match upstream_req.body(stream_body).send().await {
        Ok(r) => r,
        Err(e) => {
            warn!("Upstream proxy error for {path_and_query}: {e}");
            if wants_html {
                let snap = state.snapshot().await;
                return recovery_page(&snap.last_error, snap.restarts);
            }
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

    let status = upstream_resp.status();
    let mut builder = Response::builder().status(status);
    if let Some(resp_headers) = builder.headers_mut() {
        for (name, value) in upstream_resp.headers() {
            if is_hop_by_hop(name.as_str()) {
                continue;
            }
            resp_headers.append(name.clone(), value.clone());
        }
    }

    let response_body = Body::from_stream(upstream_resp.bytes_stream());
    builder
        .body(response_body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn proxy_websocket(
    ws: WebSocketUpgrade,
    state: Arc<AppState>,
    path_and_query: String,
    req_headers: HeaderMap,
    peer: SocketAddr,
) -> Response {
    let (path, query) = path_and_query
        .split_once('?')
        .unwrap_or((path_and_query.as_str(), ""));
    let is_wan =
        req_headers.contains_key("cf-ray") || req_headers.contains_key("cf-connecting-ip");
    let mobile_device_id = if path == "/ws" {
        let Some(tk) = extract_token(&req_headers, query) else {
            return error_response(StatusCode::FORBIDDEN, "MISSING_TOKEN", None);
        };
        let Some(dev) = state
            .device_store
            .get_device_by_api_key(&tk)
            .filter(|dev| dev.is_approved)
        else {
            warn!("BLOCKED: Revoked or invalid device attempted /ws upgrade");
            return error_response(StatusCode::FORBIDDEN, "INVALID_OR_REVOKED_TOKEN", None);
        };
        Some(dev.device_id)
    } else {
        None
    };

    let target_url = format!("{}{}", state.config.upstream_ws_base(), path_and_query);
    let mut upstream_req = match target_url.into_client_request() {
        Ok(r) => r,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };

    let out_headers = upstream_req.headers_mut();
    for (name, value) in &req_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "cookie"
                | "x-api-key"
                | "x-session-token"
                | "x-internal-verified-admin"
                | "authorization"
                | "origin"
                | "user-agent"
                | "cf-ray"
                | "cf-connecting-ip"
                | "sec-websocket-protocol"
                | "x-pclink-e2ee"
        ) {
            out_headers.append(name.clone(), value.clone());
        }
    }
    if let Ok(val) = HeaderValue::from_str(&peer.ip().to_string()) {
        out_headers.insert(HeaderName::from_static("x-forwarded-for"), val);
    }
    if let Ok(val) = HeaderValue::from_str(&state.config.internal_secret) {
        out_headers.insert(HeaderName::from_static("x-internal-gateway-secret"), val);
    }

    let (upstream_ws, _resp) = match tokio_tungstenite::connect_async(upstream_req).await {
        Ok(pair) => pair,
        Err(e) => {
            warn!("Upstream WebSocket connect failed for {path_and_query}: {e}");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };

    ws.on_upgrade(move |client_ws| {
        pump_websockets(client_ws, upstream_ws, state, mobile_device_id, is_wan)
    })
}

async fn pump_websockets(
    client_ws: WebSocket,
    upstream_ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    state: Arc<AppState>,
    mobile_device_id: Option<String>,
    is_relay: bool,
) {
    let (mut client_tx, mut client_rx) = client_ws.split();
    let (mut upstream_tx, mut upstream_rx) = upstream_ws.split();

    let (guard, disconnect, mut inject_rx): (
        Option<MobileConnGuard>,
        Option<Arc<tokio::sync::Notify>>,
        Option<tokio::sync::mpsc::Receiver<String>>,
    ) = if let Some(ref dev_id) = mobile_device_id {
        let (g, d, r) = state.ws_hub.register_mobile(dev_id, is_relay);
        state
            .ws_hub
            .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
        (Some(g), Some(d), Some(r))
    } else {
        (None, None, None)
    };

    loop {
        tokio::select! {
            _ = async {
                match disconnect.as_ref() {
                    Some(n) => n.notified().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let _ = client_tx
                    .send(AxumMsg::Close(Some(AxumCloseFrame {
                        code: 4003,
                        reason: "Device revoked".into(),
                    })))
                    .await;
                break;
            }
            injected = async {
                match inject_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending::<Option<String>>().await,
                }
            } => {
                if let Some(text) = injected {
                    if client_tx.send(AxumMsg::Text(text)).await.is_err() {
                        break;
                    }
                }
            }
            msg = client_rx.next() => {
                match msg {
                    Some(Ok(m)) => {
                        if let Some(tm) = axum_to_tung(m) {
                            let is_close = matches!(tm, TungMsg::Close(_));
                            if upstream_tx.send(tm).await.is_err() || is_close {
                                break;
                            }
                        }
                    }
                    _ => break,
                }
            }
            msg = upstream_rx.next() => {
                match msg {
                    Some(Ok(m)) => {
                        if let Some(am) = tung_to_axum(m) {
                            let is_close = matches!(am, AxumMsg::Close(_));
                            if client_tx.send(am).await.is_err() || is_close {
                                break;
                            }
                        }
                    }
                    _ => break,
                }
            }
        }
    }

    drop(guard);
    if mobile_device_id.is_some() {
        state
            .ws_hub
            .broadcast_ui(&serde_json::json!({ "type": "devices_changed" }));
    }
    debug!("WebSocket tunnel closed");
}

fn axum_to_tung(msg: AxumMsg) -> Option<TungMsg> {
    match msg {
        AxumMsg::Text(t) => Some(TungMsg::Text(t)),
        AxumMsg::Binary(b) => Some(TungMsg::Binary(b)),
        AxumMsg::Ping(p) => Some(TungMsg::Ping(p)),
        AxumMsg::Pong(p) => Some(TungMsg::Pong(p)),
        AxumMsg::Close(cf) => Some(TungMsg::Close(cf.map(|f| TungCloseFrame {
            code: CloseCode::from(f.code),
            reason: f.reason,
        }))),
    }
}

fn tung_to_axum(msg: TungMsg) -> Option<AxumMsg> {
    match msg {
        TungMsg::Text(t) => Some(AxumMsg::Text(t)),
        TungMsg::Binary(b) => Some(AxumMsg::Binary(b)),
        TungMsg::Ping(p) => Some(AxumMsg::Ping(p)),
        TungMsg::Pong(p) => Some(AxumMsg::Pong(p)),
        TungMsg::Close(cf) => Some(AxumMsg::Close(cf.map(|f| AxumCloseFrame {
            code: u16::from(f.code),
            reason: f.reason,
        }))),
        TungMsg::Frame(_) => None,
    }
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
}

fn is_hop_by_hop(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    HOP_BY_HOP_HEADERS.contains(&lower.as_str())
}

fn recovery_page(last_error: &Option<String>, restarts: u64) -> Response {
    let err_html = last_error
        .as_deref()
        .unwrap_or("Backend is initializing or restarting.")
        .replace('<', "&lt;")
        .replace('>', "&gt;");

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>PCLink Host Recovery</title>
<style>
  body {{ font-family: system-ui, sans-serif; background: #0f172a; color: #f8fafc; margin: 0; padding: 32px; display: flex; justify-content: center; }}
  .card {{ max-width: 640px; width: 100%; background: #1e293b; border: 1px solid #334155; border-radius: 16px; padding: 28px; }}
  .badge {{ display: inline-block; background: rgba(239,68,68,.18); color: #f87171; border: 1px solid rgba(239,68,68,.4); border-radius: 999px; padding: 4px 12px; font-size: 12px; font-weight: 700; margin-bottom: 14px; }}
  pre {{ background: #0f172a; border: 1px solid #334155; border-radius: 8px; padding: 14px; color: #fca5a5; white-space: pre-wrap; }}
  button {{ background: #3b82f6; color: #fff; border: 0; padding: 10px 18px; border-radius: 8px; font-weight: 600; cursor: pointer; }}
</style>
</head>
<body>
  <div class="card">
    <div class="badge">RUST HOST ACTIVE • BACKEND RECOVERING</div>
    <h1>PCLink Backend Unavailable</h1>
    <p>The Rust supervisor is online and monitoring the Python backend (restarts: {restarts}).</p>
    <pre>{err_html}</pre>
    <button onclick="fetch('/_host/restart', {{method:'POST'}}).finally(() => setTimeout(() => location.reload(), 2000))">Restart Backend</button>
  </div>
</body>
</html>"#
    );

    (StatusCode::SERVICE_UNAVAILABLE, Html(html)).into_response()
}
