//! Discovery coordinator (Task 2.2, vk #994)
//!
//! Single Responsibility: react to a debounced `NetworkChanged` event
//! (`network_watcher.rs`) by announcing this computer again
//! (`finding::announce`) — matching both reference implementations, which do the
//! same on start AND on network change
//! (kdeconnect-kde `lanlinkprovider.cpp:149,192`; kdeconnect-android
//! `LanLinkProvider.java:567,572-584`).

use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::app::AppState;

use super::{finding, network_watcher};

/// Spawns the network-change watcher and the task that reacts to it. The
/// returned handle covers the reactor task only — the watcher's own
/// sub-tasks (addresses, suspend watchdog) are spawned internally by
/// `network_watcher::watch_network_changes` and share the same
/// `shutdown` token.
pub fn spawn_network_change_reactor(
    state: Arc<AppState>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    let watcher_shutdown = shutdown.clone();
    tokio::spawn(network_watcher::watch_network_changes(tx, watcher_shutdown));

    let reactor_shutdown = shutdown.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = reactor_shutdown.cancelled() => return,
                event = rx.recv() => {
                    if event.is_none() {
                        return;
                    }
                    info!(
                        event = "network_change_reannounce",
                        "Network change detected; re-announcing identity"
                    );
                    finding::announce(&state).await;
                }
            }
        }
    })
}
