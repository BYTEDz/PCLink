use crate::core::config::HostConfig;
use crate::core::config_store::ConfigStore;
use crate::core::device_store::DeviceStore;
use crate::core::e2ee::E2eeCipher;
use crate::core::ws_hub::WsHub;
use crate::features::applications::AppCatalog;
use crate::features::auth::WebAuthStore;
use crate::features::input::InputEngine;
use crate::features::macros::MacroStore;
use crate::features::media::MediaState;
use crate::features::pairing::PairingStore;
use crate::features::server::ServerMeta;
use crate::features::shares::ShareStore;
use crate::features::streaming::StreamingManager;
use crate::features::system::SystemMonitor;
use crate::features::transfers::TransferStore;
use crate::features::utils::UtilityState;
use reqwest::Client;
use serde::Serialize;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Notify, RwLock};

#[derive(Debug, Clone, Serialize)]
pub struct HealthSnapshot {
    pub python_healthy: bool,
    pub python_pid: Option<u32>,
    pub restarts: u64,
    pub last_error: Option<String>,
    pub uptime_secs: u64,
    pub public_port: u16,
    pub internal_port: u16,
}

pub struct AppState {
    pub config: HostConfig,
    pub http_client: Client,
    pub config_store: ConfigStore,
    pub device_store: DeviceStore,
    pub e2ee: E2eeCipher,
    pub web_auth: WebAuthStore,
    pub share_store: ShareStore,
    pub transfers: TransferStore,
    pub ws_hub: WsHub,
    pub pairing: PairingStore,
    pub system: SystemMonitor,
    pub media: MediaState,
    pub utils: UtilityState,
    pub apps: AppCatalog,
    pub macros: MacroStore,
    pub input: InputEngine,
    pub streaming: StreamingManager,
    pub server_meta: ServerMeta,
    pub started_at: Instant,
    pub health: RwLock<HealthSnapshot>,
    pub restart_notify: Notify,
    pub shutdown_notify: Notify,
}

impl AppState {
    pub fn new(config: HostConfig) -> Arc<Self> {
        let http_client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(32)
            .build()
            .expect("failed to construct loopback HTTP client");

        let config_store = ConfigStore::new(&config.app_data_dir);
        let device_store = DeviceStore::new(&config.app_data_dir);
        let e2ee = E2eeCipher::new();
        let web_auth = WebAuthStore::new(&config.app_data_dir);
        let share_store = ShareStore::new(&config.app_data_dir);
        let transfers = TransferStore::new(&config.app_data_dir);
        let ws_hub = WsHub::new();
        let pairing = PairingStore::new();
        let system = SystemMonitor::new();
        let media = MediaState::new();
        let utils = UtilityState::new();
        let apps = AppCatalog::new(&config.app_data_dir);
        let macros = MacroStore::new(&config.app_data_dir);
        let input = InputEngine::new();
        let streaming = StreamingManager::new(&config.app_data_dir);
        let server_meta = ServerMeta::new();

        let health = HealthSnapshot {
            python_healthy: false,
            python_pid: None,
            restarts: 0,
            last_error: None,
            uptime_secs: 0,
            public_port: config.public_port,
            internal_port: config.internal_port,
        };

        Arc::new(Self {
            config,
            http_client,
            config_store,
            device_store,
            e2ee,
            web_auth,
            share_store,
            transfers,
            ws_hub,
            pairing,
            system,
            media,
            utils,
            apps,
            macros,
            input,
            streaming,
            server_meta,
            started_at: Instant::now(),
            health: RwLock::new(health),
            restart_notify: Notify::new(),
            shutdown_notify: Notify::new(),
        })
    }

    pub async fn snapshot(&self) -> HealthSnapshot {
        let mut s = self.health.read().await.clone();
        s.uptime_secs = self.started_at.elapsed().as_secs();
        s
    }
}
