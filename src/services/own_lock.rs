//! Whether this computer is locked
//!
//! Single Responsibility: notice when it is locked or unlocked, and tell the
//! devices that can show it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tracing::debug;

use crate::app::AppState;
use crate::device::types::DeviceId;
use crate::plugins::lock::{LockPlugin, PLUGIN_NAME, STATE};

/// Looked at again after so long. There is no one thing to listen to: what
/// locks a desktop may tell logind, the session bus or nobody
/// (`plugins::desktop_session`).
const EVERY: Duration = Duration::from_secs(5);

/// Called from the production entry point only.
pub(crate) fn watch(state: &Arc<AppState>) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = state.shutdown.cancelled() => {}
            () = follow(&state, EVERY) => {}
        }
    });
}

async fn follow(state: &AppState, every: Duration) {
    // What each device was told last.
    let mut told: HashMap<DeviceId, bool> = HashMap::new();
    loop {
        let devices = who_shows_it(state).await;
        told.retain(|device, _| devices.contains(device));
        // Nobody to tell, nothing to look for. Phones do not show it.
        if !devices.is_empty() {
            let now = state.plugins.lock.own().await;
            for device in devices {
                if told.get(&device) != Some(&now) && tell(state, &device, now).await {
                    told.insert(device, now);
                }
            }
        }
        tokio::time::sleep(every).await;
    }
}

async fn who_shows_it(state: &AppState) -> Vec<DeviceId> {
    let cm = &state.connection_manager;
    let mut who = Vec::new();
    for id in cm.connected_device_ids_with(PLUGIN_NAME).await {
        if let Ok(device) = state.registry.get(&id).await {
            if device.incoming_capabilities.iter().any(|c| c == STATE) {
                who.push(id);
            }
        }
    }
    who
}

/// Whether it got there.
async fn tell(state: &AppState, device: &DeviceId, locked: bool) -> bool {
    let packet = LockPlugin::own_packet(locked);
    let cm = &state.connection_manager;
    let sent = cm.send_packet_from(PLUGIN_NAME, device, &packet).await;
    if let Err(e) = &sent {
        debug!(device_id = %device, error = %e, event = "own_lock_not_sent", "Could not tell a device whether this computer is locked");
    }
    sent.is_ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::types::{Device, DeviceType};
    use crate::plugins::desktop_session::Screen;

    struct Fake(Arc<AtomicBool>, Arc<AtomicBool>);

    #[async_trait::async_trait]
    impl Screen for Fake {
        async fn locked(&self) -> bool {
            self.1.store(true, Ordering::SeqCst);
            self.0.load(Ordering::SeqCst)
        }
        async fn lock(&self) -> bool {
            false
        }
        async fn unlock(&self) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn who_shows_it_hears_of_each_change_once() {
        let (state, _dir) = test_state();
        let (peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let (locked, looked) = (Arc::new(AtomicBool::new(true)), Arc::default());
        let screen = Fake(locked.clone(), Arc::clone(&looked));
        state.plugins.lock.use_screen(Arc::new(screen));
        let device = Device::new(PEER_ID.to_string(), "It".to_string(), DeviceType::Laptop, 8);
        state.registry.add(device).await.unwrap();
        let soon = Duration::from_millis(5);
        let following = tokio::spawn({
            let state = state.clone();
            async move { follow(&state, soon).await }
        });
        tokio::time::sleep(soon * 20).await;
        assert!(!looked.load(Ordering::SeqCst), "a phone does not show it");

        let shows_it = |device: &mut Device| {
            device.incoming_capabilities = vec![STATE.to_string()];
            Ok(())
        };
        state
            .registry
            .modify(&PEER_ID.to_string(), shows_it)
            .await
            .unwrap();
        for expected in [true, false, true] {
            locked.store(expected, Ordering::SeqCst);
            let us = OUR_ID.to_string();
            let told = tokio::time::timeout(Duration::from_secs(5), peer.recv_packet(&us));
            let told = told.await.unwrap().unwrap();
            assert_eq!(told.packet_type, STATE);
            assert_eq!(told.body, serde_json::json!({ "isLocked": expected }));
            tokio::time::sleep(soon * 10).await;
        }
        // One that comes back does not know any more.
        let switches = &state.plugin_switches;
        let us = OUR_ID.to_string();
        for on in [false, true] {
            let peer = PEER_ID.to_string();
            switches.set(&peer, PLUGIN_NAME, on).await.unwrap();
            tokio::time::sleep(soon * 10).await;
        }
        let told = tokio::time::timeout(Duration::from_secs(5), peer.recv_packet(&us));
        let told = told.await.unwrap().unwrap();
        assert_eq!(told.body, serde_json::json!({ "isLocked": true }));
        following.abort();
        server.abort();
    }
}
