use crate::core::state::AppState;
use if_addrs::IfAddr;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use uuid::Uuid;

pub const DISCOVERY_PORT: u16 = 38099;
const BEACON_MAGIC: &str = "PCLINK_DISCOVERY_BEACON_V1";
const REQUEST_MAGIC: &str = "PCLINK_DISCOVERY_REQUEST_V1";
const BEACON_INTERVAL: Duration = Duration::from_millis(1500);
const BROADCAST_REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const RECV_TIMEOUT: Duration = Duration::from_millis(250);

pub fn spawn_discovery(state: Arc<AppState>) {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_listener = stop.clone();
    let shutdown_state = state.clone();
    tokio::spawn(async move {
        shutdown_state.shutdown_notify.notified().await;
        stop_listener.store(true, Ordering::Relaxed);
    });

    std::thread::Builder::new()
        .name("pclink-discovery".to_string())
        .spawn(move || run_discovery_loop(state, stop))
        .expect("failed to spawn pclink-discovery thread");
}

fn run_discovery_loop(state: Arc<AppState>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) && !state.web_auth.is_setup_completed() {
        std::thread::sleep(Duration::from_secs(2));
    }
    if stop.load(Ordering::Relaxed) {
        return;
    }

    let hostname = get_hostname();
    let server_id = generate_server_id();
    let mut socket = init_socket();
    if socket.is_none() {
        warn!("Discovery UDP socket unavailable; retrying in 5s.");
    }

    let mut broadcast_addrs: Vec<String> = Vec::new();
    let mut last_addr_refresh = Instant::now() - BROADCAST_REFRESH_INTERVAL;
    let mut last_beacon = Instant::now() - BEACON_INTERVAL;
    let mut last_payload: Option<Vec<u8>> = None;
    let mut previous_ips: Vec<String> = Vec::new();
    let mut buf = [0u8; 2048];

    info!("Native Rust discovery service active on UDP port {DISCOVERY_PORT}");

    while !stop.load(Ordering::Relaxed) {
        if socket.is_none() {
            std::thread::sleep(Duration::from_secs(2));
            socket = init_socket();
            continue;
        }

        let now = Instant::now();
        if broadcast_addrs.is_empty() || now.duration_since(last_addr_refresh) >= BROADCAST_REFRESH_INTERVAL {
            broadcast_addrs = get_broadcast_addresses();
            last_addr_refresh = now;
        }

        if now.duration_since(last_beacon) >= BEACON_INTERVAL {
            let ips = available_ips();
            if ips != previous_ips {
                if !previous_ips.is_empty() {
                    info!("Discovery beacon IPs changed: {:?} -> {:?}", previous_ips, ips);
                }
                previous_ips = ips.clone();
            }
            let payload = build_beacon_payload(&state, &hostname, &server_id, &ips);
            last_payload = Some(payload.clone());
            last_beacon = now;

            if let Some(ref sock) = socket {
                for bcast in &broadcast_addrs {
                    let target = format!("{bcast}:{DISCOVERY_PORT}");
                    if let Err(err) = sock.send_to(&payload, &target) {
                        debug!("Discovery send to {target} failed: {err}");
                    }
                }
            }
        }

        let should_reinit = if let Some(ref sock) = socket {
            loop {
                match sock.recv_from(&mut buf) {
                    Ok((n, addr)) => {
                        if let Ok(req) = serde_json::from_slice::<serde_json::Value>(&buf[..n]) {
                            if req.get("magic").and_then(|v| v.as_str()) == Some(REQUEST_MAGIC) {
                                let requested_id = req.get("server_id").and_then(|v| v.as_str());
                                if requested_id.is_none() || requested_id == Some(server_id.as_str()) {
                                    let reply = last_payload.clone().unwrap_or_else(|| {
                                        let ips = available_ips();
                                        build_beacon_payload(&state, &hostname, &server_id, &ips)
                                    });
                                    let _ = sock.send_to(&reply, addr);
                                }
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        break false;
                    }
                    Err(e) => {
                        debug!("Discovery recv error: {e}");
                        break true;
                    }
                }
            }
        } else {
            false
        };

        if should_reinit {
            socket = init_socket();
            broadcast_addrs.clear();
        }
    }

    info!("Native Rust discovery service stopped.");
}

fn init_socket() -> Option<UdpSocket> {
    let bind_targets: [SocketAddr; 2] = [
        SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT)),
        SocketAddr::from(([0, 0, 0, 0], 0)),
    ];
    for target in bind_targets {
        if let Ok(sock) = UdpSocket::bind(target) {
            let _ = sock.set_broadcast(true);
            let _ = sock.set_read_timeout(Some(RECV_TIMEOUT));
            if let Ok(local) = sock.local_addr() {
                if local.port() != DISCOVERY_PORT {
                    debug!("Discovery port {DISCOVERY_PORT} busy; beacon-only on {}", local.port());
                }
            }
            return Some(sock);
        }
    }
    None
}

fn build_beacon_payload(
    state: &AppState,
    hostname: &str,
    server_id: &str,
    ips: &[String],
) -> Vec<u8> {
    let remote_url = state.config_store.get_string("remote_access_url", "");
    serde_json::json!({
        "magic": BEACON_MAGIC,
        "port": state.config.public_port,
        "hostname": hostname,
        "https": true,
        "os": python_os_name().to_ascii_lowercase(),
        "server_id": server_id,
        "version": env!("CARGO_PKG_VERSION"),
        "ips": ips,
        "remote_access_url": remote_url,
    })
    .to_string()
    .into_bytes()
}

pub fn generate_server_id() -> String {
    let key = format!(
        "{}-{}-{}",
        get_hostname(),
        python_os_name(),
        python_machine_name()
    );
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, key.as_bytes()).to_string()
}

pub fn available_ips() -> Vec<String> {
    let mut local_ips = BTreeSet::new();
    let mut other_ips = BTreeSet::new();

    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if is_virtual_interface(&iface.name) {
                continue;
            }
            if let IfAddr::V4(v4) = iface.addr {
                let ip = v4.ip;
                if ip.is_loopback()
                    || ip.is_link_local()
                    || ip.is_multicast()
                    || ip.is_unspecified()
                    || ip == Ipv4Addr::new(192, 168, 137, 1)
                {
                    continue;
                }
                if ip.is_private() {
                    local_ips.insert(ip.to_string());
                } else {
                    other_ips.insert(ip.to_string());
                }
            }
        }
    }

    let mut out: Vec<String> = local_ips.into_iter().chain(other_ips).collect();
    if out.is_empty() {
        out.push("127.0.0.1".to_string());
    }
    out
}

fn get_broadcast_addresses() -> Vec<String> {
    let mut addrs = vec!["255.255.255.255".to_string()];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if is_virtual_interface(&iface.name) {
                continue;
            }
            if let IfAddr::V4(v4) = iface.addr {
                if v4.ip.is_loopback() || v4.ip.is_unspecified() {
                    continue;
                }
                let bcast = v4.broadcast.unwrap_or_else(|| {
                    Ipv4Addr::from(u32::from(v4.ip) | !u32::from(v4.netmask))
                });
                let s = bcast.to_string();
                if !addrs.contains(&s) {
                    addrs.push(s);
                }
            }
        }
    }
    addrs
}

pub fn cert_fingerprint(cert_path: &Path) -> Option<String> {
    let pem = std::fs::read_to_string(cert_path).ok()?;
    let b64: String = pem
        .lines()
        .filter(|line| !line.trim().starts_with("-----"))
        .collect();
    let der = decode_base64(&b64)?;
    let digest = Sha256::digest(&der);
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for byte in input.bytes() {
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

fn is_virtual_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("lo")
        || lower.starts_with("br-")
        || [
            "virtual",
            "vmnet",
            "loopback",
            "docker",
            "veth",
            "vethernet",
            "hyper-v",
            "wsl",
            "default switch",
            "virbr",
            "tun",
            "tap",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn get_hostname() -> String {
    #[cfg(target_os = "windows")]
    {
        std::env::var("COMPUTERNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "localhost".to_string())
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
            .or_else(|| std::env::var("HOSTNAME").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "localhost".to_string())
    }
}

fn python_os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "Darwin",
        _ => "Linux",
    }
}

fn python_machine_name() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "AMD64",
        ("windows", "aarch64") => "ARM64",
        ("macos", "aarch64") => "arm64",
        (_, other) => other,
    }
}
