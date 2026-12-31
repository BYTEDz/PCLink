mod config;
mod e2ee;
mod files;
mod proxy;
mod security;
mod state;
mod stores;
mod supervisor;
mod web_auth;

use axum::{
    routing::{get, patch, post},
    Router,
};
use axum_server::tls_rustls::RustlsConfig;
use std::net::SocketAddr;
use std::time::Duration;
use tracing::{error, info, warn};

#[tokio::main]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "pclink_host=info".into()),
        )
        .init();

    let cfg = config::HostConfig::load();
    info!(
        "Starting pclink-host on 0.0.0.0:{} (upstream 127.0.0.1:{})",
        cfg.public_port, cfg.internal_port
    );
    info!("App data dir: {}", cfg.app_data_dir.display());
    info!("Python binary: {}", cfg.python_bin);

    let state = state::AppState::new(cfg.clone());

    // Spawn Python supervisor in background
    let sup_state = state.clone();
    let sup_task = tokio::spawn(supervisor::run_supervisor(sup_state));

    // Wait briefly for existing cert/key files on first boot
    for _ in 0..30 {
        if cfg.cert_file.exists() && cfg.key_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let app = Router::new()
        .route("/_host/health", get(proxy::host_health))
        .route("/_host/restart", post(proxy::host_restart))
        .route("/heartbeat", get(files::native_heartbeat))
        .route("/auth/status", get(web_auth::auth_status))
        .route("/auth/check", get(web_auth::auth_check))
        .route("/auth/login", post(web_auth::auth_login))
        .route("/auth/logout", post(web_auth::auth_logout))
        .route(
            "/auth/change-password",
            post(web_auth::auth_change_password),
        )
        .route("/files/browse", get(files::native_browse))
        .route("/files/download", get(files::native_download))
        .route("/files/stream", get(files::native_stream))
        .route("/files/create-folder", post(files::native_create_folder))
        .route("/files/rename", patch(files::native_rename))
        .route("/files/delete", post(files::native_delete))
        .route("/files/paste", post(files::native_paste))
        .fallback(proxy::proxy_handler)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            security::security_middleware,
        ))
        .with_state(state.clone());

    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.public_port));
    let handle = axum_server::Handle::new();

    // Graceful shutdown listener
    let shutdown_handle = handle.clone();
    let shutdown_state = state.clone();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        info!("Shutdown signal received; stopping host and Python worker...");
        shutdown_state.shutdown_notify.notify_waiters();
        shutdown_handle.graceful_shutdown(Some(Duration::from_secs(5)));
    });

    if cfg.cert_file.exists() && cfg.key_file.exists() {
        match RustlsConfig::from_pem_file(&cfg.cert_file, &cfg.key_file).await {
            Ok(tls_cfg) => {
                info!("TLS enabled using {}", cfg.cert_file.display());
                if let Err(e) = axum_server::bind_rustls(addr, tls_cfg)
                    .handle(handle)
                    .serve(app.into_make_service_with_connect_info::<SocketAddr>())
                    .await
                {
                    error!("HTTPS server error: {e}");
                }
            }
            Err(e) => {
                error!("Failed to load TLS certs ({e}); exiting.");
            }
        }
    } else {
        warn!(
            "TLS cert/key not found at {} / {}; falling back to plain HTTP for Phase 1 boot.",
            cfg.cert_file.display(),
            cfg.key_file.display()
        );
        if let Err(e) = axum_server::bind(addr)
            .handle(handle)
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await
        {
            error!("HTTP server error: {e}");
        }
    }

    state.shutdown_notify.notify_waiters();
    let _ = sup_task.await;
    info!("pclink-host exited cleanly.");
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
