use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::{broadcast, mpsc, Notify};

struct MobileHandle {
    conn_id: u64,
    is_relay: bool,
    disconnect: Arc<Notify>,
    inject_tx: mpsc::Sender<String>,
}

pub struct WsHub {
    ui_tx: broadcast::Sender<String>,
    ui_count: Arc<AtomicUsize>,
    next_conn_id: AtomicU64,
    mobile: Arc<RwLock<HashMap<String, Vec<MobileHandle>>>>,
}

pub struct UiConnGuard {
    ui_count: Arc<AtomicUsize>,
}

impl Drop for UiConnGuard {
    fn drop(&mut self) {
        self.ui_count.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct MobileConnGuard {
    device_id: String,
    conn_id: u64,
    mobile: Arc<RwLock<HashMap<String, Vec<MobileHandle>>>>,
}

impl Drop for MobileConnGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.mobile.write() {
            if let Some(list) = map.get_mut(&self.device_id) {
                list.retain(|h| h.conn_id != self.conn_id);
                if list.is_empty() {
                    map.remove(&self.device_id);
                }
            }
        }
    }
}

impl WsHub {
    pub fn new() -> Self {
        let (ui_tx, _) = broadcast::channel(256);
        Self {
            ui_tx,
            ui_count: Arc::new(AtomicUsize::new(0)),
            next_conn_id: AtomicU64::new(1),
            mobile: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn subscribe_ui(&self) -> (broadcast::Receiver<String>, UiConnGuard) {
        self.ui_count.fetch_add(1, Ordering::Relaxed);
        (
            self.ui_tx.subscribe(),
            UiConnGuard {
                ui_count: self.ui_count.clone(),
            },
        )
    }

    pub fn has_ui_clients(&self) -> bool {
        self.ui_count.load(Ordering::Relaxed) > 0
    }

    pub fn has_mobile_clients(&self) -> bool {
        self.mobile
            .read()
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    }

    pub fn broadcast_ui(&self, payload: &serde_json::Value) {
        if let Ok(text) = serde_json::to_string(payload) {
            let _ = self.ui_tx.send(text);
        }
    }

    pub fn broadcast_ui_raw(&self, text: String) {
        let _ = self.ui_tx.send(text);
    }

    pub fn register_mobile(
        &self,
        device_id: &str,
        is_relay: bool,
    ) -> (MobileConnGuard, Arc<Notify>, mpsc::Receiver<String>) {
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let disconnect = Arc::new(Notify::new());
        let (inject_tx, inject_rx) = mpsc::channel(64);
        if let Ok(mut map) = self.mobile.write() {
            map.entry(device_id.to_string())
                .or_default()
                .push(MobileHandle {
                    conn_id,
                    is_relay,
                    disconnect: disconnect.clone(),
                    inject_tx,
                });
        }
        (
            MobileConnGuard {
                device_id: device_id.to_string(),
                conn_id,
                mobile: self.mobile.clone(),
            },
            disconnect,
            inject_rx,
        )
    }

    pub fn device_online_status(&self, device_id: &str) -> (bool, bool) {
        if let Ok(map) = self.mobile.read() {
            if let Some(list) = map.get(device_id) {
                if !list.is_empty() {
                    let is_relay = list.iter().any(|h| h.is_relay);
                    return (true, is_relay);
                }
            }
        }
        (false, false)
    }

    pub fn disconnect_device(&self, device_id: &str) {
        let handles: Vec<Arc<Notify>> = if let Ok(mut map) = self.mobile.write() {
            map.remove(device_id)
                .unwrap_or_default()
                .into_iter()
                .map(|h| h.disconnect)
                .collect()
        } else {
            Vec::new()
        };
        for notify in handles {
            notify.notify_waiters();
        }
    }

    pub fn send_to_device(&self, device_id: &str, payload: &serde_json::Value) {
        let Ok(text) = serde_json::to_string(payload) else {
            return;
        };
        if let Ok(map) = self.mobile.read() {
            if let Some(list) = map.get(device_id) {
                for handle in list {
                    let _ = handle.inject_tx.try_send(text.clone());
                }
            }
        }
    }

    pub fn broadcast_mobile(&self, payload: &serde_json::Value) {
        let Ok(text) = serde_json::to_string(payload) else {
            return;
        };
        if let Ok(map) = self.mobile.read() {
            for list in map.values() {
                for handle in list {
                    let _ = handle.inject_tx.try_send(text.clone());
                }
            }
        }
    }
}
