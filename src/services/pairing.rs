//! Pairing with a device
//!
//! Single Responsibility: ask a device to pair, answer its request, end
//! one that is waiting, and show a request on the desktop.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use tokio::sync::broadcast::error::RecvError;
use tracing::{info, warn};

use crate::app::AppState;
use crate::config::alerts::Occasion;
use crate::device::types::{DeviceEvent, DeviceId, PairingFailure};
use crate::plugins::desktop_popup::{Popup, Stays};
use crate::protocol::pairing::Asked;
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};

/// What [`accept_or_ask`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Paired {
    Now,
    Asked,
}

/// Accept the device's pending request, or ask it to pair when it has none.
/// Run it in a task its caller cannot drop: cut off after the yes is sent,
/// the phone would be paired and we would not.
pub(crate) async fn accept_or_ask(state: &Arc<AppState>, device_id: &DeviceId) -> Result<Paired> {
    loop {
        let answering = state.pairing_handler.one_answer_at_a_time().await;
        if let Some(asked) = asked_now(state, device_id).await {
            accept(state, device_id, &asked).await?;
            return Ok(Paired::Now);
        }
        // Asking one device does not hold up an answer to another.
        drop(answering);
        if ask(state, device_id).await? {
            return Ok(Paired::Asked);
        }
    }
}

/// The device's request, with the key of the certificate it has now.
async fn asked_now(state: &AppState, device_id: &DeviceId) -> Option<Asked> {
    if state.pairing_handler.has_incoming_request(device_id).await {
        stage_certificate(state, device_id).await;
    }
    state.pairing_handler.asked(device_id).await
}

/// Accept the request if it is still the one that was shown.
pub(crate) async fn accept_shown(
    state: &Arc<AppState>,
    device_id: &DeviceId,
    shown: &Asked,
) -> Result<()> {
    let _answering = state.pairing_handler.one_answer_at_a_time().await;
    accept(state, device_id, shown).await
}

/// Accept the request as it was shown. The caller holds
/// `one_answer_at_a_time`.
async fn accept(state: &Arc<AppState>, device_id: &DeviceId, shown: &Asked) -> Result<()> {
    let pairing = &state.pairing_handler;
    let _step = pairing.one_step_at_a_time(device_id).await;
    if asked_now(state, device_id).await.as_ref() != Some(shown) {
        return Err(Error::NoPendingPairRequest(device_id.clone()));
    }

    // Identity anchor pre-check (vk #1056, panel f07ea4a3): the
    // cert-anchor gate inside accept_pairing can REFUSE, and the
    // send below runs first — a post-send refusal would leave the
    // peer believing it is paired while we persist nothing (no
    // unwind exists on that path). Refuse here, before pair:true
    // goes on the wire.
    if !pairing.has_identity_anchor(device_id).await {
        let _ = pairing
            .end_request(device_id, PairingFailure::NotReachable)
            .await;
        return Err(Error::PairingRejected(format!(
            "Refusing pairing with {device_id}: no peer certificate (pending or pinned) was \
             presented; cert-less pairings are not accepted"
        )));
    }

    // Android acceptPairing (PairingHandler.kt:174-190): the pairing
    // completes onSend success; a failed send (or an unreachable peer)
    // fails the pairing instead — send FIRST, mark paired after, or a
    // send failure leaves us paired while the peer isn't.
    if let Err(e) = send(state, device_id, &Packet::pair_response(true)).await {
        let _ = pairing
            .end_request(device_id, PairingFailure::NotReachable)
            .await;
        return Err(e);
    }

    if let Err(e) = pairing.accept_asked(device_id, shown).await {
        take_back_the_yes(state, device_id, &e).await;
        return Err(e);
    }

    // late-pairing plugin init: pairing just completed on a connection that was UNPAIRED
    // at connect time, so no connect-time plugin notify ever fired —
    // send the init advertisements (runcommand list, …) now or the
    // phone sees nothing until reconnect.
    //
    // Spawned, like every other caller: the advertisement path waits
    // briefly for a live link, and holding the answer back for that wait
    // would be reporting a pairing that is already complete.
    let state = state.clone();
    let device_id = device_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        super::plugin_init::send_plugin_init_packets(&state, &device_id).await;
    });
    Ok(())
}

/// Accepting failed after the phone was sent our yes, so it shows the
/// pairing as done: tell it no. Not when the request was gone because
/// another accept of it has just completed this same pairing.
pub(crate) async fn take_back_the_yes(
    state: &Arc<AppState>,
    device_id: &DeviceId,
    failure: &Error,
) {
    let done_by_another = matches!(failure, Error::NoPendingPairRequest(_))
        && state.pairing_handler.is_paired(device_id).await;
    if !done_by_another {
        super::device_removal::notify_peer_unpair(state, device_id).await;
    }
}

/// Returns `false` when the device has asked by now: that is to be answered.
/// Our request would pass for the yes on its side, and not on ours.
async fn ask(state: &Arc<AppState>, device_id: &DeviceId) -> Result<bool> {
    let pairing = &state.pairing_handler;
    let _step = pairing.one_step_at_a_time(device_id).await;
    if pairing.has_incoming_request(device_id).await {
        return Ok(false);
    }
    let timestamp = pairing.initiate_pairing(device_id).await?;
    // Without the certificate there is no key to show.
    stage_certificate(state, device_id).await;
    // Carrying the SAME timestamp the handler recorded, or the two sides
    // compute different keys.
    let request = Packet::pair_request_with_timestamp(timestamp);
    if let Err(e) = send(state, device_id, &request).await {
        let _ = pairing
            .end_request(device_id, PairingFailure::NotReachable)
            .await;
        return Err(e);
    }
    let [timeout, _] = pairing.timeouts();
    expire_after(state, timeout);
    Ok(true)
}

/// Say no to the device's request, or take ours back.
pub(crate) async fn end(state: &AppState, device_id: &DeviceId) -> Result<()> {
    let _step = state.pairing_handler.one_step_at_a_time(device_id).await;
    end_now(state, device_id).await
}

/// Say no to the request that was shown.
pub(crate) async fn reject(state: &AppState, device_id: &DeviceId, shown: &Asked) -> Result<()> {
    let _step = state.pairing_handler.one_step_at_a_time(device_id).await;
    if state.pairing_handler.asked(device_id).await.as_ref() != Some(shown) {
        return Err(Error::NoPendingPairRequest(device_id.clone()));
    }
    end_now(state, device_id).await
}

/// Nobody answered in time: the other side may still be waiting.
async fn timed_out(state: &AppState, device_id: &DeviceId) {
    let pairing = &state.pairing_handler;
    let _step = pairing.one_step_at_a_time(device_id).await;
    // Not while another request, or a pairing, has taken its place.
    if !pairing.has_pending_request(device_id).await && !pairing.is_paired(device_id).await {
        super::device_removal::notify_peer_unpair(state, device_id).await;
    }
}

async fn end_now(state: &AppState, device_id: &DeviceId) -> Result<()> {
    state
        .pairing_handler
        .end_request(device_id, PairingFailure::CancelledHere)
        .await?;
    super::device_removal::notify_peer_unpair(state, device_id).await;
    Ok(())
}

/// So that accept_pairing can persist it (verify-before-write: this is the
/// only write path).
async fn stage_certificate(state: &AppState, device_id: &DeviceId) {
    let certificate = state
        .connection_manager
        .get_peer_certificate(device_id)
        .await;
    if let Some(certificate) = certificate {
        state
            .pairing_handler
            .set_pending_peer_cert(device_id, certificate)
            .await;
    }
}

async fn send(state: &AppState, device_id: &DeviceId, packet: &Packet) -> Result<()> {
    if !state.connection_manager.is_connected(device_id).await {
        return Err(Error::ConnectionError(format!(
            "Device {device_id} is not connected"
        )));
    }
    state
        .connection_manager
        .send_packet(device_id, packet)
        .await
}

/// End the requests nobody answered, once this one's time is up.
fn expire_after(state: &Arc<AppState>, timeout: SignedDuration) {
    let state = state.clone();
    tokio::spawn(async move {
        // A moment past it: until then the request still stands.
        let timeout = timeout.unsigned_abs() + Duration::from_millis(100);
        tokio::time::sleep(timeout).await;
        let _ = state.pairing_handler.cleanup_expired().await;
    });
}

const CLOCK_POPUP_EVERY: Duration = Duration::from_secs(30);

/// Show each request on the desktop, and end what nobody answers.
pub(crate) fn watch(state: &Arc<AppState>) {
    let mut events = state.broadcaster.subscribe();
    let state = state.clone();
    tokio::spawn(async move {
        let mut shown: HashMap<DeviceId, Asked> = HashMap::new();
        let mut clock_shown: Option<tokio::time::Instant> = None;
        loop {
            let event = tokio::select! {
                () = state.shutdown.cancelled() => return,
                event = events.recv() => event,
            };
            match event {
                Ok(DeviceEvent::PairRequested { device_id, .. }) => {
                    let Some(asked) = state.pairing_handler.asked(&device_id).await else {
                        continue;
                    };
                    let waiting = state.pairing_handler.incoming_requests().await;
                    shown.retain(|id, _| waiting.contains(id));
                    // Shown once: a device that repeats it would fill the
                    // screen.
                    if shown.insert(device_id.clone(), asked.clone()).as_ref() == Some(&asked) {
                        continue;
                    }
                    let [_, timeout] = state.pairing_handler.timeouts();
                    expire_after(&state, timeout);
                    let events = state.broadcaster.subscribe();
                    tokio::spawn(show_request(state.clone(), device_id, asked, events));
                }
                // As upstream (pairinghandler.cpp, pairingTimeout).
                Ok(DeviceEvent::PairingFailed {
                    device_id,
                    reason: PairingFailure::TimedOut,
                }) => {
                    // A link that is dead holds up the telling.
                    let state = state.clone();
                    tokio::spawn(async move { timed_out(&state, &device_id).await });
                }
                // Nobody else is told: the request never became one.
                Ok(DeviceEvent::PairingFailed {
                    device_id,
                    reason: PairingFailure::ClocksDiffer,
                }) => {
                    // Anyone on the network can make this happen, and as
                    // often as they like.
                    if clock_shown.is_some_and(|at| at.elapsed() < CLOCK_POPUP_EVERY) {
                        continue;
                    }
                    clock_shown = Some(tokio::time::Instant::now());
                    let state = state.clone();
                    tokio::spawn(async move {
                        let summary = |name: &str| tr!("{name} could not pair", name);
                        let body =
                            tr!("Its clock and this computer's are more than half an hour apart.");
                        state
                            .popups
                            .show(&device_id, Occasion::Pairing, summary, body)
                            .await;
                    });
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    });
}

/// A popup for the device's request, until it is answered here or there.
async fn show_request(
    state: Arc<AppState>,
    device_id: DeviceId,
    asked: Asked,
    mut events: tokio::sync::broadcast::Receiver<DeviceEvent>,
) {
    const ACCEPT: &str = "accept";
    const REJECT: &str = "reject";
    let Some(name) = state.popups.device_name(&device_id).await else {
        return;
    };
    let body = match &asked.key {
        Some(key) => tr!("Accept only if the device shows the same key: {key}", key),
        None => tr!("The device gave no key to compare.").to_string(),
    };
    let popup = Popup {
        summary: tr!("{name} wants to pair", name),
        body,
        buttons: vec![(ACCEPT, tr!("Accept")), (REJECT, tr!("Reject"))],
        stays: Stays::OnScreen,
        about: Some(Occasion::Pairing),
        ..Popup::default()
    };
    let Some(mut popup) = state.popups.post(&device_id, popup).await else {
        return;
    };
    let still_this_one =
        || async { state.pairing_handler.asked(&device_id).await.as_ref() == Some(&asked) };
    loop {
        // Asked after the subscription, so an end in between is not missed.
        if !still_this_one().await {
            return popup.close().await;
        }
        tokio::select! {
            () = state.shutdown.cancelled() => return popup.close().await,
            button = popup.answer() => {
                let answered = match button.as_deref() {
                    Some(ACCEPT) => accept_shown(&state, &device_id, &asked).await,
                    Some(REJECT) => reject(&state, &device_id, &asked).await,
                    // Closed without an answer: it can still be answered
                    // elsewhere, until its time is up.
                    _ => return,
                };
                match answered {
                    Ok(()) => info!(device_id = %device_id, ?button, event = "pair_request_answered", "Answered on the desktop"),
                    Err(e) => warn!(device_id = %device_id, ?button, error = %e, event = "pair_answer_failed", "The answer given on the desktop came to nothing"),
                }
                return popup.close().await;
            }
            // Any of them may have ended the request.
            event = events.recv() => if matches!(event, Err(RecvError::Closed)) {
                return popup.close().await;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::{Device, DeviceType};
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::protocol::{ConnectionManager, PairState};

    /// The daemon linked to a device it is not paired with, and a desktop.
    struct Rig {
        state: Arc<AppState>,
        peer: Arc<ConnectionManager>,
        desktop: Desktop,
        server: tokio::task::JoinHandle<()>,
        _dirs: [tempfile::TempDir; 2],
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    fn peer_id() -> DeviceId {
        PEER_ID.to_string()
    }

    async fn rig() -> Rig {
        let (state, dir) = test_state();
        state
            .cert_manager
            .ensure_own_certificate(OUR_ID, "Us")
            .expect("certificate");
        let (peer, server, peer_dir) = connect_peer(&state).await;
        let device = Device::new(peer_id(), "My phone".to_string(), DeviceType::Phone, 8);
        state.registry.add_announced(device).await.expect("device");
        let desktop = Desktop::start().await;
        desktop.show(&state.popups, state.registry.clone()).await;
        watch(&state);
        Rig {
            state,
            peer,
            desktop,
            server,
            _dirs: [dir, peer_dir],
        }
    }

    impl Rig {
        /// The device asks to pair, its clock this many seconds off.
        async fn device_asks(&self, off: i64) {
            let generation = self
                .state
                .connection_manager
                .get_generation(&peer_id())
                .await;
            let now = jiff::Timestamp::now().as_second();
            let request = Packet::pair_request_with_timestamp(now + off);
            crate::protocol::pairing::link_packets::handle_pair_packet(
                self.state.clone(),
                &peer_id(),
                generation.expect("linked"),
                &request,
                &mut false,
            )
            .await;
        }

        /// What the device is told next: yes or no.
        async fn device_is_told(&self) -> bool {
            let us = OUR_ID.to_string();
            // The wait for a packet ends after 30 s, about when ours does.
            for _ in 0..2 {
                if let Ok(packet) = self.peer.recv_packet(&us).await {
                    return packet.body["pair"].as_bool().expect("yes or no");
                }
            }
            panic!("the device was told nothing");
        }

        async fn pair_state(&self) -> PairState {
            self.state.pairing_handler.pair_state(&peer_id()).await
        }

        fn failure(&self) -> Option<PairingFailure> {
            self.state.pairing_handler.failure(&peer_id())
        }
    }

    #[tokio::test]
    async fn a_request_is_accepted_from_its_popup() {
        let rig = rig().await;
        rig.device_asks(0).await;
        let popup = rig.desktop.popup(1).await;
        let pairing = &rig.state.pairing_handler;
        let key = pairing.get_verification_key(&peer_id()).await;
        let key = key.expect("readable").expect("a key");
        assert_eq!(popup.summary, "My phone wants to pair");
        assert!(popup.body.contains(&key), "{}", popup.body);
        // Asked again, it is still the one request.
        rig.device_asks(0).await;

        rig.desktop.press(1, "accept").await;
        assert!(rig.device_is_told().await);
        until(|| rig.desktop.closed() == [1]).await;
        assert_eq!(rig.pair_state().await, PairState::Paired);
        assert_eq!(rig.desktop.count(), 1);
        assert_eq!(rig.state.cert_manager.pairing_key(PEER_ID), Some(key));
    }

    #[tokio::test]
    async fn a_request_is_rejected_from_its_popup() {
        let rig = rig().await;
        rig.device_asks(0).await;
        rig.desktop.popup(1).await;
        rig.desktop.press(1, "reject").await;
        assert!(!rig.device_is_told().await);
        until(|| rig.desktop.closed() == [1]).await;
        assert_eq!(rig.pair_state().await, PairState::NotPaired);
        assert_eq!(rig.failure(), Some(PairingFailure::CancelledHere));
    }

    #[tokio::test]
    async fn a_request_answered_elsewhere_takes_its_popup_along() {
        let rig = rig().await;
        rig.device_asks(0).await;
        rig.desktop.popup(1).await;
        end(&rig.state, &peer_id()).await.expect("ended");
        until(|| rig.desktop.closed() == [1]).await;
    }

    /// A popup the user closes leaves the request to the page.
    #[tokio::test]
    async fn a_dismissed_popup_answers_nothing() {
        let rig = rig().await;
        rig.device_asks(0).await;
        rig.desktop.popup(1).await;
        rig.desktop.dismiss(1).await;
        rig.device_asks(0).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(rig.desktop.count(), 1, "nor does it come back");
        assert_eq!(rig.pair_state().await, PairState::RequestedByPeer);
        let paired = accept_or_ask(&rig.state, &peer_id()).await;
        assert_eq!(paired.expect("accepted"), Paired::Now);
        assert_eq!(rig.failure(), None);
    }

    /// The key on the popup is the one the user compared.
    #[tokio::test]
    async fn the_yes_is_for_the_key_shown() {
        let rig = rig().await;
        rig.device_asks(0).await;
        let pairing = &rig.state.pairing_handler;
        let mut other = pairing.asked(&peer_id()).await.expect("asked");
        other.key = Some("00000000".to_string());
        let accepted = accept(&rig.state, &peer_id(), &other).await;
        assert!(matches!(accepted, Err(Error::NoPendingPairRequest(_))));
        let rejected = reject(&rig.state, &peer_id(), &other).await;
        assert!(matches!(rejected, Err(Error::NoPendingPairRequest(_))));
        assert_eq!(rig.pair_state().await, PairState::RequestedByPeer);
    }

    /// Protocol 7 has no key to tell two requests apart.
    #[tokio::test]
    async fn a_popup_does_not_answer_the_request_after_its_own() {
        let rig = rig().await;
        let pairing = &rig.state.pairing_handler;
        let phone = peer_id();
        let ask = || pairing.receive_pair_request(&phone, None);
        ask().await.expect("asked");
        let first = pairing.asked(&peer_id()).await.expect("waiting");
        assert_eq!(first.key, None);
        end(&rig.state, &peer_id()).await.expect("ended");
        ask().await.expect("asked again");
        assert!(accept(&rig.state, &peer_id(), &first).await.is_err());
        assert!(reject(&rig.state, &peer_id(), &first).await.is_err());
        assert_eq!(rig.pair_state().await, PairState::RequestedByPeer);
    }

    /// The no to the request that ran out would end the one made since.
    /// Both press "pair" at once: its request comes in before ours is out.
    #[tokio::test]
    async fn a_device_that_is_asking_is_not_asked() {
        let rig = rig().await;
        let pairing = &rig.state.pairing_handler;
        let step = pairing.one_step_at_a_time(&peer_id()).await;
        let state = rig.state.clone();
        let asking = tokio::spawn(async move { accept_or_ask(&state, &peer_id()).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let asked = pairing.receive_pair_request(&peer_id(), None).await;
        asked.expect("asked");
        drop(step);
        let both = asking.await.expect("ran").expect("paired");
        assert_eq!(both, Paired::Now);
        assert!(rig.device_is_told().await, "yes");
        assert_eq!(rig.pair_state().await, PairState::Paired);
    }

    #[tokio::test]
    async fn a_late_timeout_does_not_end_the_next_request() {
        let rig = rig().await;
        accept_or_ask(&rig.state, &peer_id()).await.expect("asked");
        assert!(rig.device_is_told().await);
        timed_out(&rig.state, &peer_id()).await;
        end(&rig.state, &peer_id()).await.expect("ended");
        assert!(!rig.device_is_told().await);
        accept_or_ask(&rig.state, &peer_id()).await.expect("asked");
        assert!(rig.device_is_told().await, "told no once, not twice");
    }

    /// A no waits for what is being sent to the device, and the next
    /// request for the no.
    #[tokio::test]
    async fn what_a_device_is_told_goes_in_order() {
        let rig = rig().await;
        let phone = peer_id();
        let pairing = &rig.state.pairing_handler;
        let step = pairing.one_step_at_a_time(&phone).await;
        let state = rig.state.clone();
        let asking = tokio::spawn(async move { accept_or_ask(&state, &peer_id()).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(rig.pair_state().await, PairState::NotPaired);
        let other = "another-device-aaaaaaaaaaaaaaaaaa".to_string();
        drop(rig.state.pairing_handler.one_step_at_a_time(&other).await);
        drop(step);
        asking.await.expect("ran").expect("asked");
        assert_eq!(rig.pair_state().await, PairState::Requested);
    }

    #[tokio::test]
    async fn a_request_nobody_answers_ends() {
        let rig = rig().await;
        rig.device_asks(0).await;
        rig.desktop.popup(1).await;
        assert!(!rig.device_is_told().await);
        until(|| rig.desktop.closed() == [1]).await;
        assert_eq!(rig.pair_state().await, PairState::NotPaired);
        assert_eq!(rig.failure(), Some(PairingFailure::TimedOut));
    }

    #[tokio::test]
    async fn a_request_from_here_that_nobody_answers_ends() {
        let rig = rig().await;
        let asked = accept_or_ask(&rig.state, &peer_id()).await;
        assert_eq!(asked.expect("asked"), Paired::Asked);
        assert!(rig.device_is_told().await);
        assert_eq!(rig.failure(), None);
        assert!(!rig.device_is_told().await);
        assert_eq!(rig.failure(), Some(PairingFailure::TimedOut));
        assert_eq!(rig.desktop.count(), 0);
    }

    #[tokio::test]
    async fn a_request_from_here_is_taken_back() {
        let rig = rig().await;
        assert!(end(&rig.state, &peer_id()).await.is_err(), "none to end");
        accept_or_ask(&rig.state, &peer_id()).await.expect("asked");
        assert!(rig.device_is_told().await);
        end(&rig.state, &peer_id()).await.expect("ended");
        assert!(!rig.device_is_told().await);
        assert_eq!(rig.pair_state().await, PairState::NotPaired);
        // A new one starts afresh.
        accept_or_ask(&rig.state, &peer_id()).await.expect("asked");
        assert_eq!(rig.failure(), None);
    }

    #[tokio::test]
    async fn a_device_whose_clock_differs_is_reported() {
        let rig = rig().await;
        rig.device_asks(3600).await;
        let popup = rig.desktop.popup(1).await;
        assert_eq!(popup.summary, "My phone could not pair");
        assert_eq!(rig.pair_state().await, PairState::NotPaired);
        assert_eq!(rig.failure(), Some(PairingFailure::ClocksDiffer));
        // Over and over, it does not fill the screen.
        rig.device_asks(3600).await;
        rig.device_asks(0).await;
        assert_eq!(rig.desktop.popup(2).await.summary, "My phone wants to pair");
    }

    #[tokio::test]
    async fn a_device_out_of_reach_is_not_asked() {
        let (state, _dir) = test_state();
        let asked = accept_or_ask(&state, &peer_id()).await;
        assert!(asked.is_err());
        let pairing = &state.pairing_handler;
        assert_eq!(pairing.pair_state(&peer_id()).await, PairState::NotPaired);
        let failure = pairing.failure(&peer_id());
        assert_eq!(failure, Some(PairingFailure::NotReachable));
    }
}
