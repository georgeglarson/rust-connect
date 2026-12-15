//! A phone that answers nothing on a new link
//!
//! Single Responsibility: notice such a link, and ask the phone for another.
//!
//! The Android app keeps one link object per device and hands it the new
//! socket when we reconnect. The thread that read the old socket waits
//! 300 ms after it closed, checks for a new one, and otherwise removes the
//! object (`LanLink.startListening`, `LanLinkProvider.onConnectionLost`). A
//! reconnect that lands in between is removed with it: the socket stays
//! open, the phone neither reads nor writes it, and both ends wait. A
//! phone that is really there answers what we send it within a second.
//!
//! It can also lose the new link a moment after it begins to send on it
//! (KDE Connect Android 1.37.6, `Device.removeLink` stopping the send
//! coroutine that `addLink` kept): what it had queued goes out in the
//! first few milliseconds, then nothing, while it still reads. So a phone
//! counts as there once it sends after we have sent it something.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::app::AppState;
use crate::device::types::{DeviceId, DeviceType};
use crate::protocol::connection::ConnectionManager;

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
/// phone has not begun a packet on it within `QUIET_AFTER` of the first
/// we sent it, or, if we sent none in its first `QUIET_AFTER`, since the
/// `begun`th; so one first sent something just after that gets no time to
/// answer it, nor needs any. Decided once; never completes otherwise.
/// Once dropped for this, a phone is left alone until it has answered, so
/// one with nothing to say is not reconnected over and over; one that
/// never answers anything is left alone until the daemon restarts.
pub(crate) async fn gone_quiet(
    state: &AppState,
    device_id: &DeviceId,
    generation: u64,
    begun: u64,
    since: Instant,
) {
    let window = since + QUIET_AFTER;
    tokio::time::sleep_until(window).await;
    let cm = &state.connection_manager;
    if let Some((_, Some((_, sent_at)))) = cm.begun_and_first_sent(device_id, generation).await {
        if sent_at <= window {
            tokio::time::sleep_until(sent_at + QUIET_AFTER).await;
        }
    }
    let phone = state.registry.get(device_id).await.is_ok_and(|device| {
        matches!(
            device.device_type,
            DeviceType::Phone | DeviceType::Tablet | DeviceType::Tv
        )
    });
    if phone && state.pairing_handler.is_paired(device_id).await {
        // Read last: nothing is awaited between it and the mark.
        let counts = cm.begun_and_first_sent(device_id, generation).await;
        let silent = match counts {
            Some((now, Some((first, sent_at)))) if sent_at <= window => now == first,
            Some((now, _)) => now == begun,
            None => false,
        };
        if silent && cm.mark_quiet(device_id) {
            return;
        }
        // An answer the loop read before our send was recorded.
        if matches!(counts, Some((now, Some((first, _)))) if now > first) {
            cm.clear_quiet(device_id);
        }
    }
    std::future::pending().await
}

/// Whether `device_id` has begun a packet on its link of `generation`
/// since the first of ours went out.
pub(crate) async fn answered(
    cm: &ConnectionManager,
    device_id: &DeviceId,
    generation: u64,
) -> bool {
    cm.begun_and_first_sent(device_id, generation)
        .await
        .is_some_and(|(now, first)| first.is_some_and(|(begun, _)| now > begun))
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
