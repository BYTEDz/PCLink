use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub app_data_dir: PathBuf,
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
    pub public_port: u16,
    pub internal_port: u16,
    pub work_dir: PathBuf,
    pub python_bin: String,
    pub internal_secret: String,
}

impl HostConfig {
    pub fn load() -> Self {
        let app_data_dir = resolve_app_data_dir();
        let cert_file = app_data_dir.join("cert.pem");
        let key_file = app_data_dir.join("key.pem");

        let public_port = std::env::var("PCLINK_PUBLIC_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .or_else(|| read_port_from_config(&app_data_dir.join("config.json")))
            .unwrap_or(38080);

        let internal_port = std::env::var("PCLINK_INTERNAL_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or_else(|| if public_port == 38180 { 38181 } else { 38180 });

        let work_dir = std::env::var("PCLINK_SERVER_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        let python_bin = resolve_python_bin(&work_dir);
        let internal_secret = generate_secret();

        Self {
            app_data_dir,
            cert_file,
            key_file,
            public_port,
            internal_port,
            work_dir,
            python_bin,
            internal_secret,
        }
    }

    pub fn upstream_http_base(&self) -> String {
        format!("http://127.0.0.1:{}", self.internal_port)
    }

    pub fn upstream_ws_base(&self) -> String {
        format!("ws://127.0.0.1:{}", self.internal_port)
    }
}

fn resolve_app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("PCLink");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            return home
                .join("Library")
                .join("Application Support")
                .join("PCLink");
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(".config").join("PCLink");
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PCLink")
}

fn read_port_from_config(path: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("server_port")?
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
}

fn resolve_python_bin(work_dir: &Path) -> String {
    if let Ok(explicit) = std::env::var("PCLINK_PYTHON") {
        if !explicit.trim().is_empty() {
            return explicit;
        }
    }

    if let Ok(venv) = std::env::var("VIRTUAL_ENV") {
        let venv_path = PathBuf::from(venv);
        let candidate = if cfg!(target_os = "windows") {
            venv_path.join("Scripts").join("python.exe")
        } else {
            venv_path.join("bin").join("python")
        };
        if candidate.exists() {
            return candidate.to_string_lossy().to_string();
        }
    }

    let venv_candidates = if cfg!(target_os = "windows") {
        vec![
            work_dir.join(".venv").join("Scripts").join("python.exe"),
            work_dir.join("venv").join("Scripts").join("python.exe"),
        ]
    } else {
        vec![
            work_dir.join(".venv").join("bin").join("python"),
            work_dir.join("venv").join("bin").join("python3"),
            work_dir.join("venv").join("bin").join("python"),
        ]
    };

    for candidate in venv_candidates {
        if candidate.exists() {
            return candidate.to_string_lossy().to_string();
        }
    }

    if cfg!(target_os = "windows") {
        "python".to_string()
    } else {
        "python3".to_string()
    }
}

fn generate_secret() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}
