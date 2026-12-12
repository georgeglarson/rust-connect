//! Plugin init advertisements
//!
//! Single Responsibility: Send every plugin's connect-time advertisement
//! packets to a device.

use std::time::Duration;

use crate::app::AppState;
use crate::utils::Error;

/// Notify plugins that a device is connected-and-paired and send their
/// connect-time advertisements (runcommand's command list, …) over the
/// live link. MUST be called on every path that completes pairing on an
/// established connection: the connect-time notify in the orchestrator/
/// listener fires only for devices that were ALREADY paired at connect
/// time, so a connection that pairs after connecting gets its init
/// packets only from the pairing-completion path (late-pairing plugin init).
/// Advertise every plugin's connect-time packets to a device.
///
/// Retries across a brief window rather than firing once. Pairing
/// completes at the exact moment the phone is most likely to replace the
/// link — it redials on a fixed cadence and resets its link around
/// pairing — and a single blind pass loses the whole advertisement set to
/// a handle that was just evicted. The phone is then paired with no
/// features until the next connect re-advertises, which reads as a broken
/// app for up to a full redial cycle.
///
/// Bounded on purpose: callers include the pairing path, which must not
/// hang. When every pass fails, the connect-time path in the listener
/// still re-advertises on the next connection — this only closes the gap
/// until then.
pub async fn send_plugin_init_packets(
    state: &AppState,
    device_id: &crate::device::types::DeviceId,
) {
    const ATTEMPTS: usize = 3;
    const LINK_WAIT: Duration = Duration::from_secs(2);
    const POLL: Duration = Duration::from_millis(250);

    for attempt in 1..=ATTEMPTS {
        // Wait for a live link before spending the pass. A replacement in
        // flight resolves within a poll or two; a genuinely absent link
        // burns the whole window and we fall through to the next attempt.
        let deadline = tokio::time::Instant::now() + LINK_WAIT;
        while !state.connection_manager.is_connected(device_id).await
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(POLL).await;
        }

        // Skip the whole pass if the device is no longer paired. The
        // re-establish path runs whenever a TCP connection becomes
        // available — including the post-unpair reconnect, where the
        // peer came back up but our pair state is gone. Sending plugin
        // init packets to an unpaired device re-triggers the kdeconnectd
        // Device::privateReceivedPacket unpair loop (device.cpp:391-394)
        // — every non-pair packet from an unpaired device re-emits
        // unpaired() and disk-writes the trust file. M2 finding
        // (vk #991): the M2 test's inter-phase unpair saw a 12+ cycle
        // init-packet / unpair / unpair storm that wedged the kde
        // PairingHandler queue.
        if !state.pairing_handler.is_paired(device_id).await {
            tracing::debug!(
                device_id = %device_id,
                event = "init_packets_skipped_unpaired",
                "Skipping plugin init packets: device is not paired"
            );
            return;
        }

        // Re-generate per pass: a fresh link deserves a fresh
        // advertisement set, which is exactly what the connect-time path
        // sends on every connection.
        let packets = state.plugin_registry.notify_connected(device_id).await;
        let mut failed = 0usize;
        for pkt in &packets {
            if let Err(e) = state.connection_manager.send_packet(device_id, pkt).await {
                // Refused, not lost: another pass gets the same answer, and
                // would send the phone everything else again.
                if matches!(
                    e,
                    Error::CapabilityNotSupported { .. }
                        | Error::PluginDisabled { .. }
                        | Error::DeviceNotPaired(_)
                ) {
                    continue;
                }
                failed += 1;
                tracing::debug!(
                    device_id = %device_id,
                    packet_type = %pkt.packet_type,
                    error = %e,
                    attempt,
                    event = "init_packet_send_retrying",
                    "Init packet send failed; will retry if attempts remain"
                );
            }
        }

        if failed == 0 {
            return;
        }

        tracing::debug!(
            device_id = %device_id,
            attempt,
            failed,
            total = packets.len(),
            event = "init_packet_pass_incomplete",
            "Plugin init pass did not complete"
        );
    }

    tracing::warn!(
        device_id = %device_id,
        attempts = ATTEMPTS,
        event = "init_packets_undelivered",
        "Could not deliver plugin init packets; the device will get them \
         when it next connects, but may show no features until then"
    );
}
