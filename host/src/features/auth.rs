use crate::core::security::{error_response, extract_web_session_token};
use crate::core::state::AppState;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const SESSION_TIMEOUT_SECS: u64 = 24 * 60 * 60;
const RATE_LIMIT_WINDOW_SECS: u64 = 900;
const MAX_FAILED_ATTEMPTS: u32 = 5;
const PBKDF2_ITERATIONS: u32 = 100_000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AuthConfigDisk {
    #[serde(default)]
    setup_completed: bool,
    #[serde(default)]
    password_hash: Option<String>,
    #[serde(default)]
    salt: Option<String>,
    #[serde(default)]
    created_at: Option<u64>,
}

struct SessionEntry {
    last_activity: u64,
}

struct FailedAttempt {
    count: u32,
    last_attempt: Instant,
}

struct AuthInner {
    mtime: Option<SystemTime>,
    config: AuthConfigDisk,
    sessions: HashMap<String, SessionEntry>,
    failed_attempts: HashMap<String, FailedAttempt>,
}

pub struct WebAuthStore {
    auth_file: PathBuf,
    inner: Mutex<AuthInner>,
}

impl WebAuthStore {
    pub fn new(app_data_dir: &Path) -> Self {
        let auth_file = app_data_dir.join("web_auth.json");
        let (mtime, config) = read_auth_file(&auth_file);
        Self {
            auth_file,
            inner: Mutex::new(AuthInner {
                mtime,
                config,
                sessions: HashMap::new(),
                failed_attempts: HashMap::new(),
            }),
        }
    }

    fn sync_from_disk(&self, inner: &mut AuthInner) {
        let mtime = std::fs::metadata(&self.auth_file)
            .and_then(|m| m.modified())
            .ok();
        if mtime != inner.mtime {
            let (mtime, config) = read_auth_file(&self.auth_file);
            inner.mtime = mtime;
            inner.config = config;
        }
    }

    pub fn validate_session(&self, token: &str, ip: Option<&str>) -> bool {
        let now = unix_now();
        let mut inner = self.inner.lock().unwrap();
        self.sync_from_disk(&mut inner);
        let expired = match inner.sessions.get(token) {
            Some(entry) => now.saturating_sub(entry.last_activity) > SESSION_TIMEOUT_SECS,
            None => return false,
        };
        if expired {
            inner.sessions.remove(token);
            return false;
        }
        if let Some(entry) = inner.sessions.get_mut(token) {
            entry.last_activity = now;
        }
        let _ = ip;
        true
    }

    pub fn create_session(&self, password: &str, ip: Option<&str>) -> Option<String> {
        let mut inner = self.inner.lock().unwrap();
        self.sync_from_disk(&mut inner);
        if let Some(ip) = ip {
            if let Some(attempt) = inner.failed_attempts.get(ip) {
                if attempt.last_attempt.elapsed().as_secs() > RATE_LIMIT_WINDOW_SECS {
                    inner.failed_attempts.remove(ip);
                } else if attempt.count >= MAX_FAILED_ATTEMPTS {
                    return None;
                }
            }
        }
        if !verify_password(&inner.config, password) {
            if let Some(ip) = ip {
                let attempt =
                    inner
                        .failed_attempts
                        .entry(ip.to_string())
                        .or_insert(FailedAttempt {
                            count: 0,
                            last_attempt: Instant::now(),
                        });
                attempt.count += 1;
                attempt.last_attempt = Instant::now();
            }
            return None;
        }
        if let Some(ip) = ip {
            inner.failed_attempts.remove(ip);
        }
        let token = generate_urlsafe_token(32);
        inner.sessions.insert(
            token.clone(),
            SessionEntry {
                last_activity: unix_now(),
            },
        );
        Some(token)
    }

    pub fn revoke_session(&self, token: &str) {
        self.inner.lock().unwrap().sessions.remove(token);
    }

    pub fn change_password(
        &self,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), &'static str> {
        if new_password.len() < 8 {
            return Err("New password must be at least 8 characters");
        }
        let mut inner = self.inner.lock().unwrap();
        self.sync_from_disk(&mut inner);
        if !verify_password(&inner.config, old_password) {
            return Err("Invalid old password");
        }
        inner.config.salt = Some(generate_hex_token(32));
        inner.config.password_hash = Some(hash_password(
            new_password,
            inner.config.salt.as_deref().unwrap_or_default(),
        ));
        let serialized = serde_json::to_string_pretty(&inner.config)
            .map_err(|_| "Failed serializing auth config")?;
        std::fs::write(&self.auth_file, serialized).map_err(|_| "Failed saving auth config")?;
        inner.mtime = std::fs::metadata(&self.auth_file)
            .and_then(|m| m.modified())
            .ok();
        inner.sessions.clear();
        Ok(())
    }

    pub fn is_setup_completed(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.sync_from_disk(&mut inner);
        inner.config.setup_completed
    }

    pub fn setup_password(&self, password: &str) -> Result<(), &'static str> {
        if password.len() < 8 {
            return Err("Password must be at least 8 characters");
        }
        let mut inner = self.inner.lock().unwrap();
        self.sync_from_disk(&mut inner);
        if inner.config.setup_completed {
            return Err("Setup already completed");
        }
        let salt = generate_hex_token(32);
        let password_hash = hash_password(password, &salt);
        inner.config = AuthConfigDisk {
            setup_completed: true,
            password_hash: Some(password_hash),
            salt: Some(salt),
            created_at: Some(unix_now()),
        };
        if let Some(parent) = self.auth_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let serialized = serde_json::to_string_pretty(&inner.config)
            .map_err(|_| "Failed serializing auth config")?;
        std::fs::write(&self.auth_file, serialized).map_err(|_| "Failed saving auth config")?;
        inner.mtime = std::fs::metadata(&self.auth_file)
            .and_then(|m| m.modified())
            .ok();
        Ok(())
    }

    pub fn session_info(&self) -> serde_json::Value {
        let now = unix_now();
        let mut inner = self.inner.lock().unwrap();
        self.sync_from_disk(&mut inner);
        inner
            .sessions
            .retain(|_, entry| now.saturating_sub(entry.last_activity) <= SESSION_TIMEOUT_SECS);
        serde_json::json!({
            "setup_completed": inner.config.setup_completed,
            "active_sessions": inner.sessions.len(),
            "session_timeout_hours": SESSION_TIMEOUT_SECS / 3600,
        })
    }
}

#[derive(Deserialize)]
pub struct LoginPayload {
    password: String,
}

#[derive(Deserialize)]
pub struct SetupPasswordPayload {
    password: String,
}

pub async fn auth_setup(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<SetupPasswordPayload>,
) -> Response {
    match state.web_auth.setup_password(&payload.password) {
        Ok(()) => Json(serde_json::json!({
            "status": "success",
            "message": "Password setup completed",
        }))
        .into_response(),
        Err(msg) => error_response(StatusCode::BAD_REQUEST, msg, None),
    }
}

#[derive(Deserialize)]
pub struct ChangePasswordPayload {
    old_password: String,
    new_password: String,
}

pub async fn auth_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.web_auth.session_info())
}

pub async fn auth_check(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> impl IntoResponse {
    let Some(token) = extract_web_session_token(req.headers()) else {
        return Json(serde_json::json!({
            "authenticated": false,
            "reason": "No session token",
        }));
    };
    if state
        .web_auth
        .validate_session(&token, Some(&peer.ip().to_string()))
    {
        Json(serde_json::json!({
            "authenticated": true,
            "session_valid": true,
        }))
    } else {
        Json(serde_json::json!({
            "authenticated": false,
            "reason": "Invalid or expired session",
        }))
    }
}

pub async fn auth_login(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<LoginPayload>,
) -> Response {
    let Some(token) = state
        .web_auth
        .create_session(&payload.password, Some(&peer.ip().to_string()))
    else {
        return error_response(StatusCode::UNAUTHORIZED, "Invalid password", None);
    };
    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "success",
            "message": "Login successful",
            "session_token": token,
            "redirect": "/ui/",
        })),
    )
        .into_response();
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "pclink_session={token}; Max-Age={SESSION_TIMEOUT_SECS}; Path=/; HttpOnly; SameSite=Lax"
    )) {
        resp.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    resp
}

pub async fn auth_logout(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Some(token) = extract_web_session_token(req.headers()) {
        state.web_auth.revoke_session(&token);
    }
    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "success",
            "message": "Logged out",
        })),
    )
        .into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("pclink_session=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax"),
    );
    resp
}

pub async fn auth_change_password(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if req
        .headers()
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        != Some("1")
    {
        return error_response(StatusCode::UNAUTHORIZED, "No session token", None);
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: ChangePasswordPayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid payload: {e}"),
                None,
            )
        }
    };
    match state
        .web_auth
        .change_password(&payload.old_password, &payload.new_password)
    {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "success",
                "message": "Password changed successfully",
            })),
        )
            .into_response(),
        Err(msg) => error_response(StatusCode::BAD_REQUEST, msg, None),
    }
}

fn read_auth_file(path: &Path) -> (Option<SystemTime>, AuthConfigDisk) {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let config = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    (mtime, config)
}

fn verify_password(config: &AuthConfigDisk, password: &str) -> bool {
    let (Some(stored), Some(salt)) = (&config.password_hash, &config.salt) else {
        return false;
    };
    if !config.setup_completed {
        return false;
    }
    let candidate = hash_password(password, salt);
    constant_time_eq(stored.as_bytes(), candidate.as_bytes())
}

fn hash_password(password: &str, salt: &str) -> String {
    let mut out = [0u8; 32];
    pbkdf2_hmac::<Sha256>(
        password.as_bytes(),
        salt.as_bytes(),
        PBKDF2_ITERATIONS,
        &mut out,
    );
    out.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn generate_hex_token(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn generate_urlsafe_token(num_bytes: usize) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 63] as char);
        out.push(TABLE[(n >> 12) & 63] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(n >> 6) & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[n & 63] as char);
        }
    }
    out
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
