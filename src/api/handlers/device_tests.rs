//! Device API handler tests.
//!
//! Mechanical split from `device.rs` (the test module was 600+ lines and
//! pushed the handler file past the constitution's 900-line anti-example).
//! The pair/unpair family is the file's only coherent production-code
//! seam; moving tests out follows the same convention as
//! `src/protocol/pairing/{mod.rs,tests.rs}` and
//! `src/protocol/connection/{mod.rs,tests.rs}`.
//!
//! Zero behavior change — the helpers, the test bodies, and the imports
//! are byte-identical to the original module. Only the import of the
//! parent module's items is rewritten (sibling module, not child).
//!
//! F-1: a local unpair must tell a reachable peer (`{"pair": false}`),
//! like Android's PairingHandler.unpair() — and must still succeed when
//! the peer is unreachable.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use std::sync::Arc;

use axum::extract::{Path, State};

use crate::api::handlers::device::*;
use crate::app::AppState;
use crate::config::settings::AppSettings;
use crate::device::types::DeviceState;
use crate::device::{Device, DeviceType};
use crate::protocol::{CertificateManager, ConnectionManager};

pub(crate) const OUR_ID: &str = "clientaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub(crate) const PEER_ID: &str = "peeraaaaaaaaaaaaaaaaaaaaaaaaaaaa";

pub(crate) fn test_state() -> (Arc<AppState>, tempfile::TempDir) {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let settings = AppSettings::new_with_data_dir(temp_dir.path().to_path_buf());
    let state =
        Arc::new(AppState::new_without_input(settings).expect("Value expected to be present"));
    (state, temp_dir)
}

/// In-process TLS link: `state` connected (as OUR_ID) to a peer
/// connection manager holding the server side (as PEER_ID).
pub(crate) async fn connect_peer(
    state: &Arc<AppState>,
) -> (
    Arc<ConnectionManager>,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
) {
    let peer_temp = tempfile::TempDir::new().expect("Value expected to be present");
    let peer_certs = Arc::new(CertificateManager::new(peer_temp.path().to_path_buf()));
    peer_certs.init().expect("Value expected to be present");
    let peer_cm =
        Arc::new(ConnectionManager::new(peer_certs.clone()).expect("Value expected to be present"));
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

    let server_cm = peer_cm.clone();
    let server_handle = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .expect("Value expected to be present");
        server_cm
            .accept_test(OUR_ID.to_string(), stream)
            .await
            .expect("Value expected to be present");
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });

    state.connection_manager.set_device_identity(OUR_ID, "Us");
    state
        .connection_manager
        .connect(&PEER_ID.to_string(), addr)
        .await
        .expect("Value expected to be present");

    (peer_cm, server_handle, peer_temp)
}

/// The same, paired, and with the link ready at the peer's end.
pub(crate) async fn connect_paired_peer(
    state: &Arc<AppState>,
) -> (
    Arc<ConnectionManager>,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
) {
    let linked = connect_peer(state).await;
    crate::utils::test_support::pin_link(&state.connection_manager, PEER_ID).await;
    let paired = state.pairing_handler.paired_handle();
    let now = jiff::Timestamp::now();
    paired.write().await.insert(PEER_ID.to_string(), now);
    let us = OUR_ID.to_string();
    let connected = async {
        while !linked.0.is_connected(&us).await {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), connected)
        .await
        .expect("the peer never became connected");
    linked
}

#[tokio::test]
async fn test_list_devices_renders_live_link_as_connected() {
    let (state, _t) = test_state();
    let (_peer_cm, server_handle, _pt) = connect_peer(&state).await;
    state
        .registry
        .add_announced(crate::device::Device::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            8,
        ))
        .await
        .expect("Value expected to be present");

    let response = list_devices(
        State(state.clone()),
        axum::extract::Query(std::collections::HashMap::new()),
    )
    .await
    .expect("Value expected to be present");

    assert_eq!(response.0.data.devices.len(), 1);
    assert_eq!(response.0.data.devices[0].state, DeviceState::Connected);
    assert_eq!(
        state
            .registry
            .get(&PEER_ID.to_string())
            .await
            .expect("Value expected to be present")
            .state,
        DeviceState::Discovered,
        "render-time reconciliation must not mutate the registry"
    );
    server_handle.abort();
}

#[tokio::test]
async fn test_get_device_renders_dead_link_as_disconnected() {
    let (state, _t) = test_state();
    let mut device = crate::device::Device::new(
        PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::DeviceType::Phone,
        8,
    );
    device.state = DeviceState::Connected;
    state
        .registry
        .add_announced(device)
        .await
        .expect("Value expected to be present");

    let response = get_device(State(state.clone()), Path(PEER_ID.to_string()))
        .await
        .expect("Value expected to be present");

    assert_eq!(response.0.data.state, DeviceState::Disconnected);
    assert_eq!(
        state
            .registry
            .get(&PEER_ID.to_string())
            .await
            .expect("Value expected to be present")
            .state,
        DeviceState::Connected,
        "render-time reconciliation must not mutate the registry"
    );
}

async fn pair_locally(state: &Arc<AppState>, device_id: &str) {
    state
        .pairing_handler
        .receive_pair_request(&device_id.to_string(), Some(1_700_000_000))
        .await
        .expect("Value expected to be present");
    // Stage a synthetic peer cert so the cert-anchor gate (vk #1056)
    // lets the accept through. Production code paths stage via
    // receive_pair_request_with_cert; this helper is the unit-test
    // surface and the cert is generated in a throwaway cert dir.
    let cert_der = make_test_peer_cert_der(device_id);
    state
        .pairing_handler
        .set_pending_peer_cert(&device_id.to_string(), cert_der)
        .await;
    state
        .pairing_handler
        .accept_pairing(&device_id.to_string())
        .await
        .expect("Value expected to be present");
    assert!(
        state
            .pairing_handler
            .is_paired(&device_id.to_string())
            .await
    );
}

/// Generate a peer cert DER for `device_id` in a throwaway cert dir.
/// The cert is generated via the manager's existing
/// `generate_certificate` so the resulting PEM round-trips through
/// `store_peer_certificate` cleanly when the accept fires.
fn make_test_peer_cert_der(device_id: &str) -> Vec<u8> {
    let cm_for_cert = std::sync::Arc::new(crate::protocol::crypto::CertificateManager::new(
        tempfile::TempDir::new()
            .expect("Value expected to be present")
            .path()
            .to_path_buf(),
    ));
    let (cert_pem, _) = cm_for_cert
        .generate_certificate(device_id, "Peer")
        .expect("Value expected to be present");
    openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present")
}
#[tokio::test]
async fn test_unpair_connected_peer_sends_pair_false() {
    let (state, _t) = test_state();
    let (peer_cm, server_handle, _pt) = connect_peer(&state).await;
    pair_locally(&state, PEER_ID).await;

    let result = unpair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(result.is_ok(), "unpair should succeed: {:?}", result.err());
    assert!(
        !state.pairing_handler.is_paired(&PEER_ID.to_string()).await,
        "local pairing state must be cleared"
    );

    // The reachable peer must have been told: {"pair": false}.
    let packet = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        peer_cm.recv_packet(&OUR_ID.to_string()),
    )
    .await
    .expect("pair=false must arrive on the live link")
    .expect("Value expected to be present");
    assert!(packet.is_pair());
    assert_eq!(
        packet.body.get("pair").and_then(|v| v.as_bool()),
        Some(false),
        "peer must receive a pair=false notification"
    );
    // The link stays, to pair again over it (device.cpp:295-302).
    let connections = &state.connection_manager;
    assert!(connections.is_connected(&PEER_ID.to_string()).await);

    server_handle.abort();
}

/// One that hangs up while its unpairing waits for another step of the
/// pairing, or for files to be unmounted, has asked for it all the same.
#[tokio::test]
async fn test_unpair_waits_its_turn_and_is_finished_without_its_caller() {
    let (state, _t) = test_state();
    let peer = PEER_ID.to_string();
    pair_locally(&state, PEER_ID).await;
    let step = state.pairing_handler.one_step_at_a_time(&peer).await;
    let caller = tokio::spawn(unpair_device(State(state.clone()), Path(peer.clone())));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(state.pairing_handler.is_paired(&peer).await);
    caller.abort();
    let _ = caller.await;
    drop(step);
    for _ in 0..200 {
        if !state.pairing_handler.is_paired(&peer).await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("still paired");
}

#[tokio::test]
async fn test_unpair_unreachable_device_still_succeeds() {
    let (state, _t) = test_state();
    let device_id = "unreachableaaaaaaaaaaaaaaaaaaaaaa".to_string();
    pair_locally(&state, &device_id).await;
    assert!(
        !state.connection_manager.is_connected(&device_id).await,
        "fixture: device must not be connected"
    );

    let result = unpair_device(State(state.clone()), Path(device_id.clone())).await;
    assert!(
        result.is_ok(),
        "unpair of an unreachable device must succeed: {:?}",
        result.err()
    );
    assert!(!state.pairing_handler.is_paired(&device_id).await);
}

/// Android acceptPairing (PairingHandler.kt:176-189): the pairing
/// completes onSend success — over a live link the accept packet goes
/// out and we end paired.
#[tokio::test]
async fn test_pair_accept_sends_response_then_marks_paired() {
    let (state, _t) = test_state();
    let (peer_cm, server_handle, _pt) = connect_peer(&state).await;
    state
        .pairing_handler
        .receive_pair_request(&PEER_ID.to_string(), Some(1_700_000_000))
        .await
        .expect("Value expected to be present");

    let result = pair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(
        result.is_ok(),
        "pair accept should succeed: {:?}",
        result.err()
    );
    assert!(
        state.pairing_handler.is_paired(&PEER_ID.to_string()).await,
        "a successful send completes the pairing"
    );

    // The peer must have received the accept BEFORE we marked paired.
    let packet = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        peer_cm.recv_packet(&OUR_ID.to_string()),
    )
    .await
    .expect("pair=true must arrive on the live link")
    .expect("Value expected to be present");
    assert!(packet.is_pair());
    assert_eq!(
        packet.body.get("pair").and_then(|v| v.as_bool()),
        Some(true)
    );

    server_handle.abort();
}

/// A phone never takes every type the plugins offer it. A type it does not
/// take is skipped: counting it as a lost packet sent the whole set three
/// times, and the phone answered each request three times over.
#[tokio::test]
async fn test_a_type_the_phone_does_not_take_does_not_repeat_the_rest() {
    let (state, _t) = test_state();
    state.initialize().await.unwrap();
    let (peer_cm, _server_handle, _pt) = connect_peer(&state).await;
    let peer = PEER_ID.to_string();
    crate::utils::test_support::pin_link(&state.connection_manager, &peer).await;
    state
        .pairing_handler
        .paired_handle()
        .write()
        .await
        .insert(peer.clone(), jiff::Timestamp::now());
    let taken = [
        "kdeconnect.sms.request_conversations",
        "kdeconnect.contacts.request_all_uids_timestamps",
    ];
    state
        .connection_manager
        .record_peer_capabilities(&peer, &taken.map(String::from), &["kdeconnect.ping".into()])
        .await;

    crate::services::plugin_init::send_plugin_init_packets(&state, &peer).await;
    // Everything above is on the link by now; this marks the end of it.
    let last = crate::protocol::types::Packet::pair_response(true);
    let sent = state.connection_manager.send_packet(&peer, &last).await;
    sent.unwrap();

    let mut got = Vec::new();
    loop {
        let packet = peer_cm.recv_packet(&OUR_ID.to_string()).await.unwrap();
        if packet.is_pair() {
            break;
        }
        got.push(packet.packet_type);
    }
    got.sort();
    let mut once = taken.to_vec();
    once.sort();
    assert_eq!(got, once);
}

/// late-pairing plugin init: when pairing COMPLETES on an established connection, plugins
/// must get their connect-time advertisement out (runcommand's command
/// list, …) — the orchestrator/listener notify fires only for devices
/// that were ALREADY paired at connect time, so a phone-initiated pair
/// the user accepts here is the only chance until reconnect.
#[tokio::test]
async fn test_pair_accept_sends_plugin_init_packets() {
    let (state, _t) = test_state();
    state
        .initialize()
        .await
        .expect("Value expected to be present");
    let (peer_cm, server_handle, _pt) = connect_peer(&state).await;
    state
        .pairing_handler
        .receive_pair_request(&PEER_ID.to_string(), Some(1_700_000_000))
        .await
        .expect("Value expected to be present");

    let result = pair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(
        result.is_ok(),
        "pair accept should succeed: {:?}",
        result.err()
    );

    // First packet on the link is the pair accept…
    let packet = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        peer_cm.recv_packet(&OUR_ID.to_string()),
    )
    .await
    .expect("pair=true must arrive on the live link")
    .expect("Value expected to be present");
    assert!(packet.is_pair());

    // …then plugin init advertisements (on_connected fires on every
    // connect-and-paired path). Several plugins advertise; read until
    // runcommand's shows up. A single generous deadline instead of
    // per-window timeouts: the old 8×5s loop bailed on the FIRST empty
    // window, and under full-suite parallel load a packet can take >5s
    // to traverse the link (flaky ~1/8 in CI before the change).
    // Drain until the deadline; only a link error
    // stops the wait early.
    let mut saw_runcommand = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(
            deadline - tokio::time::Instant::now(),
            peer_cm.recv_packet(&OUR_ID.to_string()),
        )
        .await
        {
            Ok(Ok(pkt)) if pkt.packet_type == "kdeconnect.runcommand" => {
                saw_runcommand = true;
                break;
            }
            Ok(Ok(_)) => continue,
            Ok(Err(_)) => break,
            Err(_) => break,
        }
    }
    assert!(
        saw_runcommand,
        "plugin init packets must follow a completed pairing"
    );

    server_handle.abort();
}

/// daemon-initiated pairing SAS: a DAEMON-initiated pairing must surface the SAS too — the
/// initiate branch stages the peer cert, so get_verification_key has a
/// peer pubkey and get_device returns the key while the request is
/// pending (previously None; the phone showed the SAS, we couldn't).
#[tokio::test]
async fn test_pair_initiate_surfaces_verification_key() {
    let (state, _t) = test_state();
    // get_verification_key reads the fixed own.crt identity — the test
    // state only has the id-keyed cert from connect_peer.
    state
        .cert_manager
        .ensure_own_certificate(OUR_ID, "Us")
        .expect("Value expected to be present");
    let (_peer_cm, server_handle, _pt) = connect_peer(&state).await;

    let result = pair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(
        result.is_ok(),
        "pair initiate should succeed: {:?}",
        result.err()
    );

    let key = state
        .pairing_handler
        .get_verification_key(&PEER_ID.to_string())
        .await
        .expect("Value expected to be present");
    assert!(
        key.as_ref().is_some_and(|k| k.len() == 8
            && k.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())),
        "a pending daemon-initiated pairing must surface an 8-char uppercase-hex SAS, got {key:?}"
    );

    // And it reaches the API surface via get_device.
    state
        .registry
        .add_announced(crate::device::Device::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            8,
        ))
        .await
        .expect("Value expected to be present");
    let device = get_device(State(state.clone()), Path(PEER_ID.to_string()))
        .await
        .expect("Value expected to be present");
    assert_eq!(device.0.data.verification_key, key);

    server_handle.abort();
}

/// The failure leg: Android's onSend failure leaves BOTH sides unpaired.
/// An unreachable peer must not leave us paired while the peer isn't.
#[tokio::test]
async fn test_pair_accept_unreachable_peer_does_not_mark_paired() {
    let (state, _t) = test_state();
    let (_peer_cm, server_handle, _pt) = connect_peer(&state).await;
    let device = Device::new(PEER_ID.to_string(), "Phone".into(), DeviceType::Phone, 8);
    state.registry.add_announced(device).await.expect("device");
    state
        .pairing_handler
        .receive_pair_request(&PEER_ID.to_string(), Some(1_700_000_000))
        .await
        .expect("Value expected to be present");

    // Drop the link so the accept packet cannot be sent.
    let generation = state
        .connection_manager
        .get_generation(&PEER_ID.to_string())
        .await
        .expect("Value expected to be present");
    state
        .connection_manager
        .disconnect(&PEER_ID.to_string(), generation)
        .await
        .expect("Value expected to be present");

    let result = pair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(
        result.is_err(),
        "accept with an unreachable peer must fail (Android: pairingFailed)"
    );
    assert!(
        !state.pairing_handler.is_paired(&PEER_ID.to_string()).await,
        "a failed send must not leave us paired while the peer isn't"
    );
    assert!(
        !state
            .pairing_handler
            .has_incoming_request(&PEER_ID.to_string())
            .await,
        "the pending request must be cleared (Android: state NotPaired)"
    );

    server_handle.abort();
}

/// The next KDE Connect hangs up on a connection that does not say which
/// device it is for.
#[tokio::test]
async fn test_connecting_by_address_says_which_device_it_is_for() {
    use tokio::io::AsyncBufReadExt;
    let (state, _t) = test_state();
    let kind = crate::device::DeviceType::Phone;
    let known = crate::device::Device::new(PEER_ID.to_string(), "Peer".to_string(), kind, 7);
    state.registry.add(known).await.expect("added");
    state.connection_manager.set_device_identity(OUR_ID, "Us");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address").to_string();
    let peer = tokio::spawn(async move {
        let (link, _) = listener.accept().await.expect("dialed");
        let mut hello = String::new();
        let mut link = tokio::io::BufReader::new(link);
        link.read_line(&mut hello).await.expect("a hello");
        serde_json::from_str::<serde_json::Value>(&hello).expect("JSON")
    });
    let body = crate::api::extractors::ApiJson(serde_json::json!({ "address": address }));
    let result = connect_device(State(state), Path(PEER_ID.to_string()), body).await;
    assert!(result.is_err(), "it hung up");
    assert!(peer.is_finished(), "dialed");
    let hello = peer.await.expect("peer");
    assert_eq!(hello["body"]["targetDeviceId"], PEER_ID);
    assert_eq!(hello["body"]["targetProtocolVersion"], 7);
}

/// disconnect_device against a REPLACED connection: the handler owns the
/// current generation, so teardown must run (Disconnected lifecycle, link
/// gone). The not-owned branch (disconnect returning false) is reachable
/// only inside the get_generation→disconnect race window and is covered
/// by the manager-level ownership tests.
#[tokio::test]
async fn test_disconnect_device_after_replacement_tears_down_current_link() {
    let (state, _t) = test_state();
    let (_peer1, server1, _pt1) = connect_peer(&state).await;
    // Same-cert redial: a second link replaces the first (new generation).
    let (_peer2, server2, _pt2) = connect_peer(&state).await;
    assert!(
        state
            .connection_manager
            .is_connected(&PEER_ID.to_string())
            .await
    );

    // Mark Connected, as the packet-loop path would have.
    let identity = crate::protocol::types::Identity::new(
        PEER_ID.to_string(),
        "Peer".to_string(),
        crate::device::types::DeviceType::Phone,
        vec![],
        vec![],
    );
    state
        .lifecycle
        .ensure_and_transition(&PEER_ID.to_string(), &identity, DeviceState::Connected)
        .await
        .expect("Value expected to be present");

    let result = disconnect_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(
        result.is_ok(),
        "disconnect should succeed: {:?}",
        result.err()
    );
    assert!(
        !state
            .connection_manager
            .is_connected(&PEER_ID.to_string())
            .await,
        "the current link must be torn down"
    );
    assert!(
        state
            .lifecycle
            .get_state(&PEER_ID.to_string())
            .await
            .is_ok_and(|s| s == DeviceState::Disconnected),
        "owning the disconnect must mark the device Disconnected"
    );

    server1.abort();
    server2.abort();
}

/// Unpairing a device keeps its plugin switches, as KDE Connect does
/// (`KdeConnectConfig::removeTrustedDevice` removes the trust and leaves
/// the device's config files): a phone paired again comes back with the
/// plugins it had. Removing the device is what drops them.
#[tokio::test]
async fn test_unpair_keeps_the_device_plugin_switches() {
    use crate::plugins::SwitchSource;
    let (state, temp) = test_state();
    state
        .plugin_switches
        .set(PEER_ID, "battery", false)
        .await
        .expect("Value expected to be present");
    pair_locally(&state, PEER_ID).await;

    let result = unpair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(result.is_ok(), "unpair must succeed: {:?}", result.err());

    assert_eq!(
        state.plugin_switches.state("battery", PEER_ID),
        (false, SwitchSource::Device),
        "the unpaired device keeps its switch"
    );
    let on_disk: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("plugin-settings.json"))
            .expect("Value expected to be present"),
    )
    .expect("Value expected to be present");
    assert_eq!(on_disk, serde_json::json!({PEER_ID: {"battery": false}}));
}

/// Removing a device that was never paired drops its switches too.
#[tokio::test]
async fn test_delete_of_a_never_paired_device_forgets_its_switches() {
    use crate::plugins::SwitchSource;
    let (state, _temp) = test_state();
    battery_off_for_a_known_peer(&state).await;

    let result = delete_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(result.is_ok(), "delete must succeed: {:?}", result.err());

    assert_eq!(
        state.plugin_switches.source("battery", PEER_ID),
        SwitchSource::Default,
        "a never-paired device's switch is dropped by delete"
    );
}

/// A DELETE whose client goes away mid-removal still removes the device
/// all the way, switches included. The caller is dropped while the
/// removal waits on the device's switch lock: the device record is gone
/// and the switch drop has not run. Cut off there, a device seen again
/// would come back with the removed device's plugins.
#[tokio::test]
async fn test_delete_whose_caller_goes_away_still_forgets_the_switches() {
    use crate::plugins::SwitchSource;
    let (state, _temp) = test_state();
    battery_off_for_a_known_peer(&state).await;
    let held = state.plugin_switches.begin_transition(PEER_ID).await;

    let caller = tokio::spawn({
        let state = state.clone();
        async move { delete_device(State(state), Path(PEER_ID.to_string())).await }
    });
    wait_for_lock_users(&state, 2).await;
    caller.abort();
    assert!(
        caller
            .await
            .expect_err("the caller was dropped")
            .is_cancelled(),
        "the caller was cancelled mid-removal"
    );
    drop(held);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.plugin_switches.state("battery", PEER_ID).1 != SwitchSource::Default {
        assert!(
            std::time::Instant::now() < deadline,
            "the removed device's switches were never forgotten"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!state.registry.contains(&PEER_ID.to_string()).await);
}

/// Battery turned off for `PEER_ID`, and `PEER_ID` in the registry.
async fn battery_off_for_a_known_peer(state: &Arc<AppState>) {
    state
        .plugin_switches
        .set(PEER_ID, "battery", false)
        .await
        .expect("set");
    state
        .registry
        .add(crate::device::Device::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            8,
        ))
        .await
        .expect("add");
}

/// Wait until `PEER_ID`'s switch lock has `users` holders and waiters.
async fn wait_for_lock_users(state: &Arc<AppState>, users: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.plugin_switches.transition_lock_users(PEER_ID) < users {
        assert!(
            std::time::Instant::now() < deadline,
            "the delete never reached the switch drop"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Removing a device is a switch change: while another one holds the
/// device's switch lock (a PUT running a plugin's hooks), the drop of its
/// switches waits for it instead of landing in the middle.
#[tokio::test]
async fn test_delete_waits_for_a_switch_change_in_flight() {
    use crate::plugins::SwitchSource;
    let (state, _temp) = test_state();
    battery_off_for_a_known_peer(&state).await;

    let guard = state.plugin_switches.begin_transition(PEER_ID).await;
    let delete = tokio::spawn({
        let state = state.clone();
        async move { delete_device(State(state), Path(PEER_ID.to_string())).await }
    });
    // The guard here is one user of the lock, the delete's switch drop
    // the second.
    wait_for_lock_users(&state, 2).await;
    assert_eq!(
        state.plugin_switches.state("battery", PEER_ID).1,
        SwitchSource::Device,
        "the switches are not dropped while another change holds the lock"
    );
    drop(guard);
    assert!(delete.await.expect("join").is_ok());
    assert_eq!(
        state.plugin_switches.state("battery", PEER_ID).1,
        SwitchSource::Default,
        "dropped once the lock is free"
    );
}

/// Removing a paired device (`DELETE /api/v1/devices/{id}`) drops its
/// plugin switches with the device record: in memory, on disk, and only
/// for that device.
#[tokio::test]
async fn test_delete_device_forgets_the_device_plugin_switches() {
    use crate::plugins::SwitchSource;
    const OTHER: &str = "other-phone-aaaaaaaaaaaaaaaaaaaaaa";
    let (state, temp) = test_state();
    state
        .plugin_switches
        .set(PEER_ID, "battery", false)
        .await
        .expect("Value expected to be present");
    state
        .plugin_switches
        .set(OTHER, "battery", false)
        .await
        .expect("Value expected to be present");
    pair_locally(&state, PEER_ID).await;
    state
        .registry
        .add(crate::device::Device::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::DeviceType::Phone,
            8,
        ))
        .await
        .expect("Value expected to be present");

    let result = delete_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(result.is_ok(), "delete must succeed: {:?}", result.err());

    assert!(
        state.plugin_switches.is_enabled("battery", PEER_ID),
        "the removed device is back on the defaults"
    );
    assert_eq!(
        state.plugin_switches.source("battery", PEER_ID),
        SwitchSource::Default
    );
    assert!(
        !state.plugin_switches.is_enabled("battery", OTHER),
        "another device keeps its switches"
    );
    let on_disk: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("plugin-settings.json"))
            .expect("Value expected to be present"),
    )
    .expect("Value expected to be present");
    assert_eq!(on_disk, serde_json::json!({OTHER: {"battery": false}}));
}

/// Audit §C, R5: the forced path. Unpair is a trust-boundary
/// teardown — the registry-level guard stands down
/// `notify_disconnected` while a live generation exists for the
/// device, and an unpair leaves the link up: it has to reach the
/// plugins past that guard.
#[tokio::test]
async fn test_unpair_teardown_runs_even_while_connected() {
    let (state, _t) = test_state();
    pair_locally(&state, PEER_ID).await;
    // Mark a live generation WITHOUT the real TLS pair — the
    // registry guard reads `get_generation`.
    state
        .connection_manager
        .mark_generation_for_test(PEER_ID, 7);

    // Recording mock plugin: the assertion target. It records
    // every device_id on_disconnected fires for; nothing else
    // depends on it.
    let recorder = Arc::new(UnpairRecorderPlugin::new());
    state
        .plugin_registry
        .register(recorder.clone() as Arc<dyn crate::plugins::Plugin>)
        .await;

    let result = unpair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(result.is_ok(), "unpair must succeed: {:?}", result.err());

    // Trust-boundary teardown MUST have run, with the link still up.
    let disconnected = recorder.disconnected_for_test().await;
    assert_eq!(
        disconnected,
        vec![PEER_ID.to_string()],
        "recording plugin saw no on_disconnected during unpair of a connected device; the registry-level guard skipped the trust-boundary teardown"
    );
}

/// Recording mock plugin for R5. Async `on_disconnected` to match
/// the real `Plugin` trait shape.
struct UnpairRecorderPlugin {
    disconnected: tokio::sync::Mutex<Vec<String>>,
}

impl UnpairRecorderPlugin {
    fn new() -> Self {
        Self {
            disconnected: tokio::sync::Mutex::new(Vec::new()),
        }
    }

    async fn disconnected_for_test(&self) -> Vec<String> {
        self.disconnected.lock().await.clone()
    }
}

#[async_trait::async_trait]
impl crate::plugins::Plugin for UnpairRecorderPlugin {
    fn name(&self) -> &str {
        "unpair-recorder-test"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![]
    }

    async fn handle_packet(
        &self,
        _device_id: &str,
        _packet: crate::protocol::types::Packet,
    ) -> crate::utils::errors::Result<Option<Vec<crate::protocol::types::Packet>>> {
        Ok(None)
    }

    async fn on_disconnected(&self, device_id: &str) {
        self.disconnected.lock().await.push(device_id.to_string());
    }
}

/// Deleting a connected device takes what it sent with it, as unpairing does.
#[tokio::test]
async fn test_delete_of_a_connected_device_tells_the_plugins() {
    let (state, _t) = test_state();
    let (_peer_cm, server_handle, _pt) = connect_peer(&state).await;
    state
        .registry
        .add_announced(crate::device::Device::new(
            PEER_ID.to_string(),
            "Peer".to_string(),
            crate::device::types::DeviceType::Phone,
            8,
        ))
        .await
        .expect("device");
    let recorder = Arc::new(UnpairRecorderPlugin::new());
    state.plugin_registry.register(recorder.clone()).await;

    let result = delete_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.0));
    assert_eq!(recorder.disconnected_for_test().await, vec![PEER_ID]);
    server_handle.abort();
}

/// The yes goes out before the pairing is stored here. When storing it
/// fails, the phone is told that it is not paired after all.
#[tokio::test]
async fn test_pair_accept_that_fails_after_the_yes_takes_it_back() {
    let (state, _t) = test_state();
    let (peer_cm, server_handle, _pt) = connect_peer(&state).await;
    state
        .pairing_handler
        .receive_pair_request(&PEER_ID.to_string(), Some(1_700_000_000))
        .await
        .expect("request");
    // Another certificate is pinned for this id: the accept will refuse.
    state
        .cert_manager
        .store_peer_certificate(PEER_ID, &make_test_peer_cert_der(PEER_ID))
        .expect("pin");

    let result = pair_device(State(state.clone()), Path(PEER_ID.to_string())).await;
    assert!(result.is_err(), "the accept was expected to fail");
    assert!(!state.pairing_handler.is_paired(&PEER_ID.to_string()).await);
    for expected in [true, false] {
        let packet = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            peer_cm.recv_packet(&OUR_ID.to_string()),
        )
        .await
        .unwrap_or_else(|_| panic!("pair={expected} never arrived"))
        .expect("packet");
        assert_eq!(packet.body["pair"], expected);
    }
    server_handle.abort();
}

/// Two accepts of one request: the one that comes second fails, and must
/// not undo the pairing the first one made.
#[tokio::test]
async fn test_a_second_accept_does_not_undo_the_first() {
    let (state, _t) = test_state();
    let (peer_cm, server_handle, _pt) = connect_peer(&state).await;
    let peer = PEER_ID.to_string();
    state
        .pairing_handler
        .receive_pair_request(&peer, Some(1_700_000_000))
        .await
        .expect("request");
    let first = pair_device(State(state.clone()), Path(peer.clone())).await;
    assert!(first.is_ok(), "{:?}", first.err().map(|e| e.0));

    let late = crate::Error::NoPendingPairRequest(peer.clone());
    crate::services::pairing::take_back_the_yes(&state, &peer, &late).await;
    state
        .connection_manager
        .send_packet(&peer, &crate::protocol::types::Packet::ping())
        .await
        .expect("ping");
    loop {
        let packet = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            peer_cm.recv_packet(&OUR_ID.to_string()),
        )
        .await
        .expect("the ping must arrive")
        .expect("packet");
        if packet.packet_type == "kdeconnect.ping" {
            break;
        }
        assert_ne!(packet.body["pair"], false, "the pairing was taken back");
    }
    server_handle.abort();
}

/// The client hangs up after the phone was sent the yes: the pairing is
/// still finished here.
#[tokio::test]
async fn test_an_accept_whose_caller_goes_away_still_pairs() {
    let (state, _t) = test_state();
    let (peer_cm, server_handle, _pt) = connect_peer(&state).await;
    let peer = PEER_ID.to_string();
    state
        .pairing_handler
        .receive_pair_request(&peer, Some(1_700_000_000))
        .await
        .expect("request");

    let held = state.pairing_handler.hold_accepts().await;
    let caller = tokio::spawn(pair_device(State(state.clone()), Path(peer.clone())));
    let yes = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        peer_cm.recv_packet(&OUR_ID.to_string()),
    )
    .await
    .expect("the yes must arrive")
    .expect("packet");
    assert_eq!(yes.body["pair"], true);
    caller.abort();
    assert!(caller.await.expect_err("dropped").is_cancelled());
    drop(held);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !state.pairing_handler.is_paired(&peer).await {
        assert!(
            std::time::Instant::now() < deadline,
            "the phone is paired and we are not"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    server_handle.abort();
}

/// Two clicks on Accept: the phone gets one yes. Android takes a second for
/// a new request and drops the pairing it has.
#[tokio::test]
async fn test_two_accepts_at_once_send_one_yes() {
    let (state, _t) = test_state();
    let (peer_cm, server_handle, _pt) = connect_peer(&state).await;
    let peer = PEER_ID.to_string();
    state
        .pairing_handler
        .receive_pair_request(&peer, Some(1_700_000_000))
        .await
        .expect("request");

    // Neither accept can finish until both have gone as far as they can.
    let held = state.pairing_handler.hold_accepts().await;
    let accept = || tokio::spawn(pair_device(State(state.clone()), Path(peer.clone())));
    let (first, second) = (accept(), accept());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    drop(held);
    let (first, second) = (first.await.expect("task"), second.await.expect("task"));
    assert!(first.is_ok() != second.is_ok(), "one accept, one refusal");
    assert!(state.pairing_handler.is_paired(&peer).await);

    state
        .connection_manager
        .send_packet(&peer, &crate::protocol::types::Packet::ping())
        .await
        .expect("ping");
    let mut answers = Vec::new();
    loop {
        let packet = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            peer_cm.recv_packet(&OUR_ID.to_string()),
        )
        .await
        .expect("the ping must arrive")
        .expect("packet");
        if packet.packet_type == "kdeconnect.ping" {
            break;
        }
        if packet.is_pair() {
            answers.push(packet.body["pair"].clone());
        }
    }
    assert_eq!(answers, [true]);
    server_handle.abort();
}

/// What `DELETE /api/v1/devices/{device_id}` can answer is in the spec,
/// the API's contract: 400 for an id that is not one, 500 for a removal
/// that stopped partway.
#[test]
fn test_delete_device_spec_lists_its_400_and_500() {
    use utoipa::OpenApi;
    let spec = serde_json::to_value(crate::api::openapi::ApiDoc::openapi()).unwrap();
    let responses = &spec["paths"]["/api/v1/devices/{device_id}"]["delete"]["responses"];
    for code in ["400", "500"] {
        assert_eq!(
            responses[code]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ApiError",
            "{code}: {responses}"
        );
    }
}

/// Unpairing says no to the device, which ends a request that was waiting.
#[tokio::test]
async fn test_unpair_ends_a_waiting_request() {
    let (state, _t) = test_state();
    let peer = PEER_ID.to_string();
    let device = Device::new(PEER_ID.to_string(), "Phone".into(), DeviceType::Phone, 8);
    state.registry.add_announced(device).await.expect("device");
    state
        .pairing_handler
        .receive_pair_request(&peer, Some(1_700_000_000))
        .await
        .expect("request");
    let unpaired = unpair_device(State(state.clone()), Path(peer.clone())).await;
    assert!(unpaired.is_ok());
    assert!(!state.pairing_handler.has_incoming_request(&peer).await);
    let again = cancel_pairing(State(state.clone()), Path(peer)).await;
    assert_eq!(again.expect_err("none left").0, 409);
}

/// The key is the one shown while pairing, kept until the device is
/// unpaired; the fingerprints are those of the two certificates.
#[tokio::test]
async fn test_the_encryption_of_a_paired_device() {
    let (state, _t) = test_state();
    state
        .cert_manager
        .ensure_own_certificate(OUR_ID, "Us")
        .expect("certificate");
    let (_peer_cm, server_handle, _pt) = connect_peer(&state).await;
    let peer = PEER_ID.to_string();
    let device = crate::device::Device::new(
        peer.clone(),
        "Peer".into(),
        crate::device::DeviceType::Phone,
        8,
    );
    state.registry.add_announced(device).await.expect("device");
    let ask = || get_device_encryption(State(state.clone()), Path(peer.clone()));
    assert_eq!(ask().await.expect_err("not paired").0, 409);

    let theirs = state.connection_manager.get_peer_certificate(&peer).await;
    let theirs = theirs.expect("linked");
    let now = jiff::Timestamp::now().as_second();
    state
        .pairing_handler
        .receive_pair_request_with_cert(&peer, Some(now), Some(theirs.clone()))
        .await
        .expect("request");
    let key = state.pairing_handler.get_verification_key(&peer).await;
    let key = key.expect("readable");
    assert!(key.is_some());
    assert!(pair_device(State(state.clone()), Path(peer.clone()))
        .await
        .is_ok());

    let info = ask().await.expect("paired").0.data;
    assert_eq!(info.verification_key, key);
    assert_eq!(info.protocol_version, 8);
    let (own, _) = state.cert_manager.load_own_certificate().expect("own");
    let own = crate::protocol::crypto::pem_to_der(&own).expect("der");
    let fingerprint = |der: &[u8]| CertificateManager::compute_fingerprint(der).expect("sum");
    assert_eq!(info.own_fingerprint, fingerprint(&own));
    assert_eq!(info.device_fingerprint, fingerprint(&theirs));

    state.pairing_handler.unpair(&peer).await.expect("unpaired");
    assert_eq!(state.cert_manager.pairing_key(PEER_ID), None);
    server_handle.abort();
}
