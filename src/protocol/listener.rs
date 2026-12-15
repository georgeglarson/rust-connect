//! TCP listener for incoming device connections
//!
//! Single Responsibility: Accept incoming TCP connections, perform identity exchange,
//! and run per-connection packet receive loops.

use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

use crate::app::AppState;
use crate::device::types::{DeviceId, DeviceState};
use crate::protocol::address::{listen, plain};
use crate::protocol::connection_loop::{run_packet_loop, LoopResult};
use crate::protocol::types::{Identity, MAX_PORT, MIN_PORT};
use crate::utils::errors::Error;

/// How long until a port that cannot be had is tried again.
const LISTEN_AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Cap on concurrent inbound connection handlers. Each accepted socket
/// spawns a task that holds TLS and connection state through identity
/// exchange, so an unbounded accept loop is an FD/memory exhaustion
/// vector; 64 is far above the device count on any real LAN.
const MAX_INBOUND_CONNECTIONS: usize = 64;

/// Take an inbound-handler slot, or None when the cap is reached (the
/// caller drops the connection). The returned permit releases the slot
/// when the handler task finishes.
fn try_acquire_inbound_slot(slots: &Arc<Semaphore>) -> Option<tokio::sync::OwnedSemaphorePermit> {
    slots.clone().try_acquire_owned().ok()
}

/// Who holds a listening TCP port, as `ss -lptn` reports it (process name
/// and pid; only sockets of our own uid are attributed). None when `ss` is
/// missing or shows nothing.
fn port_holder(port: u16) -> Option<String> {
    let out = std::process::Command::new("ss")
        .args(["-H", "-lptn", &format!("sport = :{port}")])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let users = text.lines().find_map(|l| {
        let start = l.find("users:(")?;
        Some(l[start..].trim().to_string())
    })?;
    Some(users)
}

pub struct TcpListenerService {
    state: Arc<AppState>,
}

impl TcpListenerService {
    pub fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }

    pub async fn run(&self, shutdown: CancellationToken) -> Result<(), std::io::Error> {
        let preferred_port = self.state.settings.tcp_port;
        let (listener, actual_port) = Self::bind_port(preferred_port).await?;
        info!(
            port = actual_port,
            preferred = preferred_port,
            event = "tcp_listener_ready",
            "TCP listener bound for incoming device connections"
        );
        self.run_from_bound(listener, shutdown).await
    }

    /// Listen on `preferred`, or if that is taken on the next free port of
    /// those KDE Connect uses: devices are told which one it is. A port
    /// outside them was chosen by hand and has no next one.
    pub async fn bind_port(preferred: u16) -> Result<(TcpListener, u16), std::io::Error> {
        let others: Vec<u16> = match preferred {
            MIN_PORT..=MAX_PORT => (MIN_PORT..=MAX_PORT).filter(|p| *p != preferred).collect(),
            _ => Vec::new(),
        };
        Self::bind_first(preferred, &others).await
    }

    async fn bind_first(
        preferred: u16,
        others: &[u16],
    ) -> Result<(TcpListener, u16), std::io::Error> {
        let error = match listen(preferred).await {
            Ok(listener) => return Ok((listener, preferred)),
            Err(error) => error,
        };
        // Name the holder instead of guessing (2026-09-02: the guess
        // "another rust-connect instance" was true, but the instance
        // belonged to the GDM greeter's user and the fixed string cost an
        // hour of journal archaeology).
        let holder = port_holder(preferred)
            .unwrap_or_else(|| "holder not visible (not our uid?)".to_string());
        if error.kind() == std::io::ErrorKind::AddrInUse {
            for port in others {
                if let Ok(listener) = listen(*port).await {
                    warn!(
                        preferred,
                        port,
                        holder,
                        event = "protocol_port_taken",
                        "The usual port is taken; devices are told to use another"
                    );
                    return Ok((listener, *port));
                }
            }
        }
        Err(std::io::Error::new(
            error.kind(),
            format!("failed to bind protocol port {preferred}: {error}; held by {holder}"),
        ))
    }

    pub async fn run_from_bound(
        &self,
        listener: TcpListener,
        shutdown: CancellationToken,
    ) -> Result<(), std::io::Error> {
        info!(
            event = "tcp_listener_ready",
            "TCP listener running from pre-bound socket"
        );

        let inbound_slots = Arc::new(Semaphore::new(MAX_INBOUND_CONNECTIONS));
        let mut listener = listener;
        let cm = &self.state.connection_manager;
        loop {
            // A4 (2026-09-02 audit): a bare accept loop never ended, and
            // every daemon stop paid a 5 s join timeout for it.
            let accepted = tokio::select! {
                // Turned off, nobody is let in that knocked just before.
                biased;
                _ = shutdown.cancelled() => {
                    info!(event = "tcp_listener_stopped", "TCP listener stopped on shutdown");
                    return Ok(());
                }
                () = cm.network_turned(false) => {
                    let port = listener.local_addr()?.port();
                    drop(listener);
                    info!(event = "tcp_listener_off", "Connections over the network are turned off");
                    tokio::select! {
                        _ = shutdown.cancelled() => return Ok(()),
                        again = self.listen_again(port) => listener = again,
                    }
                    continue;
                }
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok((stream, addr)) => {
                    let addr = plain(addr);
                    info!(peer = %addr, event = "tcp_connection_received", "Incoming TCP connection");
                    let Some(permit) = try_acquire_inbound_slot(&inbound_slots) else {
                        warn!(peer = %addr, event = "inbound_connection_dropped_at_cap", "Inbound handler cap reached, dropping connection");
                        continue;
                    };
                    let state = self.state.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        Self::handle_connection(state, stream, addr).await;
                    });
                }
                Err(e) => {
                    warn!(error = %e, event = "tcp_accept_failed", "Failed to accept TCP connection");
                }
            }
        }
    }

    /// Once the network is turned on again: on the same port if it is free.
    async fn listen_again(&self, port: u16) -> TcpListener {
        let cm = &self.state.connection_manager;
        loop {
            cm.network_turned(true).await;
            match Self::bind_port(port).await {
                Ok((listener, port)) => {
                    info!(
                        port,
                        event = "tcp_listener_on",
                        "Connections over the network are turned on"
                    );
                    cm.set_tcp_port(port);
                    let state = self.state.clone();
                    tokio::spawn(async move { crate::services::finding::announce(&state).await });
                    return listener;
                }
                Err(error) => {
                    warn!(%error, event = "tcp_listener_not_on", "Could not listen on the network again; trying on");
                    tokio::time::sleep(LISTEN_AGAIN).await;
                }
            }
        }
    }

    async fn handle_connection(
        state: Arc<AppState>,
        stream: tokio::net::TcpStream,
        addr: std::net::SocketAddr,
    ) {
        let cm = &state.connection_manager;
        let pairing = &state.pairing_handler;

        trace!(peer = %addr, event = "handle_connection_start", "Starting handle_connection");

        match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            cm.accept_incoming_if(stream, |device_id| {
                let state = state.clone();
                async move { crate::services::finding::admits(&state, &device_id, addr.ip()).await }
            }),
        )
        .await
        {
            Ok(Ok((device_id, remote_identity, generation))) => {
                info!(
                    device_id = %device_id,
                    device_name = %remote_identity.device_name,
                    peer = %addr,
                    event = "incoming_connection_established",
                    "Incoming connection established"
                );

                // As it is now: the name can change while the daemon runs.
                let Some(our_identity) = cm.get_identity() else {
                    let _ = cm.disconnect(&device_id, generation).await;
                    return;
                };

                trace!(device_id = %device_id, event = "starting_identity_exchange", "Starting encrypted identity exchange");

                let exchange_result = tokio::time::timeout(
                    crate::protocol::connection::EXCHANGE_WAIT,
                    Self::identity_exchange(
                        cm,
                        &our_identity,
                        &remote_identity,
                        &device_id,
                        generation,
                    ),
                )
                .await;

                let remote_identity = match exchange_result {
                    Err(_) => {
                        warn!(device_id = %device_id, event = "identity_exchange_timeout", "Identity exchange timed out");
                        // Teardown only when THIS generation owns the link:
                        // a replacement's disconnect returns false, and the
                        // replacement owns lifecycle/plugin state (same
                        // ownership gate as run_packet_loop's exit arms).
                        match cm.disconnect(&device_id, generation).await {
                            Ok(true) => {
                                state
                                    .lifecycle
                                    .try_transition(&device_id, DeviceState::Disconnected)
                                    .await;
                                state.plugin_registry.notify_disconnected(&device_id).await;
                            }
                            Ok(false) => {}
                            Err(e) => {
                                warn!(device_id = %device_id, error = %e, event = "disconnect_failed", "Failed to disconnect after identity exchange timeout");
                            }
                        }
                        return;
                    }
                    Ok(Err(e)) => {
                        // A failed encrypted-identity exchange is a failed
                        // connection — never a "connected" lifecycle on a
                        // dead link (the 2026-07-29 audit's
                        // failure-converted-to-success defect).
                        warn!(device_id = %device_id, error = %e, event = "identity_exchange_failed", "Encrypted identity exchange failed; aborting connection");
                        match cm.disconnect(&device_id, generation).await {
                            Ok(true) => {
                                state
                                    .lifecycle
                                    .try_transition(&device_id, DeviceState::Disconnected)
                                    .await;
                                state.plugin_registry.notify_disconnected(&device_id).await;
                            }
                            Ok(false) => {}
                            Err(e) => {
                                warn!(device_id = %device_id, error = %e, event = "disconnect_failed", "Failed to disconnect after identity exchange failure");
                            }
                        }
                        return;
                    }
                    Ok(Ok(identity)) => identity,
                };

                trace!(device_id = %device_id, event = "identity_exchange_success", "Identity exchange completed successfully");

                // Generation-validate and token-register ATOMICALLY: a
                // same-cert redial landing between a bare check and the
                // insert would let this stale handler overwrite the
                // replacement's token (its loop uncancellable) and claim
                // its lifecycle. A stale task exits here without touching
                // shared state — the replacement owns it.
                let conn_cancel = CancellationToken::new();
                if !cm
                    .register_cancel_token_if_current(&device_id, conn_cancel.clone(), generation)
                    .await
                {
                    info!(
                        device_id = %device_id,
                        event = "stale_generation_after_identity_exchange",
                        "Connection replaced during identity exchange; aborting stale setup"
                    );
                    return;
                }

                if !cm
                    .record_capabilities_if_current(&remote_identity, generation)
                    .await
                {
                    return;
                }

                if let Err(e) = state
                    .lifecycle
                    .ensure_and_transition(&device_id, &remote_identity, DeviceState::Connected)
                    .await
                {
                    warn!(device_id = %device_id, error = %e, event = "connected_transition_failed", "Failed to transition device to Connected");
                }

                if pairing.is_paired(&device_id).await {
                    trace!(device_id = %device_id, event = "notifying_plugins", "Device already paired, sending plugin init packets");
                    let state_clone = state.clone();
                    let device_id_clone = device_id.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        crate::services::plugin_init::send_plugin_init_packets(
                            &state_clone,
                            &device_id_clone,
                        )
                        .await;
                    });
                } else {
                    trace!(device_id = %device_id, event = "skipping_init_packets_unpaired", "Device not paired, deferring plugin init packets until pairing completes");
                    crate::services::connection_orchestrator::send_waiting_pair_request(
                        &state, &device_id,
                    )
                    .await;
                }

                trace!(device_id = %device_id, event = "starting_packet_loop", "Entering packet receive loop");
                let loop_result = run_packet_loop(
                    state.clone(),
                    conn_cancel,
                    &device_id,
                    generation,
                    state.settings.idle_timeout_secs,
                )
                .await;

                info!(
                    device_id = %device_id,
                    loop_result = match &loop_result { LoopResult::Shutdown => "Shutdown", LoopResult::Disconnected => "Disconnected", LoopResult::Quiet(_) => "Quiet" },
                    event = "packet_loop_ended",
                    "Packet loop exited"
                );

                if let Err(e) = cm.disconnect(&device_id, generation).await {
                    debug!(device_id = %device_id, error = %e, event = "disconnect_after_loop", "Disconnect after packet loop");
                }

                if let LoopResult::Quiet(address) = loop_result {
                    crate::protocol::quiet_link::ask_again(
                        state.clone(),
                        device_id.clone(),
                        address,
                    );
                }

                if matches!(loop_result, LoopResult::Disconnected)
                    && state.pairing_handler.is_paired(&device_id).await
                    && !state.shutdown.is_cancelled()
                {
                    info!(
                        device_id = %device_id,
                        event = "incoming_reconnect_triggered",
                        "Incoming connection disconnected for paired device, discovery will handle reconnect"
                    );
                }
            }
            Ok(Err(e)) => {
                warn!(error = %e, peer = %addr, event = "incoming_connection_failed", "Failed to accept incoming connection");
            }
            Err(_) => {
                warn!(peer = %addr, event = "incoming_connection_timeout", "Incoming connection timed out");
            }
        }
    }

    /// Encrypted identity exchange (inbound side). Any failure — read error,
    /// wrong packet type, unparseable identity, deviceId or protocolVersion
    /// mismatch vs the plaintext identity, send failure — is an Err, and the
    /// caller aborts the connection. `plaintext_identity` is the identity the
    /// peer sent pre-TLS; Android rejects a mid-handshake deviceId or
    /// protocolVersion change (LanLinkProvider.java:316-321). The read is
    /// generation-scoped: a redial that replaced this connection mid-exchange
    /// turns the read into a fast stale-generation error instead of stealing
    /// packets from the replacement's TLS stream. Returns what the device
    /// said encrypted, which replaces what it said before.
    async fn identity_exchange(
        cm: &crate::protocol::ConnectionManager,
        our_identity: &Identity,
        plaintext_identity: &Identity,
        device_id: &DeviceId,
        generation: u64,
    ) -> crate::utils::errors::Result<Identity> {
        trace!(device_id = %device_id, event = "identity_exchange_waiting_for_encrypted", "Waiting for encrypted identity packet from device");

        let encrypted_identity = cm
            .recv_packet_current(device_id, generation)
            .await
            .map_err(|e| {
                Error::ConnectionError(format!("Failed to read encrypted identity: {}", e))
            })?;

        trace!(device_id = %device_id, packet_type = %encrypted_identity.packet_type, event = "encrypted_identity_received_raw", "Received raw packet over TLS");

        if !encrypted_identity.is_identity() {
            return Err(Error::InvalidPacket(format!(
                "Expected encrypted identity packet, got {}",
                encrypted_identity.packet_type
            )));
        }

        let enc_identity = Identity::from_packet(encrypted_identity)
            .map_err(|e| Error::InvalidPacket(format!("Malformed encrypted identity: {}", e)))?;

        if enc_identity.device_id != *device_id {
            return Err(Error::InvalidPacket(format!(
                "Encrypted identity deviceId '{}' does not match plaintext identity '{}'",
                enc_identity.device_id, device_id
            )));
        }

        if enc_identity.protocol_version != plaintext_identity.protocol_version {
            return Err(Error::InvalidPacket(format!(
                "Encrypted identity protocolVersion {} differs from plaintext {} (mid-handshake change rejected)",
                enc_identity.protocol_version, plaintext_identity.protocol_version
            )));
        }

        debug!(device_id = %device_id, event = "encrypted_identity_received", "Received encrypted identity from device");

        trace!(device_id = %device_id, event = "sending_our_encrypted_identity", "Sending our encrypted identity to device");
        let our_identity_packet = our_identity.to_tcp_packet()?;
        cm.send_identity(device_id, generation, &our_identity_packet)
            .await
            .map_err(|e| {
                Error::ConnectionError(format!("Failed to send encrypted identity: {}", e))
            })?;
        trace!(device_id = %device_id, event = "our_encrypted_identity_sent", "Our encrypted identity sent successfully");

        info!(device_id = %device_id, event = "identity_exchange_complete", "Identity exchange complete");
        Ok(enc_identity)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    // A std Mutex is deliberate here: it serializes the port-binding tests, and the
    // guard must stay held across the bind awaits or the tests race each other.
    #![allow(clippy::await_holding_lock)]
    use super::*;

    static PORT_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The EADDRINUSE error asserted "another rust-connect instance is
    /// already running" without looking. On 2026-09-02 that was true but
    /// the holder was the GDM greeter's instance, and the fixed string
    /// cost an hour of journal archaeology. The error now names the holder.
    #[tokio::test]
    async fn test_bind_port_error_names_the_holder() {
        let holder = tokio::net::TcpListener::bind("0.0.0.0:0")
            .await
            .expect("Value expected to be present");
        let port = holder
            .local_addr()
            .expect("Value expected to be present")
            .port();
        let err = TcpListenerService::bind_port(port)
            .await
            .expect_err("the port is held");
        let msg = err.to_string();
        let pid = std::process::id().to_string();
        assert!(
            msg.contains(&pid),
            "bind error must name the holder (this test process, pid {pid}); got: {msg}"
        );
    }

    #[tokio::test]
    async fn test_inbound_slot_cap_rejects_overflow_and_recovers() {
        let slots = Arc::new(Semaphore::new(MAX_INBOUND_CONNECTIONS));
        let permits: Vec<_> = (0..MAX_INBOUND_CONNECTIONS)
            .map(|_| {
                try_acquire_inbound_slot(&slots).expect("a slot below the cap must be available")
            })
            .collect();
        assert!(
            try_acquire_inbound_slot(&slots).is_none(),
            "the cap must reject the next inbound connection"
        );
        drop(permits);
        assert!(
            try_acquire_inbound_slot(&slots).is_some(),
            "a freed slot must be reusable"
        );
    }

    #[tokio::test]
    async fn test_bind_port_zero() {
        let _guard = PORT_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let (listener, port) = TcpListenerService::bind_port(0)
            .await
            .expect("Value expected to be present");
        assert_eq!(port, 0);
        drop(listener);
    }

    #[tokio::test]
    async fn test_bind_port_fails_when_requested_port_is_taken() {
        let _guard = PORT_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let occupied = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let port = occupied
            .local_addr()
            .expect("Value expected to be present")
            .port();

        let error = TcpListenerService::bind_port(port)
            .await
            .expect_err("a configured protocol port conflict must be fatal");

        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        assert!(error.to_string().contains(&port.to_string()));
        assert!(error.to_string().contains("held by"));
        drop(occupied);
    }

    #[tokio::test]
    async fn a_taken_port_gives_the_next_free_one() {
        let _guard = PORT_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let taken = |_| async {
            let held = TcpListener::bind("0.0.0.0:0").await.expect("bind");
            let port = held.local_addr().expect("address").port();
            (held, port)
        };
        let ((_one, first), (_two, second), (free, third)) =
            (taken(1).await, taken(2).await, taken(3).await);
        drop(free);
        let (listener, port) = TcpListenerService::bind_first(first, &[second, third])
            .await
            .expect("the third is free");
        assert_eq!(port, third);
        assert_eq!(listener.local_addr().expect("address").port(), third);
    }

    #[tokio::test]
    async fn test_bind_port_prefers_requested_when_free() {
        let _guard = PORT_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let test_port = 17500u16;
        let (listener, port) = TcpListenerService::bind_port(test_port)
            .await
            .expect("Value expected to be present");
        assert_eq!(port, test_port);
        drop(listener);
    }
}

#[cfg(test)]
mod identity_exchange_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    //! P6: a failed encrypted-identity exchange must abort the connection.
    //! These tests drive the real exchange over an in-process TLS link.

    use super::*;
    use crate::protocol::connection::tls;
    use crate::protocol::crypto::CertificateManager;
    use crate::protocol::packet::PacketSerializer;
    use crate::protocol::{ConnectionManager, Packet};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    const OUR_ID: &str = "listener-our-device-aaaaaaaaaaaaaaaa";
    const PEER_ID: &str = "listener-peer-device-aaaaaaaaaaaaaa";

    fn make_identity(id: &str, protocol_version: u32) -> Identity {
        let mut identity = Identity::new(
            id.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            vec![],
            vec![],
        );
        identity.protocol_version = protocol_version;
        identity
    }

    /// A live TLS link: `mgr` holds the server side (peer id PEER_ID), and
    /// the returned stream is the peer's client end. Also returns the
    /// connection generation accept produced, for the generation-scoped
    /// exchange under test.
    async fn setup_link() -> (
        Arc<ConnectionManager>,
        tls::TlsStream,
        tempfile::TempDir,
        u64,
    ) {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let cm = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
        cm.init().expect("init");
        let mgr = Arc::new(ConnectionManager::new(cm).expect("cm"));
        mgr.set_device_identity(OUR_ID, "Us");

        let peer_temp = tempfile::TempDir::new().expect("tempdir");
        let peer_cm = Arc::new(CertificateManager::new(peer_temp.path().to_path_buf()));
        peer_cm.init().expect("init");
        peer_cm
            .ensure_own_certificate(PEER_ID, "Peer")
            .expect("peer cert");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");

        let client = tokio::spawn(async move {
            let tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
            tls::tls_connect(peer_cm, OUR_ID, tcp)
                .await
                .expect("peer tls_connect")
                .0
        });

        let (server_tcp, _) = listener.accept().await.expect("accept");
        let generation = mgr
            .accept_test(PEER_ID.to_string(), server_tcp)
            .await
            .expect("accept_test");

        let peer_stream = client.await.expect("join");
        (mgr, peer_stream, temp, generation)
    }

    async fn peer_send(peer: &mut tls::TlsStream, packet: &Packet) {
        let bytes = PacketSerializer::serialize(packet).expect("serialize");
        peer.write_all(&bytes).await.expect("write");
        peer.flush().await.expect("flush");
    }

    #[tokio::test]
    async fn test_exchange_rejects_non_identity_packet() {
        let (mgr, mut peer, _t, gen) = setup_link().await;
        peer_send(&mut peer, &Packet::ping()).await;

        let our_identity = make_identity(OUR_ID, 8);
        let plaintext = make_identity(PEER_ID, 8);
        let result = TcpListenerService::identity_exchange(
            &mgr,
            &our_identity,
            &plaintext,
            &PEER_ID.to_string(),
            gen,
        )
        .await;
        let err = result.expect_err("non-identity packet must fail the exchange");
        assert!(
            err.to_string().contains("Expected encrypted identity"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn test_exchange_rejects_device_id_mismatch() {
        let (mgr, mut peer, _t, gen) = setup_link().await;
        let wrong = make_identity("listener-impostor-device-aaaaaaaaaa", 8);
        peer_send(
            &mut peer,
            &wrong.to_tcp_packet().expect("Value expected to be present"),
        )
        .await;

        let our_identity = make_identity(OUR_ID, 8);
        let plaintext = make_identity(PEER_ID, 8);
        let result = TcpListenerService::identity_exchange(
            &mgr,
            &our_identity,
            &plaintext,
            &PEER_ID.to_string(),
            gen,
        )
        .await;
        let err = result.expect_err("deviceId mismatch must fail the exchange");
        assert!(err.to_string().contains("does not match"), "{err}");
    }

    #[tokio::test]
    async fn test_exchange_rejects_protocol_version_change() {
        let (mgr, mut peer, _t, gen) = setup_link().await;
        // Same device id as the plaintext identity, but a mid-handshake
        // protocolVersion change (LanLinkProvider.java:316-321 rejects this).
        let tampered = make_identity(PEER_ID, 7);
        peer_send(
            &mut peer,
            &tampered
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .await;

        let our_identity = make_identity(OUR_ID, 8);
        let plaintext = make_identity(PEER_ID, 8);
        let result = TcpListenerService::identity_exchange(
            &mgr,
            &our_identity,
            &plaintext,
            &PEER_ID.to_string(),
            gen,
        )
        .await;
        let err = result.expect_err("protocolVersion change must fail the exchange");
        assert!(err.to_string().contains("mid-handshake"), "{err}");
    }

    #[tokio::test]
    async fn test_exchange_happy_path_sends_our_identity() {
        let (mgr, mut peer, _t, gen) = setup_link().await;
        let plaintext = make_identity(PEER_ID, 8);
        peer_send(
            &mut peer,
            &plaintext
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .await;

        let our_identity = make_identity(OUR_ID, 8);
        TcpListenerService::identity_exchange(
            &mgr,
            &our_identity,
            &plaintext,
            &PEER_ID.to_string(),
            gen,
        )
        .await
        .expect("valid exchange must succeed");

        // The peer must receive OUR encrypted identity back.
        let mut reader = BufReader::new(peer);
        let mut line = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reader.read_until(b'\n', &mut line),
        )
        .await
        .expect("read timeout")
        .expect("read");
        let packet = PacketSerializer::deserialize(&line).expect("deserialize");
        assert!(packet.is_identity());
        let identity = Identity::from_packet(packet).expect("identity");
        assert_eq!(identity.device_id, OUR_ID);
    }
}

#[cfg(test)]
mod handle_connection_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    //! Ownership-gated teardown in handle_connection's exchange-failure
    //! arms: the generation that OWNS the link tears lifecycle down, a
    //! generation replaced mid-exchange touches nothing. Driven end-to-end
    //! through the real accept/identity-exchange path over in-process TLS.

    use super::*;
    use crate::config::settings::AppSettings;
    use crate::protocol::connection::tls;
    use crate::protocol::crypto::CertificateManager;
    use crate::protocol::packet::PacketSerializer;
    use crate::protocol::Packet;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    const OUR_ID: &str = "handler-our-device-aaaaaaaaaaaaaaaa";
    const PEER_ID: &str = "handler-peer-device-aaaaaaaaaaaaaa";

    fn test_state() -> (Arc<AppState>, tempfile::TempDir) {
        let temp_dir = tempfile::TempDir::new().expect("tempdir");
        let settings = AppSettings::new_with_data_dir(temp_dir.path().to_path_buf());
        let state = Arc::new(AppState::new_without_input(settings).expect("AppState"));
        state.connection_manager.set_device_identity(OUR_ID, "Us");
        state
            .cert_manager
            .ensure_own_certificate(OUR_ID, "Us")
            .expect("our cert");
        (state, temp_dir)
    }

    fn peer_cert_manager() -> (Arc<CertificateManager>, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let cm = Arc::new(CertificateManager::new(temp.path().to_path_buf()));
        cm.init().expect("init");
        cm.ensure_own_certificate(PEER_ID, "Peer")
            .expect("peer cert");
        (cm, temp)
    }

    fn make_identity() -> Identity {
        let mut identity = Identity::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            vec![],
            vec![],
        );
        identity.protocol_version = 8;
        identity
    }

    /// Accept one TCP connection and run the real handler on it.
    fn spawn_handler(
        state: &Arc<AppState>,
        listener: &Arc<tokio::net::TcpListener>,
    ) -> tokio::task::JoinHandle<()> {
        let state = state.clone();
        let listener = listener.clone();
        tokio::spawn(async move {
            let (stream, peer_addr) = listener.accept().await.expect("accept");
            TcpListenerService::handle_connection(state, stream, peer_addr).await;
        })
    }

    /// Peer side of the inbound path: TCP connect, plaintext identity, then
    /// TLS server role (handle_connection is the TLS client).
    async fn peer_connect(
        addr: std::net::SocketAddr,
        peer_certs: Arc<CertificateManager>,
    ) -> tls::TlsStream {
        let hello = make_identity().to_tcp_packet().expect("packet");
        peer_say_hello(addr, peer_certs, &hello).await
    }

    async fn peer_say_hello(
        addr: std::net::SocketAddr,
        peer_certs: Arc<CertificateManager>,
        hello: &Packet,
    ) -> tls::TlsStream {
        let mut tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let bytes = PacketSerializer::serialize(hello).expect("serialize");
        tcp.write_all(&bytes).await.expect("write identity");
        tcp.flush().await.expect("flush");
        tls::tls_accept(peer_certs, None, tcp)
            .await
            .expect("peer tls_accept")
            .0
    }

    async fn peer_send(peer: &mut tls::TlsStream, packet: &Packet) {
        let bytes = PacketSerializer::serialize(packet).expect("serialize");
        peer.write_all(&bytes).await.expect("write");
        peer.flush().await.expect("flush");
    }

    /// Complete the encrypted identity exchange from the peer side (send
    /// ours, read theirs) so the handler proceeds to Connected + loop.
    async fn peer_complete_exchange(peer: &mut tls::TlsStream) {
        peer_send(
            peer,
            &make_identity()
                .to_tcp_packet()
                .expect("Value expected to be present"),
        )
        .await;
        let mut reader = BufReader::new(peer);
        let mut line = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reader.read_until(b'\n', &mut line),
        )
        .await
        .expect("read our identity")
        .expect("read");
    }

    async fn wait_lifecycle(state: &Arc<AppState>, want: DeviceState) -> bool {
        for _ in 0..75 {
            if state
                .lifecycle
                .get_state(&PEER_ID.to_string())
                .await
                .is_ok_and(|s| s == want)
            {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        false
    }

    /// A desktop clipboard a test can change.
    #[derive(Default)]
    struct FakeClipboard(
        std::sync::Mutex<
            Option<tokio::sync::mpsc::UnboundedSender<crate::plugins::clipboard::Copied>>,
        >,
    );

    #[async_trait::async_trait]
    impl crate::plugins::clipboard::ClipboardBackend for FakeClipboard {
        async fn read(
            &self,
        ) -> crate::utils::errors::Result<Option<crate::plugins::clipboard::Copied>> {
            Ok(None)
        }
        fn name(&self) -> &str {
            "fake"
        }
        fn set(&self, _content: &str) -> crate::utils::Result<()> {
            Ok(())
        }
        fn set_file(&self, _: &std::path::Path) -> crate::utils::errors::Result<()> {
            Ok(())
        }

        fn spawn_watcher(
            &self,
            tx: tokio::sync::mpsc::UnboundedSender<crate::plugins::clipboard::Copied>,
        ) -> crate::utils::Result<()> {
            *self.0.lock().expect("lock") = Some(tx);
            Ok(())
        }
    }

    /// Any device on the network can open a link and say who it is. Until
    /// the user pairs it, it must be sent nothing the desktop does.
    #[tokio::test]
    async fn test_an_unpaired_device_is_not_sent_the_clipboard() {
        let (state, _t) = test_state();
        let clipboard = Arc::new(FakeClipboard::default());
        state.plugins.clipboard.set_backend(clipboard.clone());
        let copy = |text: &str| {
            let tx = clipboard.0.lock().expect("lock").clone().expect("watching");
            tx.send(crate::plugins::clipboard::Copied {
                content: crate::plugins::clipboard::Content::Text(text.to_string()),
                secret: false,
            })
            .expect("send");
        };
        let (peer_certs, _pt) = peer_cert_manager();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = Arc::new(listener.expect("bind"));
        let addr = listener.local_addr().expect("addr");
        let _handler = spawn_handler(&state, &listener);
        let mut peer = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);

        copy("a secret");
        let mut lines = BufReader::new(&mut peer).lines();
        let second = std::time::Duration::from_secs(1);
        if let Ok(line) = tokio::time::timeout(second, lines.next_line()).await {
            panic!("sent to an unpaired device: {line:?}");
        }

        // The list plugins send over leaves it out, and a sender that does
        // not use the list is refused.
        let cm = &state.connection_manager;
        let id = PEER_ID.to_string();
        assert!(cm.is_connected(&id).await);
        assert!(cm.connected_device_ids_with("clipboard").await.is_empty());
        let ping = Packet::ping();
        for sent in [
            cm.send_packet(&id, &ping).await,
            cm.send_packet_from("ping", &id, &ping).await,
        ] {
            assert!(matches!(sent, Err(Error::DeviceNotPaired(_))), "{sent:?}");
        }

        pair(&state, &peer_certs).await;
        copy("for a paired phone");
        let wait = std::time::Duration::from_secs(5);
        let line = tokio::time::timeout(wait, lines.next_line()).await;
        let line = line.expect("in time").expect("read").expect("a packet");
        assert!(line.contains("for a paired phone"), "{line}");
    }

    /// A device that connects anew has not taken the new link yet when it is
    /// up: closing the one it has tells it that we are gone.
    #[tokio::test]
    async fn a_replaced_link_stays_until_the_new_one_is_in_use() {
        let (state, _t) = test_state();
        let (peer_certs, _pt) = peer_cert_manager();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = Arc::new(listener.expect("bind"));
        let addr = listener.local_addr().expect("addr");
        let _first = spawn_handler(&state, &listener);
        let mut old = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut old).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);

        let _second = spawn_handler(&state, &listener);
        let mut new = peer_connect(addr, peer_certs).await;
        let mut rest = Vec::new();
        let mut end = std::pin::pin!(tokio::io::AsyncReadExt::read_to_end(&mut old, &mut rest));
        let moment = std::time::Duration::from_millis(500);
        // Until the device knows who we are on the new one.
        let slow = crate::protocol::connection::TAKEN_WITHIN + moment;
        let closed = tokio::time::timeout(slow, &mut end).await;
        assert!(closed.is_err(), "closed at once");
        peer_complete_exchange(&mut new).await;
        let closed = tokio::time::timeout(moment, &mut end).await;
        assert!(closed.is_err(), "closed too early");
        // Soon, as the device may be the one that uses it.
        let wait = crate::protocol::connection::TAKEN_WITHIN * 2;
        let closed = tokio::time::timeout(wait, &mut end).await;
        assert!(closed.is_ok(), "still open");
    }

    /// A hidden computer closes a stranger's link before TLS, whose
    /// certificate says who it is; a paired device gets in.
    #[tokio::test]
    async fn a_hidden_computer_turns_a_stranger_away() {
        let (state, _t) = test_state();
        let hide = crate::services::finding::ComputerChange {
            visible: Some(false),
            ..Default::default()
        };
        let hidden = crate::services::finding::change(&state, hide).await;
        assert!(!hidden.expect("hidden").visible);
        let (peer_certs, _pt) = peer_cert_manager();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = Arc::new(listener.expect("bind"));
        let addr = listener.local_addr().expect("addr");

        let handler = spawn_handler(&state, &listener);
        let hello = make_identity().to_tcp_packet().expect("packet");
        let hello = PacketSerializer::serialize(&hello).expect("serialize");
        let mut stranger = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stranger.write_all(&hello).await.expect("sent");
        handler.await.expect("turned away");
        let mut heard = Vec::new();
        let _ = tokio::io::AsyncReadExt::read_to_end(&mut stranger, &mut heard).await;
        assert!(heard.is_empty(), "{heard:?}");
        let id = PEER_ID.to_string();
        assert!(!state.connection_manager.is_connected(&id).await);
        assert!(!state.registry.contains(&id).await);

        pair(&state, &peer_certs).await;
        let _handler = spawn_handler(&state, &listener);
        let mut peer = peer_connect(addr, peer_certs).await;
        peer_complete_exchange(&mut peer).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);
    }

    /// Pair the phone whose certificate `certs` holds.
    async fn pair(state: &AppState, certs: &CertificateManager) {
        let (pem, _key) = certs.load_own_certificate().expect("certificate");
        let cert = crate::protocol::crypto::pem_to_der(&pem).expect("pem");
        state
            .cert_manager
            .store_peer_certificate(PEER_ID, &cert)
            .expect("pin");
        let paired = state.pairing_handler.paired_handle();
        let now = jiff::Timestamp::now();
        paired.write().await.insert(PEER_ID.to_string(), now);
    }

    /// The user pairs a phone while another device, using the phone's id,
    /// already has a link: it connected before a certificate was pinned.
    /// The pairing must not extend to that link, in either direction, nor
    /// can that link end it.
    #[tokio::test]
    async fn test_a_link_with_another_certificate_gains_nothing_from_a_pairing() {
        let now = jiff::Timestamp::now().as_second();
        let again = serde_json::json!({ "pair": true, "timestamp": now });
        for from_it in [
            None,
            Some(Packet::ping()),
            Some(Packet::pair_response(false)),
            Some(Packet::new("kdeconnect.pair".to_string(), again)),
        ] {
            let (state, _t) = test_state();
            let (peer_certs, _pt) = peer_cert_manager();
            let (phone_certs, _ppt) = peer_cert_manager();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
            let listener = Arc::new(listener.expect("bind"));
            let addr = listener.local_addr().expect("addr");
            let _handler = spawn_handler(&state, &listener);
            let mut peer = peer_connect(addr, peer_certs).await;
            peer_complete_exchange(&mut peer).await;
            assert!(wait_lifecycle(&state, DeviceState::Connected).await);
            pair(&state, &phone_certs).await;

            let id = PEER_ID.to_string();
            let cm = &state.connection_manager;
            if let Some(packet) = from_it {
                peer_send(&mut peer, &packet).await;
                assert!(wait_lifecycle(&state, DeviceState::Disconnected).await);
            } else {
                let sent = cm.send_packet(&id, &Packet::ping()).await;
                assert!(matches!(sent, Err(Error::CertificateError(_))), "{sent:?}");
            }
            assert!(!cm.is_connected(&id).await);
            assert!(state.pairing_handler.is_paired(&id).await);
            assert!(state.cert_manager.has_peer_fingerprint(PEER_ID));
        }
    }

    /// As above, and the other device keeps quiet. The phone still gets in.
    #[tokio::test]
    async fn test_the_paired_phone_takes_its_place_from_another_device() {
        let (state, _t) = test_state();
        let (other_certs, _ot) = peer_cert_manager();
        let (phone_certs, _pt) = peer_cert_manager();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = Arc::new(listener.expect("bind"));
        let addr = listener.local_addr().expect("addr");
        let _first = spawn_handler(&state, &listener);
        let mut other = peer_connect(addr, other_certs).await;
        peer_complete_exchange(&mut other).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);
        pair(&state, &phone_certs).await;

        let _second = spawn_handler(&state, &listener);
        let mut phone = peer_connect(addr, phone_certs).await;
        peer_complete_exchange(&mut phone).await;
        let id = PEER_ID.to_string();
        let cm = &state.connection_manager;
        cm.send_packet(&id, &Packet::ping()).await.expect("sent");
        let mut lines = BufReader::new(&mut phone).lines();
        let line = lines.next_line().await.expect("read").expect("a packet");
        assert!(line.contains("kdeconnect.ping"), "{line}");
    }

    /// A link that carried the right certificate is held to the pin that is
    /// there now, not to the one it was first compared with.
    #[tokio::test]
    async fn test_a_link_is_held_to_the_present_pin() {
        for other_phone in [true, false] {
            let (state, _t) = test_state();
            let (peer_certs, _pt) = peer_cert_manager();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
            let listener = Arc::new(listener.expect("bind"));
            let addr = listener.local_addr().expect("addr");
            let _handler = spawn_handler(&state, &listener);
            let mut peer = peer_connect(addr, peer_certs.clone()).await;
            peer_complete_exchange(&mut peer).await;
            assert!(wait_lifecycle(&state, DeviceState::Connected).await);
            pair(&state, &peer_certs).await;
            let id = PEER_ID.to_string();
            let cm = &state.connection_manager;
            cm.send_packet(&id, &Packet::ping()).await.expect("sent");

            let pins = &state.cert_manager;
            if other_phone {
                pins.store_peer_fingerprint(PEER_ID, "another:phones")
            } else {
                pins.delete_peer_certificate(PEER_ID)
            }
            .expect("changed");
            let sent = cm.send_packet(&id, &Packet::ping()).await;
            assert!(matches!(sent, Err(Error::CertificateError(_))), "{sent:?}");
        }
    }

    /// A link can be seen by every sender before the identities have been
    /// exchanged. The phone expects ours first and hangs up over anything
    /// else, so a change on the desktop has to wait its turn.
    #[tokio::test]
    async fn test_nothing_is_sent_ahead_of_our_identity() {
        let (state, _t) = test_state();
        let (peer_certs, _pt) = peer_cert_manager();
        let id = PEER_ID.to_string();
        pair(&state, &peer_certs).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = Arc::new(listener.expect("bind"));
        let addr = listener.local_addr().expect("addr");
        let _handler = spawn_handler(&state, &listener);
        let mut peer = peer_connect(addr, peer_certs).await;
        let cm = &state.connection_manager;
        let linked = async {
            while !cm.is_connected(&id).await {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let wait = std::time::Duration::from_secs(5);
        tokio::time::timeout(wait, linked).await.expect("a link");

        let early = cm.send_packet(&id, &Packet::ping()).await;
        assert!(
            matches!(&early, Err(Error::ConnectionError(e)) if e.contains("still connecting")),
            "{early:?}"
        );
        let hello = make_identity().to_tcp_packet().expect("identity");
        peer_send(&mut peer, &hello).await;
        let mut lines = BufReader::new(&mut peer).lines();
        let first = lines.next_line().await.expect("read").expect("a packet");
        assert!(first.contains("kdeconnect.identity"), "{first}");
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);
        cm.send_packet(&id, &Packet::ping()).await.expect("ready");
    }

    /// A link from PEER_ID, past the identity exchange.
    async fn link(state: &Arc<AppState>, certs: &Arc<CertificateManager>) -> tls::TlsStream {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = Arc::new(listener.expect("bind"));
        let addr = listener.local_addr().expect("addr");
        let _handler = spawn_handler(state, &listener);
        let mut peer = peer_connect(addr, certs.clone()).await;
        peer_complete_exchange(&mut peer).await;
        assert!(wait_lifecycle(state, DeviceState::Connected).await);
        peer
    }

    /// Send PEER_ID a packet from `peer` and wait until the daemon has
    /// begun to read it.
    async fn peer_says(state: &AppState, peer: &mut tls::TlsStream) {
        let id = PEER_ID.to_string();
        let cm = &state.connection_manager;
        let before = cm.packets_begun(&id).await;
        peer_send(peer, &Packet::ping()).await;
        let read = async {
            while cm.packets_begun(&id).await == before {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let wait = std::time::Duration::from_secs(5);
        tokio::time::timeout(wait, read).await.expect("read");
    }

    /// Move the clock on by `by`, with the daemon's tasks let run first.
    async fn advance(by: std::time::Duration) {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        tokio::time::pause();
        tokio::time::advance(by).await;
        tokio::time::resume();
    }

    /// Move the clock past the time a phone may say nothing, and see
    /// whether its link is still there.
    async fn still_linked_after_a_silence(state: &AppState) -> bool {
        advance(crate::protocol::quiet_link::QUIET_AFTER).await;
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            if !state
                .connection_manager
                .is_connected(&PEER_ID.to_string())
                .await
            {
                return false;
            }
        }
        true
    }

    /// Android can lose a new link while it clears up the old one
    /// (`protocol::quiet_link`): the socket is open and nobody is there.
    /// S21, 2026-12-12: 45 s without a packet after a quick restart.
    #[tokio::test]
    async fn test_a_phone_that_says_nothing_is_asked_to_connect_again() {
        let (state, _t) = test_state();
        let (certs, _pt) = peer_cert_manager();
        pair(&state, &certs).await;
        let asked = tokio::net::UdpSocket::bind("127.0.0.1:0").await;
        let asked = asked.expect("bind");
        let port = asked.local_addr().expect("addr").port();
        state.connection_manager.set_discovery_udp_port(port);

        let _gone = link(&state, &certs).await;
        assert!(!still_linked_after_a_silence(&state).await);
        assert!(wait_lifecycle(&state, DeviceState::Disconnected).await);
        let mut datagram = vec![0u8; 8192];
        let quick = std::time::Duration::from_millis(400);
        let early = tokio::time::timeout(quick, asked.recv(&mut datagram)).await;
        assert!(early.is_err(), "the phone is still clearing up");
        let wait = std::time::Duration::from_secs(5);
        for _ in ["asked", "asked again: the first was lost"] {
            let len = tokio::time::timeout(wait, asked.recv(&mut datagram)).await;
            let len = len.expect("asked").expect("recv");
            let packet = PacketSerializer::deserialize(&datagram[..len]).expect("packet");
            let identity = Identity::from_packet(packet).expect("an identity");
            assert_eq!(identity.device_id, OUR_ID);
        }

        // Still nothing to say: it is not dropped again and again.
        let _second = link(&state, &certs).await;
        assert!(still_linked_after_a_silence(&state).await);

        // Nor when it speaks first and answers nothing.
        let id = PEER_ID.to_string();
        let cm = &state.connection_manager;
        let mut third = link(&state, &certs).await;
        peer_says(&state, &mut third).await;
        cm.send_packet(&id, &Packet::ping()).await.expect("sent");
        assert!(still_linked_after_a_silence(&state).await);

        // It answered, so the next silence is news.
        peer_send(&mut third, &Packet::ping()).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let _fourth = link(&state, &certs).await;
        cm.send_packet(&id, &Packet::ping()).await.expect("sent");
        assert!(!still_linked_after_a_silence(&state).await);
    }

    /// Android can also lose the new link a moment after it begins to send
    /// on it (`protocol::quiet_link`): what it had queued goes out, then
    /// nothing more, and it answers none of ours. A15, 2026-12-15: one
    /// packet 33 ms after connecting, then silence until a restart.
    #[tokio::test]
    async fn test_a_phone_that_stops_before_it_is_asked_is_asked_again() {
        let (state, _t) = test_state();
        let (certs, _pt) = peer_cert_manager();
        pair(&state, &certs).await;
        let mut peer = link(&state, &certs).await;
        peer_says(&state, &mut peer).await;
        let id = PEER_ID.to_string();
        let cm = &state.connection_manager;
        cm.send_packet(&id, &Packet::ping()).await.expect("sent");
        assert!(!still_linked_after_a_silence(&state).await);
    }

    /// The check is made once, at the end of the time a phone may say
    /// nothing. Something we first send it later, which it need not
    /// answer, does not start it again.
    #[tokio::test]
    async fn test_a_phone_first_sent_something_later_is_not_dropped_for_it() {
        let (state, _t) = test_state();
        let (certs, _pt) = peer_cert_manager();
        pair(&state, &certs).await;
        let mut peer = link(&state, &certs).await;
        peer_says(&state, &mut peer).await;
        advance(crate::protocol::quiet_link::QUIET_AFTER * 30).await;
        let id = PEER_ID.to_string();
        let cm = &state.connection_manager;
        cm.send_packet(&id, &Packet::ping()).await.expect("sent");
        assert!(still_linked_after_a_silence(&state).await);
    }

    /// A phone has the whole time to answer the first thing we send it,
    /// however late in its first seconds that goes out. The one that does
    /// not answer shows the send was still inside them.
    #[tokio::test]
    async fn test_a_phone_first_sent_something_late_has_time_to_answer() {
        for answers in [true, false] {
            let (state, _t) = test_state();
            let (certs, _pt) = peer_cert_manager();
            pair(&state, &certs).await;
            let mut peer = link(&state, &certs).await;
            peer_says(&state, &mut peer).await;
            let window = crate::protocol::quiet_link::QUIET_AFTER;
            advance(window - std::time::Duration::from_secs(2)).await;
            let id = PEER_ID.to_string();
            let cm = &state.connection_manager;
            cm.send_packet(&id, &Packet::ping()).await.expect("sent");
            advance(std::time::Duration::from_secs(3)).await;
            if answers {
                peer_says(&state, &mut peer).await;
            }
            let linked = still_linked_after_a_silence(&state).await;
            assert_eq!(linked, answers, "answers: {answers}");
        }
    }

    /// A packet whose first part comes before an idle tick of the read and
    /// the rest after it is one packet, not a broken one.
    #[tokio::test]
    async fn test_an_idle_tick_does_not_cut_a_packet_in_two() {
        let (state, _t) = test_state();
        let (certs, _pt) = peer_cert_manager();
        let mut peer = link(&state, &certs).await;
        let packet = PacketSerializer::serialize(&Packet::ping()).expect("packet");
        let (first, rest) = packet.split_at(10);
        for (wait, part) in [(20, first), (15, rest)] {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            tokio::time::pause();
            tokio::time::advance(std::time::Duration::from_secs(wait)).await;
            tokio::time::resume();
            peer.write_all(part).await.expect("write");
            peer.flush().await.expect("flush");
        }
        // Not paired, so the packet is answered with "not paired".
        let mut lines = BufReader::new(&mut peer).lines();
        let wait = std::time::Duration::from_secs(5);
        let answer = tokio::time::timeout(wait, lines.next_line()).await;
        let answer = answer.expect("answered").expect("read").expect("a packet");
        assert!(answer.contains("kdeconnect.pair"), "{answer}");
    }

    #[tokio::test]
    async fn test_other_links_may_be_silent() {
        for who in [
            "spoke once",
            "answered",
            "answered the first",
            "is speaking",
            "not paired",
            "a laptop",
        ] {
            let (state, _t) = test_state();
            let (certs, _pt) = peer_cert_manager();
            if who != "not paired" {
                pair(&state, &certs).await;
            }
            let mut peer = link(&state, &certs).await;
            if who == "spoke once" {
                peer_send(&mut peer, &Packet::ping()).await;
            }
            if who == "answered the first" {
                let id = PEER_ID.to_string();
                let cm = &state.connection_manager;
                cm.send_packet(&id, &Packet::ping()).await.expect("sent");
                peer_says(&state, &mut peer).await;
                cm.send_packet(&id, &Packet::ping()).await.expect("sent");
            }
            if who == "answered" {
                let cm = &state.connection_manager;
                cm.send_packet(&PEER_ID.to_string(), &Packet::ping())
                    .await
                    .expect("sent");
                peer_send(&mut peer, &Packet::ping()).await;
            }
            if who == "is speaking" {
                peer.write_all(b"{\"id\":").await.expect("write");
                peer.flush().await.expect("flush");
            }
            if who == "a laptop" {
                let mut device = state
                    .registry
                    .get(&PEER_ID.to_string())
                    .await
                    .expect("known");
                device.device_type = crate::device::DeviceType::Laptop;
                state
                    .registry
                    .remove(&PEER_ID.to_string())
                    .await
                    .expect("removed");
                state.registry.add(device).await.expect("added");
            }
            assert!(still_linked_after_a_silence(&state).await, "{who}");
        }
    }

    /// An identity meant for a link that has been replaced must not go out
    /// on the new one, nor open it to other packets.
    #[tokio::test]
    async fn test_an_identity_goes_out_on_its_own_link_only() {
        let (state, _t) = test_state();
        let (peer_certs, _pt) = peer_cert_manager();
        let id = PEER_ID.to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = Arc::new(listener.expect("bind"));
        let addr = listener.local_addr().expect("addr");
        let _handler = spawn_handler(&state, &listener);
        let mut peer = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);
        pair(&state, &peer_certs).await;
        let cm = &state.connection_manager;
        let first = cm.get_generation(&id).await.expect("a link");

        let _second = spawn_handler(&state, &listener);
        let _redial = peer_connect(addr, peer_certs).await;
        let replaced = async {
            while cm.get_generation(&id).await == Some(first) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let wait = std::time::Duration::from_secs(5);
        tokio::time::timeout(wait, replaced)
            .await
            .expect("a redial");
        let hello = cm.get_identity().expect("identity");
        let hello = hello.to_tcp_packet().expect("packet");
        assert!(cm.send_identity(&id, first, &hello).await.is_err());
        let early = cm.send_packet(&id, &Packet::ping()).await;
        assert!(
            matches!(&early, Err(Error::ConnectionError(e)) if e.contains("still connecting")),
            "{early:?}"
        );
    }

    /// The next KDE Connect says little before the link is encrypted
    /// (kdeconnect-kde deviceinfo.h, toConnectionPacket), and the rest after.
    /// Nothing but the encrypted part is proof of who says it, so that is
    /// what counts, also when both are there.
    #[tokio::test]
    async fn test_what_a_device_says_encrypted_is_what_counts() {
        let short = serde_json::json!({
            "deviceId": PEER_ID, "deviceName": "Old name", "protocolVersion": 8,
            "targetDeviceId": OUR_ID, "targetProtocolVersion": 8,
        });
        let mut long = make_identity();
        long.device_name = "Old name".to_string();
        long.incoming_capabilities = vec!["kdeconnect.spoofed".to_string()];
        long.outgoing_capabilities = vec!["kdeconnect.spoofed".to_string()];
        let long = long.to_tcp_packet().expect("packet").body;
        for hello in [short, long] {
            let (state, _t) = test_state();
            let (peer_certs, _pt) = peer_cert_manager();
            let listener = Arc::new(
                tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind"),
            );
            let addr = listener.local_addr().expect("addr");
            let _handler = spawn_handler(&state, &listener);

            let hello = Packet::new("kdeconnect.identity".to_string(), hello);
            let mut peer = peer_say_hello(addr, peer_certs, &hello).await;
            let mut identity = make_identity();
            identity.device_type = "laptop".to_string();
            identity.incoming_capabilities = vec!["kdeconnect.ping".to_string()];
            identity.outgoing_capabilities = vec!["kdeconnect.battery".to_string()];
            peer_send(&mut peer, &identity.to_tcp_packet().expect("packet")).await;

            assert!(wait_lifecycle(&state, DeviceState::Connected).await);
            let id = PEER_ID.to_string();
            let device = state.registry.get(&id).await.expect("registered");
            assert_eq!(device.name, "Peer");
            assert_eq!(device.device_type, crate::device::DeviceType::Laptop);
            assert_eq!(device.incoming_capabilities, ["kdeconnect.ping"]);
            assert_eq!(device.outgoing_capabilities, ["kdeconnect.battery"]);
            let manager = &state.connection_manager;
            let recorded = manager.peer_incoming_capabilities(PEER_ID).await;
            assert_eq!(recorded.expect("recorded"), ["kdeconnect.ping"]);
        }
    }

    /// The generation that OWNS the link must tear lifecycle down when its
    /// exchange fails — the pre-fix arms disconnected without teardown and
    /// left a zombie Connected behind (this test fails on that code).
    #[tokio::test]
    async fn test_owned_exchange_failure_tears_down_lifecycle() {
        let (state, _t) = test_state();
        let (peer_certs, _pt) = peer_cert_manager();
        let listener = Arc::new(
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind"),
        );
        let addr = listener.local_addr().expect("addr");

        // gen1: full exchange → Connected → packet loop.
        let _h1 = spawn_handler(&state, &listener);
        let mut peer1 = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer1).await;
        assert!(
            wait_lifecycle(&state, DeviceState::Connected).await,
            "gen1 must reach Connected"
        );

        // gen2: same-cert redial — replaces the gen1 link (Android
        // LanLink.reset; no health precondition) — then fails the exchange
        // with a non-identity packet. gen2 owns the link.
        let _h2 = spawn_handler(&state, &listener);
        let mut peer2 = peer_connect(addr, peer_certs.clone()).await;
        peer_send(&mut peer2, &Packet::ping()).await;

        assert!(
            wait_lifecycle(&state, DeviceState::Disconnected).await,
            "the owning generation's exchange failure must mark the device Disconnected"
        );
        assert!(
            !state
                .connection_manager
                .is_connected(&PEER_ID.to_string())
                .await
        );
    }

    /// A generation replaced MID-exchange must touch nothing when its
    /// exchange dies: disconnect returns not-owned, and the replacement's
    /// Connected lifecycle stands (guard against an over-eager gate).
    #[tokio::test]
    async fn test_stale_exchange_failure_leaves_replacement_lifecycle_untouched() {
        let (state, _t) = test_state();
        let (peer_certs, _pt) = peer_cert_manager();
        let listener = Arc::new(
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind"),
        );
        let addr = listener.local_addr().expect("addr");

        // gen1 fully connected.
        let _h1 = spawn_handler(&state, &listener);
        let mut peer1 = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer1).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);
        let gen1 = state
            .connection_manager
            .get_generation(&PEER_ID.to_string())
            .await
            .expect("gen1");

        // gen2: redial, exchange left unfinished (peer2 stays silent). A
        // same-cert redial replaces a healthy link too (Android
        // LanLink.reset).
        let h2 = spawn_handler(&state, &listener);
        let peer2 = peer_connect(addr, peer_certs.clone()).await;
        let mut replaced = false;
        for _ in 0..75 {
            if state
                .connection_manager
                .get_generation(&PEER_ID.to_string())
                .await
                != Some(gen1)
            {
                replaced = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        assert!(replaced, "gen2 must replace gen1");

        // gen3: redial replaces gen2 mid-exchange; complete it.
        let _h3 = spawn_handler(&state, &listener);
        let mut peer3 = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer3).await;
        assert!(
            wait_lifecycle(&state, DeviceState::Connected).await,
            "gen3 must reach Connected"
        );

        // gen2's exchange read is still parked on its evicted stream (the
        // eviction shut only the write half; the task's in-flight read
        // holds the read half). The peer giving up on the replaced socket
        // EOFs it — as the phone does when its redial wins.
        drop(peer2);

        // gen2's failure arm: its disconnect is not-owned (gen3 holds the
        // slot), so it must have touched nothing.
        tokio::time::timeout(std::time::Duration::from_secs(5), h2)
            .await
            .expect("stale handler must finish")
            .expect("join");
        assert!(
            state
                .lifecycle
                .get_state(&PEER_ID.to_string())
                .await
                .is_ok_and(|s| s == DeviceState::Connected),
            "stale exchange failure must not clobber the replacement's lifecycle"
        );
        assert!(
            state
                .connection_manager
                .is_connected(&PEER_ID.to_string())
                .await
        );
    }

    /// Hostile-peer scenario: the peer completes the link, sends a PARTIAL
    /// JSON packet (a truncated pair request), and closes. The truncated
    /// bytes can never deserialize, so nothing is dispatched (pair state
    /// untouched) — the read path treats it as link death: Disconnected,
    /// connection slot freed, handler task ends, and the next dial gets a
    /// fresh link.
    #[tokio::test]
    async fn test_mid_packet_close_is_link_death_not_dispatch() {
        let (state, _t) = test_state();
        let (peer_certs, _pt) = peer_cert_manager();
        let listener = Arc::new(
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind"),
        );
        let addr = listener.local_addr().expect("addr");

        let handler = spawn_handler(&state, &listener);
        let mut peer = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);

        // Partial packet — a truncated pair request. If these bytes were
        // ever dispatched, the pairing handler would move to
        // RequestedByPeer.
        peer.write_all(b"{\"id\": 1, \"type\": \"kdeconnect.pair\", \"body\": {\"pair\": tr")
            .await
            .expect("write partial");
        peer.flush().await.expect("flush partial");
        drop(peer);

        assert!(
            wait_lifecycle(&state, DeviceState::Disconnected).await,
            "a mid-packet close must transition the device to Disconnected"
        );
        assert!(
            !state
                .connection_manager
                .is_connected(&PEER_ID.to_string())
                .await,
            "the dead link's slot must be freed"
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), handler)
            .await
            .expect("the handler must not hang on a mid-packet close")
            .expect("join");
        assert_eq!(
            state.pairing_handler.pair_state(&PEER_ID.to_string()).await,
            crate::protocol::pairing::PairState::NotPaired,
            "the truncated packet must not have been dispatched"
        );

        // The next dial gets a fresh, working link.
        let _h2 = spawn_handler(&state, &listener);
        let mut peer2 = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer2).await;
        assert!(
            wait_lifecycle(&state, DeviceState::Connected).await,
            "the redial after a mid-packet close must connect"
        );
    }

    /// Hostile-peer scenario, RST variant: same truncated-packet trick, but
    /// the peer aborts the socket (SO_LINGER=0 → RST on close). The read
    /// path sees a reset error instead of an EOF — same required outcome:
    /// link death, Disconnected, slot freed, no dispatch.
    #[tokio::test]
    async fn test_mid_packet_rst_is_link_death_not_dispatch() {
        let (state, _t) = test_state();
        let (peer_certs, _pt) = peer_cert_manager();
        let listener = Arc::new(
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind"),
        );
        let addr = listener.local_addr().expect("addr");

        let handler = spawn_handler(&state, &listener);
        let mut peer = peer_connect(addr, peer_certs.clone()).await;
        peer_complete_exchange(&mut peer).await;
        assert!(wait_lifecycle(&state, DeviceState::Connected).await);

        peer.write_all(b"{\"id\": 1, \"type\": \"kdeconnect.pair\", \"body\": {\"pair\": tr")
            .await
            .expect("write partial");
        peer.flush().await.expect("flush partial");
        // Abortive close: unread/queued data is discarded with a RST.
        let (tcp, _conn) = peer.get_ref();
        socket2::SockRef::from(tcp)
            .set_linger(Some(std::time::Duration::from_secs(0)))
            .expect("set linger");
        drop(peer);

        assert!(
            wait_lifecycle(&state, DeviceState::Disconnected).await,
            "a mid-packet RST must transition the device to Disconnected"
        );
        assert!(
            !state
                .connection_manager
                .is_connected(&PEER_ID.to_string())
                .await,
            "the reset link's slot must be freed"
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), handler)
            .await
            .expect("the handler must not hang on a mid-packet RST")
            .expect("join");
        assert_eq!(
            state.pairing_handler.pair_state(&PEER_ID.to_string()).await,
            crate::protocol::pairing::PairState::NotPaired,
            "the truncated packet must not have been dispatched"
        );
    }
}
