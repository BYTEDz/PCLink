use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

#[derive(Debug, Clone)]
pub struct DeviceRecord {
    pub device_id: String,
    pub device_name: String,
    pub api_key: String,
    pub is_approved: bool,
    pub permissions: HashSet<String>,
}

struct CachedConfig {
    mtime: Option<SystemTime>,
    services: HashMap<String, bool>,
}

struct CachedDevices {
    data_version: i64,
    by_key: HashMap<String, DeviceRecord>,
}

pub struct HostStores {
    config_path: PathBuf,
    devices_db_path: PathBuf,
    shares_db_path: PathBuf,
    config_cache: Mutex<CachedConfig>,
    devices_conn: Mutex<Option<Connection>>,
    devices_cache: Mutex<CachedDevices>,
    shares_conn: Mutex<Option<Connection>>,
}

impl HostStores {
    pub fn new(app_data_dir: &Path) -> Self {
        Self {
            config_path: app_data_dir.join("config.json"),
            devices_db_path: app_data_dir.join("devices.db"),
            shares_db_path: app_data_dir.join("shares.db"),
            config_cache: Mutex::new(CachedConfig {
                mtime: None,
                services: HashMap::new(),
            }),
            devices_conn: Mutex::new(None),
            devices_cache: Mutex::new(CachedDevices {
                data_version: -1,
                by_key: HashMap::new(),
            }),
            shares_conn: Mutex::new(None),
        }
    }

    pub fn is_service_enabled(&self, service: &str, default_enabled: bool) -> bool {
        let mtime = std::fs::metadata(&self.config_path)
            .and_then(|m| m.modified())
            .ok();

        let mut cache = self.config_cache.lock().unwrap();
        if mtime != cache.mtime || cache.mtime.is_none() {
            let mut parsed_services = HashMap::new();
            if let Ok(raw) = std::fs::read_to_string(&self.config_path) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(obj) = json.get("services").and_then(|v| v.as_object()) {
                        for (k, v) in obj {
                            if let Some(b) = v.as_bool() {
                                parsed_services.insert(k.clone(), b);
                            }
                        }
                    }
                }
            }
            cache.services = parsed_services;
            cache.mtime = mtime;
        }

        cache
            .services
            .get(service)
            .copied()
            .unwrap_or(default_enabled)
    }

    pub fn get_transfer_cleanup_days(&self) -> u64 {
        std::fs::read_to_string(&self.config_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|value| value.get("transfer_cleanup_threshold")?.as_u64())
            .unwrap_or(7)
    }

    pub fn get_device_by_api_key(&self, api_key: &str) -> Option<DeviceRecord> {
        if api_key.is_empty() {
            return None;
        }

        let mut conn_guard = self.devices_conn.lock().unwrap();
        if conn_guard.is_none() && self.devices_db_path.exists() {
            if let Ok(conn) = Connection::open_with_flags(
                &self.devices_db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            ) {
                let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
                *conn_guard = Some(conn);
            }
        }

        let conn = conn_guard.as_ref()?;
        let current_ver: i64 = conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap_or(-1);

        {
            let mut cache = self.devices_cache.lock().unwrap();
            if current_ver != cache.data_version {
                cache.by_key.clear();
                cache.data_version = current_ver;
            } else if let Some(hit) = cache.by_key.get(api_key) {
                return Some(hit.clone());
            }
        }

        let mut stmt = conn
            .prepare_cached(
                "SELECT device_id, device_name, api_key, is_approved, permissions
             FROM devices WHERE api_key = ?",
            )
            .ok()?;
        let rec = stmt
            .query_row([api_key], |row| {
                let device_id: String = row.get(0)?;
                let device_name: String = row
                    .get::<_, Option<String>>(1)?
                    .unwrap_or_else(|| "Unknown Device".to_string());
                let key: String = row.get(2)?;
                let is_approved: bool = row.get(3)?;
                let perms_raw: String = row.get::<_, Option<String>>(4)?.unwrap_or_default();
                Ok(DeviceRecord {
                    device_id,
                    device_name,
                    api_key: key,
                    is_approved,
                    permissions: normalize_permissions(&perms_raw),
                })
            })
            .ok()?;

        let mut cache = self.devices_cache.lock().unwrap();
        if current_ver == cache.data_version {
            cache.by_key.insert(api_key.to_string(), rec.clone());
        }
        Some(rec)
    }

    pub fn get_device_name_by_id(&self, device_id: &str) -> Option<String> {
        let mut conn_guard = self.devices_conn.lock().unwrap();
        if conn_guard.is_none() && self.devices_db_path.exists() {
            if let Ok(conn) = Connection::open_with_flags(
                &self.devices_db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            ) {
                let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
                *conn_guard = Some(conn);
            }
        }
        conn_guard
            .as_ref()?
            .query_row(
                "SELECT device_name FROM devices WHERE device_id = ?",
                [device_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
    }

    pub fn validate_share_token(&self, token: &str, file_path: &str) -> bool {
        if token.is_empty() || file_path.is_empty() {
            return false;
        }

        let mut conn_guard = self.shares_conn.lock().unwrap();
        if conn_guard.is_none() && self.shares_db_path.exists() {
            if let Ok(conn) = Connection::open_with_flags(
                &self.shares_db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            ) {
                let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
                *conn_guard = Some(conn);
            }
        }

        let conn = match conn_guard.as_ref() {
            Some(c) => c,
            None => return false,
        };
        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT file_path, expires_at FROM shared_links WHERE token = ?",
                [token],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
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
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn normalize_permissions(raw: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for item in raw.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let mapped = match item {
            "/files/upload"
            | "/files/delete"
            | "/files/compress"
            | "/files/extract"
            | "/files/create-folder"
            | "/files/rename"
            | "/files/batch-rename"
            | "/files/paste" => "files_write",
            "/files/browse" | "/files/thumbnail" | "/files/download" | "/files/media-info"
            | "/files/stream" | "/files" | "/phone/files" => "files_read",
            "/system/processes" => "processes",
            "/system/power" | "/system" => "power",
            "/system/volume" | "/media" => "media",
            "/info" => "info",
            "/input" | "/utils/clipboard" | "/utils" => "input",
            "/terminal" | "/utils/command" => "terminal",
            "/macro" => "macros",
            "/applications" => "apps",
            "/utils/screenshot" => "screenshot",
            "/api/extensions" | "/extensions" => "extensions",
            "/desktop-streaming" => "desktop_streaming",
            other => other,
        };
        out.insert(mapped.to_string());
    }
    out
}
