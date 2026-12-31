use crate::config::HostConfig;
use crate::e2ee::E2eeCipher;
use crate::shares::ShareStore;
use crate::stores::HostStores;
use crate::transfers::TransferStore;
use crate::web_auth::WebAuthStore;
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
    pub stores: HostStores,
    pub e2ee: E2eeCipher,
    pub web_auth: WebAuthStore,
    pub share_store: ShareStore,
    pub transfers: TransferStore,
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

        let stores = HostStores::new(&config.app_data_dir);
        let e2ee = E2eeCipher::new();
        let web_auth = WebAuthStore::new(&config.app_data_dir);
        let share_store = ShareStore::new(&config.app_data_dir);
        let transfers = TransferStore::new(&config.app_data_dir);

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
            stores,
            e2ee,
            web_auth,
            share_store,
            transfers,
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
