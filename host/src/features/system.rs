use crate::core::security::{error_response, query_param};
use crate::core::state::AppState;
use crate::features::discovery::generate_server_id;
use axum::{
    extract::{Path as AxumPath, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use if_addrs::IfAddr;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use sysinfo::{Components, Disks, Networks, Pid, ProcessesToUpdate, System, Users};

#[derive(Deserialize)]
pub struct KillPayload {
    pub pid: u32,
}

struct MonitorInner {
    sys: System,
    disks: Disks,
    networks: Networks,
    components: Components,
    users: Users,
    last_net_update: Instant,
    last_net_bytes: (u64, u64),
    last_speed: (f64, f64),
    cached_mac: Option<String>,
}

pub struct SystemMonitor {
    inner: Mutex<MonitorInner>,
}

impl SystemMonitor {
    pub fn new() -> Self {
        let mut sys = System::new_all();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let disks = Disks::new_with_refreshed_list();
        let networks = Networks::new_with_refreshed_list();
        let components = Components::new_with_refreshed_list();
        let users = Users::new_with_refreshed_list();
        let initial_bytes = sum_physical_net_bytes(&networks);
        Self {
            inner: Mutex::new(MonitorInner {
                sys,
                disks,
                networks,
                components,
                users,
                last_net_update: Instant::now(),
                last_net_bytes: initial_bytes,
                last_speed: (0.0, 0.0),
                cached_mac: None,
            }),
        }
    }

    pub fn system_info(&self) -> serde_json::Value {
        let mut inner = self.inner.lock().unwrap();
        inner.sys.refresh_cpu_usage();
        inner.sys.refresh_memory();
        inner.networks.refresh(true);
        inner.components.refresh(true);

        let now = Instant::now();
        let delta = now.duration_since(inner.last_net_update).as_secs_f64();
        let curr_bytes = sum_physical_net_bytes(&inner.networks);
        if delta >= 0.4 {
            let up_mbps = ((curr_bytes.0.saturating_sub(inner.last_net_bytes.0)) as f64 * 8.0
                / delta)
                / 1_000_000.0;
            let down_mbps = ((curr_bytes.1.saturating_sub(inner.last_net_bytes.1)) as f64 * 8.0
                / delta)
                / 1_000_000.0;
            inner.last_speed = (round2(up_mbps.max(0.0)), round2(down_mbps.max(0.0)));
            inner.last_net_bytes = curr_bytes;
            inner.last_net_update = now;
        }

        let per_cpu: Vec<f64> = inner
            .sys
            .cpus()
            .iter()
            .map(|c| round1(c.cpu_usage() as f64))
            .collect();
        let cpu_freq = inner
            .sys
            .cpus()
            .first()
            .map(|c| c.frequency() as f64)
            .filter(|f| *f > 0.0);

        let total_mem = inner.sys.total_memory();
        let used_mem = inner.sys.used_memory();
        let avail_mem = inner.sys.available_memory();
        let ram_pct = if total_mem > 0 {
            round1((used_mem as f64 / total_mem as f64) * 100.0)
        } else {
            0.0
        };

        let total_swap = inner.sys.total_swap();
        let used_swap = inner.sys.used_swap();
        let free_swap = inner.sys.free_swap();
        let swap_pct = if total_swap > 0 {
            round1((used_swap as f64 / total_swap as f64) * 100.0)
        } else {
            0.0
        };

        let mut interfaces = BTreeMap::new();
        if let Ok(ifaces) = if_addrs::get_if_addrs() {
            for iface in ifaces {
                if let IfAddr::V4(v4) = iface.addr {
                    interfaces.entry(iface.name).or_insert_with(|| {
                        serde_json::json!({
                            "ip": v4.ip.to_string(),
                            "is_up": true,
                            "speed_mbps": 0,
                        })
                    });
                }
            }
        }

        let mut total_sent = 0u64;
        let mut total_recv = 0u64;
        for (_name, data) in inner.networks.list() {
            total_sent = total_sent.saturating_add(data.total_transmitted());
            total_recv = total_recv.saturating_add(data.total_received());
        }

        let cpu_temp = inner
            .components
            .iter()
            .find(|c| {
                let l = c.label().to_ascii_lowercase();
                l.contains("coretemp")
                    || l.contains("k10temp")
                    || l.contains("package")
                    || l.contains("tctl")
                    || l.contains("tdie")
                    || l.contains("cpu")
            })
            .and_then(|c| c.temperature())
            .map(|t| round1(t as f64));
        let sensors = match cpu_temp {
            Some(t) => serde_json::json!({ "cpu_temp_celsius": t }),
            None => serde_json::json!({}),
        };

        let load = System::load_average();
        let load_avg = vec![round2(load.one), round2(load.five), round2(load.fifteen)];
        let os_family = match std::env::consts::OS {
            "windows" => "windows",
            "macos" => "darwin",
            _ => "linux",
        };
        let os_name = System::long_os_version()
            .or_else(System::name)
            .unwrap_or_else(|| os_family.to_string());
        let os_distro = System::distribution_id();
        let os_kernel = System::kernel_version().unwrap_or_default();
        let hostname = System::host_name().unwrap_or_else(|| "localhost".to_string());

        serde_json::json!({
            "os": os_name,
            "os_family": os_family,
            "os_distro": os_distro,
            "os_kernel": os_kernel,
            "arch": System::cpu_arch(),
            "python_version": "rust-native",
            "hostname": hostname,
            "server_id": generate_server_id(),
            "uptime_seconds": System::uptime(),
            "boot_time": System::boot_time(),
            "cpu": {
                "percent": round1(inner.sys.global_cpu_usage() as f64),
                "per_cpu_percent": per_cpu,
                "physical_cores": inner.sys.physical_core_count(),
                "total_cores": inner.sys.cpus().len(),
                "current_freq_mhz": cpu_freq,
                "max_freq_mhz": null,
            },
            "ram": {
                "percent": ram_pct,
                "total_gb": round2(total_mem as f64 / 1_073_741_824.0),
                "used_gb": round2(used_mem as f64 / 1_073_741_824.0),
                "available_gb": round2(avail_mem as f64 / 1_073_741_824.0),
            },
            "swap": {
                "percent": swap_pct,
                "total_gb": round2(total_swap as f64 / 1_073_741_824.0),
                "used_gb": round2(used_swap as f64 / 1_073_741_824.0),
                "free_gb": round2(free_swap as f64 / 1_073_741_824.0),
            },
            "network": {
                "speed": {
                    "upload_mbps": inner.last_speed.0,
                    "download_mbps": inner.last_speed.1,
                },
                "io_total": {
                    "bytes_sent": total_sent,
                    "bytes_recv": total_recv,
                },
                "interfaces": interfaces,
            },
            "users": [],
            "load_avg": load_avg,
            "battery": {},
            "disk_io": null,
            "sensors": sensors,
            "fans": {},
            "procs": inner.sys.processes().len(),
        })
    }

    pub fn disks_info(&self) -> serde_json::Value {
        let mut inner = self.inner.lock().unwrap();
        inner.disks.refresh(true);

        const IGNORED_FS: &[&str] = &[
            "", "overlay", "aufs", "squashfs", "tmpfs", "devtmpfs", "proc", "sysfs", "cgroup",
            "cgroup2", "nsfs", "ramfs", "rpc_pipefs", "devpts", "vfat",
        ];
        const IGNORED_PREFIXES: &[&str] = &[
            "/var/lib/docker",
            "/var/lib/containerd",
            "/snap",
            "/var/snap",
            "/flatpak",
            "/dev",
            "/proc",
            "/sys",
            "/run",
            "/docker",
            "/containers",
            "/boot",
            "/efi",
        ];

        let mut list = Vec::new();
        for disk in inner.disks.list() {
            let fs = disk.file_system().to_string_lossy().to_ascii_lowercase();
            if IGNORED_FS.contains(&fs.as_str()) {
                continue;
            }
            let mount = disk.mount_point().to_string_lossy().to_string();
            let mount_lower = mount.to_ascii_lowercase();
            let dev_lower = disk.name().to_string_lossy().to_ascii_lowercase();
            if IGNORED_PREFIXES
                .iter()
                .any(|p| mount_lower.starts_with(p))
                || mount_lower.contains("docker")
                || dev_lower.contains("docker")
                || mount_lower.contains("containerd")
                || dev_lower.contains("containerd")
                || dev_lower.starts_with("/dev/loop")
                || dev_lower.starts_with("overlay")
            {
                continue;
            }
            let total = disk.total_space();
            let free = disk.available_space();
            let used = total.saturating_sub(free);
            if total == 0 {
                continue;
            }
            let pct = ((used as f64 / total as f64) * 100.0) as u64;
            let label = disk.name().to_string_lossy().to_string();
            let display_label = if mount.contains("/media/") || mount.contains("/run/media/") {
                disk.mount_point()
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string()
            } else if label.starts_with("/dev/") {
                String::new()
            } else {
                label
            };
            list.push(serde_json::json!({
                "device": mount,
                "label": display_label,
                "total": format_bytes(total),
                "used": format_bytes(used),
                "free": format_bytes(free),
                "percent": pct,
            }));
        }
        serde_json::json!({ "disks": list })
    }

    pub fn processes(&self) -> Vec<serde_json::Value> {
        let mut inner = self.inner.lock().unwrap();
        inner.sys.refresh_processes(ProcessesToUpdate::All, true);
        inner.users.refresh();

        inner
            .sys
            .processes()
            .iter()
            .map(|(pid, proc_)| {
                let username = proc_
                    .user_id()
                    .and_then(|uid| inner.users.get_user_by_id(uid))
                    .map(|u| u.name().to_string())
                    .unwrap_or_else(|| "N/A".to_string());
                serde_json::json!({
                    "pid": pid.as_u32(),
                    "name": proc_.name().to_string_lossy(),
                    "username": username,
                    "cpu_percent": round2(proc_.cpu_usage() as f64),
                    "memory_mb": round2(proc_.memory() as f64 / 1_048_576.0),
                    "icon_base64": null,
                })
            })
            .collect()
    }

    pub fn kill_process(&self, pid: u32) -> Result<String, (StatusCode, String)> {
        let mut inner = self.inner.lock().unwrap();
        let target = Pid::from_u32(pid);
        inner
            .sys
            .refresh_processes(ProcessesToUpdate::Some(&[target]), true);
        let Some(proc_) = inner.sys.process(target) else {
            return Err((StatusCode::NOT_FOUND, format!("Process {pid} not found.")));
        };
        let name = proc_.name().to_string_lossy().to_string();
        if proc_.kill() {
            Ok(format!("Process {pid} ({name}) terminated."))
        } else {
            Err((
                StatusCode::FORBIDDEN,
                format!("Access denied for process {pid}."),
            ))
        }
    }

    pub fn wol_info(&self) -> serde_json::Value {
        let mut inner = self.inner.lock().unwrap();
        if let Some(ref mac) = inner.cached_mac {
            return serde_json::json!({ "supported": true, "mac_address": mac });
        }
        inner.networks.refresh(true);
        for (name, data) in inner.networks.list() {
            if is_ignored_nic(name) {
                continue;
            }
            let mac = data.mac_address().to_string();
            if !mac.is_empty() && mac != "00:00:00:00:00:00" {
                inner.cached_mac = Some(mac.clone());
                return serde_json::json!({ "supported": true, "mac_address": mac });
            }
        }
        serde_json::json!({ "supported": false, "mac_address": null })
    }
}

pub async fn get_system_info(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let data = tokio::task::spawn_blocking(move || state.system.system_info())
        .await
        .unwrap_or_else(|_| serde_json::json!({}));
    Json(data)
}

pub async fn get_disks_info(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let data = tokio::task::spawn_blocking(move || state.system.disks_info())
        .await
        .unwrap_or_else(|_| serde_json::json!({ "disks": [] }));
    Json(data)
}

pub async fn get_running_processes(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let data = tokio::task::spawn_blocking(move || state.system.processes())
        .await
        .unwrap_or_default();
    Json(data)
}

pub async fn kill_process(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<KillPayload>,
) -> Response {
    match tokio::task::spawn_blocking(move || state.system.kill_process(payload.pid)).await {
        Ok(Ok(message)) => {
            Json(serde_json::json!({ "status": "success", "message": message })).into_response()
        }
        Ok(Err((code, msg))) => error_response(code, &msg, None),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to kill process",
            None,
        ),
    }
}

pub async fn power_command(AxumPath(command): AxumPath<String>, req: Request) -> Response {
    let hybrid = query_param(req.uri().query().unwrap_or(""), "hybrid")
        .map(|v| !v.eq_ignore_ascii_case("false") && v != "0")
        .unwrap_or(true);

    let result = tokio::task::spawn_blocking(move || execute_power_command(&command, hybrid)).await;
    match result {
        Ok(Ok(())) => Json(serde_json::json!({ "status": "command sent" })).into_response(),
        Ok(Err((code, msg))) => error_response(code, &msg, None),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Power command failed",
            None,
        ),
    }
}

pub async fn get_wol_info(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.system.wol_info())
}

pub fn spawn_telemetry_broadcaster(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let has_ui = state.ws_hub.has_ui_clients();
            let has_mobile = state.ws_hub.has_mobile_clients();
            if !has_ui && !has_mobile {
                tokio::select! {
                    _ = state.shutdown_notify.notified() => return,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => continue,
                }
            }

            let state_clone = state.clone();
            let msg = tokio::task::spawn_blocking(move || {
                let services = state_clone.config_store.get_services_map();
                let info_enabled = services
                    .get("info")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let media_enabled = services
                    .get("media")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);

                let mut update_data = serde_json::json!({
                    "type": "UPDATE_STATE",
                    "services": services,
                    "server_id": generate_server_id(),
                    "remote_access_url": state_clone.config_store.get_string("remote_access_url", ""),
                    "safe_mode": false,
                });

                if info_enabled {
                    update_data["system"] = state_clone.system.system_info();
                } else {
                    update_data["system"] = serde_json::json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "platform": std::env::consts::OS,
                    });
                }

                if media_enabled {
                    if let Ok(media_val) = serde_json::to_value(state_clone.media.current_info()) {
                        update_data["media"] = media_val;
                    }
                }

                serde_json::json!({
                    "type": "update",
                    "data": update_data,
                })
            })
            .await;

            if let Ok(payload) = msg {
                if has_ui {
                    state.ws_hub.broadcast_ui(&payload);
                }
                if has_mobile {
                    state.ws_hub.broadcast_mobile(&payload);
                }
            }

            tokio::select! {
                _ = state.shutdown_notify.notified() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
            }
        }
    });
}

pub(crate) fn execute_power_command(
    command: &str,
    hybrid: bool,
) -> Result<(), (StatusCode, String)> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let args: Vec<&str> = match command {
            "shutdown" if hybrid => vec!["shutdown", "/s", "/hybrid", "/t", "1"],
            "shutdown" => vec!["shutdown", "/s", "/t", "1"],
            "reboot" => vec!["shutdown", "/r", "/t", "1"],
            "lock" => vec!["rundll32.exe", "user32.dll,LockWorkStation"],
            "sleep" => vec!["rundll32.exe", "powrprof.dll,SetSuspendState", "0,1,0"],
            "logout" => vec!["shutdown", "/l"],
            other => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Unsupported command: {other}"),
                ))
            }
        };
        let status = Command::new(args[0])
            .args(&args[1..])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return if status.success() {
            Ok(())
        } else {
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Power command failed".to_string(),
            ))
        };
    }
    #[cfg(target_os = "macos")]
    {
        let _ = hybrid;
        let args: Vec<&str> = match command {
            "shutdown" => vec!["osascript", "-e", "tell app \"System Events\" to shut down"],
            "reboot" => vec!["osascript", "-e", "tell app \"System Events\" to restart"],
            "lock" => vec![
                "osascript",
                "-e",
                "tell app \"loginwindow\" to \u{00ab}event aevtrlok\u{00bb}",
            ],
            "sleep" => vec!["pmset", "sleepnow"],
            "logout" => vec!["osascript", "-e", "tell app \"System Events\" to log out"],
            other => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Unsupported command: {other}"),
                ))
            }
        };
        let status = Command::new(args[0])
            .args(&args[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return if status.success() {
            Ok(())
        } else {
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Power command failed".to_string(),
            ))
        };
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = hybrid;
        let user = std::env::var("USER").unwrap_or_default();
        let candidates: Vec<Vec<String>> = match command {
            "shutdown" => vec![
                vec!["systemctl".into(), "poweroff".into()],
                vec!["sudo".into(), "-n".into(), "systemctl".into(), "poweroff".into()],
                vec!["poweroff".into()],
            ],
            "reboot" => vec![
                vec!["systemctl".into(), "reboot".into()],
                vec!["sudo".into(), "-n".into(), "systemctl".into(), "reboot".into()],
                vec!["reboot".into()],
            ],
            "lock" => vec![
                vec!["loginctl".into(), "lock-session".into()],
                vec!["xdg-screensaver".into(), "lock".into()],
            ],
            "sleep" => vec![
                vec!["systemctl".into(), "suspend".into()],
                vec!["sudo".into(), "-n".into(), "systemctl".into(), "suspend".into()],
            ],
            "logout" => vec![vec!["loginctl".into(), "terminate-user".into(), user]],
            other => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Unsupported command: {other}"),
                ))
            }
        };
        for cmd in candidates {
            if let Ok(status) = Command::new(&cmd[0])
                .args(&cmd[1..])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                if status.success() {
                    return Ok(());
                }
            }
        }
        Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Power command failed".to_string(),
        ))
    }
}

fn sum_physical_net_bytes(networks: &Networks) -> (u64, u64) {
    let mut sent = 0u64;
    let mut recv = 0u64;
    let mut matched = false;
    for (name, data) in networks.list() {
        if is_ignored_nic(name) {
            continue;
        }
        sent = sent.saturating_add(data.total_transmitted());
        recv = recv.saturating_add(data.total_received());
        matched = true;
    }
    if !matched {
        for (_name, data) in networks.list() {
            sent = sent.saturating_add(data.total_transmitted());
            recv = recv.saturating_add(data.total_received());
        }
    }
    (sent, recv)
}

fn is_ignored_nic(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["lo", "br-", "docker", "veth", "virbr", "vmnet", "tun", "tap", "wg", "tailscale"]
        .iter()
        .any(|p| lower.starts_with(p))
        || [
            "loopback",
            "virtual",
            "vethernet",
            "hyper-v",
            "wsl",
            "default switch",
        ]
        .iter()
        .any(|n| lower.contains(n))
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_073_741_824 {
        format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
    } else {
        format!("{:.0} MB", bytes as f64 / 1_048_576.0)
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
