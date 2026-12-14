//! Removing a device: what `DELETE /api/v1/devices/{device_id}` does,
//! and the `{"pair": false}` that unpair sends too.

use std::sync::Arc;

use crate::app::AppState;
use crate::device::types::DeviceId;
use crate::utils::errors::Error;

/// Best-effort `{"pair": false}` to a connected peer before a local unpair,
/// mirroring Android's `PairingHandler.unpair()` (PairingHandler.kt:213-221)
/// — a reachable peer must drop its side of the pairing too, but an
/// unreachable or dead link must never fail the unpair itself.
pub(crate) async fn notify_peer_unpair(state: &AppState, device_id: &DeviceId) {
    if !state.connection_manager.is_connected(device_id).await {
        return;
    }
    let unpair_pkt = crate::protocol::types::Packet::pair_response(false);
    if let Err(e) = state
        .connection_manager
        .send_packet(device_id, &unpair_pkt)
        .await
    {
        tracing::warn!(
            device_id = %device_id,
            error = %e,
            event = "unpair_notify_failed",
            "Failed to notify peer of unpair (pair=false)"
        );
    }
}

/// Everything `DELETE /api/v1/devices/{device_id}/unpair` does. Run it in a
/// task its caller cannot drop: cut off after the pairing ended, the files
/// of the device would stay mounted. The link stays, to pair again over it
/// (device.cpp:295-302).
pub(crate) async fn unpair(state: &AppState, device_id: &DeviceId) -> Result<(), Error> {
    let pairing = &state.pairing_handler;
    // A request that comes now starts after this.
    let _step = pairing.one_step_at_a_time(device_id).await;
    notify_peer_unpair(state, device_id).await;
    // The same no ends a request that was waiting.
    if pairing.has_pending_request(device_id).await {
        let _ = pairing.reject_pairing(device_id).await;
    }

    // The device may have unpaired just before: that it is unpaired is all
    // that was asked for. Where an earlier unpair could not remove the pinned
    // certificate, only a further one can, so it runs for leftovers too.
    //
    // The device's plugin switches stay, as in KDE Connect: paired again,
    // it comes back with the plugins it had. Removing the device drops them.
    let unpaired = match pairing.unpair(device_id).await {
        Err(Error::DeviceNotPaired(_)) => Ok(()),
        other => other,
    };
    let_go(state, device_id).await;
    unpaired
}

/// Drop what a device sent while it was paired (its files' mount and login,
/// notification history, lock state, …), connected as it may still be. Call
/// it once the device is unpaired: until then it may send more.
pub(crate) async fn let_go(state: &AppState, device_id: &DeviceId) {
    // Told that the device is gone, the plugin leaves the mount of a
    // connected one alone.
    state.plugins.sftp.cleanup_device(device_id).await;
    state.plugin_registry.notify_unpaired(device_id).await;
}

/// Everything `DELETE /api/v1/devices/{device_id}` does, in order. Run it
/// in a task its caller cannot drop (the handler does): cut off between
/// the device record and the switch drop, a device seen again would come
/// back with the removed device's plugins.
pub(crate) async fn remove_device(
    state: &Arc<AppState>,
    device_id: &DeviceId,
) -> Result<(), Error> {
    if !state.registry.contains(device_id).await {
        return Err(Error::not_found("device", Some(device_id.clone())));
    }

    // Notify the peer BEFORE tearing the link down (same as unpair_device).
    notify_peer_unpair(state, device_id).await;

    // Clean up SFTP state before disconnect fires on_disconnected. The
    // disconnect path also runs cleanup via the plugin's on_disconnected,
    // but doing it here means the device's mount point is released even
    // if the link teardown races with the registry removal.
    state.plugins.sftp.cleanup_device(device_id).await;

    if state.connection_manager.is_connected(device_id).await {
        let generation = state.connection_manager.get_generation(device_id).await;
        if let Some(gen) = generation {
            let _ = state.connection_manager.disconnect(device_id, gen).await;
        }
    }
    // The packet loop sees its link already gone and tells nobody, so the
    // plugins are told here to drop what the device sent.
    state.plugin_registry.notify_disconnected(device_id).await;

    // The unpair is best-effort here: the device record goes away
    // either way. A failed certificate cleanup is worth a log line — the
    // pin it leaves behind keeps the old device trusted.
    if let Err(e) = state.pairing_handler.unpair(device_id).await {
        if !matches!(e, Error::DeviceNotPaired(_)) {
            tracing::warn!(
                device_id = %device_id,
                error = %e,
                event = "delete_device_unpair_failed",
                "Unpairing a deleted device failed; its certificate pin may still be on disk"
            );
        }
    }
    // Unpairing says so too, but this one may not have been paired.
    state.plugin_registry.forget_device(device_id).await;
    let _ = state.registry.remove(device_id).await;
    state.lifecycle.remove(device_id).await;
    crate::services::plugin_switch::forget_device(state, device_id).await;
    Ok(())
}
