use super::*;
use crate::utils::test_support::{bypasses_readonly_dir, set_dir_mode};

fn setup() -> (PairingHandler, tempfile::TempDir) {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager);
    (handler, temp_dir)
}

#[tokio::test]
async fn test_initiate_pairing() {
    let (handler, _temp) = setup();
    assert!(
        !handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(
        handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert_eq!(
        handler
            .pair_state(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::Requested
    );
}

#[tokio::test]
async fn test_accept_pairing() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;

    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(
        handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        !handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert_eq!(
        handler
            .pair_state(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::Paired
    );
}

#[tokio::test]
async fn test_reject_pairing() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    handler
        .reject_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(
        !handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        !handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert_eq!(
        handler
            .pair_state(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::NotPaired
    );
}

#[tokio::test]
async fn test_accept_without_pending_returns_error() {
    let (handler, _temp) = setup();
    let result = handler.accept_pairing(&"nonexistent".to_string()).await;
    assert!(result.is_err());
    assert!(!handler.is_paired(&"nonexistent".to_string()).await);
}

#[tokio::test]
async fn test_reject_nonexistent_request() {
    let (handler, _temp) = setup();
    let result = handler.reject_pairing(&"nonexistent".to_string()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_duplicate_pairing_initiation() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let result = handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;
    assert!(result.is_ok());
}

// Pairing-layer self-guard tests. This is defense-in-depth BEHIND three
// existing connection-layer self-guards (landed 2026-07-29):
// `protocol/discovery.rs:185-186` (ignore our own broadcasts),
// `services/connection_orchestrator.rs:207-219` (never dial our own
// identity), `protocol/connection/inbound.rs:93-101` (reject an incoming
// connection claiming our id). Those stop a live remote peer from ever
// reaching pairing code; none of them touch `paired.json`, which only this
// module writes — see the `own_device_id` field doc in mod.rs. Don't read
// the tests below as "nothing was guarded before this" — they cover the
// layer that's actually new.
//
// `with_own_device_id` lets a test configure the id before construction;
// `setup_with_own_id` builds a handler with it set. The three refuse_*
// tests below cover the paths that can originate pairing state: an
// outbound request we initiate, an inbound request a peer sends us, and
// the no-pending-request-required force-accept.
// `test_initiate_pairing_allows_non_own_device_id` is the control — it
// pins the guard to "refuses self", not "refuses everything" (a predicate
// of `own_device_id.is_some()` would pass the three refuse_* tests too).
fn setup_with_own_id(own_id: &str) -> (PairingHandler, tempfile::TempDir) {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager).with_own_device_id(own_id.to_string());
    (handler, temp_dir)
}

#[tokio::test]
async fn test_initiate_pairing_refuses_own_device_id() {
    let (handler, _temp) = setup_with_own_id("self-device-id-aaaaaaaaaaaaaaaa");

    let result = handler
        .initiate_pairing(&"self-device-id-aaaaaaaaaaaaaaaa".to_string())
        .await;

    assert!(result.is_err());
    assert!(
        !handler
            .has_pending_request(&"self-device-id-aaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_receive_pair_request_refuses_own_device_id() {
    let (handler, _temp) = setup_with_own_id("self-device-id-aaaaaaaaaaaaaaaa");

    let result = handler
        .receive_pair_request(
            &"self-device-id-aaaaaaaaaaaaaaaa".to_string(),
            Some(jiff::Timestamp::now().as_second()),
        )
        .await;

    assert!(result.is_err());
    assert_eq!(
        handler
            .pair_state(&"self-device-id-aaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::NotPaired
    );
}

#[tokio::test]
async fn test_force_accept_pairing_refuses_own_device_id() {
    let (handler, _temp) = setup_with_own_id("self-device-id-aaaaaaaaaaaaaaaa");

    let result = handler
        .force_accept_pairing(&"self-device-id-aaaaaaaaaaaaaaaa".to_string())
        .await;

    assert!(result.is_err());
    assert!(
        !handler
            .is_paired(&"self-device-id-aaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

// Control for the three refuse_* tests above (self-pairing review,
// Important-2): with an own id configured, pairing with a DIFFERENT id —
// the configuration production always runs in — must still succeed. A
// predicate as broad as `own_device_id.is_some()` refuses every peer once
// `set_own_device_id` fires and would still pass all three refuse_* tests;
// only this one catches it.
#[tokio::test]
async fn test_initiate_pairing_allows_non_own_device_id() {
    let (handler, _temp) = setup_with_own_id("self-device-id-aaaaaaaaaaaaaaaa");

    let result = handler
        .initiate_pairing(&"peer-device-id-bbbbbbbbbbbbbbbb".to_string())
        .await;

    assert!(result.is_ok());
    assert_eq!(
        handler
            .pair_state(&"peer-device-id-bbbbbbbbbbbbbbbb".to_string())
            .await,
        PairState::Requested
    );
}

// Self-pairing review, Important-1: `load_from_disk` (called from
// bootstrap.rs, strictly before `Daemon::load_identity` sets the own id)
// is a fourth path into `paired` that the three guards above cannot cover
// — the id isn't known yet when it runs. `set_own_device_id` prunes any
// matching entry once the id becomes known; this reproduces the exact
// on-disk shape a stale/restored/rolled-back `paired.json` would have.
#[tokio::test]
async fn test_set_own_device_id_prunes_self_entry_loaded_from_disk() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let path = temp_dir.path().join("paired.json");

    // Seed paired.json with an entry keyed to what will become our own id.
    // No own id is set on this handler, so the pairing completes exactly
    // like any other — this is what a build predating the guard, a
    // restored backup, or a rollback would have written.
    let seeding_handler = PairingHandler::new(cert_manager.clone()).with_persistence(path.clone());
    seeding_handler
        .initiate_pairing(&"future-self-id-aaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&seeding_handler, "future-self-id-aaaaaaaaaaaaaaaaaaaaa").await;
    seeding_handler
        .accept_pairing(&"future-self-id-aaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    // Fresh handler + load_from_disk stands in for bootstrap.rs's
    // load_persisted_data, which runs before the own id is known.
    let handler = PairingHandler::new(cert_manager).with_persistence(path.clone());
    handler
        .load_from_disk()
        .await
        .expect("Value expected to be present");
    assert!(
        handler
            .is_paired(&"future-self-id-aaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );

    handler
        .set_own_device_id("future-self-id-aaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;

    assert!(
        !handler
            .is_paired(&"future-self-id-aaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );

    // The prune must persist immediately — otherwise the entry survives on
    // disk until some other save event happens to occur, and an unclean
    // shutdown in between would leave it to be reloaded next boot
    // (stop_services re-persists `paired` on every shutdown regardless).
    let contents = std::fs::read_to_string(&path).expect("Value expected to be present");
    let parsed: HashMap<String, String> =
        serde_json::from_str(&contents).expect("Value expected to be present");
    assert!(!parsed.contains_key("future-self-id-aaaaaaaaaaaaaaaaaaaaa"));
}

#[tokio::test]
async fn test_pair_already_paired() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let result = handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_unpair() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    handler
        .unpair(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    assert!(
        !handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_unpair_not_paired() {
    let (handler, _temp) = setup();
    let result = handler.unpair(&"nonexistent".to_string()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_handle_pair_response_accept() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;

    handler
        .handle_pair_response(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), true)
        .await
        .expect("Value expected to be present");
    assert!(
        handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_handle_pair_response_reject() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    handler
        .handle_pair_response(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), false)
        .await
        .expect("Value expected to be present");
    assert_eq!(
        handler.failure(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
        Some(PairingFailure::CancelledThere)
    );
    assert!(
        !handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_paired_devices() {
    let (handler, _temp) = setup();
    assert!(handler.paired_devices().await.is_empty());

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    handler
        .initiate_pairing(&"device-2aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-2aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-2aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let mut devices = handler.paired_devices().await;
    devices.sort();
    assert_eq!(
        devices,
        vec![
            "device-1aaaaaaaaaaaaaaaaaaaaaaaaa",
            "device-2aaaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );
}

#[tokio::test]
async fn test_pending_devices() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let pending = handler.pending_devices().await;
    assert_eq!(pending, vec!["device-1aaaaaaaaaaaaaaaaaaaaaaaaa"]);
}

#[tokio::test]
async fn test_paired_since() {
    let (handler, _temp) = setup();
    assert!(handler
        .paired_since(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .is_none());

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(handler
        .paired_since(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .is_some());
}

#[tokio::test]
async fn test_cleanup_expired() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager).with_timeout(SignedDuration::from_millis(50));

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let removed = handler
        .cleanup_expired()
        .await
        .expect("Value expected to be present");
    assert_eq!(removed, 1);
    assert!(
        !handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_repair_after_unpair() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .unpair(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert_eq!(
        handler
            .pair_state(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::NotPaired
    );

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    assert!(
        handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    assert!(
        handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_accept_expired_request_fails() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager).with_timeout(SignedDuration::from_millis(50));

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let result = handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;
    assert!(result.is_err());
    assert!(
        !handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

/// Hostile-peer scenario: the peer's pair accept is delayed to JUST INSIDE
/// the request timeout — the pairing must complete in full: paired state,
/// peer cert trusted, paired.json written. (The production requester-side
/// timeout is PAIR_REQUEST_TIMEOUT_SECS = 30s, shrunk here via
/// `with_timeout`; the expiry semantics don't depend on the value.)
#[tokio::test]
async fn test_delayed_pair_response_inside_timeout_completes() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let device_id = "delay-peer-aaaaaaaaaaaaaaaaaaaaaa".to_string();

    // A real peer cert, staged exactly as the packet loop stages it
    // (set_pending_peer_cert) when the peer's accept arrives.
    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_id, "Peer")
        .expect("Value expected to be present");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");

    let persist_path = temp_dir.path().join("paired.json");
    let handler = PairingHandler::new(cert_manager.clone())
        .with_timeout(SignedDuration::from_millis(400))
        .with_persistence(persist_path.clone());

    handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");
    handler.set_pending_peer_cert(&device_id, cert_der).await;

    // The accept lands just inside the timeout.
    tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;
    handler
        .handle_pair_response(&device_id, true)
        .await
        .expect("an accept inside the timeout must complete the pairing");

    assert!(handler.is_paired(&device_id).await);
    assert!(
        cert_manager.has_peer_fingerprint(&device_id),
        "a completed pairing must trust the peer certificate"
    );
    let saved = std::fs::read_to_string(&persist_path)
        .expect("paired.json must be written on a completed pairing");
    assert!(
        saved.contains(&device_id),
        "paired.json must record the device: {saved}"
    );
}

/// Hostile-peer scenario: the peer's pair accept arrives PAST the request
/// timeout — a clean rejection with NO half-paired state: not paired, the
/// pending cert never reaches the trust store, paired.json never written.
#[tokio::test]
async fn test_delayed_pair_response_past_timeout_leaves_no_trace() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let device_id = "delay-peer-aaaaaaaaaaaaaaaaaaaaaa".to_string();

    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_id, "Peer")
        .expect("Value expected to be present");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");

    let persist_path = temp_dir.path().join("paired.json");
    let handler = PairingHandler::new(cert_manager.clone())
        .with_timeout(SignedDuration::from_millis(400))
        .with_persistence(persist_path.clone());

    handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");
    handler.set_pending_peer_cert(&device_id, cert_der).await;

    // The accept lands past the timeout.
    tokio::time::sleep(tokio::time::Duration::from_millis(800)).await;
    let result = handler.handle_pair_response(&device_id, true).await;
    let err = result.expect_err("an accept past the timeout must be rejected");
    assert!(
        matches!(err, Error::PairingTimeout(_)),
        "unexpected error: {err}"
    );

    assert!(!handler.is_paired(&device_id).await);
    assert_eq!(
        handler.pair_state(&device_id).await,
        PairState::NotPaired,
        "no half-paired state may remain"
    );
    assert!(
        !cert_manager.has_peer_fingerprint(&device_id),
        "a timed-out pairing must NOT trust the peer certificate"
    );
    assert!(
        !persist_path.exists(),
        "paired.json must not be written for a timed-out pairing"
    );
}

/// A pairing that times out must not leave its staged peer cert
/// behind. The cert is staged at TLS handshake (set_pending_peer_cert) for
/// the pairing stretch and is inert once the request expires — the lazy
/// cleanup removed the request but the cert used to linger, so a later
/// accept in a fresh stretch could persist a cert from a DEAD pairing.
#[tokio::test]
async fn test_expired_request_drops_staged_cert() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let device_id = "expire-peer-aaaaaaaaaaaaaaaaaaaaaa".to_string();

    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_id, "Peer")
        .expect("Value expected to be present");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");

    let handler =
        PairingHandler::new(cert_manager.clone()).with_timeout(SignedDuration::from_millis(400));

    handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");
    handler.set_pending_peer_cert(&device_id, cert_der).await;

    // The accept lands past the timeout: rejected, request cleared — and
    // the staged cert must be cleared with it.
    tokio::time::sleep(tokio::time::Duration::from_millis(800)).await;
    let err = handler
        .handle_pair_response(&device_id, true)
        .await
        .expect_err("an accept past the timeout must be rejected");
    assert!(
        matches!(err, Error::PairingTimeout(_)),
        "unexpected error: {err}"
    );
    assert_eq!(handler.pair_state(&device_id).await, PairState::NotPaired);

    // A fresh pairing stretch with no re-staged cert (the unit-level
    // equivalent of a peer whose accept arrives without a re-staged cert):
    // the dead stretch's cert is gone, so the fresh accept must fail the
    // cert-anchor gate (vk #1056) and refuse the pairing entirely — both
    // halves of the invariant (no persisted fingerprint AND no paired
    // entry) hold for the same reason.
    handler
        .receive_pair_request(&device_id, Some(jiff::Timestamp::now().as_second()))
        .await
        .expect("Value expected to be present");
    let err = handler
        .accept_pairing(&device_id)
        .await
        .expect_err("a fresh request with no peer cert must be refused");
    assert!(
        matches!(err, Error::PairingRejected(_)),
        "unexpected error: {err}"
    );
    assert!(
        !cert_manager.has_peer_fingerprint(&device_id),
        "the timed-out pairing's staged cert must not leak into a later accept"
    );
}

/// Follow-up to the reap invariant above: `cleanup_expired` is the OTHER
/// lazy-expiry path — invoked from `initiate_pairing` and
/// `receive_pair_request` — and must drop staged certs for the requests it
/// reaps. Before the follow-up fix it swept the request maps only, so a
/// cert from a dead stretch still lingered whenever ANY device's pairing
/// activity triggered the sweep.
#[tokio::test]
async fn test_cleanup_expired_drops_staged_cert() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let device_id = "sweep-peer-bbbbbbbbbbbbbbbbbbbbbb".to_string();

    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_id, "Peer")
        .expect("Value expected to be present");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");

    let handler =
        PairingHandler::new(cert_manager.clone()).with_timeout(SignedDuration::from_millis(400));

    handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");
    handler.set_pending_peer_cert(&device_id, cert_der).await;

    // The request expires; the sweep (not an accept attempt) reaps it — and
    // must reap the staged cert with it.
    tokio::time::sleep(tokio::time::Duration::from_millis(800)).await;
    let removed = handler
        .cleanup_expired()
        .await
        .expect("Value expected to be present");
    assert_eq!(removed, 1, "the expired request must be swept");

    // A fresh pairing stretch with no re-staged cert: the swept cert is
    // gone, so the fresh accept must fail the cert-anchor gate (vk #1056)
    // and refuse the pairing entirely.
    handler
        .receive_pair_request(&device_id, Some(jiff::Timestamp::now().as_second()))
        .await
        .expect("Value expected to be present");
    let err = handler
        .accept_pairing(&device_id)
        .await
        .expect_err("a fresh request with no peer cert must be refused");
    assert!(
        matches!(err, Error::PairingRejected(_)),
        "unexpected error: {err}"
    );
    assert!(
        !cert_manager.has_peer_fingerprint(&device_id),
        "a swept pairing's staged cert must not leak into a later accept"
    );
}

/// The flip side of the reap invariant: the sweep must not wipe the cert
/// staged for the CURRENT packet. The real inbound flow's dead-stretch
/// scenario — an expired request for this device lingers, then a fresh
/// pair request arrives carrying its cert: the reap of the dead stretch
/// must leave the fresh cert in place and the accept must persist it.
/// connection_loop stages via receive_pair_request_with_cert, which
/// stages after cleanup_expired; staging before the sweep would lose the
/// cert to this device's own reap — a silently cert-less pairing.
#[tokio::test]
async fn test_sweep_preserves_freshly_staged_cert() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let device_id = "sweep-peer-cccccccccccccccccccccc".to_string();

    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_id, "Peer")
        .expect("Value expected to be present");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");

    let handler = PairingHandler::new(cert_manager.clone())
        .with_timeout(SignedDuration::from_millis(400))
        .with_accept_timeout(SignedDuration::from_millis(400));

    // Dead stretch: an incoming request with no staged cert, left to expire.
    handler
        .receive_pair_request(&device_id, Some(jiff::Timestamp::now().as_second()))
        .await
        .expect("Value expected to be present");
    tokio::time::sleep(tokio::time::Duration::from_millis(800)).await;

    // Fresh stretch: the request carries its cert (the connection-loop
    // order). The sweep reaps the dead stretch inside this call.
    handler
        .receive_pair_request_with_cert(
            &device_id,
            Some(jiff::Timestamp::now().as_second()),
            Some(cert_der),
        )
        .await
        .expect("Value expected to be present");

    // The accept must persist the fresh cert — if the sweep had wiped it,
    // this pairs the device with NO certificate (verify-before-write
    // bypassed).
    handler
        .accept_pairing(&device_id)
        .await
        .expect("the fresh, unexpired request must accept");
    assert!(
        cert_manager.has_peer_fingerprint(&device_id),
        "the cert staged with the fresh request must survive the dead stretch's reap"
    );
}

/// A cert must be staged only
/// once its request is known LIVE. A request rejected by the max-pending
/// cap takes no slot and has no expiry path — if its cert were staged
/// anyway it would orphan in pending_certs, and a later certless stretch
/// for the same device would persist the orphan at accept.
#[tokio::test]
async fn test_rejected_request_stages_no_cert() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let device_a = "orphan-a-aaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let device_b = "orphan-b-bbbbbbbbbbbbbbbbbbbbbbb".to_string();

    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_b, "PeerB")
        .expect("Value expected to be present");
    let cert_der_b = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");

    let handler = PairingHandler::new(cert_manager.clone()).with_max_pending(1);

    // A fills the single pending slot.
    handler
        .receive_pair_request(&device_a, Some(jiff::Timestamp::now().as_second()))
        .await
        .expect("Value expected to be present");

    // B's request — carrying a cert — is rejected by the cap. The cert must
    // NOT be staged: the request it belonged to never existed.
    let err = handler
        .receive_pair_request_with_cert(
            &device_b,
            Some(jiff::Timestamp::now().as_second()),
            Some(cert_der_b),
        )
        .await
        .expect_err("the over-cap request must be rejected");
    assert!(
        matches!(err, Error::PairingRejected(_)),
        "unexpected error: {err}"
    );

    // A pairs and frees the slot. B retries certless (as after a link
    // reconnect that staged nothing). The cert-anchor gate (vk #1056)
    // refuses B's accept; the rejected request's cert has no place to
    // orphan because nothing accepts.
    stage_test_cert(&handler, &device_a).await;
    handler
        .accept_pairing(&device_a)
        .await
        .expect("Value expected to be present");
    handler
        .receive_pair_request(&device_b, Some(jiff::Timestamp::now().as_second()))
        .await
        .expect("Value expected to be present");
    let err = handler
        .accept_pairing(&device_b)
        .await
        .expect_err("B's certless retry must be refused");
    assert!(
        matches!(err, Error::PairingRejected(_)),
        "unexpected error: {err}"
    );
    assert!(
        !cert_manager.has_peer_fingerprint(&device_b),
        "a rejected request's cert must not orphan into a later accept"
    );
}

/// pair_state must not report Requested/RequestedByPeer for entries past
/// their timeout: the maps are cleaned lazily, and a stale outgoing request
/// mis-classified the test phone's fresh pair request as the accept of our
/// dead one (live failure, 2026-07-30).
#[tokio::test]
async fn test_pair_state_ignores_expired_requests() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager)
        .with_timeout(SignedDuration::from_millis(50))
        .with_accept_timeout(SignedDuration::from_millis(50));

    let out_dev = "device-out".to_string();
    handler
        .initiate_pairing(&out_dev)
        .await
        .expect("Value expected to be present");
    assert_eq!(handler.pair_state(&out_dev).await, PairState::Requested);

    let in_dev = "device-in".to_string();
    handler
        .receive_pair_request(&in_dev, Some(jiff::Timestamp::now().as_second()))
        .await
        .expect("Value expected to be present");
    assert_eq!(
        handler.pair_state(&in_dev).await,
        PairState::RequestedByPeer
    );

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    assert_eq!(handler.pair_state(&out_dev).await, PairState::NotPaired);
    assert_eq!(handler.pair_state(&in_dev).await, PairState::NotPaired);
}

#[tokio::test]
async fn test_cleanup_preserves_non_expired() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager).with_timeout(SignedDuration::from_secs(60));

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"device-2aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let removed = handler
        .cleanup_expired()
        .await
        .expect("Value expected to be present");
    assert_eq!(removed, 0);
    assert!(
        handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        handler
            .has_pending_request(&"device-2aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_multiple_pending_devices() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"caaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let mut pending = handler.pending_devices().await;
    pending.sort();
    assert_eq!(
        pending,
        vec![
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "caaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );

    stage_test_cert(&handler, "baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(
        handler
            .is_paired(&"baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        handler
            .has_pending_request(&"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        handler
            .has_pending_request(&"caaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert_eq!(
        handler.paired_devices().await,
        vec!["baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]
    );
}

#[tokio::test]
async fn test_pair_state_not_paired() {
    let (handler, _temp) = setup();
    assert_eq!(
        handler.pair_state(&"ghost".to_string()).await,
        PairState::NotPaired
    );
}

#[tokio::test]
async fn test_paired_since_none_when_not_paired() {
    let (handler, _temp) = setup();
    assert!(handler.paired_since(&"ghost".to_string()).await.is_none());
}

#[tokio::test]
async fn test_is_paired_false() {
    let (handler, _temp) = setup();
    assert!(!handler.is_paired(&"nobody".to_string()).await);
}

#[tokio::test]
async fn test_rate_limit_rejects_when_max_pending() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager)
        .with_max_pending(3)
        .with_timeout(SignedDuration::from_secs(60));

    handler
        .initiate_pairing(&"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"caaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let result = handler.initiate_pairing(&"d".to_string()).await;
    assert!(result.is_err());
    assert!(result
        .expect_err("pairing should be rejected")
        .to_string()
        .contains("Too many pending"));
}

/// Releases up to 0.3.2 wrote the time of pairing with no, three, six or
/// nine digits after the second, whichever it took. All of them still load.
/// What is written now is the same UTC time without the zeros at the end of
/// the fraction (`.12Z` for `.120Z`), which those releases read too.
#[tokio::test]
async fn a_pairing_saved_by_an_older_release_still_loads() {
    let temp_dir = tempfile::TempDir::new().expect("temp dir");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("certificate");
    let path = temp_dir.path().join("paired.json");
    let phone = "dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let handler = PairingHandler::new(cert_manager.clone()).with_persistence(path.clone());
    handler.initiate_pairing(&phone).await.expect("request");
    stage_test_cert(&handler, &phone).await;
    handler.accept_pairing(&phone).await.expect("accept");

    let written: HashMap<String, String> =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    let time = &written[&phone];
    assert!(
        time.len() >= 20 && time.as_bytes()[10] == b'T' && time.ends_with('Z'),
        "{time}"
    );

    for (saved, nanos) in [
        ("2026-08-10T04:01:02Z", 0),
        ("2026-08-10T04:01:02.120Z", 120_000_000),
        ("2026-08-10T04:01:02.120300Z", 120_300_000),
        ("2026-08-10T04:01:02.120300456Z", 120_300_456),
    ] {
        let file = serde_json::json!({ phone.clone(): saved }).to_string();
        std::fs::write(&path, file).expect("write");
        let handler = PairingHandler::new(cert_manager.clone()).with_persistence(path.clone());
        handler.load_from_disk().await.expect(saved);
        let since = handler.paired_since(&phone).await.expect(saved);
        assert_eq!(since.as_second(), 1_786_334_462, "{saved}");
        assert_eq!(since.subsec_nanosecond(), nanos, "{saved}");
    }
}

#[tokio::test]
async fn test_save_and_load_paired_devices() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let path = temp_dir.path().join("paired.json");

    let handler = PairingHandler::new(cert_manager.clone())
        .with_persistence(path.clone())
        .with_timeout(SignedDuration::from_secs(60));

    handler
        .initiate_pairing(&"dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"dev-2aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "dev-2aaaaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"dev-2aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(path.exists());
    let contents =
        std::fs::read_to_string(&path).expect("Serialization of known types cannot fail");
    let parsed: HashMap<String, String> =
        serde_json::from_str(&contents).expect("Value expected to be present");
    assert!(parsed.contains_key("dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(parsed.contains_key("dev-2aaaaaaaaaaaaaaaaaaaaaaaaaaa"));

    let handler2 = PairingHandler::new(cert_manager)
        .with_persistence(path)
        .with_timeout(SignedDuration::from_secs(60));
    handler2
        .load_from_disk()
        .await
        .expect("Value expected to be present");

    assert!(
        handler2
            .is_paired(&"dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        handler2
            .is_paired(&"dev-2aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(handler2
        .paired_since(&"dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .is_some());

    let mut devices = handler2.paired_devices().await;
    devices.sort();
    assert_eq!(
        devices,
        vec![
            "dev-1aaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "dev-2aaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );
}

#[tokio::test]
async fn test_load_from_missing_file_starts_empty() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let path = temp_dir.path().join("nonexistent.json");

    let handler = PairingHandler::new(cert_manager)
        .with_persistence(path)
        .with_timeout(SignedDuration::from_secs(60));

    handler
        .load_from_disk()
        .await
        .expect("Value expected to be present");
    assert!(handler.paired_devices().await.is_empty());
}

#[tokio::test]
async fn test_save_load_preserves_paired_state() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let path = temp_dir.path().join("paired.json");

    let handler1 = PairingHandler::new(cert_manager.clone())
        .with_persistence(path.clone())
        .with_timeout(SignedDuration::from_secs(60));

    handler1
        .initiate_pairing(&"phoneaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler1, "phoneaaaaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler1
        .accept_pairing(&"phoneaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let handler2 = PairingHandler::new(cert_manager.clone())
        .with_persistence(path.clone())
        .with_timeout(SignedDuration::from_secs(60));
    handler2
        .load_from_disk()
        .await
        .expect("Value expected to be present");

    assert_eq!(
        handler2
            .pair_state(&"phoneaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::Paired
    );

    let result = handler2
        .initiate_pairing(&"phoneaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_unpair_removes_peer_cert_and_fingerprint() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    cert_manager
        .ensure_certificate("peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa", "Peer")
        .expect("Value expected to be present");
    let (cert_pem, _key_pem) = cert_manager
        .generate_certificate("peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa", "Peer")
        .expect("Value expected to be present");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");
    cert_manager
        .store_peer_certificate("peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa", &cert_der)
        .expect("Value expected to be present");

    assert!(cert_manager.has_peer_certificate("peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(cert_manager.has_peer_fingerprint("peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa"));

    let handler = PairingHandler::new(cert_manager.clone());
    handler
        .initiate_pairing(&"peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .accept_pairing(&"peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .unpair(&"peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(!cert_manager.has_peer_certificate("peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(!cert_manager.has_peer_fingerprint("peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa"));
}

/// A certificate cleanup that fails must be reported, not swallowed: the
/// pin file stays on disk, so the old device keeps its trust anchor while
/// the daemon believes the unpair succeeded. The retry must be able to
/// finish the job.
#[tokio::test]
async fn test_unpair_reports_a_failed_certificate_cleanup() {
    if bypasses_readonly_dir() {
        eprintln!(
            "skipping test_unpair_reports_a_failed_certificate_cleanup: this process ignores the \
             read-only directory mode"
        );
        return;
    }

    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let device_id = "peer-1aaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let handler = PairingHandler::new(cert_manager.clone());
    handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, &device_id).await;
    handler
        .accept_pairing(&device_id)
        .await
        .expect("Value expected to be present");
    assert!(cert_manager.has_peer_fingerprint(&device_id));

    // The certificate directory becomes read-only: the pin files cannot be
    // unlinked.
    set_dir_mode(temp_dir.path(), 0o500);

    let result = handler.unpair(&device_id).await;

    // Put write access back before asserting and retrying.
    set_dir_mode(temp_dir.path(), 0o700);

    assert!(
        result.is_err(),
        "a failed certificate delete must be reported, not swallowed"
    );
    assert!(
        !handler.is_paired(&device_id).await,
        "the device is unpaired in memory regardless"
    );
    assert!(
        cert_manager.has_peer_fingerprint(&device_id),
        "the pin is still on disk — the old device would still be trusted"
    );

    // The retry clears the leftover pin.
    handler
        .unpair(&device_id)
        .await
        .expect("the second unpair must finish the cleanup");
    assert!(!cert_manager.has_peer_fingerprint(&device_id));
    assert!(!cert_manager.has_peer_certificate(&device_id));
}

/// A failed unpair can leave the per-device certificate or key behind
/// after the pin itself is gone. The retry must still find and remove
/// them, not answer "not paired" with files left on disk.
#[tokio::test]
async fn test_unpair_retry_removes_a_leftover_device_certificate() {
    let (handler, temp_dir) = setup();
    let device_id = "leftoveraaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let cert_file = temp_dir.path().join(format!("{device_id}.crt"));
    std::fs::write(&cert_file, "leftover").expect("write leftover cert");
    assert!(!handler.is_paired(&device_id).await);

    handler
        .unpair(&device_id)
        .await
        .expect("an unpair with a leftover file must finish the cleanup");
    assert!(!cert_file.exists(), "the leftover certificate is removed");
}

/// A pin whose existence cannot be checked (the certificate directory
/// is not searchable) must not be read as "gone": the unpair attempts
/// the delete and reports its failure.
#[tokio::test]
async fn test_unpair_reports_a_pin_it_cannot_check() {
    if bypasses_readonly_dir() {
        eprintln!(
            "skipping test_unpair_reports_a_pin_it_cannot_check: this process ignores the \
             directory mode"
        );
        return;
    }
    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let cert_dir = temp_dir.path().join("certs");
    let cert_manager = Arc::new(CertificateManager::new(cert_dir.clone()));
    cert_manager.init().expect("init");
    let device_id = "hiddenpinaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    std::fs::write(cert_dir.join(format!("{device_id}_fingerprint.txt")), "ab").expect("write pin");
    let handler = PairingHandler::new(cert_manager.clone());

    // No search permission: stat of any file inside fails.
    set_dir_mode(&cert_dir, 0o600);
    let leftover = handler.has_leftover_certificates(&device_id);
    let result = handler.unpair(&device_id).await;
    set_dir_mode(&cert_dir, 0o700);

    assert!(leftover, "an unreadable pin counts as still there");
    assert!(
        result.is_err() && !matches!(result, Err(Error::DeviceNotPaired(_))),
        "the failed delete is reported, not \"not paired\": {result:?}"
    );
    assert!(cert_manager.has_peer_fingerprint(&device_id));
}

/// A device that was never paired and left no pin behind is still
/// reported as not paired.
#[tokio::test]
async fn test_unpair_of_a_never_paired_device_still_reports_not_paired() {
    let (handler, _temp) = setup();
    let result = handler.unpair(&"nonexistent".to_string()).await;
    assert!(matches!(result, Err(Error::DeviceNotPaired(_))));
}

#[tokio::test]
async fn test_list_known_peers() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let (cert_pem_a, _) = cert_manager
        .generate_certificate("aliceaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Alice")
        .expect("Value expected to be present");
    let cert_der_a = openssl::x509::X509::from_pem(&cert_pem_a)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");
    cert_manager
        .store_peer_certificate("aliceaaaaaaaaaaaaaaaaaaaaaaaaaaa", &cert_der_a)
        .expect("Value expected to be present");

    let (cert_pem_b, _) = cert_manager
        .generate_certificate("bobaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Bob")
        .expect("Value expected to be present");
    let cert_der_b = openssl::x509::X509::from_pem(&cert_pem_b)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");
    cert_manager
        .store_peer_certificate("bobaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &cert_der_b)
        .expect("Value expected to be present");

    let mut peers = cert_manager
        .list_known_peers()
        .expect("Value expected to be present");
    peers.sort();
    assert_eq!(
        peers,
        vec![
            "aliceaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "bobaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );
}

#[tokio::test]
async fn test_list_known_peers_empty() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let peers = cert_manager
        .list_known_peers()
        .expect("Value expected to be present");
    assert!(peers.is_empty());
}

#[tokio::test]
async fn test_no_persistence_path_skips_save() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let handler = PairingHandler::new(cert_manager);
    handler
        .initiate_pairing(&"devaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "devaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"devaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    assert!(!temp_dir.path().join("paired.json").exists());
}

#[tokio::test]
async fn test_receive_pair_request() {
    let (handler, _temp) = setup();
    handler
        .receive_pair_request(
            &"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            Some(1_700_000_000),
        )
        .await
        .expect("Value expected to be present");

    assert!(
        handler
            .has_incoming_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert_eq!(
        handler
            .pair_state(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::RequestedByPeer
    );
}

#[tokio::test]
async fn test_auto_accept_when_both_initiate() {
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .receive_pair_request(
            &"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            Some(1_700_000_000),
        )
        .await
        .expect("Value expected to be present");

    assert!(
        handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        !handler
            .has_pending_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

/// The device was paired a moment after another one, using its id, asked.
#[tokio::test]
async fn test_another_certificate_cannot_restart_a_pairing() {
    let (handler, _temp) = setup();
    let id = "device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler.initiate_pairing(&id).await.expect("initiated");
    stage_test_cert(&handler, &id).await;
    handler.accept_pairing(&id).await.expect("paired");

    let theirs = Some(b"another certificate".to_vec());
    let asked = handler
        .receive_pair_request_with_cert(&id, Some(1_700_000_000), theirs)
        .await;
    assert!(matches!(asked, Err(Error::CertificateError(_))));
    assert!(handler.is_paired(&id).await);
    assert!(!handler.has_incoming_request(&id).await);
}

#[tokio::test]
async fn test_receive_pair_request_while_paired() {
    // Android semantics (PairingHandler.kt:60-68): a pair request from an
    // already-paired device unpairs BOTH sides and starts over as a fresh
    // incoming request — never a silent re-confirm.
    let (handler, _temp) = setup();
    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let result = handler
        .receive_pair_request(
            &"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            Some(1_700_000_000),
        )
        .await;
    assert!(result.is_ok());
    assert!(
        !handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        "pair request while paired must unpair (Android semantics)"
    );
    assert!(
        handler
            .has_incoming_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        "the request must restart as a fresh incoming pairing"
    );
}

#[tokio::test]
async fn test_incoming_requests() {
    let (handler, _temp) = setup();
    handler
        .receive_pair_request(
            &"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            Some(1_700_000_000),
        )
        .await
        .expect("Value expected to be present");
    handler
        .receive_pair_request(
            &"baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            Some(1_700_000_000),
        )
        .await
        .expect("Value expected to be present");

    let mut incoming = handler.incoming_requests().await;
    incoming.sort();
    assert_eq!(
        incoming,
        vec![
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );
}

#[tokio::test]
async fn test_accept_pairing_with_incoming_only() {
    let (handler, _temp) = setup();
    handler
        .receive_pair_request(
            &"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            Some(1_700_000_000),
        )
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;

    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    assert!(
        handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert!(
        !handler
            .has_incoming_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_receive_pair_request_rate_limited() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager)
        .with_max_pending(3)
        .with_timeout(SignedDuration::from_secs(60));

    handler
        .initiate_pairing(&"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"baaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .initiate_pairing(&"caaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let result = handler
        .receive_pair_request(&"d".to_string(), Some(1_700_000_000))
        .await;
    assert!(result.is_err());
    assert!(result
        .expect_err("pairing should be rejected")
        .to_string()
        .contains("Too many pending"));
}

#[tokio::test]
async fn test_receive_pair_request_duplicate_ignored() {
    // Android PairingHandler.kt:53-58: a second pairing request while one is
    // pending is IGNORED — the first request (and its SAS timestamp) stands,
    // never overwritten.
    let (handler, _temp) = setup();
    let peer_id = "dup-device-aaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .cert_manager
        .ensure_own_certificate("our-device-aaaaaaaaaaaaaaaaaaaaaaaa", "Us")
        .expect("Value expected to be present");
    let cm_for_cert = Arc::new(CertificateManager::new(
        tempfile::TempDir::new()
            .expect("Value expected to be present")
            .path()
            .to_path_buf(),
    ));
    let cert_der = make_cert_der(&cm_for_cert, &peer_id, "Peer");

    let first_ts = 1_700_000_000i64;
    let second_ts = 1_700_000_999i64;
    handler
        .receive_pair_request(&peer_id, Some(first_ts))
        .await
        .expect("Value expected to be present");
    handler
        .set_pending_peer_cert(&peer_id, cert_der.clone())
        .await;
    handler
        .receive_pair_request(&peer_id, Some(second_ts))
        .await
        .expect("Value expected to be present");

    assert_eq!(
        handler.pair_state(&peer_id).await,
        PairState::RequestedByPeer
    );
    assert!(handler.has_incoming_request(&peer_id).await);

    // The SAS must be computed over the FIRST request's timestamp — the
    // duplicate must not have overwritten it.
    let key = handler
        .get_verification_key(&peer_id)
        .await
        .expect("Value expected to be present")
        .expect("SAS must exist while pairing is pending");
    let (our_pem, _) = handler
        .cert_manager
        .load_own_certificate()
        .expect("Value expected to be present");
    let our_der = openssl::x509::X509::from_pem(&our_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");
    let our_pub =
        CertificateManager::extract_pubkey_der(&our_der).expect("Value expected to be present");
    let peer_pub =
        CertificateManager::extract_pubkey_der(&cert_der).expect("Value expected to be present");
    assert_eq!(
        key,
        CertificateManager::compute_verification_key(&our_pub, &peer_pub, first_ts),
        "duplicate request must not overwrite the first request's timestamp"
    );
    assert_ne!(
        key,
        CertificateManager::compute_verification_key(&our_pub, &peer_pub, second_ts),
        "the ignored duplicate's timestamp must not reach the SAS"
    );

    stage_test_cert(&handler, &peer_id).await;
    handler
        .accept_pairing(&peer_id)
        .await
        .expect("Value expected to be present");
    assert!(handler.is_paired(&peer_id).await);
}

#[tokio::test]
async fn test_receive_pair_request_without_timestamp_accepted_as_v7() {
    // Protocol v7 peers send no timestamp — Android gates the requirement on
    // protocolVersion >= 8 (PairingHandler.kt:71-83), and the loop enforces
    // it there. At handler level a timestamp-less request is a valid v7
    // request: it is stored (timestamp sentinel 0, no SAS surfaces).
    let (handler, _temp) = setup();

    handler
        .receive_pair_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), None)
        .await
        .expect("v7 timestamp-less request must be accepted");
    assert!(
        handler
            .has_incoming_request(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
    assert_eq!(
        handler
            .pair_state(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await,
        PairState::RequestedByPeer
    );
}

#[tokio::test]
async fn test_default_timeouts_match_android() {
    // Android: 30s waiting for the peer's accept (requester,
    // PairingHandler.kt:151), 25s waiting for the local user's response
    // (accepter, PairingHandler.kt:88).
    assert_eq!(PAIR_REQUEST_TIMEOUT_SECS, 30);
    assert_eq!(PAIR_ACCEPT_TIMEOUT_SECS, 25);
}

#[tokio::test]
async fn test_incoming_request_uses_accept_timeout() {
    // The accepter-side timeout applies to incoming requests; the
    // requester-side timeout to outgoing ones.
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager)
        .with_timeout(SignedDuration::from_secs(60))
        .with_accept_timeout(SignedDuration::from_millis(50));

    handler
        .initiate_pairing(&"out".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .receive_pair_request(&"in".to_string(), Some(1_700_000_000))
        .await
        .expect("Value expected to be present");

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let removed = handler
        .cleanup_expired()
        .await
        .expect("Value expected to be present");
    assert_eq!(removed, 1, "only the incoming request must expire");
    assert!(handler.has_pending_request(&"out".to_string()).await);
    assert!(!handler.has_pending_request(&"in".to_string()).await);
}

#[tokio::test]
async fn test_pending_devices_includes_both_maps() {
    let (handler, _temp) = setup();

    handler
        .initiate_pairing(&"outgoing-dev".to_string())
        .await
        .expect("Value expected to be present");
    handler
        .receive_pair_request(&"incoming-dev".to_string(), Some(1_700_000_000))
        .await
        .expect("Value expected to be present");

    let mut pending = handler.pending_devices().await;
    pending.sort();
    assert_eq!(pending, vec!["incoming-dev", "outgoing-dev"]);
}

/// The certificate fingerprint is what makes a device the paired one. A
/// saved pairing without it must not let in whoever uses the id next.
#[tokio::test]
async fn test_a_saved_pairing_without_its_fingerprint_is_ignored() {
    const KEPT: &str = "pinned-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const LOST: &str = "unpinned-aaaaaaaaaaaaaaaaaaaaaaaaaa";
    let temp = tempfile::TempDir::new().expect("setup");
    let certs = Arc::new(CertificateManager::new(temp.path().join("certs")));
    certs.init().expect("setup");
    certs.store_peer_fingerprint(KEPT, "aa:bb").expect("setup");
    let path = temp.path().join("paired.json");
    let saved = HashMap::from([
        (KEPT, jiff::Timestamp::now()),
        (LOST, jiff::Timestamp::now()),
    ]);
    std::fs::write(&path, serde_json::to_string(&saved).expect("setup")).expect("setup");

    let handler = PairingHandler::new(certs).with_persistence(path);
    handler.load_from_disk().await.expect("setup");
    assert!(handler.is_paired(&KEPT.to_string()).await);
    assert!(!handler.is_paired(&LOST.to_string()).await);
}

#[tokio::test]
async fn test_load_from_disk_corrupt_json() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let path = temp_dir.path().join("paired.json");

    std::fs::write(&path, "this is not json {{{").expect("Value expected to be present");

    let handler = PairingHandler::new(cert_manager)
        .with_persistence(path)
        .with_timeout(SignedDuration::from_secs(60));
    let result = handler.load_from_disk().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_concurrent_initiate_pairing_same_device() {
    let (handler, _temp) = setup();
    let handler = Arc::new(handler);
    let device_id: DeviceId = "device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string();

    let h1 = handler.clone();
    let h2 = handler.clone();
    let d1 = device_id.clone();
    let d2 = device_id.clone();

    let t1: tokio::task::JoinHandle<std::result::Result<(), crate::utils::errors::Error>> =
        tokio::spawn(async move { h1.initiate_pairing(&d1).await.map(|_| ()) });
    let t2: tokio::task::JoinHandle<std::result::Result<(), crate::utils::errors::Error>> =
        tokio::spawn(async move { h2.initiate_pairing(&d2).await.map(|_| ()) });

    let (r1, r2) = tokio::join!(t1, t2);
    let r1 = r1.expect("Value expected to be present");
    let r2 = r2.expect("Value expected to be present");
    assert!(
        r1.is_ok() || r2.is_ok(),
        "At least one concurrent initiate should succeed"
    );
    assert!(
        handler.has_pending_request(&device_id).await || handler.is_paired(&device_id).await,
        "Device should be in pending or paired state"
    );
}

#[tokio::test]
async fn test_concurrent_accept_and_initiate() {
    let (handler, _temp) = setup();
    let handler = Arc::new(handler);
    let device_id: DeviceId = "device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string();

    handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, &device_id).await;

    let h1 = handler.clone();
    let h2 = handler.clone();
    let d1 = device_id.clone();
    let d2 = device_id.clone();

    let t1: tokio::task::JoinHandle<std::result::Result<(), crate::utils::errors::Error>> =
        tokio::spawn(async move { h1.accept_pairing(&d1).await });
    let t2: tokio::task::JoinHandle<std::result::Result<(), crate::utils::errors::Error>> =
        tokio::spawn(async move { h2.initiate_pairing(&d2).await.map(|_| ()) });

    let (r1, r2) = tokio::join!(t1, t2);
    assert!(r1.expect("Value expected to be present").is_ok());
    assert!(r2.expect("Value expected to be present").is_err());
    assert!(handler.is_paired(&device_id).await);
}

#[tokio::test]
async fn test_get_verification_key_returns_none_when_no_pending() {
    let (handler, _temp) = setup();
    let key = handler
        .get_verification_key(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;
    assert!(key.is_ok());
    assert!(key.expect("Value expected to be present").is_none());
}

/// A stale entry must surface NO key: an accept fired against a stale SAS
/// during test-phone live validation (2026-07-30) hit the expired request
/// instead of the phone's fresh one.
#[tokio::test]
async fn test_get_verification_key_returns_none_when_expired() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager)
        .with_timeout(SignedDuration::from_millis(50))
        .with_accept_timeout(SignedDuration::from_millis(50));

    let out_dev = "device-out".to_string();
    handler
        .initiate_pairing(&out_dev)
        .await
        .expect("Value expected to be present");
    let in_dev = "device-in".to_string();
    handler
        .receive_pair_request(&in_dev, Some(jiff::Timestamp::now().as_second()))
        .await
        .expect("Value expected to be present");

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    assert_eq!(handler.pair_state(&out_dev).await, PairState::NotPaired);
    assert!(handler
        .get_verification_key(&out_dev)
        .await
        .expect("Value expected to be present")
        .is_none());
    assert!(handler
        .get_verification_key(&in_dev)
        .await
        .expect("Value expected to be present")
        .is_none());

    // The live-lookup helpers must not see expired entries either — a stale
    // incoming entry sent an unrequested pair=true onto the wire during
    // test-phone live validation (pair_device's accept branch fired on it,
    // 2026-07-30).
    assert!(!handler.has_incoming_request(&in_dev).await);
    assert!(!handler.has_pending_request(&in_dev).await);
    assert!(!handler.has_pending_request(&out_dev).await);
}

#[tokio::test]
async fn test_max_pending_boundary_at_one() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let handler = PairingHandler::new(cert_manager)
        .with_max_pending(1)
        .with_timeout(SignedDuration::from_secs(60));

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    let result = handler
        .initiate_pairing(&"device-2aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await;
    assert!(result.is_err());
    assert!(result
        .expect_err("pairing should be rejected")
        .to_string()
        .contains("Too many pending"));
}

#[tokio::test]
async fn test_persistence_write_and_reload() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    let path = temp_dir.path().join("paired.json");

    let handler = PairingHandler::new(cert_manager.clone())
        .with_persistence(path.clone())
        .with_timeout(SignedDuration::from_secs(60));

    handler
        .initiate_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");
    assert!(
        handler
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );

    let handler2 = PairingHandler::new(cert_manager)
        .with_persistence(path)
        .with_timeout(SignedDuration::from_secs(60));
    handler2
        .load_from_disk()
        .await
        .expect("Value expected to be present");
    assert!(
        handler2
            .is_paired(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

#[tokio::test]
async fn test_load_from_disk_corrupt_json_fails() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let path = temp_dir.path().join("paired.json");
    std::fs::write(&path, "not valid json{{{").expect("Value expected to be present");

    let handler = PairingHandler::new(cert_manager).with_persistence(path);

    let result = handler.load_from_disk().await;
    assert!(
        result.is_err(),
        "Should fail when persistence file contains corrupt JSON"
    );
}

#[tokio::test]
async fn test_save_to_disk_unwritable_parent_fails() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");

    let path = std::path::PathBuf::from("/proc/1/paired.json");
    let handler = PairingHandler::new(cert_manager).with_persistence(path);
    handler
        .receive_pair_request(
            &"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            Some(1_700_000_000),
        )
        .await
        .expect("Value expected to be present");
    stage_test_cert(&handler, "device-1aaaaaaaaaaaaaaaaaaaaaaaaa").await;
    handler
        .accept_pairing(&"device-1aaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        .await
        .expect("Value expected to be present");

    let result = handler.save_to_disk().await;
    assert!(
        result.is_err(),
        "Should fail when parent directory cannot be created"
    );
}

// ---- P4: verify-before-write + SAS conformance ----

/// Generate a cert for `id` and return its DER.
fn make_cert_der(cm: &CertificateManager, id: &str, name: &str) -> Vec<u8> {
    let (cert_pem, _) = cm
        .generate_certificate(id, name)
        .expect("Value expected to be present");
    openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present")
}

#[tokio::test]
async fn test_peer_cert_not_stored_until_pairing_confirmed() {
    let (handler, _temp) = setup();
    let peer_id = "peer-verify-before-write-aaaaaaaa".to_string();

    let cm_for_cert = Arc::new(CertificateManager::new(
        tempfile::TempDir::new()
            .expect("Value expected to be present")
            .path()
            .to_path_buf(),
    ));
    let cert_der = make_cert_der(&cm_for_cert, &peer_id, "Peer");

    handler
        .receive_pair_request(&peer_id, Some(1_700_000_000))
        .await
        .expect("Value expected to be present");
    handler.set_pending_peer_cert(&peer_id, cert_der).await;

    assert!(
        !handler.cert_manager.has_peer_certificate(&peer_id),
        "cert must NOT hit disk before the pairing is confirmed"
    );
    assert!(!handler.cert_manager.has_peer_fingerprint(&peer_id));

    handler
        .accept_pairing(&peer_id)
        .await
        .expect("Value expected to be present");

    assert!(
        handler.cert_manager.has_peer_certificate(&peer_id),
        "cert must be persisted exactly when the pairing is confirmed"
    );
    assert!(handler.cert_manager.has_peer_fingerprint(&peer_id));
}

#[tokio::test]
async fn test_pending_cert_cleared_on_reject() {
    let (handler, _temp) = setup();
    let peer_id = "peer-reject-clear-aaaaaaaaaaaaaaa".to_string();

    let cm_for_cert = Arc::new(CertificateManager::new(
        tempfile::TempDir::new()
            .expect("Value expected to be present")
            .path()
            .to_path_buf(),
    ));
    let cert_der = make_cert_der(&cm_for_cert, &peer_id, "Peer");

    handler
        .receive_pair_request(&peer_id, Some(1_700_000_000))
        .await
        .expect("Value expected to be present");
    handler.set_pending_peer_cert(&peer_id, cert_der).await;
    handler
        .reject_pairing(&peer_id)
        .await
        .expect("Value expected to be present");

    assert!(!handler.cert_manager.has_peer_certificate(&peer_id));
    assert!(!handler.cert_manager.has_peer_fingerprint(&peer_id));
}

#[tokio::test]
async fn test_mutual_auto_accept_persists_cert() {
    let (handler, _temp) = setup();
    let peer_id = "peer-mutual-aaaaaaaaaaaaaaaaaaaaa".to_string();

    let cm_for_cert = Arc::new(CertificateManager::new(
        tempfile::TempDir::new()
            .expect("Value expected to be present")
            .path()
            .to_path_buf(),
    ));
    let cert_der = make_cert_der(&cm_for_cert, &peer_id, "Peer");

    handler
        .initiate_pairing(&peer_id)
        .await
        .expect("Value expected to be present");
    handler.set_pending_peer_cert(&peer_id, cert_der).await;
    // Peer also initiated: auto-accept path.
    handler
        .receive_pair_request(&peer_id, Some(1_700_000_000))
        .await
        .expect("Value expected to be present");

    assert!(handler.is_paired(&peer_id).await);
    assert!(handler.cert_manager.has_peer_certificate(&peer_id));
}

#[tokio::test]
async fn test_verification_key_matches_android_algorithm_and_timestamp() {
    let (handler, _temp) = setup();
    let peer_id = "peer-sas-aaaaaaaaaaaaaaaaaaaaaaaa".to_string();

    // Own identity is required (the SAS includes our pubkey).
    handler
        .cert_manager
        .ensure_own_certificate("our-device-aaaaaaaaaaaaaaaaaaaaaaaa", "Us")
        .expect("Value expected to be present");

    let cm_for_cert = Arc::new(CertificateManager::new(
        tempfile::TempDir::new()
            .expect("Value expected to be present")
            .path()
            .to_path_buf(),
    ));
    let cert_der = make_cert_der(&cm_for_cert, &peer_id, "Peer");

    let pair_ts = 1700000000i64;
    handler
        .receive_pair_request(&peer_id, Some(pair_ts))
        .await
        .expect("Value expected to be present");
    handler
        .set_pending_peer_cert(&peer_id, cert_der.clone())
        .await;

    let key = handler
        .get_verification_key(&peer_id)
        .await
        .expect("Value expected to be present")
        .expect("SAS must exist while pairing is pending");

    // Independently recompute with the same algorithm.
    let (our_pem, _) = handler
        .cert_manager
        .load_own_certificate()
        .expect("Value expected to be present");
    let our_der = openssl::x509::X509::from_pem(&our_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");
    let our_pub =
        CertificateManager::extract_pubkey_der(&our_der).expect("Value expected to be present");
    let peer_pub =
        CertificateManager::extract_pubkey_der(&cert_der).expect("Value expected to be present");
    let expected = CertificateManager::compute_verification_key(&our_pub, &peer_pub, pair_ts);

    assert_eq!(key, expected);
    assert!(
        key.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()),
        "SAS must be 8 uppercase hex chars, got {}",
        key
    );

    // A different pair-packet timestamp MUST yield a different key (this is
    // what makes the phone's and our display match: both use the request's
    // timestamp, not "now").
    let other = CertificateManager::compute_verification_key(&our_pub, &peer_pub, pair_ts + 1);
    assert_ne!(key, other);
}

/// The SAS must be computable the moment an incoming request (carrying its
/// cert) is staged — the daemon logs it then, and API surfaces read it for
/// display before the accept.
#[tokio::test]
async fn test_verification_key_available_while_incoming_request_pending() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager
        .ensure_own_certificate("test-daemon-aaaaaaaaaaaaaaaaaaaaaa", "Test Daemon")
        .expect("Value expected to be present");
    let device_id = "sas-visible-aaaaaaaaaaaaaaaaaaaaaa".to_string();

    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_id, "Peer")
        .expect("Value expected to be present");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("Value expected to be present")
        .to_der()
        .expect("Value expected to be present");

    let handler = PairingHandler::new(cert_manager.clone());
    handler
        .receive_pair_request_with_cert(
            &device_id,
            Some(jiff::Timestamp::now().as_second()),
            Some(cert_der),
        )
        .await
        .expect("Value expected to be present");

    let key = handler
        .get_verification_key(&device_id)
        .await
        .expect("Value expected to be present");
    assert!(
        key.is_some(),
        "SAS must be available while the incoming request is pending"
    );
}

// ---- vk #1056: pairing must require a peer certificate ----
//
// The TLS handshake can complete without the peer presenting a certificate
// (outbound.rs:207/214 -> tls.rs:155 makes client auth optional when
// device_id is None). The pre-fix code happily accepted such a pairing,
// storing the device id into `paired` without ever persisting a fingerprint
// -- and the SAS was uncomputable because get_verification_key requires
// a peer cert. These tests pin the fix: both `accept_pairing` and
// `force_accept_pairing` must refuse an accept that has neither a pending
// cert from the live handshake nor an already-pinned peer cert on disk.

fn make_external_cert_der(peer_id: &str) -> Vec<u8> {
    // Build a peer's cert in a throwaway cert dir so we never collide
    // with the handler-under-test's own cert storage. The cert manager's
    // device_id validator requires 32-38 chars, so pad short test ids
    // with `a` before generating the cert.
    let cm_for_cert = Arc::new(CertificateManager::new(
        tempfile::TempDir::new()
            .expect("Value expected to be present")
            .path()
            .to_path_buf(),
    ));
    let valid_id = pad_device_id(peer_id);
    make_cert_der(&cm_for_cert, &valid_id, "Peer")
}

/// Pads a short test device id out to the cert manager's 32-char minimum
/// with trailing `a`s. Used only by test helpers that need to seed a
/// peer cert for short, non-conformant ids.
fn pad_device_id(id: &str) -> String {
    const MIN_DEVICE_ID_LEN: usize = 32;
    if id.len() >= MIN_DEVICE_ID_LEN {
        id.to_string()
    } else {
        let mut padded = String::from(id);
        while padded.len() < MIN_DEVICE_ID_LEN {
            padded.push('a');
        }
        padded
    }
}

/// Stages a synthetic peer cert in `pending_certs` so the cert-anchor
/// gate (vk #1056) lets `accept_pairing` / `force_accept_pairing`
/// through. Production code paths stage the cert via
/// `receive_pair_request_with_cert` or the API layer; tests that go
/// through `initiate_pairing` + `accept_pairing` must mirror that by
/// calling this helper before the accept.
async fn stage_test_cert(handler: &PairingHandler, device_id: &str) {
    let cert_der = make_external_cert_der(device_id);
    handler
        .set_pending_peer_cert(&device_id.to_string(), cert_der)
        .await;
}

/// The user compared the key of one certificate; the device came back with
/// another before the yes.
#[tokio::test]
async fn a_yes_is_not_for_another_certificate() {
    let (handler, _temp) = setup();
    handler
        .cert_manager
        .ensure_own_certificate("us-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Us")
        .expect("ours");
    let peer = "peer-two-certs-aaaaaaaaaaaaaaaaaa".to_string();
    let now = Timestamp::now().as_second();
    handler
        .receive_pair_request(&peer, Some(now))
        .await
        .expect("asked");
    stage_test_cert(&handler, &peer).await;
    let shown = handler.asked(&peer).await.expect("waiting");
    assert!(shown.key.is_some());
    stage_test_cert(&handler, &peer).await;
    let accepted = handler.accept_asked(&peer, &shown).await;
    assert!(
        matches!(accepted, Err(Error::NoPendingPairRequest(_))),
        "{accepted:?}"
    );
    // Changed after that look: refused where the certificate is stored.
    let accepted = handler.complete_pairing(&peer, Some(&shown)).await;
    assert!(
        matches!(accepted, Err(Error::PairingRejected(_))),
        "{accepted:?}"
    );
    assert!(!handler.is_paired(&peer).await);
    assert!(!handler.cert_manager.has_peer_fingerprint(&peer));

    handler
        .receive_pair_request(&peer, Some(now))
        .await
        .expect("asked");
    stage_test_cert(&handler, &peer).await;
    let shown = handler.asked(&peer).await.expect("waiting");
    handler.accept_asked(&peer, &shown).await.expect("paired");
    assert_eq!(handler.cert_manager.pairing_key(&peer), shown.key);
}

#[tokio::test]
async fn a_key_left_behind_is_cleaned_up_by_the_next_unpair() {
    let (handler, _temp) = setup();
    let peer = "peer-left-key-aaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .cert_manager
        .store_pairing_key(&peer, Some("AB"))
        .expect("kept");
    assert!(handler.has_leftover_certificates(&peer));
    handler.unpair(&peer).await.expect("cleaned up");
    assert_eq!(handler.cert_manager.pairing_key(&peer), None);
}

#[tokio::test]
async fn test_accept_pairing_refuses_cert_less_first_time_peer() {
    let (handler, _temp) = setup();
    let peer_id = "peer-certless-aaaaaaaaaaaaaaaaaaaa".to_string();

    // Incoming pair request from a peer that did NOT present a cert --
    // no set_pending_peer_cert call. Pre-fix: accept_pairing would mark
    // the device paired with no fingerprint and an uncomputable SAS.
    handler
        .receive_pair_request(&peer_id, Some(1_700_000_000))
        .await
        .expect("Value expected to be present");

    let result = handler.accept_pairing(&peer_id).await;
    assert!(
        matches!(result, Err(Error::PairingRejected(_))),
        "cert-less accept must fail with PairingRejected, got {:?}",
        result
    );
    assert!(
        !handler.is_paired(&peer_id).await,
        "device must NOT be marked paired when no cert anchor exists"
    );
    assert!(
        !handler.cert_manager.has_peer_certificate(&peer_id),
        "no cert may be written to disk when the accept failed"
    );
    assert!(
        !handler.cert_manager.has_peer_fingerprint(&peer_id),
        "no fingerprint may be written to disk when the accept failed"
    );
}

#[tokio::test]
async fn test_accept_pairing_with_pending_cert_still_works() {
    // Control for the refuse test above: a pending cert (the happy path)
    // must keep passing. Pinned on by existing tests, but listed here so
    // the three accept-pairing cases sit side-by-side and a regression in
    // any one of them is loud.
    let (handler, _temp) = setup();
    let peer_id = "peer-with-pending-cert-aaaaaaaaaaaaaa".to_string();

    handler
        .receive_pair_request(&peer_id, Some(1_700_000_000))
        .await
        .expect("Value expected to be present");
    let cert_der = make_external_cert_der(&peer_id);
    handler.set_pending_peer_cert(&peer_id, cert_der).await;

    handler
        .accept_pairing(&peer_id)
        .await
        .expect("Value expected to be present");
    assert!(handler.is_paired(&peer_id).await);
    assert!(handler.cert_manager.has_peer_certificate(&peer_id));
    assert!(handler.cert_manager.has_peer_fingerprint(&peer_id));
}

#[tokio::test]
async fn test_accept_pairing_repairs_via_pinned_cert() {
    // Re-pairing a known device: no pending cert (the cert never made it
    // across the new handshake), but a pinned cert from a prior pairing
    // exists on disk. The accept must succeed -- the device is already
    // identity-bound via TOFU and the new TLS session has not (yet) shown
    // a fresh cert. We seed the pinned cert directly (without going
    // through accept_pairing, which would also insert into `paired`) so
    // the device is not yet paired but the cert anchor is present.
    let (handler, _temp) = setup();
    let peer_id = "peer-repair-pinned-aaaaaaaaaaaaaaaa".to_string();

    let cert_der = make_external_cert_der(&peer_id);
    handler
        .cert_manager
        .store_peer_certificate(&peer_id, &cert_der)
        .expect("Value expected to be present");
    assert!(handler.cert_manager.has_peer_certificate(&peer_id));
    assert!(!handler.is_paired(&peer_id).await);

    // A fresh incoming request, this time with no staged cert (cert-less
    // handshake). Accept must succeed via the pinned-cert path.
    handler
        .receive_pair_request(&peer_id, Some(1_700_000_001))
        .await
        .expect("Value expected to be present");
    handler
        .accept_pairing(&peer_id)
        .await
        .expect("accept must succeed when pinned cert anchors the identity");
    assert!(handler.is_paired(&peer_id).await);
    // Pinned cert must be intact (no re-store with a different value --
    // there was no new cert to store).
    let pinned = handler
        .cert_manager
        .load_peer_certificate_pem(&peer_id)
        .expect("Value expected to be present");
    assert!(!pinned.is_empty());
}

#[tokio::test]
async fn test_force_accept_pairing_refuses_cert_less_first_time_peer() {
    let (handler, _temp) = setup();
    let peer_id = "peer-force-certless-aaaaaaaaaaaaaaaaa".to_string();

    // force_accept_pairing has no pending-request prerequisite, but the
    // same cert anchor must hold: a first-time peer with no pinned cert
    // and no staged cert must NOT be force-accepted.
    let result = handler.force_accept_pairing(&peer_id).await;
    assert!(
        matches!(result, Err(Error::PairingRejected(_))),
        "cert-less force_accept must fail with PairingRejected, got {:?}",
        result
    );
    assert!(!handler.is_paired(&peer_id).await);
    assert!(!handler.cert_manager.has_peer_certificate(&peer_id));
    assert!(!handler.cert_manager.has_peer_fingerprint(&peer_id));
}

#[tokio::test]
async fn test_force_accept_pairing_with_pending_cert_still_works() {
    let (handler, _temp) = setup();
    let peer_id = "peer-force-with-cert-aaaaaaaaaaaaaaaa".to_string();

    let cert_der = make_external_cert_der(&peer_id);
    handler.set_pending_peer_cert(&peer_id, cert_der).await;
    handler
        .force_accept_pairing(&peer_id)
        .await
        .expect("Value expected to be present");
    assert!(handler.is_paired(&peer_id).await);
    assert!(handler.cert_manager.has_peer_certificate(&peer_id));
    assert!(handler.cert_manager.has_peer_fingerprint(&peer_id));
}

#[tokio::test]
async fn test_force_accept_pairing_repairs_via_pinned_cert() {
    let (handler, _temp) = setup();
    let peer_id = "peer-force-repair-aaaaaaaaaaaaaaaaaaa".to_string();

    // Seed the pinned cert directly (without pairing). The device is not
    // paired but the cert anchor is present on disk.
    let cert_der = make_external_cert_der(&peer_id);
    handler
        .cert_manager
        .store_peer_certificate(&peer_id, &cert_der)
        .expect("Value expected to be present");
    assert!(handler.cert_manager.has_peer_certificate(&peer_id));
    assert!(!handler.is_paired(&peer_id).await);

    // Now force_accept with NO staged cert -- must succeed via pinned.
    handler
        .force_accept_pairing(&peer_id)
        .await
        .expect("force_accept must succeed when pinned cert anchors the identity");
    assert!(handler.is_paired(&peer_id).await);
}

/// H1 (#172 audit, protocol-g1): `cleanup_expired` held the `incoming`
/// write guard while waiting for an `outgoing` read, and
/// `initiate_pairing` / `receive_pair_request` held an `outgoing` read
/// guard (a statement temporary) while waiting for `incoming`. tokio's
/// RwLock is write-preferring, so a third task queued on
/// `outgoing.write()` closed the cycle and every pairing call parked for
/// good. Phone-driven pair requests racing API-driven pair initiations
/// reproduce it. The bound is far above the run's normal time (well
/// under a second); it only trips when the tasks are wedged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_concurrent_pair_requests_and_initiations_do_not_deadlock() {
    let (handler, _temp) = setup();
    let handler = Arc::new(handler);
    const TASKS_PER_KIND: usize = 3;
    const ITERATIONS: usize = 3000;

    let mut tasks = Vec::new();
    for t in 0..TASKS_PER_KIND {
        let incoming_side = handler.clone();
        tasks.push(tokio::spawn(async move {
            for i in 0..ITERATIONS {
                let id = format!("in{:02}{:028}", t, i);
                // At most six requests are pending at once (one per task),
                // under the default cap of 10, so every call must succeed.
                incoming_side
                    .receive_pair_request(&id, Some(1))
                    .await
                    .expect("pair request");
                incoming_side.reject_pairing(&id).await.expect("reject");
            }
        }));
        let outgoing_side = handler.clone();
        tasks.push(tokio::spawn(async move {
            for i in 0..ITERATIONS {
                let id = format!("out{:02}{:027}", t, i);
                outgoing_side.initiate_pairing(&id).await.expect("initiate");
                outgoing_side
                    .handle_pair_response(&id, false)
                    .await
                    .expect("pair response");
            }
        }));
    }

    let all = futures::future::join_all(tasks);
    let joined = tokio::time::timeout(std::time::Duration::from_secs(60), all)
        .await
        .expect("pairing calls wedged: concurrent pair requests and initiations deadlocked");
    for result in joined {
        result.expect("a pairing task panicked");
    }
}

/// protocol-g2 (#172 audit): `cleanup_expired` computed its removal count
/// as `before - outgoing.len()` after re-taking the lock, so an
/// `initiate_pairing` insert landing in between underflowed: a panic in
/// debug builds, a count near usize::MAX in release. Overlapping API pair
/// calls are enough.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_overlapping_initiations_never_report_a_bogus_cleanup_count() {
    // A timeout far longer than the run, so a slow machine never sees a
    // request genuinely expire and the sweep's correct answer stays 0.
    let temp_dir = tempfile::TempDir::new().expect("temp dir");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("cert manager init");
    let handler =
        Arc::new(PairingHandler::new(cert_manager).with_timeout(SignedDuration::from_secs(3600)));
    const TASKS: usize = 4;
    const ITERATIONS: usize = 3000;

    let mut tasks = Vec::new();
    for t in 0..TASKS {
        let h = handler.clone();
        tasks.push(tokio::spawn(async move {
            for i in 0..ITERATIONS {
                let id = format!("ov{:02}{:028}", t, i);
                h.initiate_pairing(&id).await.expect("initiate");
                // Nothing here is expired, so a sweep must report 0.
                let removed = h.cleanup_expired().await.expect("sweep");
                assert_eq!(removed, 0, "bogus cleanup count {removed}");
                h.handle_pair_response(&id, false)
                    .await
                    .expect("pair response");
            }
        }));
    }

    let all = futures::future::join_all(tasks);
    let joined = tokio::time::timeout(std::time::Duration::from_secs(60), all)
        .await
        .expect("initiate/cleanup tasks wedged");
    for result in joined {
        result.expect("an initiate/cleanup task panicked");
    }
}

// -- T2 (OpenProject #172): the queued pair request on connect.
//
// The connection orchestrator re-sends a queued pair_request when a link
// comes up (src/services/connection_orchestrator.rs:72). It gets the
// timestamp from `pending_outgoing_timestamp`, so that lookup has to
// report the timestamp of the request that is actually queued — and
// nothing at all when there is no live request to re-send.

const PENDING_TS_DEVICE: &str = "pending-ts-device-aaaaaaaaaaaaaa";

#[tokio::test]
async fn test_pending_outgoing_timestamp_none_when_nothing_queued() {
    let (handler, _temp) = setup();

    assert_eq!(
        handler
            .pending_outgoing_timestamp(&PENDING_TS_DEVICE.to_string())
            .await,
        None,
        "no queued pair request must report no timestamp"
    );
}

#[tokio::test]
async fn test_pending_outgoing_timestamp_is_the_queued_request_timestamp() {
    let (handler, _temp) = setup();
    let device_id = PENDING_TS_DEVICE.to_string();

    let pair_timestamp = handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");

    // The timestamp the queue holds is the one the pair packet carries.
    let queued = handler
        .outgoing
        .read()
        .await
        .get(&device_id)
        .expect("the pair request must be queued")
        .pair_timestamp;
    assert_eq!(queued, pair_timestamp);

    // Give the queued request a timestamp no clock read could produce,
    // so the lookup can only report it by reading the queue.
    let marker = 1_234_567;
    handler
        .outgoing
        .write()
        .await
        .get_mut(&device_id)
        .expect("the pair request must be queued")
        .pair_timestamp = marker;

    assert_eq!(
        handler.pending_outgoing_timestamp(&device_id).await,
        Some(marker),
        "the queued request's own timestamp must be reported"
    );
}

#[tokio::test]
async fn test_pending_outgoing_timestamp_none_when_request_expired() {
    let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("Value expected to be present");
    // A negative timeout expires the request the moment it is queued,
    // whatever the clock resolution.
    let handler = PairingHandler::new(cert_manager).with_timeout(SignedDuration::from_millis(-1));

    let device_id = PENDING_TS_DEVICE.to_string();
    handler
        .initiate_pairing(&device_id)
        .await
        .expect("Value expected to be present");

    assert_eq!(
        handler.pending_outgoing_timestamp(&device_id).await,
        None,
        "an expired request must not be re-sent on connect"
    );
}

// -- The pairing races left open by #172.

/// The expiry sweep releases `outgoing` before it takes `incoming`. A
/// fresh request for the same device can stage its cert in that gap; the
/// sweep must drop only the cert of the request that expired, not the
/// fresh one (a later accept would otherwise pin nothing).
#[tokio::test]
async fn test_expiry_sweep_keeps_a_cert_staged_for_a_newer_request() {
    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager.init().expect("init");
    // Outgoing requests expire the moment they are made.
    let handler =
        Arc::new(PairingHandler::new(cert_manager).with_timeout(SignedDuration::from_millis(-1)));
    let device_id = "sweeprace-aaaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .initiate_pairing(&device_id)
        .await
        .expect("initiate");

    // Hold `incoming`, so the sweep stops after it has taken the expired
    // outgoing request and before it reaches the staged certs.
    let mut incoming = handler.incoming.write().await;
    let sweeper = {
        let handler = handler.clone();
        tokio::spawn(async move { handler.cleanup_expired().await })
    };
    // `try_read`, never an await on `outgoing` while `incoming` is held.
    // The count bounds one failure mode: a sweep that never takes the
    // request would otherwise spin this loop forever instead of failing.
    let mut spins = 0u32;
    while handler
        .outgoing
        .try_read()
        .map_or(true, |outgoing| outgoing.contains_key(&device_id))
    {
        spins += 1;
        assert!(
            spins < 1_000_000,
            "the sweep never took the expired request"
        );
        tokio::task::yield_now().await;
    }

    // In the gap: a fresh incoming request from the same device, with its
    // cert staged.
    let mut fresh = PairingRequest::new(device_id.clone());
    fresh.timeout = SignedDuration::from_secs(PAIR_ACCEPT_TIMEOUT_SECS);
    fresh.generation = handler.new_generation();
    let fresh_generation = fresh.generation;
    incoming.insert(device_id.clone(), fresh);
    // Staged directly: `stage_cert` would read `incoming`, held here.
    handler.pending_certs.write().await.insert(
        device_id.clone(),
        StagedCert {
            generation: Some(fresh_generation),
            der: make_external_cert_der(&device_id),
        },
    );
    drop(incoming);

    let removed = sweeper.await.expect("join").expect("sweep");
    assert_eq!(removed, 1, "the expired outgoing request is swept");
    assert!(
        handler.pending_certs.read().await.contains_key(&device_id),
        "the cert staged for the fresh request must survive the sweep"
    );
}

/// Accept and unpair for one device must not interleave. Here the
/// device still has its pin on disk from an earlier pairing (an unpair
/// whose cleanup failed) and a new pair request pending. An unpair that
/// checked `paired` before the accept marked the device paired saw "not
/// paired, pin on disk" and deleted the pin, and the accept, which
/// passed its identity gate on that same pin, then marked the device
/// paired with no pin. A paired device must have its pin.
async fn unpair_then_accept_with_paired_held(force: bool) {
    let (handler, _temp) = setup();
    let handler = Arc::new(handler);
    let device_id = "acceptrace-aaaaaaaaaaaaaaaaaaaaaa".to_string();

    // A full pairing writes the pin; dropping the in-memory entry leaves
    // the pin behind, the state a failed unpair cleanup leaves.
    handler
        .receive_pair_request(&device_id, Some(1_700_000_000))
        .await
        .expect("pair request");
    stage_test_cert(&handler, &device_id).await;
    handler.accept_pairing(&device_id).await.expect("accept");
    handler.paired.write().await.remove(&device_id);
    assert!(handler.cert_manager.has_peer_fingerprint(&device_id));
    // A new pair request, with no cert staged: the accept will anchor on
    // the pin already on disk.
    handler
        .receive_pair_request(&device_id, Some(1_700_000_001))
        .await
        .expect("second pair request");

    // Hold `paired`, then poll each call once by hand: the unpair runs up
    // to `paired` and parks there first, then the accept runs as far as
    // it can and parks. Each poll returning Pending is the proof the call
    // reached its wait, in that order; nothing depends on the scheduler.
    let paired_guard = handler.paired.write().await;
    let unpair = handler.unpair(&device_id);
    tokio::pin!(unpair);
    assert!(
        futures::poll!(unpair.as_mut()).is_pending(),
        "the unpair parks on `paired`"
    );
    let accept = async {
        if force {
            handler.force_accept_pairing(&device_id).await
        } else {
            handler.accept_pairing(&device_id).await
        }
    };
    tokio::pin!(accept);
    assert!(
        futures::poll!(accept.as_mut()).is_pending(),
        "the accept parks behind the unpair"
    );
    drop(paired_guard);
    unpair.await.expect("unpair removes the pin");
    let _ = accept.await;

    assert_eq!(
        handler.is_paired(&device_id).await,
        handler.cert_manager.has_peer_fingerprint(&device_id),
        "paired with no pin (or a pin left without a pairing)"
    );
}

#[tokio::test]
async fn test_unpair_and_accept_do_not_interleave() {
    unpair_then_accept_with_paired_held(false).await;
}

#[tokio::test]
async fn test_unpair_and_force_accept_do_not_interleave() {
    unpair_then_accept_with_paired_held(true).await;
}

/// An accept takes only the cert staged for the request it removed. A
/// newer request from the same device that staged its cert after that
/// removal keeps it; the accept must not pin it.
#[tokio::test]
async fn test_accept_does_not_take_a_newer_requests_cert() {
    let (handler, _temp) = setup();
    let handler = Arc::new(handler);
    let device_id = "takerace-aaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .receive_pair_request(&device_id, Some(1_700_000_000))
        .await
        .expect("pair request");
    // Request A has no cert staged (the accept will refuse on that), so
    // only a newer request's cert could make it pin anything.

    // Hold the staged certs: the accept removes request A, then parks.
    let mut certs = handler.pending_certs.write().await;
    let accept = {
        let (handler, id) = (handler.clone(), device_id.clone());
        tokio::spawn(async move { handler.accept_pairing(&id).await })
    };
    while handler
        .incoming
        .try_read()
        .map_or(true, |incoming| incoming.contains_key(&device_id))
    {
        tokio::task::yield_now().await;
    }
    // Request B arrives and stages its cert.
    let mut newer = PairingRequest::new(device_id.clone());
    newer.timeout = SignedDuration::from_secs(PAIR_ACCEPT_TIMEOUT_SECS);
    newer.generation = handler.new_generation();
    let newer_generation = newer.generation;
    handler
        .incoming
        .try_write()
        .expect("incoming is free")
        .insert(device_id.clone(), newer);
    certs.insert(
        device_id.clone(),
        StagedCert {
            generation: Some(newer_generation),
            der: make_external_cert_der(&device_id),
        },
    );
    drop(certs);

    let result = accept.await.expect("accept task");
    assert!(
        result.is_err(),
        "request A had no cert of its own: {result:?}"
    );
    assert!(!handler.cert_manager.has_peer_fingerprint(&device_id));
    assert!(
        handler
            .pending_certs
            .read()
            .await
            .get(&device_id)
            .is_some_and(|staged| staged.generation == Some(newer_generation)),
        "request B keeps its cert"
    );
}

/// A second initiate replaces the first outgoing request; the cert staged
/// for the first goes with it, or nothing would ever reap it.
#[tokio::test]
async fn test_reinitiate_retires_the_replaced_requests_cert() {
    let (handler, _temp) = setup();
    let device_id = "reinit-aaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler.initiate_pairing(&device_id).await.expect("first");
    stage_test_cert(&handler, &device_id).await;
    handler.initiate_pairing(&device_id).await.expect("second");
    assert!(
        !handler.pending_certs.read().await.contains_key(&device_id),
        "the replaced request's cert must not outlive it"
    );
}

/// A pair request publishes itself, then stages its cert. If the request
/// is rejected in between, the cert staged after must not stay behind.
#[tokio::test]
async fn test_cert_staged_after_its_request_was_rejected_is_dropped() {
    let (handler, _temp) = setup();
    let handler = Arc::new(handler);
    let device_id = "stagerace-aaaaaaaaaaaaaaaaaaaaaaa".to_string();

    // Hold the staged certs: the request lands in `incoming`, then the
    // staging parks.
    let certs = handler.pending_certs.write().await;
    let receive = {
        let (handler, id) = (handler.clone(), device_id.clone());
        tokio::spawn(async move {
            handler
                .receive_pair_request_with_cert(
                    &id,
                    Some(1_700_000_000),
                    Some(make_external_cert_der(&id)),
                )
                .await
        })
    };
    while !handler
        .incoming
        .try_read()
        .is_ok_and(|incoming| incoming.contains_key(&device_id))
    {
        tokio::task::yield_now().await;
    }
    // The reject lands in the gap (its cert removal found nothing staged).
    handler
        .incoming
        .try_write()
        .expect("incoming is free")
        .remove(&device_id);
    drop(certs);

    let _ = receive.await.expect("receive task");
    assert!(
        !handler.pending_certs.read().await.contains_key(&device_id),
        "a cert whose request is gone must not stay staged"
    );
}

/// A reject removes the requests first and their certs after: a cert
/// staged (and re-checked against a still-pending request) while the
/// reject was on its way must not outlive the reject.
#[tokio::test]
async fn test_reject_takes_a_cert_staged_while_it_ran() {
    let (handler, _temp) = setup();
    let handler = Arc::new(handler);
    let device_id = "rejectrace-aaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .receive_pair_request(&device_id, Some(1_700_000_000))
        .await
        .expect("pair request");
    let generation = handler.incoming.read().await[&device_id].generation;

    // Hold `outgoing`: the reject parks before it removes any request.
    let outgoing = handler.outgoing.write().await;
    let reject = {
        let (handler, id) = (handler.clone(), device_id.clone());
        tokio::spawn(async move { handler.reject_pairing(&id).await })
    };
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert!(
        !reject.is_finished(),
        "the reject must be parked on `outgoing`"
    );
    // The stager inserts its cert; its re-check saw the request pending.
    handler.pending_certs.write().await.insert(
        device_id.clone(),
        StagedCert {
            generation: Some(generation),
            der: make_external_cert_der(&device_id),
        },
    );
    drop(outgoing);

    reject.await.expect("reject task").expect("reject");
    assert!(
        !handler.pending_certs.read().await.contains_key(&device_id),
        "the rejected request's cert must go with it"
    );
}

/// A cert staged late for a replaced request must not overwrite the cert
/// already staged for the request that replaced it.
#[tokio::test]
async fn test_late_cert_for_a_replaced_request_keeps_the_newer_cert() {
    let (handler, _temp) = setup();
    let device_id = "latestage-aaaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler.initiate_pairing(&device_id).await.expect("first");
    let first = handler
        .outgoing
        .read()
        .await
        .get(&device_id)
        .map(|r| r.generation)
        .expect("first request");
    handler.initiate_pairing(&device_id).await.expect("second");
    let newer = make_external_cert_der(&device_id);
    handler
        .set_pending_peer_cert(&device_id, newer.clone())
        .await;

    // The first initiation's staging, resuming after it was replaced.
    handler
        .stage_cert(&device_id, Some(first), b"stale".to_vec())
        .await;

    let staged = handler.pending_certs.read().await.get(&device_id).cloned();
    assert_eq!(
        staged.map(|s| s.der),
        Some(newer),
        "the newer request's cert must stay staged"
    );
}

/// The verification key pairs a request's timestamp with the cert staged
/// for that same request, never with one staged for another.
#[tokio::test]
async fn test_verification_key_ignores_a_cert_staged_for_another_request() {
    let temp_dir = tempfile::TempDir::new().expect("temp dir");
    let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
    cert_manager
        .ensure_own_certificate("test-daemon-aaaaaaaaaaaaaaaaaaaaaa", "Test Daemon")
        .expect("own cert");
    let device_id = "saspair-aaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let (cert_pem, _) = cert_manager
        .generate_certificate(&device_id, "Peer")
        .expect("peer cert");
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .expect("pem")
        .to_der()
        .expect("der");
    let handler = PairingHandler::new(cert_manager.clone());
    handler
        .receive_pair_request_with_cert(
            &device_id,
            Some(jiff::Timestamp::now().as_second()),
            Some(cert_der),
        )
        .await
        .expect("pair request");
    let staged = |offset: u64| {
        let handler = &handler;
        let device_id = &device_id;
        async move {
            let mut certs = handler.pending_certs.write().await;
            let cert = certs.get_mut(device_id).expect("staged");
            let generation = handler
                .incoming
                .try_read()
                .expect("incoming free")
                .get(device_id)
                .map(|r| r.generation)
                .expect("request");
            cert.generation = Some(generation + offset);
        }
    };
    staged(0).await;
    assert!(
        matches!(handler.get_verification_key(&device_id).await, Ok(Some(_))),
        "control: the request's own cert gives a key"
    );
    staged(1).await;
    let key = handler.get_verification_key(&device_id).await;
    assert!(
        !matches!(key, Ok(Some(_))),
        "no key from another request's cert, got {key:?}"
    );
}

/// A cert staged late with no request to belong to must not replace one
/// staged for a request: the untagged one would match any request.
#[tokio::test]
async fn test_late_untagged_cert_keeps_a_tagged_cert() {
    let (handler, _temp) = setup();
    let device_id = "untagged-aaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .initiate_pairing(&device_id)
        .await
        .expect("initiate");
    let staged = make_external_cert_der(&device_id);
    handler
        .set_pending_peer_cert(&device_id, staged.clone())
        .await;

    handler
        .stage_cert(&device_id, None, b"untagged".to_vec())
        .await;

    let kept = handler.pending_certs.read().await.get(&device_id).cloned();
    assert_eq!(kept.map(|s| s.der), Some(staged));
}

/// The device's request ran out, and one from here is waiting.
#[tokio::test]
async fn a_timeout_is_not_told_of_while_another_request_waits() {
    let (handler, _temp) = setup();
    let handler = handler.with_accept_timeout(SignedDuration::from_millis(1));
    let peer = "peer-both-ways-aaaaaaaaaaaaaaaaaa".to_string();
    handler
        .receive_pair_request(&peer, None)
        .await
        .expect("asked");
    handler.initiate_pairing(&peer).await.expect("asked back");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    handler.cleanup_expired().await.expect("swept");
    assert_eq!(handler.failure(&peer), None);

    let alone = "peer-one-way-aaaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .receive_pair_request(&alone, None)
        .await
        .expect("asked");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    handler.cleanup_expired().await.expect("swept");
    assert_eq!(handler.failure(&alone), Some(PairingFailure::TimedOut));
}

/// What went wrong before does not stay with a pairing that came about.
#[tokio::test]
async fn a_paired_device_has_no_failure() {
    let (handler, _temp) = setup();
    let peer = "peer-after-all-aaaaaaaaaaaaaaaaaaa".to_string();
    handler
        .receive_pair_request(&peer, None)
        .await
        .expect("asked");
    handler.failed(&peer, PairingFailure::ClocksDiffer);
    stage_test_cert(&handler, &peer).await;
    handler.accept_pairing(&peer).await.expect("paired");
    assert_eq!(handler.failure(&peer), None);

    handler.failed(&peer, PairingFailure::ClocksDiffer);
    handler.force_accept_pairing(&peer).await.expect("paired");
    assert_eq!(handler.failure(&peer), None);
}

/// An upstream wire fixture: type and body.
fn upstream(name: &str) -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/upstream-wire/pairing")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture reads"))
        .expect("fixture parses")
}

/// The keys of a JSON object.
fn keys(body: &serde_json::Value) -> std::collections::BTreeSet<String> {
    body.as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect()
}

/// The pair packets this program builds are the ones upstream sends. Its
/// answers have the time besides: to a device that forgot having asked, an
/// acceptance is a request, and one without the time is refused.
#[tokio::test]
async fn the_pair_packets_it_builds_have_the_upstream_keys() {
    let request = crate::protocol::types::Packet::pair_request();
    let wire = upstream("request.json");
    assert_eq!(request.packet_type, wire["type"]);
    assert_eq!(keys(&request.body), keys(&wire["body"]));
    let timestamp = request.body["timestamp"].as_i64().expect("in seconds");
    let now = jiff::Timestamp::now().as_second();
    assert!(
        (timestamp - now).abs() < 60,
        "the timestamp must be in seconds, within a minute of now: {timestamp} vs {now}"
    );

    for (accepted, name) in [(true, "accept.json"), (false, "reject.json")] {
        let answer = crate::protocol::types::Packet::pair_response(accepted);
        let wire = upstream(name);
        assert_eq!(answer.packet_type, wire["type"], "{name}");
        assert_eq!(answer.body["pair"], wire["body"]["pair"], "{name}");
        let mut expected = keys(&wire["body"]);
        expected.extend(keys(&request.body));
        assert_eq!(keys(&answer.body), expected, "{name}");
    }
}
