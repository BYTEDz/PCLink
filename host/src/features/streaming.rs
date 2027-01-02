use crate::core::security::{error_response, extract_token, extract_web_session_token};
use crate::core::state::AppState;
use axum::{
    extract::{
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Path as AxumPath, Request, State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command as TokioCommand};
use tokio::sync::{mpsc, Mutex, RwLock};

#[cfg(not(target_os = "windows"))]
const IPC_PATH: &str = "/tmp/ferrumcast.sock";
#[cfg(target_os = "windows")]
const IPC_PATH: &str = r"\\.\pipe\ferrumcast";

#[cfg(not(target_os = "windows"))]
const BIN_NAME: &str = "ferrumcast";
#[cfg(target_os = "windows")]
const BIN_NAME: &str = "ferrumcast.exe";

const START_SETTLE_WAIT: Duration = Duration::from_millis(350);
const RELEASES_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, PartialEq, Eq)]
struct StreamMode {
    audio_only: bool,
    audio: bool,
    audio_bitrate: i64,
    srtp: bool,
}

struct SubscriberEntry {
    name: String,
    ip: String,
    tx: mpsc::Sender<String>,
}

struct EngineInner {
    child: Option<Child>,
    ipc_tx: Option<mpsc::Sender<String>>,
    listen_task: Option<tokio::task::JoinHandle<()>>,
    srtp_key: Option<String>,
    last_mode: Option<StreamMode>,
    last_error: Option<String>,
    active_http_clients: HashSet<String>,
    subscribers: HashMap<u64, SubscriberEntry>,
    active_bin_path: PathBuf,
    version_cache: HashMap<PathBuf, (std::time::SystemTime, String)>,
    releases_cache: Option<(Instant, Vec<Value>)>,
}

pub struct StreamingManager {
    ferrumcast_dir: PathBuf,
    versions_dir: PathBuf,
    active_config_file: PathBuf,
    token_file: PathBuf,
    next_sub_id: AtomicU64,
    inner: Arc<Mutex<EngineInner>>,
    http_client: RwLock<Option<reqwest::Client>>,
}

impl StreamingManager {
    pub fn new(app_data_dir: &Path) -> Self {
        let ferrumcast_dir = app_data_dir.join("ferrumcast");
        let versions_dir = ferrumcast_dir.join("versions");
        let active_config_file = ferrumcast_dir.join("active.json");
        let token_file = resolve_token_file();
        let active_bin_path = resolve_active_engine_path(&active_config_file, &versions_dir);

        Self {
            ferrumcast_dir,
            versions_dir,
            active_config_file,
            token_file,
            next_sub_id: AtomicU64::new(1),
            inner: Arc::new(Mutex::new(EngineInner {
                child: None,
                ipc_tx: None,
                listen_task: None,
                srtp_key: None,
                last_mode: None,
                last_error: None,
                active_http_clients: HashSet::new(),
                subscribers: HashMap::new(),
                active_bin_path,
                version_cache: HashMap::new(),
                releases_cache: None,
            })),
            http_client: RwLock::new(None),
        }
    }

    async fn tls_client(&self) -> Result<reqwest::Client, String> {
        if let Some(c) = self.http_client.read().await.as_ref() {
            return Ok(c.clone());
        }
        let client = reqwest::Client::builder()
            .user_agent("PCLink-Server")
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        *self.http_client.write().await = Some(client.clone());
        Ok(client)
    }

    fn refresh_engine_path_locked(&self, inner: &mut EngineInner) -> PathBuf {
        let path = resolve_active_engine_path(&self.active_config_file, &self.versions_dir);
        inner.active_bin_path = path.clone();
        path
    }

    async fn engine_alive_locked(inner: &mut EngineInner) -> bool {
        if let Some(child) = inner.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(_)) | Err(_) => {
                    inner.child = None;
                    inner.ipc_tx = None;
                }
            }
        }
        false
    }

    fn active_hosts_locked(inner: &EngineInner, default_ip: &str) -> String {
        let mut ips: HashSet<String> = inner
            .subscribers
            .values()
            .map(|s| s.ip.clone())
            .chain(inner.active_http_clients.iter().cloned())
            .filter(|ip| !ip.is_empty() && ip != "127.0.0.1")
            .collect();
        if ips.is_empty() {
            return default_ip.to_string();
        }
        let mut sorted: Vec<String> = ips.drain().collect();
        sorted.sort();
        sorted.join(",")
    }

    async fn broadcast_subscribers(inner_arc: &Arc<Mutex<EngineInner>>, msg: &Value) {
        let Ok(text) = serde_json::to_string(msg) else {
            return;
        };
        let txs: Vec<mpsc::Sender<String>> = {
            let inner = inner_arc.lock().await;
            inner.subscribers.values().map(|s| s.tx.clone()).collect()
        };
        for tx in txs {
            let _ = tx.try_send(text.clone());
        }
    }

    async fn broadcast_devices_update(&self) {
        let names: Vec<String> = {
            let inner = self.inner.lock().await;
            let set: HashSet<String> = inner.subscribers.values().map(|s| s.name.clone()).collect();
            let mut v: Vec<String> = set.into_iter().collect();
            v.sort();
            v
        };
        let msg = serde_json::json!({
            "type": "STREAM_DEVICES_UPDATE",
            "count": names.len(),
            "devices": names,
        });
        Self::broadcast_subscribers(&self.inner, &msg).await;
    }

    pub async fn send_command(&self, cmd: Value) -> Result<(), String> {
        let normalized = normalize_json_keys_snake(cmd);
        let line = serde_json::to_string(&normalized).map_err(|e| e.to_string())?;
        let tx = {
            let inner = self.inner.lock().await;
            inner.ipc_tx.clone()
        };
        let Some(tx) = tx else {
            return Err("Mirror engine IPC is not connected".to_string());
        };
        tx.send(format!("{line}\n"))
            .await
            .map_err(|_| "Mirror engine IPC channel closed".to_string())
    }

    pub async fn stop_engine(&self) {
        let (mut child, listen_task) = {
            let mut inner = self.inner.lock().await;
            inner.srtp_key = None;
            inner.last_mode = None;
            inner.active_http_clients.clear();
            inner.ipc_tx = None;
            (inner.child.take(), inner.listen_task.take())
        };

        if let Some(handle) = listen_task {
            handle.abort();
        }
        if let Some(ref mut proc) = child {
            #[cfg(target_os = "windows")]
            if let Some(pid) = proc.id() {
                let _ = TokioCommand::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
            let _ = proc.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), proc.wait()).await;
        }
    }

    pub async fn start_engine(
        &self,
        client_host: Option<String>,
        srtp_key: Option<String>,
        raw_config: Map<String, Value>,
    ) -> Result<(), String> {
        let mut config: Map<String, Value> = Map::new();
        for (k, v) in raw_config {
            config.insert(camel_to_snake(&k), v);
        }

        let audio_bitrate = config
            .get("audio_bitrate")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(128);
        let requested_mode = StreamMode {
            audio_only: config
                .get("audio_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            audio: config
                .get("audio")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            audio_bitrate,
            srtp: srtp_key.is_some(),
        };

        let register_hosts = |inner: &mut EngineInner| {
            if let Some(ref host_csv) = client_host {
                for h in host_csv.split(',') {
                    let clean = h.trim();
                    if !clean.is_empty() {
                        inner.active_http_clients.insert(clean.to_string());
                    }
                }
            }
        };

        // Fast path: reuse alive engine when stream mode matches
        let reuse_cmd: Option<Value> = {
            let mut inner = self.inner.lock().await;
            let alive = Self::engine_alive_locked(&mut inner).await && inner.ipc_tx.is_some();
            if alive {
                if inner.last_mode.as_ref() == Some(&requested_mode) {
                    register_hosts(&mut inner);
                    inner.srtp_key = srtp_key.clone();
                    let all_hosts = Self::active_hosts_locked(
                        &inner,
                        client_host.as_deref().unwrap_or("127.0.0.1"),
                    );
                    let mut cfg = Map::new();
                    cfg.insert("type".to_string(), Value::String("RESTART_PIPELINE".to_string()));
                    cfg.insert(
                        "output_mode".to_string(),
                        Value::String(if all_hosts.is_empty() { "webrtc" } else { "rtp" }.to_string()),
                    );
                    cfg.insert("client_host".to_string(), Value::String(all_hosts));
                    if let Some(fps) = config.get("fps") {
                        cfg.insert("framerate".to_string(), fps.clone());
                    }
                    if let Some(ref k) = srtp_key {
                        cfg.insert("srtp_key".to_string(), Value::String(k.clone()));
                    }
                    for (k, v) in &config {
                        if !cfg.contains_key(k) {
                            cfg.insert(k.clone(), v.clone());
                        }
                    }
                    Some(Value::Object(cfg))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(cmd) = reuse_cmd {
            tracing::info!("FerrumCast alive; updating pipeline via IPC");
            self.send_command(cmd).await?;
            return Ok(());
        }

        // Stop any stale process before spawning a fresh one
        self.stop_engine().await;

        let (bin_path, all_hosts) = {
            let mut inner = self.inner.lock().await;
            let path = self.refresh_engine_path_locked(&mut inner);
            register_hosts(&mut inner);
            inner.srtp_key = srtp_key.clone();
            inner.last_error = None;
            let hosts = Self::active_hosts_locked(
                &inner,
                client_host.as_deref().unwrap_or("127.0.0.1"),
            );
            (path, hosts)
        };

        if !bin_path.exists() {
            return Err(format!("Mirror engine not found at {}", bin_path.display()));
        }

        #[cfg(not(target_os = "windows"))]
        if Path::new(IPC_PATH).exists() {
            let _ = std::fs::remove_file(IPC_PATH);
        }

        let mut args: Vec<String> = Vec::new();
        const IGNORED: &[&str] = &[
            "srtp",
            "srtp_key",
            "fps",
            "output_mode",
            "outputmode",
            "udp_host",
            "udphost",
            "token",
            "client_host",
        ];
        for (k, v) in &config {
            if v.is_null() || IGNORED.contains(&k.as_str()) {
                continue;
            }
            let flag = format!("--{}", k.replace('_', "-"));
            match v {
                Value::Bool(true) => args.push(flag),
                Value::Bool(false) => {}
                Value::String(s) => {
                    args.push(flag);
                    args.push(s.clone());
                }
                other => {
                    args.push(flag);
                    args.push(other.to_string());
                }
            }
        }
        if let Some(fps) = config.get("fps").filter(|v| !v.is_null()) {
            args.push("--fps".to_string());
            args.push(fps.to_string().trim_matches('"').to_string());
        }
        if let Some(ref key) = srtp_key {
            args.push("--srtp-key".to_string());
            args.push(key.clone());
        }
        if let Ok(token) = std::fs::read_to_string(&self.token_file) {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                args.push("--token".to_string());
                args.push(trimmed.to_string());
            }
        }
        args.push("--output".to_string());
        args.push("rtp".to_string());
        args.push("--host".to_string());
        args.push(all_hosts);

        let mut cmd = TokioCommand::new(&bin_path);
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_engine_env(&mut cmd, &bin_path);

        tracing::info!("Starting FerrumCast: {} {}", bin_path.display(), args.join(" "));
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed spawning FerrumCast: {e}"))?;

        let last_stderr = Arc::new(Mutex::new(None::<String>));
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        tracing::info!("FERRUMCAST [OUT]: {trimmed}");
                    }
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let err_slot = last_stderr.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = strip_ansi(line.trim());
                    if !clean.is_empty() {
                        if clean.contains(" ERROR ") || clean.contains("WARN ") {
                            tracing::warn!("FERRUMCAST: {clean}");
                        } else {
                            tracing::info!("FERRUMCAST: {clean}");
                        }
                        *err_slot.lock().await = Some(clean);
                    }
                }
            });
        }

        {
            let mut inner = self.inner.lock().await;
            inner.child = Some(child);
        }

        // Wait for IPC connection while checking for early process exit
        let (ipc_tx, listen_handle) = match self.connect_ipc_with_checks(&last_stderr).await {
            Ok(pair) => pair,
            Err(err) => {
                self.stop_engine().await;
                let mut inner = self.inner.lock().await;
                inner.last_error = Some(err.clone());
                return Err(err);
            }
        };

        {
            let mut inner = self.inner.lock().await;
            inner.ipc_tx = Some(ipc_tx);
            inner.listen_task = Some(listen_handle);
            inner.last_mode = Some(requested_mode);
        }

        // Brief settle window to catch immediate StreamError / stream_session_stopped / crash
        tokio::time::sleep(START_SETTLE_WAIT).await;
        let early_err = {
            let mut inner = self.inner.lock().await;
            if let Some(err) = inner.last_error.clone() {
                Some(err)
            } else if !Self::engine_alive_locked(&mut inner).await {
                let stderr_msg = last_stderr.lock().await.clone();
                Some(
                    stderr_msg
                        .unwrap_or_else(|| "FerrumCast exited immediately after start".to_string()),
                )
            } else {
                None
            }
        };

        if let Some(err) = early_err {
            tracing::error!("FerrumCast fast-fail detected on start: {err}");
            self.stop_engine().await;
            return Err(err);
        }

        Ok(())
    }

    async fn connect_ipc_with_checks(
        &self,
        last_stderr: &Arc<Mutex<Option<String>>>,
    ) -> Result<(mpsc::Sender<String>, tokio::task::JoinHandle<()>), String> {
        for _ in 0..150 {
            {
                let mut inner = self.inner.lock().await;
                if !Self::engine_alive_locked(&mut inner).await {
                    let stderr_msg = last_stderr.lock().await.clone();
                    return Err(stderr_msg.unwrap_or_else(|| {
                        "FerrumCast exited before IPC socket became ready".to_string()
                    }));
                }
            }

            if let Some(pair) = try_connect_ipc(self.inner.clone()).await {
                tracing::info!("FerrumCast IPC connected");
                return Ok(pair);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err("FerrumCast IPC connection timed out".to_string())
    }

    pub async fn diagnose_system(&self) -> Value {
        let bin_path = {
            let mut inner = self.inner.lock().await;
            self.refresh_engine_path_locked(&mut inner)
        };
        let binary_exists = bin_path.exists();
        let mut encoders: Vec<String> = Vec::new();
        let mut status = "supported".to_string();
        let mut probe_error: Option<String> = None;

        #[cfg(target_os = "linux")]
        let (display_server, xdg_portal, pipewire) = {
            let display_server = if let Some(wd) =
                std::env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty())
            {
                format!("Wayland ({wd})")
            } else if let Some(d) = std::env::var("DISPLAY").ok().filter(|s| !s.is_empty()) {
                format!("X11 ({d})")
            } else {
                status = "headless_unsupported".to_string();
                "headless / no display server".to_string()
            };

            let pw_ok = std::env::var("XDG_RUNTIME_DIR")
                .map(|d| PathBuf::from(d).join("pipewire-0").exists())
                .unwrap_or(false)
                || find_in_path("pipewire").is_some();
            let pipewire = if pw_ok { "running" } else { "not_detected" }.to_string();

            let portal_ok = TokioCommand::new("pgrep")
                .args(["-f", "xdg-desktop-portal"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success());
            let xdg_portal = if portal_ok { "running" } else { "not_detected" }.to_string();
            (display_server, xdg_portal, pipewire)
        };

        #[cfg(not(target_os = "linux"))]
        let (display_server, xdg_portal, pipewire) = (
            "unknown".to_string(),
            "unknown".to_string(),
            "unknown".to_string(),
        );

        if binary_exists {
            let mut cmd = TokioCommand::new(&bin_path);
            cmd.arg("--probe")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            apply_engine_env(&mut cmd, &bin_path);

            match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    if let Some(last_line) = stdout.lines().rev().find(|l| !l.trim().is_empty()) {
                        if let Ok(caps) = serde_json::from_str::<Value>(last_line) {
                            if let Some(arr) = caps.get("encoders").and_then(|v| v.as_array()) {
                                encoders = arr
                                    .iter()
                                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                                    .collect();
                            }
                        }
                    }
                }
                Ok(Ok(out)) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let fallback = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    probe_error = Some(if !err.is_empty() { err } else { fallback });
                    status = if cfg!(target_os = "windows") {
                        "binary_failure"
                    } else {
                        "gstreamer_error"
                    }
                    .to_string();
                }
                Ok(Err(e)) => {
                    probe_error = Some(e.to_string());
                    status = "gstreamer_error".to_string();
                }
                Err(_) => {
                    probe_error = Some(
                        "Probe timeout (10s) - GStreamer initialization may be failing".to_string(),
                    );
                    status = "binary_failure".to_string();
                }
            }
        } else {
            status = "missing_binary".to_string();
        }

        if cfg!(target_os = "linux") && binary_exists {
            if display_server.contains("Wayland") && xdg_portal != "running" {
                status = "wayland_missing_portal".to_string();
            } else if encoders.is_empty() && status == "supported" {
                status = "gstreamer_error".to_string();
            }
        }

        let active_version = self.get_binary_version(&bin_path).await;
        let mut resp = serde_json::json!({
            "platform": std::env::consts::OS,
            "binary_exists": binary_exists,
            "display_server": display_server,
            "xdg_portal": xdg_portal,
            "pipewire": pipewire,
            "encoders": encoders,
            "status": status,
            "active_path": bin_path.to_string_lossy(),
            "active_version": active_version,
        });
        if let Some(err) = probe_error {
            resp["probe_error"] = Value::String(err);
        }
        resp
    }

    async fn get_binary_version(&self, path: &Path) -> String {
        if !path.exists() {
            return "Unknown".to_string();
        }
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some(mt) = mtime {
            let inner = self.inner.lock().await;
            if let Some((cached_mt, ver)) = inner.version_cache.get(path) {
                if *cached_mt == mt {
                    return ver.clone();
                }
            }
        }

        let mut cmd = TokioCommand::new(path);
        cmd.arg("--version")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let ver = text
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or(&text)
                    .to_string();
                if let Some(mt) = mtime {
                    self.inner
                        .lock()
                        .await
                        .version_cache
                        .insert(path.to_path_buf(), (mt, ver.clone()));
                }
                return ver;
            }
        }
        "v0.1.0".to_string()
    }

    pub async fn get_installed_versions(&self) -> Vec<Value> {
        let active_path = {
            let mut inner = self.inner.lock().await;
            self.refresh_engine_path_locked(&mut inner)
        };
        let mut versions = Vec::new();
        let bundled = find_bundled_path();
        let bundled_exists = bundled.exists();
        let bundled_ver = if bundled_exists {
            self.get_binary_version(&bundled).await
        } else {
            "v0.1.0".to_string()
        };
        let bundled_size = std::fs::metadata(&bundled).map(|m| m.len()).unwrap_or(0);
        versions.push(serde_json::json!({
            "tag": "bundled",
            "display_name": format!("{bundled_ver} (Bundled)"),
            "is_bundled": true,
            "is_active": active_path == bundled,
            "size_bytes": bundled_size,
            "path": bundled.to_string_lossy(),
        }));

        if let Ok(entries) = std::fs::read_dir(&self.versions_dir) {
            for entry in entries.flatten() {
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let bin_file = dir.join(BIN_NAME);
                if !bin_file.exists() {
                    continue;
                }
                let ver_str = self.get_binary_version(&bin_file).await;
                let mut tag_name = entry.file_name().to_string_lossy().to_string();
                let info_file = dir.join("info.json");
                if let Ok(raw) = std::fs::read_to_string(&info_file) {
                    if let Ok(info) = serde_json::from_str::<Value>(&raw) {
                        if let Some(t) = info.get("tag_name").and_then(|v| v.as_str()) {
                            tag_name = t.to_string();
                        }
                    }
                }
                let size = std::fs::metadata(&bin_file).map(|m| m.len()).unwrap_or(0);
                versions.push(serde_json::json!({
                    "tag": tag_name,
                    "display_name": format!("{tag_name} ({ver_str})"),
                    "is_bundled": false,
                    "is_active": active_path == bin_file,
                    "size_bytes": size,
                    "path": bin_file.to_string_lossy(),
                }));
            }
        }
        versions
    }

    pub async fn fetch_github_releases(&self) -> Vec<Value> {
        {
            let inner = self.inner.lock().await;
            if let Some((at, ref cached)) = inner.releases_cache {
                if at.elapsed() < RELEASES_CACHE_TTL {
                    return cached.clone();
                }
            }
        }

        let Ok(client) = self.tls_client().await else {
            return Vec::new();
        };
        let resp = match client
            .get("https://api.github.com/repos/BYTEDz/FerrumCast/releases")
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(_) | Err(_) => {
                return self
                    .inner
                    .lock()
                    .await
                    .releases_cache
                    .as_ref()
                    .map(|(_, c)| c.clone())
                    .unwrap_or_default();
            }
        };

        let Ok(bytes) = resp.bytes().await else {
            return Vec::new();
        };
        let Ok(raw_releases) = serde_json::from_slice::<Vec<Value>>(&bytes) else {
            return Vec::new();
        };

        let os_type = current_os_name();
        let arch = current_arch_name();
        let target_triple = if arch == "arm64" { "aarch64" } else { arch };

        let mut parsed = Vec::new();
        for r in raw_releases {
            let tag = r.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
            let name = r.get("name").and_then(|v| v.as_str()).unwrap_or(tag);
            let assets = r.get("assets").and_then(|v| v.as_array());
            let mut matching_url: Option<String> = None;

            if let Some(assets) = assets {
                for a in assets {
                    let aname = a
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if aname.contains(os_type) && aname.contains(target_triple) {
                        matching_url = a
                            .get("browser_download_url")
                            .and_then(|v| v.as_str())
                            .map(ToOwned::to_owned);
                        break;
                    }
                }
                if matching_url.is_none() {
                    for a in assets {
                        let aname = a
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if aname.contains(os_type)
                            || (os_type == "windows" && aname.ends_with(".exe"))
                        {
                            matching_url = a
                                .get("browser_download_url")
                                .and_then(|v| v.as_str())
                                .map(ToOwned::to_owned);
                            break;
                        }
                    }
                }
                if matching_url.is_none() {
                    matching_url = assets
                        .first()
                        .and_then(|a| a.get("browser_download_url"))
                        .and_then(|v| v.as_str())
                        .map(ToOwned::to_owned);
                }
            }

            parsed.push(serde_json::json!({
                "tag_name": tag,
                "name": name,
                "published_at": r.get("published_at"),
                "body": r.get("body").and_then(|v| v.as_str()).unwrap_or(""),
                "download_url": matching_url,
                "prerelease": r.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false),
            }));
        }

        self.inner.lock().await.releases_cache = Some((Instant::now(), parsed.clone()));
        parsed
    }

    pub async fn select_active_version(&self, tag: &str) -> Result<Value, (StatusCode, String)> {
        let mut inner = self.inner.lock().await;
        if Self::engine_alive_locked(&mut inner).await {
            return Err((
                StatusCode::BAD_REQUEST,
                "Cannot switch version while desktop streaming is active.".to_string(),
            ));
        }
        std::fs::create_dir_all(&self.ferrumcast_dir)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        if tag != "bundled" {
            let target_bin = self.versions_dir.join(tag).join(BIN_NAME);
            if !target_bin.exists() {
                return Err((
                    StatusCode::NOT_FOUND,
                    format!("Version '{tag}' is not installed."),
                ));
            }
        }
        let cfg = serde_json::json!({ "active_version": tag });
        std::fs::write(&self.active_config_file, serde_json::to_string_pretty(&cfg).unwrap())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let new_path = self.refresh_engine_path_locked(&mut inner);
        Ok(serde_json::json!({
            "success": true,
            "active_version": tag,
            "active_path": new_path.to_string_lossy(),
        }))
    }

    pub async fn delete_version_cache(&self, tag: &str) -> Result<Value, (StatusCode, String)> {
        if tag == "bundled" {
            return Err((
                StatusCode::BAD_REQUEST,
                "Cannot delete bundled binary.".to_string(),
            ));
        }
        let active_path = {
            let mut inner = self.inner.lock().await;
            self.refresh_engine_path_locked(&mut inner)
        };
        let target_dir = self.versions_dir.join(tag);
        let target_bin = target_dir.join(BIN_NAME);
        if active_path == target_bin {
            return Err((
                StatusCode::BAD_REQUEST,
                "Cannot delete currently active version. Switch to another version first."
                    .to_string(),
            ));
        }
        if target_dir.exists() {
            std::fs::remove_dir_all(&target_dir)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            return Ok(serde_json::json!({ "success": true, "deleted": tag }));
        }
        Err((
            StatusCode::NOT_FOUND,
            format!("Version folder '{tag}' not found."),
        ))
    }

    pub async fn download_version(
        &self,
        tag: &str,
        download_url: Option<String>,
    ) -> Result<Value, (StatusCode, String)> {
        {
            let mut inner = self.inner.lock().await;
            if Self::engine_alive_locked(&mut inner).await {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Cannot update binary while desktop streaming is active.".to_string(),
                ));
            }
        }
        let url = match download_url {
            Some(u) if !u.is_empty() => u,
            _ => {
                let releases = self.fetch_github_releases().await;
                releases
                    .into_iter()
                    .find(|r| r.get("tag_name").and_then(|v| v.as_str()) == Some(tag))
                    .and_then(|r| r.get("download_url").and_then(|v| v.as_str()).map(ToOwned::to_owned))
                    .unwrap_or_else(|| {
                        let ext = if cfg!(target_os = "windows") { ".exe" } else { "" };
                        format!(
                            "https://github.com/BYTEDz/FerrumCast/releases/download/{tag}/ferrumcast_{}_{}{ext}",
                            current_os_name(),
                            current_arch_name()
                        )
                    })
            }
        };

        let target_dir = self.versions_dir.join(tag);
        std::fs::create_dir_all(&target_dir)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let tmp_bin = target_dir.join(format!("{BIN_NAME}.tmp"));
        let target_bin = target_dir.join(BIN_NAME);

        let client = self
            .tls_client()
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Download failed: {e}")))?;
        if !resp.status().is_success() {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Download failed with HTTP {}", resp.status()),
            ));
        }

        let bytes = resp
            .bytes()
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Download failed: {e}")))?;
        std::fs::write(&tmp_bin, &bytes)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        let tmp_clone = tmp_bin.clone();
        let dir_clone = target_dir.clone();
        let bin_clone = target_bin.clone();
        tokio::task::spawn_blocking(move || unpack_or_install(&tmp_clone, &dir_clone, &bin_clone))
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(mut perms) = std::fs::metadata(&target_bin).map(|m| m.permissions()) {
                perms.set_mode(0o755);
                let _ = std::fs::set_permissions(&target_bin, perms);
            }
        }

        let ver = self.get_binary_version(&target_bin).await;
        let info = serde_json::json!({
            "tag_name": tag,
            "version_string": ver,
            "download_url": url,
        });
        let _ = std::fs::write(
            target_dir.join("info.json"),
            serde_json::to_string_pretty(&info).unwrap(),
        );
        self.select_active_version(tag).await?;

        Ok(serde_json::json!({
            "success": true,
            "tag": tag,
            "version": ver,
            "path": target_bin.to_string_lossy(),
        }))
    }

    pub fn reset_portal_token(&self) -> bool {
        if self.token_file.exists() {
            std::fs::remove_file(&self.token_file).is_ok()
        } else {
            false
        }
    }
}

#[cfg(not(target_os = "windows"))]
async fn try_connect_ipc(
    inner_arc: Arc<Mutex<EngineInner>>,
) -> Option<(mpsc::Sender<String>, tokio::task::JoinHandle<()>)> {
    if !Path::new(IPC_PATH).exists() {
        return None;
    }
    let stream = tokio::net::UnixStream::connect(IPC_PATH).await.ok()?;
    let (read_half, mut write_half) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<String>(64);

    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if write_half.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = write_half.flush().await;
        }
    });

    let listen_handle = tokio::spawn(async move {
        let mut lines = BufReader::new(read_half).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(msg) = serde_json::from_str::<Value>(trimmed) {
                if let Some(err_text) = extract_ipc_error(&msg) {
                    tracing::error!("FerrumCast IPC error: {err_text}");
                    inner_arc.lock().await.last_error = Some(err_text);
                }
                StreamingManager::broadcast_subscribers(&inner_arc, &msg).await;
            }
        }
        let mut inner = inner_arc.lock().await;
        inner.ipc_tx = None;
    });

    Some((tx, listen_handle))
}

#[cfg(target_os = "windows")]
async fn try_connect_ipc(
    inner_arc: Arc<Mutex<EngineInner>>,
) -> Option<(mpsc::Sender<String>, tokio::task::JoinHandle<()>)> {
    use std::io::{BufRead, Write};
    let pipe = tokio::task::spawn_blocking(|| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(IPC_PATH)
            .ok()
    })
    .await
    .ok()??;
    let mut write_pipe = pipe.try_clone().ok()?;
    let (tx, mut rx) = mpsc::channel::<String>(64);

    tokio::task::spawn_blocking(move || {
        while let Some(line) = rx.blocking_recv() {
            if write_pipe.write_all(line.as_bytes()).is_err() {
                break;
            }
            let _ = write_pipe.flush();
        }
    });

    let listen_handle = tokio::spawn(async move {
        let (line_tx, mut line_rx) = mpsc::channel::<String>(64);
        tokio::task::spawn_blocking(move || {
            let reader = std::io::BufReader::new(pipe);
            for line in reader.lines().map_while(Result::ok) {
                if line_tx.blocking_send(line).is_err() {
                    break;
                }
            }
        });
        while let Some(line) = line_rx.recv().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(msg) = serde_json::from_str::<Value>(trimmed) {
                if let Some(err_text) = extract_ipc_error(&msg) {
                    tracing::error!("FerrumCast IPC error: {err_text}");
                    inner_arc.lock().await.last_error = Some(err_text);
                }
                StreamingManager::broadcast_subscribers(&inner_arc, &msg).await;
            }
        }
        let mut inner = inner_arc.lock().await;
        inner.ipc_tx = None;
    });

    Some((tx, listen_handle))
}

fn extract_ipc_error(msg: &Value) -> Option<String> {
    let t = msg
        .get("type")
        .or_else(|| msg.get("event"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let lower = t.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "streamerror" | "stream_error" | "error" | "stream_session_stopped"
    ) {
        let reason = msg
            .get("message")
            .or_else(|| msg.get("error"))
            .or_else(|| msg.get("reason"))
            .and_then(|v| v.as_str())
            .unwrap_or(t);
        return Some(reason.to_string());
    }
    None
}

// --- HTTP & WebSocket Handlers ---

pub async fn start_desktop_streaming(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let body_bytes = match axum::body::to_bytes(req.into_body(), 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let body_map: Map<String, Value> = serde_json::from_slice::<Value>(&body_bytes)
        .ok()
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();

    let output_mode = body_map
        .get("outputMode")
        .and_then(|v| v.as_str())
        .unwrap_or("rtp");

    let client_host = if output_mode == "webrtc" {
        None
    } else {
        body_map
            .get("client_host")
            .or_else(|| body_map.get("clientHost"))
            .or_else(|| body_map.get("udpHost"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| Some(peer.ip().to_string()))
    };

    let srtp_key = if body_map
        .get("srtp")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let mut bytes = [0u8; 30];
        rand::thread_rng().fill_bytes(&mut bytes);
        Some(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
    } else {
        None
    };

    let encoder = body_map
        .get("encoder")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .to_string();

    match state
        .streaming
        .start_engine(client_host.clone(), srtp_key.clone(), body_map)
        .await
    {
        Ok(()) => {
            let mut res = serde_json::json!({
                "success": true,
                "host": client_host,
                "encoder": encoder,
            });
            if let Some(key) = srtp_key {
                res["srtp_key"] = Value::String(key);
            }
            Json(res).into_response()
        }
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &err, None),
    }
}

pub async fn stop_desktop_streaming(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> impl IntoResponse {
    let body_bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = serde_json::from_slice::<Value>(&body_bytes).unwrap_or_else(|_| Value::Null);
    let stop_all = body
        .get("stop_all")
        .or_else(|| body.get("stopAll"))
        .or_else(|| body.get("force"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if stop_all {
        state.input.release_all();
        state.streaming.stop_engine().await;
        return Json(serde_json::json!({ "success": true, "stopped_all": true }));
    }

    let remaining_hosts = {
        let mut inner = state.streaming.inner.lock().await;
        inner.active_http_clients.remove(&peer.ip().to_string());
        let alive = StreamingManager::engine_alive_locked(&mut inner).await;
        let hosts = StreamingManager::active_hosts_locked(&inner, "");
        if alive && !hosts.is_empty() {
            Some(hosts)
        } else {
            None
        }
    };

    if let Some(hosts) = remaining_hosts {
        let _ = state
            .streaming
            .send_command(serde_json::json!({
                "type": "RESTART_PIPELINE",
                "client_host": hosts,
            }))
            .await;
    } else {
        state.input.release_all();
        state.streaming.stop_engine().await;
    }

    Json(serde_json::json!({ "success": true, "stopped_all": false }))
}

pub async fn stop_all_desktop_streaming(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    state.input.release_all();
    state.streaming.stop_engine().await;
    Json(serde_json::json!({ "success": true, "stopped_all": true }))
}

pub async fn get_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let (active, srtp_key, mut active_clients, mut devices) = {
        let mut inner = state.streaming.inner.lock().await;
        let active = StreamingManager::engine_alive_locked(&mut inner).await;
        let names: HashSet<String> = inner.subscribers.values().map(|s| s.name.clone()).collect();
        let count = inner.subscribers.len() + inner.active_http_clients.len();
        (
            active,
            inner.srtp_key.clone(),
            count,
            names.into_iter().collect::<Vec<_>>(),
        )
    };
    if active_clients == 0 && active {
        active_clients = 1;
        devices = vec!["Unknown Device".to_string()];
    }
    let diag = state.streaming.diagnose_system().await;
    let encoders = diag
        .get("encoders")
        .cloned()
        .unwrap_or_else(|| serde_json::json!(["x264"]));

    Json(serde_json::json!({
        "active": active,
        "engine": "ferrumcast",
        "srtp_key": srtp_key,
        "active_clients": active_clients,
        "devices": devices,
        "encoders": encoders,
    }))
}

pub async fn get_diagnostics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.streaming.diagnose_system().await)
}

pub async fn list_ferrumcast_versions(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let installed = state.streaming.get_installed_versions().await;
    let releases = state.streaming.fetch_github_releases().await;
    let active_path = {
        let mut inner = state.streaming.inner.lock().await;
        state.streaming.refresh_engine_path_locked(&mut inner)
    };
    Json(serde_json::json!({
        "installed": installed,
        "releases": releases,
        "active_path": active_path.to_string_lossy(),
    }))
}

pub async fn select_ferrumcast_version(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let Some(tag) = body.get("tag").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "Tag is required", None);
    };
    match state.streaming.select_active_version(tag).await {
        Ok(val) => Json(val).into_response(),
        Err((code, msg)) => error_response(code, &msg, None),
    }
}

pub async fn download_ferrumcast_version(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let Some(tag) = body.get("tag").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "Tag is required", None);
    };
    let url = body
        .get("download_url")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    match state.streaming.download_version(tag, url).await {
        Ok(val) => Json(val).into_response(),
        Err((code, msg)) => error_response(code, &msg, None),
    }
}

pub async fn delete_ferrumcast_version(
    State(state): State<Arc<AppState>>,
    AxumPath(tag): AxumPath<String>,
) -> Response {
    match state.streaming.delete_version_cache(&tag).await {
        Ok(val) => Json(val).into_response(),
        Err((code, msg)) => error_response(code, &msg, None),
    }
}

pub async fn reset_portal(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let success = state.streaming.reset_portal_token();
    Json(serde_json::json!({ "success": success }))
}

pub async fn send_engine_input(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid payload", None),
    };
    let val: Value = match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) if v.is_object() => v,
        _ => return error_response(StatusCode::BAD_REQUEST, "Invalid payload", None),
    };

    if is_input_event(&val) {
        if !state.config_store.is_service_enabled("input", true) {
            return error_response(
                StatusCode::FORBIDDEN,
                "The 'input' service is currently disabled globally.",
                None,
            );
        }
        let is_admin = parts
            .headers
            .get("x-internal-verified-admin")
            .and_then(|v| v.to_str().ok())
            == Some("1");
        let allowed = is_admin || {
            let query = parts.uri.query().unwrap_or("");
            extract_token(&parts.headers, query)
                .and_then(|tk| state.device_store.get_device_by_api_key(&tk))
                .is_some_and(|d| d.is_approved && d.permissions.contains("input"))
        };
        if !allowed {
            return error_response(StatusCode::FORBIDDEN, "PERMISSION_DENIED", None);
        }
        process_input_event(&state, &val);
        return Json(serde_json::json!({ "success": true })).into_response();
    }

    match state.streaming.send_command(val).await {
        Ok(()) => Json(serde_json::json!({ "success": true })).into_response(),
        Err(msg) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &msg, None),
    }
}

pub async fn desktop_streaming_ws(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let headers: &HeaderMap = req.headers();
    let query = req.uri().query().unwrap_or("");
    let client_ip = peer.ip().to_string();

    let is_admin = headers
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        == Some("1")
        || extract_web_session_token(headers)
            .is_some_and(|tk| state.web_auth.validate_session(&tk, Some(&client_ip)));

    let (token, device_name, has_stream_perm) = if is_admin {
        (None, "Web UI".to_string(), true)
    } else {
        let Some(tk) = extract_token(headers, query) else {
            return error_response(StatusCode::FORBIDDEN, "AUTH_FAILED", None);
        };
        let Some(dev) = state
            .device_store
            .get_device_by_api_key(&tk)
            .filter(|d| d.is_approved)
        else {
            return error_response(StatusCode::FORBIDDEN, "AUTH_FAILED", None);
        };
        let has_perm = dev.permissions.contains("desktop_streaming");
        (Some(tk), dev.device_name, has_perm)
    };

    if !state.config_store.is_service_enabled("desktop_streaming", false) {
        return error_response(StatusCode::FORBIDDEN, "SERVICE_DISABLED", None);
    }
    if !has_stream_perm {
        return error_response(StatusCode::FORBIDDEN, "PERMISSION_DENIED", None);
    }

    ws.on_upgrade(move |socket| {
        handle_streaming_socket(socket, state, is_admin, token, device_name, client_ip)
    })
}

async fn handle_streaming_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    is_admin: bool,
    token: Option<String>,
    device_name: String,
    client_ip: String,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let sub_id = state.streaming.next_sub_id.fetch_add(1, Ordering::Relaxed);
    let (sub_tx, mut sub_rx) = mpsc::channel::<String>(64);

    {
        let mut inner = state.streaming.inner.lock().await;
        inner.subscribers.insert(
            sub_id,
            SubscriberEntry {
                name: device_name.clone(),
                ip: client_ip,
                tx: sub_tx,
            },
        );
    }
    state.streaming.broadcast_devices_update().await;

    loop {
        tokio::select! {
            out = sub_rx.recv() => {
                match out {
                    Some(text) => {
                        if ws_tx.send(Message::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            msg = ws_rx.next() => {
                let Some(Ok(message)) = msg else {
                    break;
                };
                match message {
                    Message::Text(text) => {
                        let Ok(val) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        if !val.is_object() {
                            continue;
                        }
                        if !state.config_store.is_service_enabled("desktop_streaming", false) {
                            let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                                code: 4003,
                                reason: "SERVICE_DISABLED".into(),
                            }))).await;
                            break;
                        }
                        let input_globally_on = state.config_store.is_service_enabled("input", true);
                        let can_input = if is_admin {
                            input_globally_on
                        } else if let Some(ref tk) = token {
                            let Some(dev) = state
                                .device_store
                                .get_device_by_api_key(tk)
                                .filter(|d| d.is_approved)
                            else {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                                    code: 4003,
                                    reason: "DEVICE_REVOKED".into(),
                                }))).await;
                                break;
                            };
                            if !dev.permissions.contains("desktop_streaming") {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                                    code: 4003,
                                    reason: "PERMISSION_DENIED".into(),
                                }))).await;
                                break;
                            }
                            input_globally_on && dev.permissions.contains("input")
                        } else {
                            false
                        };

                        if is_input_event(&val) {
                            if can_input {
                                process_input_event(&state, &val);
                            }
                            continue;
                        }
                        let _ = state.streaming.send_command(val).await;
                    }
                    Message::Ping(p) => {
                        let _ = ws_tx.send(Message::Pong(p)).await;
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    state.input.release_all();
    let remaining_hosts = {
        let mut inner = state.streaming.inner.lock().await;
        inner.subscribers.remove(&sub_id);
        let remaining = inner.subscribers.len() + inner.active_http_clients.len();
        let alive = StreamingManager::engine_alive_locked(&mut inner).await;
        if remaining == 0 {
            None
        } else if alive {
            Some(StreamingManager::active_hosts_locked(&inner, "127.0.0.1"))
        } else {
            Some(String::new())
        }
    };
    state.streaming.broadcast_devices_update().await;

    match remaining_hosts {
        None => state.streaming.stop_engine().await,
        Some(hosts) if !hosts.is_empty() => {
            let _ = state
                .streaming
                .send_command(serde_json::json!({
                    "type": "RESTART_PIPELINE",
                    "client_host": hosts,
                }))
                .await;
        }
        _ => {}
    }
}

// --- Input Event Helpers ---

fn is_input_event(data: &Value) -> bool {
    let msg_type = data.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let has_action = data
        .get("action")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty());
    has_action
        || matches!(
            msg_type,
            "MOUSE_INPUT" | "mouse_control" | "KEYBOARD_INPUT" | "keyboard_control"
        )
        || data.get("key").is_some()
        || data.get("scan_code").is_some()
        || data.get("text").is_some()
}

fn process_input_event(state: &AppState, data: &Value) {
    let action = data.get("action").and_then(|v| v.as_str()).unwrap_or("");
    match action {
        "move" => {
            let dx = data
                .get("dx")
                .or_else(|| data.get("x"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                .round() as i32;
            let dy = data
                .get("dy")
                .or_else(|| data.get("y"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                .round() as i32;
            state.input.mouse_move(dx, dy);
            return;
        }
        "click" => {
            let btn = data.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            state.input.mouse_click(btn, 1);
            return;
        }
        "double_click" => {
            let btn = data.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            state.input.mouse_click(btn, 2);
            return;
        }
        "down" | "button_down" if data.get("key").is_none() && data.get("scan_code").is_none() => {
            let btn = data.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            state.input.mouse_down(btn);
            return;
        }
        "up" | "button_up" if data.get("key").is_none() && data.get("scan_code").is_none() => {
            let btn = data.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            state.input.mouse_up(btn);
            return;
        }
        "scroll" => {
            let dx = data
                .get("dx")
                .or_else(|| data.get("delta_x"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                .round() as i32;
            let dy = data
                .get("dy")
                .or_else(|| data.get("delta_y"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                .round() as i32;
            state.input.mouse_scroll(dx, dy);
            return;
        }
        _ => {}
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

    if let Some(key) = data.get("key").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        match action {
            "down" => state.input.key_down(key, modifiers),
            "up" => state.input.key_up(key, modifiers),
            _ => state.input.press_key(key, modifiers),
        }
    } else if let Some(text) = data.get("text").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        state.input.type_text(text);
    } else if let Some(sc) = data.get("scan_code").and_then(|v| v.as_u64()) {
        state.input.raw_key(sc as u16, action == "down");
    }
}

// --- Path & Archive Helpers ---

fn current_os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "darwin",
        _ => "linux",
    }
}

fn current_arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn resolve_token_file() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        std::env::temp_dir().join("ferrumcast.token")
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("ferrumcast.token")
    }
}

fn find_bundled_path() -> PathBuf {
    let structured = format!(
        "src/pclink/assets/bin/{}_{}/{}",
        current_os_name(),
        current_arch_name(),
        BIN_NAME
    );
    let legacy = format!("src/pclink/assets/bin/{BIN_NAME}");
    let mut bases = vec![PathBuf::from(".")];
    if let Ok(exe) = std::env::current_exe() {
        let mut p = exe.parent().map(PathBuf::from);
        for _ in 0..4 {
            if let Some(dir) = p {
                bases.push(dir.clone());
                p = dir.parent().map(PathBuf::from);
            } else {
                break;
            }
        }
    }
    for base in &bases {
        let s = base.join(&structured);
        if s.exists() {
            return s;
        }
        let l = base.join(&legacy);
        if l.exists() {
            return l;
        }
    }

    // Sibling workspace fallbacks (e.g. when running inside a git worktree)
    let sibling_candidates = [
        format!("../FerrumCast/target/release/{BIN_NAME}"),
        format!("../pclink-server/{structured}"),
        format!("../pclink-server/{legacy}"),
        format!("../FerrumCast/target/debug/{BIN_NAME}"),
    ];
    for base in &bases {
        for rel in &sibling_candidates {
            let p = base.join(rel);
            if p.exists() {
                return p;
            }
        }
    }
    PathBuf::from(structured)
}

fn resolve_active_engine_path(active_cfg: &Path, versions_dir: &Path) -> PathBuf {
    if let Ok(raw) = std::fs::read_to_string(active_cfg) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(tag) = val
                .get("active_version")
                .and_then(|v| v.as_str())
                .filter(|t| !t.is_empty() && *t != "bundled")
            {
                let candidate = versions_dir.join(tag).join(BIN_NAME);
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }
    let bundled = find_bundled_path();
    if bundled.exists() {
        return bundled;
    }
    if let Some(found) = find_in_path(BIN_NAME) {
        return found;
    }
    bundled
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn apply_engine_env(cmd: &mut TokioCommand, bin_path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        if let Some(parent) = bin_path.parent() {
            candidates.push(parent.to_path_buf());
        }
        candidates.push(PathBuf::from(r"C:\Program Files\gstreamer\1.0\msvc_x86_64\bin"));
        candidates.push(PathBuf::from(r"C:\gstreamer\1.0\msvc_x86_64\bin"));
        for base in candidates {
            if base.is_dir() {
                let exe_dir = base.to_string_lossy().to_string();
                let current_path = std::env::var("PATH").unwrap_or_default();
                if !current_path.contains(&exe_dir) {
                    cmd.env("PATH", format!("{exe_dir};{current_path}"));
                }
                cmd.env("GST_PLUGIN_PATH", &exe_dir);
                cmd.env("GST_PLUGIN_SYSTEM_PATH", "");
                let scanner = base.join("gst-plugin-scanner.exe");
                if scanner.exists() {
                    cmd.env("GST_PLUGIN_SCANNER", scanner);
                }
                break;
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (cmd, bin_path);
}

fn unpack_or_install(tmp_bin: &Path, target_dir: &Path, target_bin: &Path) -> Result<(), String> {
    let mut extracted = false;
    if let Ok(file) = std::fs::File::open(tmp_bin) {
        if let Ok(mut archive) = zip::ZipArchive::new(file) {
            for i in 0..archive.len() {
                let Ok(mut entry) = archive.by_index(i) else {
                    continue;
                };
                if entry.is_dir() {
                    continue;
                }
                let Some(flat_name) = Path::new(entry.name()).file_name() else {
                    continue;
                };
                let dest = target_dir.join(flat_name);
                let mut out = std::fs::File::create(&dest).map_err(|e| e.to_string())?;
                std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
                extracted = true;
            }
        }
    }
    if !extracted {
        if std::process::Command::new("tar")
            .args(["-xf"])
            .arg(tmp_bin)
            .arg("-C")
            .arg(target_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            extracted = true;
        }
    }
    if extracted {
        let _ = std::fs::remove_file(tmp_bin);
    } else {
        std::fs::rename(tmp_bin, target_bin).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out.trim().to_string()
}

fn normalize_json_keys_snake(val: Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(camel_to_snake(&k), v);
            }
            Value::Object(out)
        }
        other => other,
    }
}
