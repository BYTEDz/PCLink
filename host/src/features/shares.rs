use crate::core::security::{error_response, extract_token};
use crate::core::state::AppState;
use crate::features::files::validate_user_path;
use axum::{
    extract::{Path as AxumPath, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Deserialize)]
pub struct SharePayload {
    pub path: String,
    pub expires_in: Option<i64>,
}

#[derive(Serialize)]
struct ShareEntry {
    token: String,
    file_path: String,
    created_at: String,
    expires_at: Option<String>,
    device_id: String,
    device_name: String,
}

pub struct ShareStore {
    db_path: PathBuf,
    conn: Mutex<Option<Connection>>,
}

impl ShareStore {
    pub fn new(app_data_dir: &Path) -> Self {
        let db_path = app_data_dir.join("shares.db");
        let store = Self {
            db_path,
            conn: Mutex::new(None),
        };
        let _ = store.ensure_conn();
        store
    }

    fn ensure_conn(&self) -> Result<(), String> {
        let mut guard = self.conn.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }
        if let Some(parent) = self.db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let conn = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|error| error.to_string())?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
        conn.execute(
            "CREATE TABLE IF NOT EXISTS shared_links (
                token TEXT PRIMARY KEY,
                file_path TEXT NOT NULL,
                created_at TEXT NOT NULL,
                expires_at TEXT,
                device_id TEXT NOT NULL
            )",
            [],
        )
        .map_err(|error| error.to_string())?;
        *guard = Some(conn);
        Ok(())
    }

    pub fn create_share(
        &self,
        path: &str,
        device_id: &str,
        expires_in: Option<i64>,
    ) -> Result<String, String> {
        self.ensure_conn()?;
        let token = generate_urlsafe_token(32);
        let now = Utc::now();
        let expires_at = expires_in.map(|seconds| (now + Duration::seconds(seconds)).to_rfc3339());
        let guard = self.conn.lock().unwrap();
        let conn = guard.as_ref().ok_or("shares.db unavailable")?;
        conn.execute(
            "INSERT INTO shared_links (token,file_path,created_at,expires_at,device_id)
             VALUES (?1,?2,?3,?4,?5)",
            params![token, path, now.to_rfc3339(), expires_at, device_id],
        )
        .map_err(|error| error.to_string())?;
        Ok(token)
    }

    pub fn list_shares(
        &self,
        device_id: Option<&str>,
    ) -> Result<Vec<(String, String, String, Option<String>, String)>, String> {
        self.ensure_conn()?;
        let guard = self.conn.lock().unwrap();
        let conn = guard.as_ref().ok_or("shares.db unavailable")?;
        let now = Utc::now().to_rfc3339();
        let mut rows = Vec::new();
        let mut statement = if device_id.is_some() {
            conn.prepare(
                "SELECT token,file_path,created_at,expires_at,device_id FROM shared_links
                 WHERE (expires_at IS NULL OR expires_at > ?1) AND device_id = ?2
                 ORDER BY created_at DESC",
            )
            .map_err(|error| error.to_string())?
        } else {
            conn.prepare(
                "SELECT token,file_path,created_at,expires_at,device_id FROM shared_links
                 WHERE expires_at IS NULL OR expires_at > ?1
                 ORDER BY created_at DESC",
            )
            .map_err(|error| error.to_string())?
        };
        if let Some(device_id) = device_id {
            let iterator = statement
                .query_map(params![now, device_id], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })
                .map_err(|error| error.to_string())?;
            for row in iterator.flatten() {
                rows.push(row);
            }
        } else {
            let iterator = statement
                .query_map(params![now], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })
                .map_err(|error| error.to_string())?;
            for row in iterator.flatten() {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    pub fn owner(&self, token: &str) -> Option<String> {
        let _ = self.ensure_conn();
        let guard = self.conn.lock().unwrap();
        guard
            .as_ref()?
            .query_row(
                "SELECT device_id FROM shared_links WHERE token = ?",
                [token],
                |row| row.get(0),
            )
            .ok()
    }

    pub fn revoke(&self, token: &str) -> Result<(), String> {
        self.ensure_conn()?;
        let guard = self.conn.lock().unwrap();
        guard
            .as_ref()
            .ok_or("shares.db unavailable")?
            .execute("DELETE FROM shared_links WHERE token = ?", [token])
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    pub fn validate_share_token(&self, token: &str, file_path: &str) -> bool {
        if token.is_empty() || file_path.is_empty() {
            return false;
        }
        let _ = self.ensure_conn();
        let row: Option<(String, Option<String>)> = {
            let guard = self.conn.lock().unwrap();
            let Some(conn) = guard.as_ref() else {
                return false;
            };
            conn.query_row(
                "SELECT file_path, expires_at FROM shared_links WHERE token = ?",
                [token],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()
        };
        let Some((stored_path, expires_at_opt)) = row else {
            return false;
        };
        if stored_path != file_path {
            return false;
        }
        if let Some(exp_str) = expires_at_opt {
            if !exp_str.is_empty() {
                if let Ok(exp_dt) = DateTime::parse_from_rfc3339(&exp_str) {
                    if Utc::now() > exp_dt.with_timezone(&Utc) {
                        let _ = self.revoke(token);
                        return false;
                    }
                }
            }
        }
        true
    }
}

pub async fn create_share_link(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let query = req.uri().query().unwrap_or("");
    let token = extract_token(req.headers(), query);
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let bytes = match axum::body::to_bytes(req.into_body(), 256 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: SharePayload = match serde_json::from_slice(&bytes) {
        Ok(payload) => payload,
        Err(error) => {
            return error_response(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string(), None)
        }
    };
    if validate_user_path(&payload.path, true).is_err() {
        return error_response(StatusCode::NOT_FOUND, "Path not found", None);
    }
    let device_id = token
        .as_deref()
        .and_then(|token| state.device_store.get_device_by_api_key(token))
        .map(|device| device.device_id)
        .unwrap_or_else(|| "unknown_device".to_string());
    let share_token =
        match state
            .share_store
            .create_share(&payload.path, &device_id, payload.expires_in)
        {
            Ok(token) => token,
            Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error, None),
        };
    let host = host.unwrap_or_else(|| format!("localhost:{}", state.config.public_port));
    Json(serde_json::json!({
        "token": share_token,
        "download_url": format!("https://{host}/files/download?path={}&token={}", payload.path, share_token),
        "expires_in": payload.expires_in
    }))
    .into_response()
}

pub async fn list_shares(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let is_web = req
        .headers()
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        == Some("1");
    let device_id = if is_web {
        None
    } else {
        let token = extract_token(req.headers(), req.uri().query().unwrap_or(""));
        token
            .and_then(|token| state.device_store.get_device_by_api_key(&token))
            .map(|device| device.device_id)
    };
    let rows = match state.share_store.list_shares(device_id.as_deref()) {
        Ok(rows) => rows,
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error, None),
    };
    let shares = rows
        .into_iter()
        .map(|(token, file_path, created_at, expires_at, device_id)| {
            let device_name = if device_id == "unknown_device" {
                "Web UI".to_string()
            } else {
                state
                    .device_store
                    .get_device_name_by_id(&device_id)
                    .unwrap_or_else(|| device_id.clone())
            };
            ShareEntry {
                token,
                file_path,
                created_at,
                expires_at,
                device_id,
                device_name,
            }
        })
        .collect::<Vec<_>>();
    Json(serde_json::json!({"shares": shares})).into_response()
}

pub async fn revoke_share(
    AxumPath(token): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let is_web = req
        .headers()
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        == Some("1");
    if !is_web {
        let api_token = extract_token(req.headers(), req.uri().query().unwrap_or(""));
        let owner = api_token
            .and_then(|token| state.device_store.get_device_by_api_key(&token))
            .map(|device| device.device_id);
        if owner.as_deref() != state.share_store.owner(&token).as_deref() {
            return error_response(StatusCode::NOT_FOUND, "Share token not found", None);
        }
    }
    match state.share_store.revoke(&token) {
        Ok(()) => Json(serde_json::json!({"status":"revoked"})).into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error, None),
    }
}

fn generate_urlsafe_token(size: usize) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = vec![0u8; size];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut output = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let value = (b0 << 16) | (b1 << 8) | b2;
        output.push(TABLE[(value >> 18) & 63] as char);
        output.push(TABLE[(value >> 12) & 63] as char);
        if chunk.len() > 1 {
            output.push(TABLE[(value >> 6) & 63] as char);
        }
        if chunk.len() > 2 {
            output.push(TABLE[value & 63] as char);
        }
    }
    output
}
