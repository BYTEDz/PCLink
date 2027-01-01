use crate::core::state::AppState;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::time::sleep;
use tracing::{error, info, warn};

const HEALTH_INTERVAL: Duration = Duration::from_secs(3);
const STARTUP_GRACE: Duration = Duration::from_secs(30);
const MAX_CONSECUTIVE_FAILS: u32 = 4;

pub async fn run_supervisor(state: Arc<AppState>) {
    let mut backoff_secs = 1u64;
    let mut restart_count = 0u64;

    loop {
        let mut child = match spawn_python(&state) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!(
                    "Failed to spawn Python ({}): {}",
                    state.config.python_bin, e
                );
                error!("{msg}");
                {
                    let mut h = state.health.write().await;
                    h.python_healthy = false;
                    h.python_pid = None;
                    h.last_error = Some(msg);
                }
                tokio::select! {
                    _ = sleep(Duration::from_secs(backoff_secs)) => {}
                    _ = state.restart_notify.notified() => {
                        backoff_secs = 1;
                    }
                    _ = state.shutdown_notify.notified() => {
                        info!("Supervisor shutting down.");
                        return;
                    }
                }
                backoff_secs = (backoff_secs * 2).min(15);
                continue;
            }
        };

        let pid = child.id();
        info!(
            "Spawned PCLink Python worker (pid={:?}, loopback=127.0.0.1:{})",
            pid, state.config.internal_port
        );
        {
            let mut h = state.health.write().await;
            h.python_pid = pid;
            h.python_healthy = false;
            h.restarts = restart_count;
            h.last_error = None;
        }

        let health_url = format!("{}/heartbeat", state.config.upstream_http_base());
        let booted_at = std::time::Instant::now();
        let mut consecutive_fails = 0u32;
        let mut manual_restart = false;
        let mut shutting_down = false;

        loop {
            tokio::select! {
                status = child.wait() => {
                    match status {
                        Ok(s) => {
                            let msg = format!("Python worker exited with status: {s}");
                            warn!("{msg}");
                            let mut h = state.health.write().await;
                            h.python_healthy = false;
                            h.python_pid = None;
                            h.last_error = Some(msg);
                        }
                        Err(e) => {
                            let msg = format!("Error waiting on Python worker: {e}");
                            error!("{msg}");
                            let mut h = state.health.write().await;
                            h.python_healthy = false;
                            h.python_pid = None;
                            h.last_error = Some(msg);
                        }
                    }
                    break;
                }
                _ = state.restart_notify.notified() => {
                    info!("Manual restart requested; restarting Python worker...");
                    manual_restart = true;
                    terminate_child(&mut child).await;
                    break;
                }
                _ = state.shutdown_notify.notified() => {
                    info!("Stopping Python worker for host shutdown...");
                    shutting_down = true;
                    terminate_child(&mut child).await;
                    break;
                }
                _ = sleep(HEALTH_INTERVAL) => {
                    let ok = check_heartbeat(&state, &health_url).await;
                    if ok {
                        consecutive_fails = 0;
                        backoff_secs = 1;
                        let mut h = state.health.write().await;
                        if !h.python_healthy {
                            info!("Python worker is healthy and serving /heartbeat");
                        }
                        h.python_healthy = true;
                        h.last_error = None;
                    } else if booted_at.elapsed() >= STARTUP_GRACE {
                        consecutive_fails += 1;
                        let mut h = state.health.write().await;
                        h.python_healthy = false;
                        h.last_error = Some(format!(
                            "Health check failed ({consecutive_fails}/{MAX_CONSECUTIVE_FAILS})"
                        ));
                        drop(h);

                        if consecutive_fails >= MAX_CONSECUTIVE_FAILS {
                            error!("Python worker unresponsive; restarting...");
                            terminate_child(&mut child).await;
                            break;
                        }
                    }
                }
            }
        }

        if shutting_down {
            let mut h = state.health.write().await;
            h.python_healthy = false;
            h.python_pid = None;
            return;
        }

        restart_count += 1;
        if manual_restart {
            backoff_secs = 1;
        } else {
            warn!("Restarting Python worker in {backoff_secs}s (restart #{restart_count})...");
            tokio::select! {
                _ = sleep(Duration::from_secs(backoff_secs)) => {}
                _ = state.restart_notify.notified() => {}
                _ = state.shutdown_notify.notified() => { return; }
            }
            backoff_secs = (backoff_secs * 2).min(15);
        }
    }
}

fn spawn_python(state: &AppState) -> std::io::Result<Child> {
    let src_dir = state.config.work_dir.join("src");
    let python_path = match std::env::var_os("PYTHONPATH") {
        Some(existing) if !existing.is_empty() => {
            let mut paths = vec![src_dir.clone()];
            paths.extend(std::env::split_paths(&existing));
            std::env::join_paths(paths).unwrap_or_else(|_| src_dir.into_os_string())
        }
        _ => src_dir.into_os_string(),
    };

    let mut cmd = Command::new(&state.config.python_bin);
    cmd.args(["-m", "pclink.main"])
        .current_dir(&state.config.work_dir)
        .env("PYTHONPATH", python_path)
        .env("PCLINK_HOST_MANAGED", "1")
        .env(
            "PCLINK_INTERNAL_PORT",
            state.config.internal_port.to_string(),
        )
        .env("PCLINK_PUBLIC_PORT", state.config.public_port.to_string())
        .env("PCLINK_INTERNAL_SECRET", &state.config.internal_secret)
        .env("PYTHONUNBUFFERED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    cmd.spawn()
}

async fn check_heartbeat(state: &AppState, url: &str) -> bool {
    match state
        .http_client
        .get(url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
    {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
    }
}

async fn terminate_child(child: &mut Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}
