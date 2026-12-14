//! A phone that never says anything on a new link
//!
//! Single Responsibility: notice such a link, and ask the phone for another.
//!
//! The Android app keeps one link object per device and hands it the new
//! socket when we reconnect. The thread that read the old socket waits
//! 300 ms after it closed, checks for a new one, and otherwise removes the
//! object (`LanLink.startListening`, `LanLinkProvider.onConnectionLost`). A
//! reconnect that lands in between is removed with it: the socket stays
//! open, the phone neither reads nor writes it, and both ends wait. A
//! phone that is really there sends its first packets within a second.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::app::AppState;
use crate::device::types::{DeviceId, DeviceType};

/// How long a phone may say nothing after it connects.
pub(crate) const QUIET_AFTER: Duration = Duration::from_secs(10);

/// How long to wait before each request for another link. The first wait
/// leaves the phone to finish with the old one: a new link inside its
/// 300 ms would go the same way. The others are for a datagram that gets
/// lost on the Wi-Fi.
const ASK_AFTER: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(10),
];

/// Completes when the link that began at `since` is one to drop: a paired
/// phone has sent nothing on it, nor begun a packet after the `begun`th. Never completes otherwise. Once dropped
/// for this, a phone is left alone until it has been heard from, so one
/// with nothing to say is not reconnected over and over.
pub(crate) async fn gone_quiet(
    state: &AppState,
    device_id: &DeviceId,
    heard: bool,
    begun: u64,
    since: Instant,
) {
    if !heard {
        tokio::time::sleep_until(since + QUIET_AFTER).await;
        let phone = state.registry.get(device_id).await.is_ok_and(|device| {
            matches!(
                device.device_type,
                DeviceType::Phone | DeviceType::Tablet | DeviceType::Tv
            )
        });
        let cm = &state.connection_manager;
        if phone
            && state.pairing_handler.is_paired(device_id).await
            && cm.packets_begun(device_id).await == begun
            && cm.mark_quiet(device_id)
        {
            return;
        }
    }
    std::future::pending().await
}

/// Tell the phone at `address` that we are here, which makes it connect.
/// For links the phone made; one that we made, we make again.
pub(crate) fn ask_again(state: Arc<AppState>, device_id: DeviceId, address: SocketAddr) {
    tokio::spawn(async move {
        for wait in ASK_AFTER {
            tokio::time::sleep(wait).await;
            let cm = &state.connection_manager;
            if state.shutdown.is_cancelled()
                || !cm.uses_network()
                || cm.is_connected(&device_id).await
                || !state.pairing_handler.is_paired(&device_id).await
            {
                return;
            }
            let Some(identity) = cm.get_identity() else {
                debug!(device_id = %device_id, event = "quiet_link_no_identity", "No local identity; not asking for another link");
                return;
            };
            cm.asked.remember_if(address.ip(), || true);
            for port in crate::protocol::types::peer_udp_ports(cm.discovery_udp_port()) {
                match crate::protocol::udp_unicast::unicast_identity(&identity, address, port).await
                {
                    Ok(target) => info!(
                        device_id = %device_id,
                        target = %target,
                        event = "quiet_link_asked_again",
                        "Asked the phone to connect again"
                    ),
                    Err(e) => warn!(
                        device_id = %device_id,
                        address = %address,
                        port,
                        error = %e,
                        event = "quiet_link_ask_failed",
                        "Could not ask the phone to connect again"
                    ),
                }
            }
        }
    });
}
