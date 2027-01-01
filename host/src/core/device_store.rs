use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

pub const CANONICAL_PERMISSIONS: &[&str] = &[
    "files_read",
    "files_write",
    "processes",
    "power",
    "info",
    "input",
    "media",
    "terminal",
    "macros",
    "extensions",
    "apps",
    "screenshot",
    "desktop_streaming",
];

#[derive(Debug, Clone)]
pub struct DeviceRecord {
    pub device_id: String,
    pub device_name: String,
    pub api_key: String,
    pub is_approved: bool,
    pub permissions: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct DeviceFullRecord {
    pub device_id: String,
    pub device_name: String,
    pub api_key: String,
    pub platform: String,
    pub client_version: String,
    pub current_ip: String,
    pub is_approved: bool,
    pub last_seen: String,
    pub hardware_id: String,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlacklistEntry {
    pub hardware_id: String,
    pub reason: String,
    pub banned_at: String,
}

struct CachedDevices {
    data_version: i64,
    by_key: HashMap<String, DeviceRecord>,
}

pub struct DeviceStore {
    db_path: PathBuf,
    conn: Mutex<Option<Connection>>,
    rw_conn: Mutex<Option<Connection>>,
    cache: Mutex<CachedDevices>,
}

impl DeviceStore {
    pub fn new(app_data_dir: &Path) -> Self {
        Self {
            db_path: app_data_dir.join("devices.db"),
            conn: Mutex::new(None),
            rw_conn: Mutex::new(None),
            cache: Mutex::new(CachedDevices {
                data_version: -1,
                by_key: HashMap::new(),
            }),
        }
    }

    fn ensure_rw_conn<'a>(
        &self,
        guard: &'a mut Option<Connection>,
    ) -> Result<&'a Connection, String> {
        if guard.is_none() {
            if let Some(parent) = self.db_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let conn = Connection::open_with_flags(
                &self.db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            )
            .map_err(|e| e.to_string())?;
            let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
            let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
            *guard = Some(conn);
        }
        guard.as_ref().ok_or_else(|| "devices.db unavailable".to_string())
    }

    pub fn update_device_ip(&self, device_id: &str, new_ip: &str) -> Result<bool, String> {
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let old_ip: Option<String> = conn
            .query_row(
                "SELECT current_ip FROM devices WHERE device_id = ?",
                [device_id],
                |r| r.get(0),
            )
            .ok();
        let Some(old_ip) = old_ip else {
            return Ok(false);
        };
        if old_ip != new_ip {
            let now = Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO ip_change_log (device_id, old_ip, new_ip, timestamp)
                 VALUES (?1, ?2, ?3, ?4)",
                params![device_id, old_ip, new_ip, now],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE devices SET current_ip = ?1, last_seen = ?2 WHERE device_id = ?3",
                params![new_ip, now, device_id],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(true)
    }

    pub fn update_device_last_seen(&self, device_id: &str) -> Result<bool, String> {
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let now = Utc::now().to_rfc3339();
        let changed = conn
            .execute(
                "UPDATE devices SET last_seen = ?1 WHERE device_id = ?2",
                params![now, device_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    pub fn is_hardware_banned(&self, hardware_id: &str) -> bool {
        if hardware_id.is_empty() {
            return false;
        }
        let mut guard = self.conn.lock().unwrap();
        let Some(conn) = self.ensure_read_conn(&mut guard) else {
            return false;
        };
        conn.query_row(
            "SELECT 1 FROM blacklist WHERE hardware_id = ?",
            [hardware_id],
            |_| Ok(true),
        )
        .unwrap_or(false)
    }

    pub fn get_all_devices(&self) -> Vec<DeviceFullRecord> {
        let mut guard = self.conn.lock().unwrap();
        let Some(conn) = self.ensure_read_conn(&mut guard) else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT device_id, device_name, api_key, platform, client_version,
                    current_ip, is_approved, last_seen, hardware_id, permissions
             FROM devices ORDER BY last_seen DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], map_full_device) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    pub fn get_device_by_id(&self, device_id: &str) -> Option<DeviceFullRecord> {
        let mut guard = self.conn.lock().unwrap();
        let conn = self.ensure_read_conn(&mut guard)?;
        conn.query_row(
            "SELECT device_id, device_name, api_key, platform, client_version,
                    current_ip, is_approved, last_seen, hardware_id, permissions
             FROM devices WHERE device_id = ?",
            [device_id],
            map_full_device,
        )
        .ok()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_device(
        &self,
        device_id: &str,
        device_name: &str,
        device_fingerprint: &str,
        platform: &str,
        client_version: &str,
        current_ip: &str,
        hardware_id: &str,
        default_permissions: &[String],
    ) -> Result<DeviceFullRecord, String> {
        if !hardware_id.is_empty() && self.is_hardware_banned(hardware_id) {
            return Err(format!(
                "This device ({hardware_id}) has been permanently banned from this server."
            ));
        }
        let now = Utc::now().to_rfc3339();
        let existing = self.get_device_by_id(device_id);
        let (api_key, is_approved, permissions, hw) = if let Some(dev) = existing {
            let hw = if hardware_id.is_empty() {
                dev.hardware_id
            } else {
                hardware_id.to_string()
            };
            (dev.api_key, dev.is_approved, dev.permissions, hw)
        } else {
            (
                Uuid::new_v4().to_string(),
                false,
                normalize_permissions_list(default_permissions),
                hardware_id.to_string(),
            )
        };
        let perms_csv = permissions.join(",");
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let created_at: String = conn
            .query_row(
                "SELECT created_at FROM devices WHERE device_id = ?",
                [device_id],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| now.clone());
        conn.execute(
            "INSERT INTO devices
             (device_id, device_name, api_key, device_fingerprint, platform,
              client_version, current_ip, is_approved, created_at, last_seen,
              hardware_id, permissions)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(device_id) DO UPDATE SET
               device_name = excluded.device_name,
               api_key = excluded.api_key,
               device_fingerprint = excluded.device_fingerprint,
               platform = excluded.platform,
               client_version = excluded.client_version,
               current_ip = excluded.current_ip,
               is_approved = excluded.is_approved,
               last_seen = excluded.last_seen,
               hardware_id = excluded.hardware_id,
               permissions = excluded.permissions",
            params![
                device_id,
                device_name,
                api_key,
                device_fingerprint,
                platform,
                client_version,
                current_ip,
                is_approved,
                created_at,
                now,
                hw,
                perms_csv,
            ],
        )
        .map_err(|e| e.to_string())?;
        self.invalidate_cache();
        Ok(DeviceFullRecord {
            device_id: device_id.to_string(),
            device_name: device_name.to_string(),
            api_key,
            platform: platform.to_string(),
            client_version: client_version.to_string(),
            current_ip: current_ip.to_string(),
            is_approved,
            last_seen: now,
            hardware_id: hw,
            permissions,
        })
    }

    pub fn approve_device(&self, device_id: &str) -> Result<bool, String> {
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let changed = conn
            .execute(
                "UPDATE devices SET is_approved = 1 WHERE device_id = ?",
                [device_id],
            )
            .map_err(|e| e.to_string())?;
        self.invalidate_cache();
        Ok(changed > 0)
    }

    pub fn rotate_api_key(&self, device_id: &str) -> Result<Option<String>, String> {
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let new_key = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let changed = conn
            .execute(
                "UPDATE devices SET api_key = ?1, last_seen = ?2 WHERE device_id = ?3",
                params![new_key, now, device_id],
            )
            .map_err(|e| e.to_string())?;
        self.invalidate_cache();
        Ok((changed > 0).then_some(new_key))
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool, String> {
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        conn.execute("DELETE FROM ip_change_log WHERE device_id = ?", [device_id])
            .map_err(|e| e.to_string())?;
        let changed = conn
            .execute("DELETE FROM devices WHERE device_id = ?", [device_id])
            .map_err(|e| e.to_string())?;
        self.invalidate_cache();
        Ok(changed > 0)
    }

    pub fn ban_hardware(&self, hardware_id: &str, reason: &str) -> Result<Vec<String>, String> {
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT OR REPLACE INTO blacklist (hardware_id, reason, banned_at) VALUES (?1,?2,?3)",
            params![hardware_id, reason, now],
        )
        .map_err(|e| e.to_string())?;
        let mut ids = Vec::new();
        if let Ok(mut stmt) = conn.prepare("SELECT device_id FROM devices WHERE hardware_id = ?") {
            if let Ok(rows) = stmt.query_map([hardware_id], |r| r.get::<_, String>(0)) {
                ids.extend(rows.flatten());
            }
        }
        for id in &ids {
            conn.execute("DELETE FROM ip_change_log WHERE device_id = ?", [id])
                .map_err(|e| e.to_string())?;
        }
        conn.execute("DELETE FROM devices WHERE hardware_id = ?", [hardware_id])
            .map_err(|e| e.to_string())?;
        self.invalidate_cache();
        Ok(ids)
    }

    pub fn unban_hardware(&self, hardware_id: &str) -> Result<bool, String> {
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let changed = conn
            .execute(
                "DELETE FROM blacklist WHERE hardware_id = ?",
                [hardware_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    pub fn update_device_permissions(
        &self,
        device_id: &str,
        permissions: &[String],
    ) -> Result<bool, String> {
        let perms_csv = normalize_permissions_list(permissions).join(",");
        let mut guard = self.rw_conn.lock().unwrap();
        let conn = self.ensure_rw_conn(&mut guard)?;
        let changed = conn
            .execute(
                "UPDATE devices SET permissions = ?1 WHERE device_id = ?2",
                params![perms_csv, device_id],
            )
            .map_err(|e| e.to_string())?;
        self.invalidate_cache();
        Ok(changed > 0)
    }

    fn invalidate_cache(&self) {
        let mut cache = self.cache.lock().unwrap();
        cache.by_key.clear();
        cache.data_version = -1;
    }

    fn ensure_read_conn<'a>(
        &self,
        guard: &'a mut Option<Connection>,
    ) -> Option<&'a Connection> {
        if guard.is_none() && self.db_path.exists() {
            if let Ok(conn) = Connection::open_with_flags(
                &self.db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            ) {
                let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
                *guard = Some(conn);
            }
        }
        guard.as_ref()
    }

    pub fn get_device_by_api_key(&self, api_key: &str) -> Option<DeviceRecord> {
        if api_key.is_empty() {
            return None;
        }
        let mut guard = self.conn.lock().unwrap();
        let conn = self.ensure_read_conn(&mut guard)?;
        let current_ver: i64 = conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap_or(-1);

        {
            let mut cache = self.cache.lock().unwrap();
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
                    permissions: normalize_permissions_set(&perms_raw),
                })
            })
            .ok()?;

        let mut cache = self.cache.lock().unwrap();
        if current_ver == cache.data_version {
            cache.by_key.insert(api_key.to_string(), rec.clone());
        }
        Some(rec)
    }

    pub fn get_device_name_by_id(&self, device_id: &str) -> Option<String> {
        let mut guard = self.conn.lock().unwrap();
        let conn = self.ensure_read_conn(&mut guard)?;
        conn.query_row(
            "SELECT device_name FROM devices WHERE device_id = ?",
            [device_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
    }

    pub fn get_blacklist(&self) -> Vec<BlacklistEntry> {
        let mut guard = self.conn.lock().unwrap();
        let Some(conn) = self.ensure_read_conn(&mut guard) else {
            return Vec::new();
        };
        let Ok(mut stmt) =
            conn.prepare("SELECT hardware_id, reason, banned_at FROM blacklist ORDER BY banned_at DESC")
        else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok(BlacklistEntry {
                hardware_id: row.get(0)?,
                reason: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                banned_at: row.get(2)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }
}

pub fn normalize_permissions_list(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let mapped = map_legacy_permission(item.trim());
        if CANONICAL_PERMISSIONS.contains(&mapped) && !out.iter().any(|existing: &String| existing == mapped) {
            out.push(mapped.to_string());
        }
    }
    out
}

pub fn normalize_permissions_set(raw: &str) -> HashSet<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(map_legacy_permission)
        .map(ToOwned::to_owned)
        .collect()
}

fn map_full_device(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeviceFullRecord> {
    let perms_raw: String = row.get::<_, Option<String>>(9)?.unwrap_or_default();
    let perm_vec: Vec<String> = perms_raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(DeviceFullRecord {
        device_id: row.get(0)?,
        device_name: row
            .get::<_, Option<String>>(1)?
            .unwrap_or_else(|| "Unknown Device".to_string()),
        api_key: row.get(2)?,
        platform: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        client_version: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
        current_ip: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
        is_approved: row.get(6)?,
        last_seen: row.get(7)?,
        hardware_id: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
        permissions: normalize_permissions_list(&perm_vec),
    })
}

fn map_legacy_permission(item: &str) -> &str {
    match item {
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
    }
}
