//! Connection orchestrator
//!
//! Single Responsibility: Manage the full connection lifecycle for a device.
//! This includes connecting, pairing, running the packet loop, and reconnecting.
//!
//! Eliminates duplicated connection logic from daemon.rs and API handlers.

use std::net::SocketAddr;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::app::AppState;
use crate::device::DeviceState;
use crate::protocol::address::with_port;
use crate::protocol::connection_loop::{self, LoopResult};
use crate::protocol::types::Identity;

/// Computes exponential backoff delay with jitter.
pub fn backoff_delay(
    attempt: u32,
    base: std::time::Duration,
    cap: std::time::Duration,
) -> std::time::Duration {
    let mut delay = base;
    for _ in 1..attempt {
        delay = std::cmp::min(delay * 2, cap);
    }
    let jitter = delay.as_millis() as u64 / 4;
    let jitter = rand::random::<u64>() % (jitter * 2 + 1);
    delay + std::time::Duration::from_millis(jitter)
}

/// On each new link, whichever side made it.
pub(crate) async fn send_waiting_pair_request(state: &AppState, connected_id: &String) {
    // If a pair request is queued (INITIATE call from the API that landed
    // while the link was down — handlers/device.rs:245-258 silently drops
    // the packet when not connected), send it now that we have a live
    // socket. Without this the queued request sits in PairingHandler.outgoing
    // until timeout, the peer never sees a pair_request packet, and the
    // D-Bus pairStateChanged(2,) signal never fires (M2 finding, vk #991).
    if !state.pairing_handler.is_paired(connected_id).await {
        if let Some(timestamp) = state
            .pairing_handler
            .pending_outgoing_timestamp(connected_id)
            .await
        {
            let pkt = crate::protocol::types::Packet::pair_request_with_timestamp(timestamp);
            match state
                .connection_manager
                .send_packet(connected_id, &pkt)
                .await
            {
                Ok(()) => info!(
                    device_id = %connected_id,
                    event = "pair_request_sent_on_connect",
                    "Sent queued pair_request on link re-establish"
                ),
                Err(e) => warn!(
                    device_id = %connected_id,
                    error = %e,
                    event = "pair_request_send_failed_on_connect",
                    "Failed to send queued pair_request on link re-establish"
                ),
            }
        }
    }
}

/// Runs the post-connection setup: token registration, lifecycle transition,
/// pairing. Token registration is generation-scoped and atomic — an inbound
/// same-cert redial that replaced this outbound link during
/// `connect_to_device` must not let the stale task overwrite the
/// replacement's token or claim its lifecycle; in that case this errs and
/// the caller abandons the setup.
async fn run_connection_setup(
    state: &Arc<AppState>,
    connected_id: &String,
    remote_identity: &Identity,
    generation: u64,
) -> crate::utils::Result<CancellationToken> {
    let conn_cancel = CancellationToken::new();
    if !state
        .connection_manager
        .register_cancel_token_if_current(connected_id, conn_cancel.clone(), generation)
        .await
    {
        return Err(crate::utils::errors::Error::ConnectionError(format!(
            "Connection for {} replaced during setup (stale generation {})",
            connected_id, generation
        )));
    }

    let _ = state
        .lifecycle
        .ensure_and_transition(connected_id, remote_identity, DeviceState::Connected)
        .await;

    send_waiting_pair_request(state, connected_id).await;

    if state.pairing_handler.is_paired(connected_id).await {
        let state_clone = state.clone();
        let device_id_clone = connected_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            crate::services::plugin_init::send_plugin_init_packets(&state_clone, &device_id_clone)
                .await;
        });
    }

    Ok(conn_cancel)
}

/// Runs the full connection sequence: setup + packet loop.
pub(crate) async fn run_connection_sequence(
    state: Arc<AppState>,
    connected_id: String,
    remote_identity: Identity,
    generation: u64,
) -> LoopResult {
    let conn_cancel = match run_connection_setup(
        &state,
        &connected_id,
        &remote_identity,
        generation,
    )
    .await
    {
        Ok(cancel) => cancel,
        Err(e) => {
            warn!(error = %e, device_id = %connected_id, event = "connection_setup_failed", "Failed to set up connection");
            return LoopResult::Disconnected;
        }
    };

    connection_loop::run_packet_loop(
        state.clone(),
        conn_cancel,
        &connected_id,
        generation,
        state.settings.idle_timeout_secs,
    )
    .await
}

/// Removes a device id from `ConnectionManager::pending_connections` when
/// dropped, so every exit path of a dial — success, error, panic — releases
/// the in-flight marker. Shared by the discovery dial and the reconnect loop
/// (2026-09-02 audit, C1b: the reconnect loop never registered, so a
/// discovery event could dial the same device concurrently).
struct PendingGuard {
    pending: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        // Poison-tolerant: the add path recovers via into_inner(), so
        // the remove path must too or entries leak forever.
        let mut lock = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        lock.remove(&self.id);
    }
}

/// Whether to make a link again that ended with `result`. With `keep`, any
/// that the phone or the network ended; otherwise only one that answered
/// nothing.
fn make_again(result: &LoopResult, keep: bool) -> bool {
    match result {
        LoopResult::Quiet(_) => true,
        LoopResult::Disconnected => keep,
        LoopResult::Shutdown => false,
    }
}

/// Reconnect loop with exponential backoff. With `keep`, a link made here
/// is made again when it ends; otherwise only when the phone answered
/// nothing on it.
async fn reconnect_loop(
    state: Arc<AppState>,
    identity: Identity,
    addr: SocketAddr,
    device_id: String,
    keep: bool,
) {
    let max_retries: u32 = 5;

    for attempt in 1..=max_retries {
        if state.shutdown.is_cancelled() {
            return;
        }

        let delay = backoff_delay(
            attempt,
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(30),
        );

        info!(
            device_id = %device_id,
            attempt = attempt,
            max_retries = max_retries,
            delay_secs = delay.as_secs(),
            event = "reconnect_attempt",
            "Attempting reconnection with exponential backoff"
        );

        // Shutdown-interruptible backoff: a bare sleep would hold the
        // reconnect task alive for up to the full delay past shutdown.
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = state.shutdown.cancelled() => return,
        }

        if state.shutdown.is_cancelled() || state.connection_manager.is_connected(&device_id).await
        {
            return;
        }

        let our_identity = match state.connection_manager.get_identity() {
            Some(id) => id,
            None => return,
        };

        // Same in-flight marker as the discovery dial: if another dial for
        // this device is already under way, this attempt yields to it.
        if !state
            .connection_manager
            .add_pending_connection(&device_id)
            .await
        {
            debug!(
                device_id = %device_id,
                attempt = attempt,
                event = "reconnect_yielded_to_pending_dial",
                "Another dial to this device is in flight; skipping this attempt"
            );
            continue;
        }
        let connect_result = {
            let _guard = PendingGuard {
                pending: state.connection_manager.pending_connections.clone(),
                id: device_id.clone(),
            };
            state
                .connection_manager
                .connect_to_device(&our_identity, addr, Some(&identity))
                .await
        };

        match connect_result {
            Ok((connected_id, remote_identity, new_generation)) => {
                info!(
                    device_id = %connected_id,
                    attempt = attempt,
                    event = "reconnect_success",
                    "Successfully reconnected to device"
                );

                let result = run_connection_sequence(
                    state.clone(),
                    connected_id.clone(),
                    remote_identity,
                    new_generation,
                )
                .await;

                // It may have been paired on this one.
                let keep = keep || state.pairing_handler.is_paired(&connected_id).await;
                if make_again(&result, keep)
                    && !state.shutdown.is_cancelled()
                    && attempt < max_retries
                {
                    continue;
                }
                return;
            }
            Err(e) => {
                debug!(
                    device_id = %device_id,
                    attempt = attempt,
                    error = %e,
                    event = "reconnect_failed",
                    "Reconnection attempt failed"
                );
            }
        }
    }

    warn!(
        device_id = %device_id,
        event = "reconnect_exhausted",
        "Exhausted reconnection attempts"
    );
}

/// A link that ends this soon ended because both sides made one at once:
/// each took the one that was ready last for the one to keep.
const CROSSED_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// How much longer one of two that dialed at once waits before it dials
/// again: more than the other's wait differs from its own.
const LETS_GO_FIRST: std::time::Duration = std::time::Duration::from_secs(2);

/// How long until a device that hung up is dialed again, past our own limit.
const HUNG_UP_RETRY: std::time::Duration = std::time::Duration::from_millis(1500);

/// Whether a paired device says that it speaks an older protocol than it
/// did.
pub(crate) async fn is_downgrade(state: &AppState, identity: &Identity) -> bool {
    let device_id = &identity.device_id;
    if !state.pairing_handler.is_paired(device_id).await {
        return false;
    }
    let known = state.registry.get(device_id).await;
    let known = known.map_or(0, |device| device.protocol_version);
    let is_older = known > identity.protocol_version;
    if is_older {
        info!(
            device_id = %device_id,
            stored_version = known,
            announced_version = identity.protocol_version,
            event = "protocol_downgrade_refused",
            "Refusing to connect to a paired device using an older protocol version"
        );
    }
    is_older
}

/// Spawns a connection task for a discovered device.
pub fn spawn_discovered_connection(state: Arc<AppState>, identity: Identity, addr: SocketAddr) {
    let device_id = identity.device_id.clone();

    // Self-guard: never dial our own advertised identity (reflected broadcast,
    // second interface, or spoof).
    {
        let our_id = state
            .connection_manager
            .device_id
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if device_id == our_id {
            return;
        }
    }

    let tcp_port = identity.tcp_port.unwrap_or(1716);
    let connect_addr = with_port(addr, tcp_port);

    tokio::spawn(async move {
        // A link over Bluetooth gives way to this one.
        if state.connection_manager.is_on_network(&device_id).await {
            return;
        }

        // Android isProtocolDowngrade (LanLinkProvider.java:280-283,
        // 351-354): a trusted device re-announcing a LOWER protocolVersion
        // than we last knew is refused — never dial it.
        if is_downgrade(&state, &identity).await {
            return;
        }

        // Identity check BEFORE adding to the pending set — an early return
        // after add_pending_connection without a guard is a permanent leak.
        let our_identity = match state.connection_manager.get_identity() {
            Some(id) => id,
            None => return,
        };

        let dial = async || {
            let connections = &state.connection_manager;
            if !connections.add_pending_connection(&device_id).await {
                return None;
            }
            let _guard = PendingGuard {
                pending: connections.pending_connections.clone(),
                id: device_id.clone(),
            };

            info!(
                device_id = %device_id,
                address = %connect_addr,
                event = "initiating_outgoing_connection",
                "Initiating outgoing connection to discovered device"
            );

            let expected = Some(&identity);
            Some(
                connections
                    .connect_to_device(&our_identity, connect_addr, expected)
                    .await,
            )
        };

        let mut result = dial().await;
        // kdeconnect-kde hangs up on a second connection within 500 ms
        // (lanlinkprovider.cpp, rateLimitByIp). When both sides dial at once
        // and its own try comes to nothing, there would be no link at all.
        // Not after any other error: our own limit is one of them.
        if matches!(result, Some(Err(crate::utils::errors::Error::TlsError(_)))) {
            tokio::select! {
                _ = state.shutdown.cancelled() => return,
                _ = tokio::time::sleep(HUNG_UP_RETRY) => {}
            }
            if state.shutdown.is_cancelled()
                || state.connection_manager.is_on_network(&device_id).await
            {
                return;
            }
            result = dial().await;
        }

        let Some(result) = result else { return };
        match result {
            Ok((connected_id, remote_identity, generation)) => {
                info!(
                    device_id = %connected_id,
                    device_name = %remote_identity.device_name,
                    event = "outgoing_connection_success",
                    "Successfully connected to device"
                );

                let made = tokio::time::Instant::now();
                let result = run_connection_sequence(
                    state.clone(),
                    connected_id.clone(),
                    remote_identity,
                    generation,
                )
                .await;

                let is_crossed = made.elapsed() < CROSSED_WITHIN;
                // The one that replaced it ends as soon as the device says
                // that it took the other.
                if is_crossed && state.connection_manager.is_connected(&connected_id).await {
                    tokio::select! {
                        _ = state.shutdown.cancelled() => return,
                        _ = tokio::time::sleep(crate::protocol::connection::TAKEN_WITHIN) => {}
                    }
                }
                if is_crossed && our_identity.device_id > connected_id {
                    tokio::select! {
                        _ = state.shutdown.cancelled() => return,
                        _ = tokio::time::sleep(LETS_GO_FIRST) => {}
                    }
                }
                let is_paired = state.pairing_handler.is_paired(&connected_id).await;
                if !matches!(result, LoopResult::Shutdown)
                    && (is_paired || is_crossed)
                    && !state.shutdown.is_cancelled()
                {
                    reconnect_loop(state, identity, connect_addr, connected_id, is_paired).await;
                }
            }
            Err(e) => {
                debug!(
                    device_id = %device_id,
                    error = %e,
                    event = "outgoing_connection_failed",
                    "Failed outgoing connection attempt"
                );
            }
        }
    });
}

/// Connects to a device, runs setup, and spawns the packet loop in the background.
/// Returns the connected device ID and generation immediately.
/// Used by the API's connect_device endpoint.
pub async fn connect_and_spawn_loop(
    state: Arc<AppState>,
    our_identity: Identity,
    addr: SocketAddr,
) -> crate::utils::Result<(String, u64)> {
    let (connected_id, remote_identity, generation) = state
        .connection_manager
        .connect_to_device(&our_identity, addr, None)
        .await
        .map_err(|e| crate::utils::errors::Error::ConnectionError(e.to_string()))?;

    let conn_cancel =
        run_connection_setup(&state, &connected_id, &remote_identity, generation).await?;

    tokio::spawn(run_dialed_link(
        state,
        conn_cancel,
        remote_identity,
        addr,
        generation,
    ));

    Ok((connected_id, generation))
}

/// Run the packet loop of a link made for the API. If the phone answers
/// nothing on it, dial `addr` again: that may be the only way to it. A link
/// that ends otherwise stays down, as the API's caller may have ended it,
/// unless the device was paired on one that was made again.
async fn run_dialed_link(
    state: Arc<AppState>,
    conn_cancel: CancellationToken,
    peer: Identity,
    addr: SocketAddr,
    generation: u64,
) {
    let idle_timeout_secs = state.settings.idle_timeout_secs;
    let result = connection_loop::run_packet_loop(
        state.clone(),
        conn_cancel,
        &peer.device_id,
        generation,
        idle_timeout_secs,
    )
    .await;
    if matches!(result, LoopResult::Quiet(_)) {
        let device_id = peer.device_id.clone();
        reconnect_loop(state, peer, addr, device_id, false).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    //! Outbound setup is generation-guarded symmetrically with the inbound
    //! listener: a stale generation must not register its token or claim
    //! the replacement's lifecycle.

    use super::*;
    use crate::config::settings::AppSettings;
    use crate::protocol::{CertificateManager, ConnectionManager};
    use std::sync::Arc;

    const OUR_ID: &str = "orch-our-device-aaaaaaaaaaaaaaaaaaa";
    const PEER_ID: &str = "orch-peer-device-aaaaaaaaaaaaaaaaaa";

    /// Test helper: build a peer cert DER in a throwaway cert dir so the
    /// cert-anchor gate (vk #1056) can be staged into a handler that
    /// would otherwise refuse a cert-less force-accept. The cert's id is
    /// pad-extended to the cert manager's 32-char minimum.
    fn make_external_cert_der(peer_id: &str) -> Vec<u8> {
        const MIN_DEVICE_ID_LEN: usize = 32;
        let mut valid_id = String::from(peer_id);
        while valid_id.len() < MIN_DEVICE_ID_LEN {
            valid_id.push('a');
        }
        let cm_for_cert = Arc::new(CertificateManager::new(
            tempfile::TempDir::new()
                .expect("Value expected to be present")
                .path()
                .to_path_buf(),
        ));
        let (cert_pem, _) = cm_for_cert
            .generate_certificate(&valid_id, "Peer")
            .expect("Value expected to be present");
        openssl::x509::X509::from_pem(&cert_pem)
            .expect("Value expected to be present")
            .to_der()
            .expect("Value expected to be present")
    }

    fn test_state() -> (Arc<AppState>, tempfile::TempDir) {
        let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
        let settings = AppSettings::new_with_data_dir(temp_dir.path().to_path_buf());
        let state =
            Arc::new(AppState::new_without_input(settings).expect("Value expected to be present"));
        state.connection_manager.set_device_identity(OUR_ID, "Us");
        (state, temp_dir)
    }

    /// In-process link: state's connection manager (client role) connected
    /// to a peer manager holding the server side. A second call for the
    /// same PEER_ID replaces the first link with a new generation.
    async fn connect_peer(
        state: &Arc<AppState>,
    ) -> (tokio::task::JoinHandle<()>, tempfile::TempDir, u64) {
        let peer_temp = tempfile::TempDir::new().expect("Value expected to be present");
        let peer_certs = Arc::new(CertificateManager::new(peer_temp.path().to_path_buf()));
        peer_certs.init().expect("Value expected to be present");
        let peer_cm = Arc::new(
            ConnectionManager::new(peer_certs.clone()).expect("Value expected to be present"),
        );
        peer_cm.set_device_identity(PEER_ID, "Peer");
        peer_certs
            .ensure_certificate(PEER_ID, "Peer")
            .expect("Value expected to be present");
        state
            .cert_manager
            .ensure_certificate(OUR_ID, "Us")
            .expect("Value expected to be present");
        peer_certs
            .ensure_certificate(OUR_ID, "Us")
            .expect("Value expected to be present");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let addr = listener.local_addr().expect("Value expected to be present");

        let server_handle = tokio::spawn(async move {
            let (stream, _) = listener
                .accept()
                .await
                .expect("Value expected to be present");
            peer_cm
                .accept_test(OUR_ID.to_string(), stream)
                .await
                .expect("Value expected to be present");
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });

        let generation = state
            .connection_manager
            .connect(&PEER_ID.to_string(), addr)
            .await
            .expect("Value expected to be present");
        (server_handle, peer_temp, generation)
    }

    fn peer_identity() -> Identity {
        Identity::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::types::DeviceType::Phone,
            vec![],
            vec![],
        )
    }

    #[tokio::test]
    async fn test_run_connection_setup_rejects_stale_generation() {
        let (state, _t) = test_state();
        let (_h1, _t1, gen1) = connect_peer(&state).await;
        let (_h2, _t2, gen2) = connect_peer(&state).await;
        assert!(gen2 > gen1, "second link must replace the first");

        // The stale outbound task: setup must refuse — no token
        // registration, no lifecycle claim (before the guard it registered
        // unconditionally and overwrote the replacement's token).
        let err = run_connection_setup(&state, &PEER_ID.to_string(), &peer_identity(), gen1)
            .await
            .expect_err("a stale generation must not complete setup");
        assert!(
            err.to_string().contains("replaced during setup"),
            "unexpected error: {err}"
        );
        assert!(
            state
                .lifecycle
                .get_state(&PEER_ID.to_string())
                .await
                .is_err(),
            "stale setup must not claim the lifecycle"
        );

        // The live generation sets up normally: token registered and
        // cancellable, lifecycle Connected.
        let token = run_connection_setup(&state, &PEER_ID.to_string(), &peer_identity(), gen2)
            .await
            .expect("current generation must complete setup");
        state
            .connection_manager
            .cancel_loop(&PEER_ID.to_string())
            .await;
        assert!(
            token.is_cancelled(),
            "the live generation's token must be registered"
        );
        assert!(
            state
                .lifecycle
                .get_state(&PEER_ID.to_string())
                .await
                .is_ok_and(|s| s == DeviceState::Connected),
            "live setup must mark the device Connected"
        );
    }

    #[test]
    fn test_only_a_kept_link_is_made_again_after_it_worked() {
        let quiet = LoopResult::Quiet((std::net::Ipv4Addr::LOCALHOST, 1).into());
        for (result, keep, again) in [
            (&quiet, true, true),
            (&quiet, false, true),
            (&LoopResult::Disconnected, true, true),
            (&LoopResult::Disconnected, false, false),
            (&LoopResult::Shutdown, true, false),
        ] {
            assert_eq!(make_again(result, keep), again);
        }
    }

    /// A link we dialed ourselves is dialed again when the phone never says
    /// anything on it, and by nobody else: an identity over UDP as well
    /// would have the phone connect at the same time.
    #[tokio::test]
    async fn test_a_silent_phone_we_dialed_is_dialed_again() {
        let (state, _t) = test_state();
        let id = PEER_ID.to_string();
        let (_peer, _pt, generation) = connect_peer(&state).await;
        let cancel = run_connection_setup(&state, &id, &peer_identity(), generation).await;
        let cancel = cancel.expect("setup");
        let paired = state.pairing_handler.paired_handle();
        paired.write().await.insert(id, jiff::Timestamp::now());
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await;
        let udp = udp.expect("bind");
        let port = udp.local_addr().expect("addr").port();
        state.connection_manager.set_discovery_udp_port(port);
        let phone = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let phone = phone.expect("bind");
        let addr = phone.local_addr().expect("addr");

        tokio::spawn(run_dialed_link(
            state.clone(),
            cancel,
            peer_identity(),
            addr,
            generation,
        ));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        tokio::time::pause();
        tokio::time::advance(crate::protocol::quiet_link::QUIET_AFTER).await;
        tokio::time::resume();

        let wait = std::time::Duration::from_secs(5);
        let dialed = tokio::time::timeout(wait, phone.accept()).await;
        assert!(dialed.is_ok(), "not dialed again");
        let mut datagram = [0u8; 16];
        let quick = std::time::Duration::from_millis(500);
        let asked = tokio::time::timeout(quick, udp.recv(&mut datagram)).await;
        assert!(asked.is_err(), "asked over UDP too");
    }

    /// Shutdown during the backoff sleep must end the reconnect loop
    /// promptly instead of waiting out the full delay.
    #[tokio::test]
    async fn test_reconnect_loop_backoff_aborts_on_shutdown() {
        let (state, _t) = test_state();

        let addr: SocketAddr = "127.0.0.1:1".parse().expect("Value expected to be present");
        let state_clone = state.clone();
        let handle = tokio::spawn(async move {
            reconnect_loop(
                state_clone,
                peer_identity(),
                addr,
                PEER_ID.to_string(),
                true,
            )
            .await;
        });

        // Let the loop enter its first backoff sleep, then shut down.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        state.shutdown.cancel();

        tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("reconnect loop must exit promptly on shutdown during backoff")
            .expect("Value expected to be present");
    }

    /// Lane-C repro (audit-2026-09-02-remaining-brief.md, section C, lead
    /// 1, second anchor): `reconnect_loop` (`:141`) dials via
    /// `connect_to_device` with no `add_pending_connection` guard at all,
    /// unlike `spawn_discovered_connection` (`:284-328`), which registers
    /// in `pending_connections` before it dials and is deduped by it on a
    /// second concurrent call for the same device. This marks the device
    /// pending FIRST — exactly what a concurrent discovery-triggered dial
    /// would have done — and shows `reconnect_loop` still completes a
    /// real TCP dial to it, unaware the device is already "in flight" per
    /// that guard. Deterministic, not a timing race: `reconnect_loop`
    /// simply never reads `pending_connections`.
    #[tokio::test]
    async fn test_reconnect_loop_ignores_pending_connections_guard() {
        let (state, _t) = test_state();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let addr = listener.local_addr().expect("Value expected to be present");

        // Simulate a discovery-triggered dial already in flight for this
        // device (what `spawn_discovered_connection` registers before it
        // calls `connect_to_device`).
        assert!(
            state
                .connection_manager
                .add_pending_connection(&PEER_ID.to_string())
                .await,
            "first pending registration must succeed"
        );
        // The guard works as intended for ITS OWN callers: a second
        // discovery-triggered dial for the same device is deduped.
        assert!(
            !state
                .connection_manager
                .add_pending_connection(&PEER_ID.to_string())
                .await,
            "a second discovery-triggered dial for the same device must be deduped by the pending guard"
        );

        let state_clone = state.clone();
        let peer_id = PEER_ID.to_string();
        tokio::spawn(async move {
            reconnect_loop(state_clone, peer_identity(), addr, peer_id, true).await;
        });

        // reconnect_loop's first attempt fires after the attempt=1 backoff
        // (base 1s + up to 25% jitter). If it respected
        // `pending_connections` the way `spawn_discovered_connection`
        // does, it would see the device already pending and skip dialing
        // — the listener would never observe a connection.
        let accept =
            tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept()).await;
        assert!(
            accept.is_err(),
            "reconnect_loop dialed {addr} despite {PEER_ID} already being marked pending by \
             another caller — it never checks or registers in `pending_connections`, unlike \
             spawn_discovered_connection's add_pending_connection guard which would have deduped \
             a second discovery-triggered dial for the same id"
        );
    }

    /// P2 self-guard: a discovered identity carrying OUR OWN device id
    /// (reflected broadcast, second interface, spoof) must be dropped
    /// before anything is spawned, dialed, or registered.
    #[tokio::test]
    async fn test_spawn_discovered_connection_ignores_self_identity() {
        let (state, _t) = test_state();

        // A listener standing by: if the guard regresses, the connection
        // task dials it.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let addr = listener.local_addr().expect("Value expected to be present");

        let mut self_identity = peer_identity();
        self_identity.device_id = OUR_ID.to_string();
        self_identity.tcp_port = Some(addr.port());

        spawn_discovered_connection(state.clone(), self_identity, addr);

        let dial =
            tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept()).await;
        assert!(dial.is_err(), "our own identity must never be dialed");
        {
            let pending = state
                .connection_manager
                .pending_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            assert!(
                !pending.contains(OUR_ID),
                "our own id must never enter the pending set"
            );
        }
        assert!(
            !state
                .connection_manager
                .is_connected(&OUR_ID.to_string())
                .await,
            "our own id must never be registered as a connection"
        );
    }

    /// Android isProtocolDowngrade (LanLinkProvider.java:280-283): a PAIRED
    /// device re-announcing a lower protocolVersion than we last knew is
    /// refused — never dialed.
    #[tokio::test]
    async fn test_spawn_discovered_connection_refuses_protocol_downgrade() {
        let (state, _t) = test_state();

        // The device is paired and last known at protocol version 8.
        state
            .registry
            .add(crate::device::Device::new(
                PEER_ID.to_string(),
                "Peer".to_string(),
                crate::device::types::DeviceType::Phone,
                8,
            ))
            .await
            .expect("Value expected to be present");
        // The cert-anchor gate (vk #1056) refuses a force-accept without
        // a pending or pinned cert. Stage a synthetic peer cert so the
        // test exercises the protocol-downgrade path, not the gate.
        let cert_der = make_external_cert_der(PEER_ID);
        state
            .pairing_handler
            .set_pending_peer_cert(&PEER_ID.to_string(), cert_der)
            .await;
        state
            .pairing_handler
            .force_accept_pairing(&PEER_ID.to_string())
            .await
            .expect("Value expected to be present");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let addr = listener.local_addr().expect("Value expected to be present");

        let mut identity = peer_identity();
        identity.protocol_version = 7;
        identity.tcp_port = Some(addr.port());
        identity.device_name = "Somebody else".to_string();
        identity.incoming_capabilities = vec!["kdeconnect.spoofed".to_string()];
        identity.outgoing_capabilities = vec!["kdeconnect.spoofed".to_string()];
        crate::services::discovery_handlers::on_device_discovered(state.clone(), identity, addr);

        let dial =
            tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept()).await;
        assert!(
            dial.is_err(),
            "a paired device announcing a lower protocolVersion must never be dialed"
        );
        let known = state
            .registry
            .get(&PEER_ID.to_string())
            .await
            .expect("known");
        assert_eq!((known.name.as_str(), known.protocol_version), ("Peer", 8));
        assert!(known.incoming_capabilities.is_empty());
    }

    /// Control for the self-guard: a real peer identity IS dialed, so the
    /// early return above is specific to self, not a dead discovery path.
    #[tokio::test]
    async fn test_spawn_discovered_connection_dials_peer_identity() {
        let (state, _t) = test_state();

        // Peer side: an accept_test server, same shape as connect_peer's.
        let peer_temp = tempfile::TempDir::new().expect("Value expected to be present");
        let peer_certs = Arc::new(CertificateManager::new(peer_temp.path().to_path_buf()));
        peer_certs.init().expect("Value expected to be present");
        let peer_cm = Arc::new(
            ConnectionManager::new(peer_certs.clone()).expect("Value expected to be present"),
        );
        peer_cm.set_device_identity(PEER_ID, "Peer");
        peer_certs
            .ensure_certificate(PEER_ID, "Peer")
            .expect("Value expected to be present");
        state
            .cert_manager
            .ensure_certificate(OUR_ID, "Us")
            .expect("Value expected to be present");
        peer_certs
            .ensure_certificate(OUR_ID, "Us")
            .expect("Value expected to be present");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let addr = listener.local_addr().expect("Value expected to be present");

        // Peer side: spawn_discovered_connection dials via connect_to_device
        // (plaintext identity, then TLS-server role), so the peer answers
        // with the matching test helper — accept_test_as_client, not the
        // raw-TLS accept_test that pairs with the connect() helper.
        // It hangs up the first time, as KDE Connect does when busy.
        let server_handle = tokio::spawn(async move {
            let (first, _) = listener.accept().await.expect("the first dial");
            let mut hello = String::new();
            let mut first = tokio::io::BufReader::new(first);
            tokio::io::AsyncBufReadExt::read_line(&mut first, &mut hello)
                .await
                .expect("a hello");
            drop(first);
            // Without these the next KDE Connect hangs up every time
            // (deviceinfo.h, isValidConnectionPacket).
            let hello: serde_json::Value = serde_json::from_str(&hello).expect("JSON");
            assert_eq!(hello["body"]["targetDeviceId"], PEER_ID);
            assert_eq!(hello["body"]["targetProtocolVersion"], 8);
            let (stream, _) = listener
                .accept()
                .await
                .expect("Value expected to be present");
            peer_cm
                .accept_test_as_client(OUR_ID.to_string(), stream, addr.port())
                .await
                .expect("Value expected to be present");
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });

        let mut identity = peer_identity();
        identity.tcp_port = Some(addr.port());
        spawn_discovered_connection(state.clone(), identity, addr);

        let mut connected = false;
        for _ in 0..200 {
            if state
                .connection_manager
                .is_connected(&PEER_ID.to_string())
                .await
            {
                connected = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(connected, "a discovered peer identity must be dialed");

        // Stop the spawned packet loop (it owns the link until shutdown).
        state.shutdown.cancel();
        server_handle.abort();
    }

    /// Both sides dial at once, each takes the link that is ready last for
    /// the one to keep, and ends the other: none is left. A request to pair
    /// that waits would be lost with it.
    #[tokio::test]
    async fn a_link_that_ends_as_soon_as_it_is_made_is_made_once_more() {
        for says_who_it_is in [false, true] {
            let (state, _t) = test_state();
            let folder = tempfile::TempDir::new().unwrap();
            let certs = Arc::new(CertificateManager::new(folder.path().to_path_buf()));
            certs.init().unwrap();
            certs.ensure_certificate(PEER_ID, "Peer").unwrap();
            state.cert_manager.ensure_certificate(OUR_ID, "Us").unwrap();
            let peer = ConnectionManager::new(certs.clone()).unwrap();
            peer.set_device_identity(PEER_ID, "Peer");
            let us = OUR_ID.to_string();
            state
                .pairing_handler
                .initiate_pairing(&PEER_ID.to_string())
                .await
                .unwrap();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut identity = peer_identity();
            identity.tcp_port = Some(addr.port());
            spawn_discovered_connection(state.clone(), identity, addr);

            let (first, _) = listener.accept().await.unwrap();
            if says_who_it_is {
                let accepted = peer.accept_test_as_client(us.clone(), first, addr.port());
                let generation = accepted.await.unwrap();
                peer.disconnect(&us, generation).await.unwrap();
            } else {
                let mut first = tokio::io::BufReader::new(first);
                let mut hello = String::new();
                tokio::io::AsyncBufReadExt::read_line(&mut first, &mut hello)
                    .await
                    .unwrap();
                let first = first.into_inner();
                crate::protocol::connection::tls::tls_connect(certs, &us, first)
                    .await
                    .unwrap();
            }

            let wait = std::time::Duration::from_secs(10);
            let again = tokio::time::timeout(wait, listener.accept()).await;
            let (second, _) = again.expect("not dialed again").unwrap();
            let accepted = peer.accept_test_as_client(us.clone(), second, addr.port());
            accepted.await.unwrap();
            let asked = tokio::time::timeout(wait, peer.recv_packet(&us)).await;
            assert!(asked.expect("nothing came").unwrap().is_pair());
            assert!(
                state
                    .connection_manager
                    .is_connected(&PEER_ID.to_string())
                    .await
            );
            state.shutdown.cancel();
        }
    }

    /// Announcements under a false name come as fast as their sender likes.
    /// Those beyond our limit are not dialed later on either.
    #[tokio::test]
    async fn what_came_too_soon_after_another_is_not_dialed() {
        let (state, _t) = test_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = &state.connection_manager.last_connection_attempt;
        let now = std::time::Instant::now();
        attempts.write().await.insert(addr.ip().to_string(), now);
        let mut identity = peer_identity();
        identity.tcp_port = Some(addr.port());
        spawn_discovered_connection(state.clone(), identity, addr);
        let wait = HUNG_UP_RETRY * 2;
        let dialed = tokio::time::timeout(wait, listener.accept()).await;
        assert!(dialed.is_err(), "dialed after all");
    }

    /// One end of a pair of computers that both run this program.
    async fn computer(id: &str) -> (Arc<AppState>, Identity, SocketAddr, tempfile::TempDir) {
        let folder = tempfile::TempDir::new().unwrap();
        let settings = AppSettings::new_with_data_dir(folder.path().to_path_buf());
        let state = Arc::new(AppState::new_without_input(settings).unwrap());
        state
            .connection_manager
            .set_device_identity(id, "A computer");
        state
            .cert_manager
            .ensure_own_certificate(id, "A computer")
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut identity = state.connection_manager.get_identity().unwrap();
        identity.tcp_port = Some(addr.port());
        let service = crate::protocol::listener::TcpListenerService::new(state.clone());
        let shutdown = state.shutdown.clone();
        tokio::spawn(async move { service.run_from_bound(listener, shutdown).await });
        (state, identity, addr, folder)
    }

    /// Once both have a link to the other, or neither has.
    async fn both_are(one: &Arc<AppState>, two: &Arc<AppState>, linked: bool) {
        let are = async {
            for (state, other) in [(one, PEER_ID), (two, OUR_ID)] {
                let cm = &state.connection_manager;
                while cm.is_connected(&other.to_string()).await != linked {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        };
        let wait = std::time::Duration::from_secs(10);
        let are = tokio::time::timeout(wait, are).await;
        are.unwrap_or_else(|_| panic!("never: linked is {linked}"));
    }

    /// Whichever link each of them takes: one is left that both use, and
    /// what was asked for meanwhile arrives.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_that_dial_each_other_at_once_end_up_connected() {
        let meet = || async {
            let (one, one_is, one_at, _t1) = computer(OUR_ID).await;
            let (two, two_is, two_at, _t2) = computer(PEER_ID).await;
            let (first, second) = (OUR_ID.to_string(), PEER_ID.to_string());
            one.pairing_handler.initiate_pairing(&second).await.unwrap();
            spawn_discovered_connection(one.clone(), two_is, two_at);
            spawn_discovered_connection(two.clone(), one_is, one_at);
            let asked = async {
                while !two.pairing_handler.has_pending_request(&first).await {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            };
            let wait = std::time::Duration::from_secs(15);
            let asked = tokio::time::timeout(wait, asked).await.is_ok();
            // Once what was closed is closed, and made again.
            tokio::time::sleep(CROSSED_WITHIN * 2).await;
            let yes = crate::protocol::types::Packet::pair_response(true);
            let sent = two.connection_manager.send_packet(&first, &yes).await;
            let answered = async {
                while !one.pairing_handler.is_paired(&second).await {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            };
            let answered = tokio::time::timeout(CROSSED_WITHIN, answered).await;
            one.shutdown.cancel();
            two.shutdown.cancel();
            asked && sent.is_ok() && answered.is_ok()
        };
        let met = futures::future::join_all((0..12).map(|_| meet())).await;
        assert!(met.iter().all(|asked| *asked), "{met:?}");
    }

    /// Or they would dial at the same moment once more.
    #[tokio::test]
    async fn after_both_dialed_at_once_one_lets_the_other_go_first() {
        let redialed_after = async |ours: &str, theirs: &str| {
            let (one, _, _, _t1) = computer(ours).await;
            let (two, two_is, two_at, _t2) = computer(theirs).await;
            let (first, second) = (ours.to_string(), theirs.to_string());
            let linked = async || {
                while !two.connection_manager.is_connected(&first).await
                    || !one.connection_manager.is_connected(&second).await
                {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            };
            spawn_discovered_connection(one.clone(), two_is, two_at);
            linked().await;
            let cm = &two.connection_manager;
            let generation = cm.get_generation(&first).await.unwrap();
            cm.disconnect(&first, generation).await.unwrap();
            while one.connection_manager.is_connected(&second).await {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let ended = std::time::Instant::now();
            linked().await;
            one.shutdown.cancel();
            two.shutdown.cancel();
            ended.elapsed()
        };
        let (first, second) = tokio::join!(
            redialed_after(OUR_ID, PEER_ID),
            redialed_after(PEER_ID, OUR_ID)
        );
        let until_it_is_there = LETS_GO_FIRST + std::time::Duration::from_secs(1);
        assert!(first < until_it_is_there, "{first:?}");
        assert!(second >= until_it_is_there, "{second:?}");
    }

    #[tokio::test]
    async fn a_device_paired_on_a_link_made_again_is_reconnected_after_it() {
        let (one, _, _, _t1) = computer(OUR_ID).await;
        let (two, two_is, two_at, _t2) = computer(PEER_ID).await;
        let (first, second) = (OUR_ID.to_string(), PEER_ID.to_string());
        one.pairing_handler.initiate_pairing(&second).await.unwrap();
        let again = reconnect_loop(one.clone(), two_is, two_at, second.clone(), false);
        tokio::spawn(again);
        let soon = |what: &'static str, is: futures::future::BoxFuture<'static, ()>| async move {
            let wait = std::time::Duration::from_secs(10);
            tokio::time::timeout(wait, is).await.expect(what);
        };
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(20));

        let state = two.clone();
        let id = first.clone();
        let asked = async move {
            while !state.pairing_handler.has_pending_request(&id).await {
                pause().await;
            }
        };
        soon("a request", Box::pin(asked)).await;
        let yes = crate::protocol::types::Packet::pair_response(true);
        let link = &two.connection_manager;
        link.send_packet(&first, &yes).await.unwrap();
        let state = one.clone();
        let paired = async move {
            while !state.pairing_handler.is_paired(&second).await {
                pause().await;
            }
        };
        soon("paired", Box::pin(paired)).await;

        let before = link.get_generation(&first).await.unwrap();
        link.disconnect(&first, before).await.unwrap();
        let state = two.clone();
        let back = async move {
            let cm = &state.connection_manager;
            while cm
                .get_generation(&first)
                .await
                .is_none_or(|now| now == before)
            {
                pause().await;
            }
        };
        soon("connected again", Box::pin(back)).await;
        one.shutdown.cancel();
        two.shutdown.cancel();
    }

    #[tokio::test]
    async fn a_link_over_bluetooth_gives_way_to_one_on_the_network() {
        use crate::protocol::connection::over_bluetooth::Side;
        let (one, _, _, _t1) = computer(OUR_ID).await;
        let (two, two_is, two_at, _t2) = computer(PEER_ID).await;
        let (a, b) = tokio::io::duplex(1024);
        let both = |_| std::future::ready(true);
        let (called, calling) = tokio::join!(
            one.connection_manager
                .greet_over_bluetooth(a, Side::Called, both),
            two.connection_manager
                .greet_over_bluetooth(b, Side::Calling, both),
        );
        for (state, met) in [(&one, called), (&two, calling)] {
            let (id, identity, generation) = met.unwrap();
            let link = run_connection_sequence(state.clone(), id, identity, generation);
            tokio::spawn(link);
        }

        spawn_discovered_connection(one.clone(), two_is, two_at);
        let moved = async {
            for (state, other) in [(&one, PEER_ID), (&two, OUR_ID)] {
                let cm = &state.connection_manager;
                while !cm.is_on_network(&other.to_string()).await {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        };
        let wait = std::time::Duration::from_secs(10);
        tokio::time::timeout(wait, moved).await.expect("moved");
        // And stays, once the other is closed.
        tokio::time::sleep(crate::protocol::connection::TAKEN_WITHIN * 2).await;
        for (state, other) in [(&one, PEER_ID), (&two, OUR_ID)] {
            let cm = &state.connection_manager;
            assert!(cm.is_on_network(&other.to_string()).await);
            state.shutdown.cancel();
        }
    }

    /// A link there is already, whose packets nobody reads yet.
    #[tokio::test]
    async fn a_link_made_just_before_the_network_was_off_is_ended() {
        use crate::api::handlers::device_tests::{connect_paired_peer, test_state, PEER_ID};
        let (state, _t) = test_state();
        let _linked = connect_paired_peer(&state).await;
        let peer = PEER_ID.to_string();
        let cm = &state.connection_manager;
        let generation = cm.get_generation(&peer).await.unwrap();
        cm.network.send_replace(false);
        cm.network.send_replace(true);
        let token = tokio_util::sync::CancellationToken::new();
        let read = connection_loop::run_packet_loop(state.clone(), token, &peer, generation, 0);
        let wait = std::time::Duration::from_secs(2);
        assert!(tokio::time::timeout(wait, read).await.is_ok(), "kept");
        assert!(!cm.is_connected(&peer).await);
    }

    #[tokio::test]
    async fn off_the_network_there_is_no_link_and_nobody_listens() {
        use crate::services::finding::{change, ComputerChange};
        let (one, one_is, one_at, _t1) = computer(OUR_ID).await;
        let (two, two_is, two_at, _t2) = computer(PEER_ID).await;
        one.connection_manager.set_tcp_port(one_at.port());
        let network = |lan| ComputerChange {
            lan: Some(lan),
            ..ComputerChange::default()
        };

        spawn_discovered_connection(one.clone(), two_is.clone(), two_at);
        both_are(&one, &two, true).await;
        change(&one, network(false)).await.unwrap();
        both_are(&one, &two, false).await;
        // Nor is one made, from either side.
        let refused = async {
            while tokio::net::TcpStream::connect(one_at).await.is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        let wait = std::time::Duration::from_secs(10);
        tokio::time::timeout(wait, refused).await.expect("closed");
        let us = one.connection_manager.get_identity().unwrap();
        let dialed = one
            .connection_manager
            .connect_to_device(&us, two_at, Some(&two_is));
        let error = dialed.await.unwrap_err().to_string();
        assert!(error.contains("turned off"), "{error}");

        change(&one, network(true)).await.unwrap();
        let listens = async {
            while tokio::net::TcpStream::connect(one_at).await.is_err() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(wait, listens).await.expect("on again");
        // Past the limit for dialing one address.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        spawn_discovered_connection(two.clone(), one_is, one_at);
        both_are(&one, &two, true).await;
        one.shutdown.cancel();
        two.shutdown.cancel();
    }

    /// Two computers of its own: where a link was cut before, it may be
    /// dialed again at any moment, also while this one is being ended.
    #[tokio::test]
    async fn a_link_ends_also_if_the_network_is_on_again_before_anyone_looks() {
        let (one, _, _, _t1) = computer(OUR_ID).await;
        let (two, two_is, two_at, _t2) = computer(PEER_ID).await;
        spawn_discovered_connection(one.clone(), two_is, two_at);
        both_are(&one, &two, true).await;
        let ends = [(&one, PEER_ID.to_string()), (&two, OUR_ID.to_string())];
        let mut links = Vec::new();
        for (state, other) in &ends {
            let cm = &state.connection_manager;
            links.push(cm.get_generation(other).await.unwrap());
        }

        one.connection_manager.network.send_replace(false);
        one.connection_manager.network.send_replace(true);
        // Not "is not connected": it is made again soon, and that could be
        // over before we look.
        let ended = async {
            for ((state, other), link) in ends.iter().zip(links) {
                let cm = &state.connection_manager;
                while cm.get_generation(other).await == Some(link) {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        };
        let wait = std::time::Duration::from_secs(10);
        tokio::time::timeout(wait, ended).await.expect("ended");
        one.shutdown.cancel();
        two.shutdown.cancel();
    }
}
