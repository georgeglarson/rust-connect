//! Packet receive loop for established device connections
//!
//! Single Responsibility: Read packets from an established TLS connection,
//! handle pairing protocol (in `pairing::link_packets`), and route plugin
//! packets.

use std::sync::Arc;
use std::time::Duration;

use tracing::{debug, info, trace, warn};

use crate::app::AppState;
use crate::device::types::{DeviceId, DeviceState};
use crate::protocol::pairing::link_packets::{
    handle_pair_packet, notify_unpaired_once, PairOutcome,
};
use crate::protocol::quiet_link;
use tokio_util::sync::CancellationToken;

pub enum LoopResult {
    Shutdown,
    Disconnected,
    /// The phone at this address answered nothing, so its link was
    /// dropped (`quiet_link`). Whoever made the link sees to the next one.
    Quiet(std::net::SocketAddr),
}

/// End a paired device's link that does not carry the certificate it was
/// paired with.
async fn drop_unpinned(state: &AppState, device_id: &DeviceId, generation: u64) -> LoopResult {
    warn!(
        device_id = %device_id,
        event = "link_certificate_not_pinned",
        "Dropping a link that does not carry the paired certificate"
    );
    tear_down(state, device_id, generation).await;
    LoopResult::Disconnected
}

/// Lifecycle + plugin notification only while OUR generation owns the link:
/// disconnect returns false when a same-cert replacement holds the slot, and
/// a stale loop must not mark the live replacement Disconnected (the F-4
/// stale-loop race). True when the link was ours and is gone.
async fn tear_down(state: &AppState, device_id: &DeviceId, generation: u64) -> bool {
    match state
        .connection_manager
        .disconnect(device_id, generation)
        .await
    {
        Ok(true) => {
            state
                .lifecycle
                .try_transition(device_id, DeviceState::Disconnected)
                .await;
            state.plugin_registry.notify_disconnected(device_id).await;
            true
        }
        Ok(false) => false,
        Err(e) => {
            warn!(device_id = %device_id, error = %e, event = "disconnect_failed", "Failed to disconnect");
            false
        }
    }
}

pub async fn run_packet_loop(
    state: Arc<AppState>,
    conn_cancel: CancellationToken,
    device_id: &DeviceId,
    generation: u64,
    idle_timeout_secs: u64,
) -> LoopResult {
    let cm = &state.connection_manager;
    let router = &state.packet_router;
    let pairing = &state.pairing_handler;
    let plugin_registry = &state.plugin_registry;
    let lifecycle = &state.lifecycle;

    let idle_check_interval = if idle_timeout_secs > 0 {
        Some(Duration::from_secs(30))
    } else {
        None
    };

    // Parity gap 1 (docs/parity-checklist.md): an unpaired peer's non-pair
    // packets are dropped, but the peer must be TOLD — kde replies
    // pair:false (device.cpp:391-394), Android auto-unpairs. Once per
    // unpaired stretch on this link (reset by any pair-packet activity),
    // not once per packet.
    let mut unpair_notified = false;

    let started = tokio::time::Instant::now();
    let begun = cm.packets_begun(device_id).await;
    // It answered something we sent on this link (`quiet_link`).
    let mut answered = false;
    let mut network = cm.network_of(device_id, generation).await;
    let is_on_network = network.is_some();
    let quiet = quiet_link::gone_quiet(&state, device_id, begun, started);
    tokio::pin!(quiet);

    loop {
        tokio::select! {
            result = cm.recv_packet_current(device_id, generation) => {
                match result {
                    Ok(packet) => {
                        if !answered
                            && cm
                                .begun_since_first_sent(device_id)
                                .await
                                .is_some_and(|(answers, _)| answers > 0)
                        {
                            answered = true;
                            cm.clear_quiet(device_id);
                        }
                        trace!(
                            device_id = %device_id,
                            packet_type = %packet.packet_type,
                            event = "packet_loop_received",
                            "Packet loop received packet"
                        );

                        if packet.is_pair() {
                            match handle_pair_packet(
                                state.clone(),
                                device_id,
                                generation,
                                &packet,
                                &mut unpair_notified,
                            )
                            .await
                            {
                                PairOutcome::Handled => continue,
                                PairOutcome::NotPinned => {
                                    return drop_unpinned(&state, device_id, generation).await;
                                }
                            }
                        }
                        if !pairing.is_paired(device_id).await {
                            notify_unpaired_once(cm, device_id, &packet, &mut unpair_notified)
                                .await;
                            continue;
                        }
                        if !cm.link_has_pinned_cert(device_id, generation).await {
                            return drop_unpinned(&state, device_id, generation).await;
                        }
                        match router.route(device_id, packet).await {
                            Ok(Some(packets)) => {
                                for p in packets {
                                    if let Err(e) = cm.send_packet(device_id, &p).await {
                                        warn!(
                                            error = %e,
                                            device_id = %device_id,
                                            packet_type = %p.packet_type,
                                            event = "plugin_reply_failed",
                                            "Failed to send plugin reply packet"
                                        );
                                    }
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                warn!(
                                    error = %e,
                                    device_id = %device_id,
                                    event = "route_failed",
                                    "Failed to route packet"
                                );
                            }
                        }
                    }
                    Err(crate::utils::errors::Error::ConnectionTimeout(_)) => {
                        // Idle tick only. Liveness is owned by the kernel:
                        // TCP keepalive (30s idle / 10s interval / 3 probes)
                        // plus TCP_USER_TIMEOUT (30s) are configured on every
                        // link (inbound + outbound, see protocol::keepalive),
                        // so a dead peer surfaces as a recv ERROR within ~60s
                        // and falls into the disconnect branch below.
                        //
                        // Deliberately NO application-level probe here: the
                        // 2026-08-06 first attempt sent a real `kdeconnect.ping`
                        // per idle tick, and Android renders incoming pings as
                        // user-visible "Ping!" notifications — the keepalive
                        // nagged the user's phone every 30 seconds (George's
                        // post-reboot report). Peer-visible packets are never
                        // a valid liveness probe.
                        debug!(
                            device_id = %device_id,
                            event = "recv_timeout",
                            "recv_packet timeout; kernel keepalive owns liveness"
                        );
                    }
                    Err(e) => {
                        info!(
                            error = %e,
                            device_id = %device_id,
                            event = "device_disconnected",
                            "Device disconnected"
                        );
                        tear_down(&state, device_id, generation).await;
                        return LoopResult::Disconnected;
                    }
                }
            }
            () = &mut quiet, if is_on_network => {
                let address = cm.get_peer_addr(device_id).await;
                if !tear_down(&state, device_id, generation).await {
                    // Replaced just now: the new link has its own chance.
                    cm.clear_quiet(device_id);
                    return LoopResult::Disconnected;
                }
                warn!(
                    device_id = %device_id,
                    event = "quiet_link",
                    "The phone has answered nothing since it connected; starting over"
                );
                return match address {
                    Some(address) => LoopResult::Quiet(address),
                    None => LoopResult::Disconnected,
                };
            }
            () = async {
                if let Some(network) = &mut network {
                    if *network.borrow() {
                        let _ = network.changed().await;
                    }
                }
            }, if is_on_network => {
                info!(device_id = %device_id, event = "network_turned_off", "Connections over the network were turned off");
                tear_down(&state, device_id, generation).await;
                return LoopResult::Disconnected;
            }
            _ = conn_cancel.cancelled() => {
                info!(
                    device_id = %device_id,
                    event = "connection_replaced",
                    "Connection replaced by new incoming connection"
                );
                // Generation-scoped cleanup: after a same-cert replacement
                // the NEW connection owns the cancel-token slot and the
                // lifecycle. Removing the token here would strip the
                // replacement's freshly-registered token; marking
                // Disconnected would clobber the live link's state.
                if cm.remove_cancel_token_if_current(device_id, generation).await {
                    lifecycle.try_transition(device_id, DeviceState::Disconnected).await;
                }
                return LoopResult::Disconnected;
            }
            _ = state.shutdown.cancelled() => {
                info!(
                    device_id = %device_id,
                    event = "connection_loop_shutdown",
                    "Shutting down connection loop"
                );
                match cm.disconnect(device_id, generation).await {
                    Ok(true) => {
                        lifecycle.try_transition(device_id, DeviceState::Disconnected).await;
                        plugin_registry.notify_disconnected(device_id).await;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        warn!(device_id = %device_id, error = %e, event = "shutdown_disconnect_failed", "Failed to disconnect on shutdown");
                    }
                }
                return LoopResult::Shutdown;
            }
            _ = async {
                if let Some(interval) = idle_check_interval {
                    loop {
                        tokio::time::sleep(interval).await;
                        if let Some(info) = cm.get_connection_info(device_id).await {
                            let threshold = jiff::SignedDuration::from_secs(idle_timeout_secs as i64);
                            if info.is_idle(threshold) {
                                info!(
                                    device_id = %device_id,
                                    idle_secs = (jiff::Timestamp::now() - info.last_activity).as_secs(),
                                    event = "idle_timeout",
                                    "Connection idle timeout, disconnecting"
                                );
                                match cm.disconnect(device_id, generation).await {
                                    Ok(true) => {
                                        lifecycle.try_transition(device_id, DeviceState::Disconnected).await;
                                        plugin_registry.notify_disconnected(device_id).await;
                                    }
                                    Ok(false) => {}
                                    Err(e) => {
                                        warn!(device_id = %device_id, error = %e, event = "idle_disconnect_failed", "Failed to disconnect on idle");
                                    }
                                }
                                return LoopResult::Disconnected;
                            }
                        }
                    }
                }
                futures::future::pending().await
            } => {}
        }
    }
}
