mod core;
mod features;
mod gateway;

use axum::{
    routing::{delete, get, patch, post},
    Router,
};
use axum_server::tls_rustls::RustlsConfig;
use std::net::SocketAddr;
use std::time::Duration;
use tracing::{error, info, warn};

#[tokio::main]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cfg = core::config::HostConfig::load();
    core::logging::init_logging(&cfg.app_data_dir);
    info!(
        "Starting pclink-host on 0.0.0.0:{} (upstream 127.0.0.1:{})",
        cfg.public_port, cfg.internal_port
    );
    info!("App data dir: {}", cfg.app_data_dir.display());
    info!("Python binary: {}", cfg.python_bin);

    let state = core::state::AppState::new(cfg.clone());

    // Spawn Python supervisor in background
    let sup_state = state.clone();
    let sup_task = tokio::spawn(gateway::supervisor::run_supervisor(sup_state));
    features::transfers::TransferStore::spawn_stale_cleanup(state.clone());
    features::discovery::spawn_discovery(state.clone());
    features::ws_ui::spawn_python_ui_bridge(state.clone());
    features::system::spawn_telemetry_broadcaster(state.clone());
    features::control_api::spawn_control_api(state.clone());
    features::web_ui::spawn_prewarm_cache(state.clone());

    // Wait briefly for existing cert/key files on first boot
    for _ in 0..30 {
        if cfg.cert_file.exists() && cfg.key_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let app = Router::new()
        .route("/", get(features::web_ui::redirect_root))
        .route("/ui", get(features::web_ui::serve_web_ui))
        .route("/ui/", get(features::web_ui::serve_web_ui))
        .route("/ui/auth", get(features::web_ui::serve_auth_page))
        .route(
            "/ui/cache/:filename",
            get(features::web_ui::serve_cached_asset),
        )
        .route(
            "/ui/static/*path",
            get(features::web_ui::serve_static_file),
        )
        .route("/ui/assets/*path", get(features::web_ui::serve_asset_file))
        .route("/_host/health", get(gateway::proxy::host_health))
        .route("/_host/restart", post(gateway::proxy::host_restart))
        .route("/logs", get(core::logging::get_server_logs))
        .route("/logs/clear", post(core::logging::clear_server_logs))
        .route("/heartbeat", get(features::files::native_heartbeat))
        .route("/status", get(features::server::server_status))
        .route("/qr-payload", get(features::server::get_qr_payload))
        .route("/announce", post(features::server::announce_device))
        .route("/settings/load", get(features::server::load_server_settings))
        .route(
            "/settings/save",
            post(features::server::save_server_settings),
        )
        .route("/open-data-dir", post(features::server::open_data_dir))
        .route("/updates/check", get(features::server::check_for_updates))
        .route("/auth/setup", post(features::auth::auth_setup))
        .route("/info/system", get(features::system::get_system_info))
        .route("/info/disks", get(features::system::get_disks_info))
        .route(
            "/system/processes",
            get(features::system::get_running_processes),
        )
        .route(
            "/system/processes/kill",
            post(features::system::kill_process),
        )
        .route(
            "/system/power/:command",
            post(features::system::power_command),
        )
        .route(
            "/system/wake-on-lan/info",
            get(features::system::get_wol_info),
        )
        .route("/info/media", get(features::media::get_media_info))
        .route("/media", get(features::media::get_media_info))
        .route("/media/", get(features::media::get_media_info))
        .route("/media/command", post(features::media::media_command))
        .route("/media/seek", post(features::media::seek_media_position))
        .route("/system/volume", get(features::media::get_volume))
        .route(
            "/system/volume/set/:level",
            post(features::media::set_volume),
        )
        .route("/utils/command", post(features::utils::run_command))
        .route("/utils/clipboard", get(features::utils::get_clipboard))
        .route("/utils/clipboard", post(features::utils::set_clipboard))
        .route("/utils/screenshot", get(features::utils::get_screenshot))
        .route(
            "/applications",
            get(features::applications::get_applications),
        )
        .route(
            "/applications/",
            get(features::applications::get_applications),
        )
        .route(
            "/applications/launch",
            post(features::applications::launch_application),
        )
        .route(
            "/applications/icon",
            get(features::applications::get_application_icon),
        )
        .route(
            "/applications/icon/",
            get(features::applications::get_application_icon),
        )
        .route(
            "/api/applications",
            get(features::applications::get_applications),
        )
        .route(
            "/api/applications/",
            get(features::applications::get_applications),
        )
        .route(
            "/api/applications/launch",
            post(features::applications::launch_application),
        )
        .route(
            "/api/applications/icon",
            get(features::applications::get_application_icon),
        )
        .route(
            "/api/applications/icon/",
            get(features::applications::get_application_icon),
        )
        .route("/macro", get(features::macros::get_macros))
        .route("/macro/", get(features::macros::get_macros))
        .route("/macro", post(features::macros::save_macro))
        .route("/macro/", post(features::macros::save_macro))
        .route(
            "/macro/available-actions",
            get(features::macros::get_available_actions),
        )
        .route("/macro/execute", post(features::macros::execute_macro))
        .route("/macro/:macro_id", delete(features::macros::delete_macro))
        .route("/macro/:macro_id/run", post(features::macros::run_macro))
        .route(
            "/macro/:macro_id/duplicate",
            post(features::macros::duplicate_macro),
        )
        .route("/ws", get(features::ws_mobile::ws_mobile_handler))
        .route("/ws/ui", get(features::ws_ui::ws_ui_handler))
        .route("/input/keyboard", post(features::input::send_keyboard_input))
        .route("/input/mouse/move", post(features::input::move_mouse))
        .route("/input/mouse/click", post(features::input::click_mouse))
        .route("/input/mouse/scroll", post(features::input::scroll_mouse))
        .route(
            "/desktop-streaming/start",
            post(features::streaming::start_desktop_streaming),
        )
        .route(
            "/desktop-streaming/stop",
            post(features::streaming::stop_desktop_streaming),
        )
        .route(
            "/desktop-streaming/stop-all",
            post(features::streaming::stop_all_desktop_streaming),
        )
        .route(
            "/desktop-streaming/status",
            get(features::streaming::get_status),
        )
        .route(
            "/desktop-streaming/diagnostics",
            get(features::streaming::get_diagnostics),
        )
        .route(
            "/desktop-streaming/ferrumcast/versions",
            get(features::streaming::list_ferrumcast_versions),
        )
        .route(
            "/desktop-streaming/ferrumcast/select",
            post(features::streaming::select_ferrumcast_version),
        )
        .route(
            "/desktop-streaming/ferrumcast/download",
            post(features::streaming::download_ferrumcast_version),
        )
        .route(
            "/desktop-streaming/ferrumcast/versions/:tag",
            delete(features::streaming::delete_ferrumcast_version),
        )
        .route(
            "/desktop-streaming/reset-portal",
            post(features::streaming::reset_portal),
        )
        .route(
            "/desktop-streaming/input/engine",
            post(features::streaming::send_engine_input),
        )
        .route(
            "/desktop-streaming/ws",
            get(features::streaming::desktop_streaming_ws),
        )
        .route(
            "/pairing/request",
            post(features::pairing::pairing_request),
        )
        .route(
            "/pairing/reconnect",
            post(features::pairing::pairing_reconnect),
        )
        .route(
            "/pairing/ip-change",
            post(features::pairing::notify_ip_change),
        )
        .route(
            "/ui/pairing/list",
            get(features::pairing::list_pending_pairings),
        )
        .route(
            "/ui/pairing/approve",
            post(features::pairing::approve_pairing),
        )
        .route("/ui/pairing/deny", post(features::pairing::deny_pairing))
        .route(
            "/ui/devices",
            get(features::devices::get_connected_devices),
        )
        .route(
            "/ui/devices/remove-all",
            post(features::devices::remove_all_devices),
        )
        .route(
            "/ui/devices/revoke",
            post(features::devices::revoke_single_device),
        )
        .route("/ui/devices/ban", post(features::devices::ban_device))
        .route("/ui/devices/unban", post(features::devices::unban_hardware))
        .route(
            "/ui/devices/:device_id/permissions",
            post(features::devices::update_device_permission),
        )
        .route(
            "/ui/devices/:device_id/permissions/bulk",
            post(features::devices::update_device_permissions_bulk),
        )
        .route(
            "/ui/devices/settings/defaults/permissions",
            post(features::devices::update_default_permissions),
        )
        .route(
            "/settings/defaults/permissions",
            post(features::devices::update_default_permissions),
        )
        .route(
            "/ui/services/toggle",
            post(features::devices::toggle_service),
        )
        .route("/ui/services", get(features::settings::get_services))
        .route("/ui/services/", get(features::settings::get_services))
        .route(
            "/ui/services/list",
            get(features::settings::list_services_states),
        )
        .route(
            "/ui/devices/blacklist",
            get(features::settings::get_banned_list),
        )
        .route(
            "/ui/devices/settings/defaults/permissions",
            get(features::settings::get_default_permissions),
        )
        .route(
            "/settings/defaults/permissions",
            get(features::settings::get_default_permissions),
        )
        .route(
            "/transfers/cleanup/status",
            get(features::settings::get_transfer_cleanup_status),
        )
        .route(
            "/transfers/cleanup/execute",
            post(features::settings::execute_transfer_cleanup),
        )
        .route(
            "/transfers/cleanup/config",
            post(features::settings::update_transfer_cleanup_config),
        )
        .route("/auth/status", get(features::auth::auth_status))
        .route("/auth/check", get(features::auth::auth_check))
        .route("/auth/login", post(features::auth::auth_login))
        .route("/auth/logout", post(features::auth::auth_logout))
        .route(
            "/auth/change-password",
            post(features::auth::auth_change_password),
        )
        .route("/files/browse", get(features::files::native_browse))
        .route("/files/download", get(features::files::native_download))
        .route("/files/stream", get(features::files::native_stream))
        .route(
            "/files/thumbnail",
            get(features::file_extras::native_thumbnail),
        )
        .route(
            "/files/media-info",
            get(features::file_extras::native_media_info),
        )
        .route(
            "/files/compress",
            post(features::file_extras::native_compress),
        )
        .route(
            "/files/extract",
            post(features::file_extras::native_extract),
        )
        .route("/files/open", post(features::file_extras::native_open))
        .route(
            "/files/create-folder",
            post(features::files::native_create_folder),
        )
        .route("/files/rename", patch(features::files::native_rename))
        .route("/files/delete", post(features::files::native_delete))
        .route("/files/paste", post(features::files::native_paste))
        .route(
            "/files/batch-rename",
            post(features::files::native_batch_rename),
        )
        .route("/files/share", post(features::shares::create_share_link))
        .route("/files/shares", get(features::shares::list_shares))
        .route(
            "/files/shares/:share_token",
            delete(features::shares::revoke_share),
        )
        .route(
            "/files/upload/config",
            get(features::transfers::get_upload_config),
        )
        .route(
            "/files/upload/initiate",
            post(features::transfers::initiate_upload),
        )
        .route(
            "/files/upload/status/:upload_id",
            get(features::transfers::get_upload_status),
        )
        .route(
            "/files/upload/chunk/:upload_id",
            post(features::transfers::upload_chunk),
        )
        .route(
            "/files/upload/complete/:upload_id",
            post(features::transfers::complete_upload),
        )
        .route(
            "/files/upload/cancel/:upload_id",
            delete(features::transfers::cancel_upload),
        )
        .route(
            "/files/download/config",
            get(features::transfers::get_download_config),
        )
        .route(
            "/files/download/initiate",
            post(features::transfers::initiate_download),
        )
        .route(
            "/files/download/status/:download_id",
            get(features::transfers::get_download_status),
        )
        .route(
            "/files/download/chunk/:download_id",
            get(features::transfers::download_chunk),
        )
        .route(
            "/files/download/cancel/:download_id",
            delete(features::transfers::cancel_download),
        )
        .fallback(gateway::proxy::proxy_handler)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            core::security::security_middleware,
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
    state.streaming.stop_engine().await;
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
