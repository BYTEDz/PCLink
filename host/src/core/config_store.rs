use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub struct ServiceDescriptor {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub description: &'static str,
    pub default_enabled: bool,
}

pub const SERVICE_DESCRIPTORS: &[ServiceDescriptor] = &[
    ServiceDescriptor {
        id: "files_read",
        title: "File Access (Read)",
        icon: "folder",
        description: "Browse system files and download contents.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "files_write",
        title: "File Access (Write)",
        icon: "edit-3",
        description: "Upload, rename, move, and delete files.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "input",
        title: "Remote Input & Clipboard",
        icon: "mouse-pointer",
        description: "Control cursor, keyboard typing, and sync clipboard.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "media",
        title: "Media & Volume Control",
        icon: "play-circle",
        description: "Control media playback and system master volume.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "apps",
        title: "Applications",
        icon: "grid",
        description: "View and launch installed applications.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "processes",
        title: "Processes",
        icon: "activity",
        description: "View and manage running system processes.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "power",
        title: "Power Control",
        icon: "power",
        description: "Shutdown, restart, sleep, or lock the system.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "info",
        title: "System Status",
        icon: "info",
        description: "Monitor battery and hardware status.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "screenshot",
        title: "Screen Capture",
        icon: "camera",
        description: "Capture system screen snapshots.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "macros",
        title: "Macros",
        icon: "zap",
        description: "Execute automated task scripts.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "extensions",
        title: "Extensions",
        icon: "package",
        description: "Manage and run server extensions.",
        default_enabled: true,
    },
    ServiceDescriptor {
        id: "desktop_streaming",
        title: "Desktop Streaming",
        icon: "monitor",
        description: "Stream device screen to connected device.",
        default_enabled: false,
    },
    ServiceDescriptor {
        id: "terminal",
        title: "Terminal & Shell",
        icon: "terminal",
        description: "Direct shell and terminal access (High Risk).",
        default_enabled: false,
    },
];

struct CachedConfig {
    mtime: Option<SystemTime>,
    raw: Map<String, Value>,
}

pub struct ConfigStore {
    config_path: PathBuf,
    cache: Mutex<CachedConfig>,
}

impl ConfigStore {
    pub fn new(app_data_dir: &Path) -> Self {
        let config_path = app_data_dir.join("config.json");
        let (mtime, raw) = read_config_map(&config_path);
        Self {
            config_path,
            cache: Mutex::new(CachedConfig { mtime, raw }),
        }
    }

    fn sync_locked(&self, cache: &mut CachedConfig) {
        let mtime = std::fs::metadata(&self.config_path)
            .and_then(|m| m.modified())
            .ok();
        if mtime != cache.mtime || cache.mtime.is_none() {
            let (new_mtime, new_raw) = read_config_map(&self.config_path);
            cache.mtime = new_mtime;
            cache.raw = new_raw;
        }
    }

    fn write_locked(&self, cache: &mut CachedConfig) -> Result<(), String> {
        if let Some(parent) = self.config_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let serialized =
            serde_json::to_string_pretty(&Value::Object(cache.raw.clone())).map_err(|e| e.to_string())?;
        let tmp_path = self.config_path.with_extension("json.tmp");
        std::fs::write(&tmp_path, serialized).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp_path, &self.config_path).map_err(|e| e.to_string())?;
        cache.mtime = std::fs::metadata(&self.config_path)
            .and_then(|m| m.modified())
            .ok();
        Ok(())
    }

    pub fn is_service_enabled(&self, service: &str, default_enabled: bool) -> bool {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        if let Some(val) = cache
            .raw
            .get("services")
            .and_then(|v| v.as_object())
            .and_then(|obj| obj.get(service))
            .and_then(|v| v.as_bool())
        {
            return val;
        }
        SERVICE_DESCRIPTORS
            .iter()
            .find(|d| d.id == service)
            .map(|d| d.default_enabled)
            .unwrap_or(default_enabled)
    }

    pub fn get_services_map(&self) -> Map<String, Value> {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        let stored = cache.raw.get("services").and_then(|v| v.as_object());
        let mut out = Map::new();
        for desc in SERVICE_DESCRIPTORS {
            let enabled = stored
                .and_then(|obj| obj.get(desc.id))
                .and_then(|v| v.as_bool())
                .unwrap_or(desc.default_enabled);
            out.insert(desc.id.to_string(), Value::Bool(enabled));
        }
        out
    }

    pub fn get_services_detailed(&self) -> Vec<Value> {
        let map = self.get_services_map();
        SERVICE_DESCRIPTORS
            .iter()
            .map(|desc| {
                let enabled = map
                    .get(desc.id)
                    .and_then(|v| v.as_bool())
                    .unwrap_or(desc.default_enabled);
                serde_json::json!({
                    "id": desc.id,
                    "title": desc.title,
                    "icon": desc.icon,
                    "description": desc.description,
                    "enabled": enabled,
                })
            })
            .collect()
    }

    pub fn get_default_permissions(&self) -> Vec<String> {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        match cache
            .raw
            .get("default_device_permissions")
            .and_then(|v| v.as_array())
        {
            Some(arr) => arr
                .iter()
                .filter_map(|v| v.as_str())
                .map(ToOwned::to_owned)
                .collect(),
            None => vec![
                "files_read",
                "files_write",
                "info",
                "input",
                "media",
                "apps",
                "screenshot",
                "macros",
                "processes",
            ]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
        }
    }

    pub fn get_transfer_cleanup_days(&self) -> u64 {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        cache
            .raw
            .get("transfer_cleanup_threshold")
            .and_then(|v| v.as_u64())
            .unwrap_or(7)
    }

    pub fn get_string(&self, key: &str, default: &str) -> String {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        cache
            .raw
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or(default)
            .to_string()
    }

    pub fn get_bool(&self, key: &str, default: bool) -> bool {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        cache
            .raw
            .get(key)
            .and_then(|v| v.as_bool())
            .unwrap_or(default)
    }

    pub fn get_u64(&self, key: &str, default: u64) -> u64 {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        cache
            .raw
            .get(key)
            .and_then(|v| v.as_u64())
            .unwrap_or(default)
    }

    pub fn get_value(&self, key: &str) -> Option<Value> {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        cache.raw.get(key).cloned()
    }

    pub fn set_value(&self, key: &str, value: Value) -> Result<(), String> {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        cache.raw.insert(key.to_string(), value);
        self.write_locked(&mut cache)
    }

    pub fn set_service_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<Map<String, Value>, String> {
        if !SERVICE_DESCRIPTORS.iter().any(|d| d.id == name) {
            return Err(format!("Service '{name}' not found."));
        }
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        let stored = cache.raw.get("services").and_then(|v| v.as_object());
        let mut out = Map::new();
        for desc in SERVICE_DESCRIPTORS {
            let val = if desc.id == name {
                enabled
            } else {
                stored
                    .and_then(|obj| obj.get(desc.id))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(desc.default_enabled)
            };
            out.insert(desc.id.to_string(), Value::Bool(val));
        }
        cache
            .raw
            .insert("services".to_string(), Value::Object(out.clone()));
        self.write_locked(&mut cache)?;
        Ok(out)
    }

    pub fn set_default_permissions(&self, permissions: &[String]) -> Result<(), String> {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        let arr: Vec<Value> = permissions.iter().map(|s| Value::String(s.clone())).collect();
        cache
            .raw
            .insert("default_device_permissions".to_string(), Value::Array(arr));
        self.write_locked(&mut cache)
    }

    pub fn set_transfer_cleanup_days(&self, days: u64) -> Result<(), String> {
        let mut cache = self.cache.lock().unwrap();
        self.sync_locked(&mut cache);
        cache
            .raw
            .insert("transfer_cleanup_threshold".to_string(), Value::from(days));
        self.write_locked(&mut cache)
    }
}

fn read_config_map(path: &Path) -> (Option<SystemTime>, Map<String, Value>) {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let map = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    (mtime, map)
}
