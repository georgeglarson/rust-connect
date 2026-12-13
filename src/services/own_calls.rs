//! Calls on this computer's own modem
//!
//! Single Responsibility: notice them in ModemManager, tell the devices that
//! show calls, and ring silently when one of them asks for it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tracing::{debug, info};
use zbus::message::Type;
use zbus::wire::OwnedObjectPath;
use zbus::MatchRule;

use crate::app::AppState;
use crate::plugins::mmtelephony::{MmTelephonyPlugin, CALL, PLUGIN_NAME};
use crate::plugins::CallVolume;

const MODEMS: &str = "org.freedesktop.ModemManager1";

/// The bus is looked for again after this long.
const AGAIN: Duration = Duration::from_secs(60);

/// Whose call it is, for what changes the volume for calls.
const OWN: &str = "this computer";

#[zbus::proxy(
    interface = "org.freedesktop.ModemManager1.Call",
    default_service = "org.freedesktop.ModemManager1"
)]
trait Call {
    // It may be a hidden one at first, and known later.
    #[zbus(property(emits_changed_signal = "false"))]
    fn number(&self) -> zbus::Result<String>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn state(&self) -> zbus::Result<i32>;
}

/// Called from the production entry point only: the modem of whoever runs
/// the tests is none of theirs.
pub(crate) fn watch(state: &Arc<AppState>) {
    let state = state.clone();
    tokio::spawn(async move {
        let following = async {
            loop {
                let ended = match zbus::Connection::system().await {
                    Ok(bus) => follow(&state, &bus).await,
                    Err(error) => Err(error),
                };
                debug!(error = ?ended.err(), event = "own_calls_unknown", "The system bus is not there to tell of calls");
                tokio::time::sleep(AGAIN).await;
            }
        };
        tokio::select! {
            () = state.shutdown.cancelled() => {}
            () = following => {}
        }
    });
}

/// The daemon stops, so nobody hears any more how a call ends.
pub(crate) async fn end(state: &AppState) {
    state.plugins.pausemusic.call_over(OWN).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Now {
    Event(&'static str),
    Over,
    /// Dialing, held, and other things no device shows.
    Other,
}

/// `MMCallState`.
fn now(state: i32) -> Now {
    match state {
        3 => Now::Event("ringing"),
        4 => Now::Event("talking"),
        7 => Now::Over,
        _ => Now::Other,
    }
}

/// What the devices were told last of a call.
struct Told {
    event: &'static str,
    number: String,
}

/// Until the bus is gone.
async fn follow(state: &AppState, bus: &zbus::Connection) -> zbus::Result<()> {
    let mut told = HashMap::new();
    let mut silent = false;
    let ended = listen(state, bus, &mut told, &mut silent).await;
    // How they go on is not heard any more.
    let calls: Vec<_> = told.keys().cloned().collect();
    for call in calls {
        over(state, &mut told, &call).await;
    }
    if silent {
        state.plugins.pausemusic.call_over(OWN).await;
    }
    ended
}

async fn listen(
    state: &AppState,
    bus: &zbus::Connection,
    told: &mut HashMap<OwnedObjectPath, Told>,
    silent: &mut bool,
) -> zbus::Result<()> {
    let of_modems = || MatchRule::builder().msg_type(Type::Signal).sender(MODEMS);
    // Of every modem, also one that is plugged in later.
    let calls = of_modems().interface("org.freedesktop.ModemManager1.Modem.Voice");
    let changes = of_modems().interface("org.freedesktop.ModemManager1.Call");
    let mut calls = zbus::MessageStream::for_match_rule(calls.build()?, bus, None).await?;
    let mut changes = zbus::MessageStream::for_match_rule(changes.build()?, bus, None).await?;
    let daemon = zbus::fdo::DBusProxy::new(bus).await?;
    let mut gone = daemon
        .receive_name_owner_changed_with_args(&[(0, MODEMS)])
        .await?;
    loop {
        tokio::select! {
            message = calls.next() => {
                let Some(message) = message else { break };
                let message = message?;
                let Ok(call) = message.body().deserialize::<OwnedObjectPath>() else { continue };
                let header = message.header();
                match header.member().map(|member| member.as_str()) {
                    Some("CallAdded") => look(state, bus, told, call).await,
                    Some("CallDeleted") => over(state, told, &call).await,
                    _ => {}
                }
            }
            message = changes.next() => {
                let Some(message) = message else { break };
                let message = message?;
                let header = message.header();
                let is_state = header.member().is_some_and(|m| m.as_str() == "StateChanged");
                if let Some(path) = header.path().filter(|_| is_state) {
                    look(state, bus, told, path.to_owned().into()).await;
                }
            }
            change = gone.next() => {
                let Some(change) = change else { break };
                if change.args()?.new_owner().is_some() { continue }
                let calls: Vec<_> = told.keys().cloned().collect();
                for call in calls {
                    over(state, told, &call).await;
                }
            }
            () = state.plugins.mmtelephony.quiet_wanted() => {
                if rings(told) && !*silent {
                    *silent = true;
                    info!(event = "own_call_muted", "A device asked for quiet: no sound until the call is answered");
                    state.plugins.pausemusic.change_volume(OWN, CallVolume::Mute, false).await;
                }
            }
        }
        if *silent && !rings(told) {
            *silent = false;
            state.plugins.pausemusic.call_over(OWN).await;
        }
    }
    Err(zbus::Error::InvalidReply)
}

fn rings(told: &HashMap<OwnedObjectPath, Told>) -> bool {
    told.values().any(|call| call.event == "ringing")
}

/// Asked, not taken from the signal: a call that is new may ring already.
async fn look(
    state: &AppState,
    bus: &zbus::Connection,
    told: &mut HashMap<OwnedObjectPath, Told>,
    call: OwnedObjectPath,
) {
    let asked = async {
        let call = CallProxy::builder(bus).path(call.clone()).build().await?;
        zbus::Result::Ok((call.state().await?, call.number().await?))
    };
    let (now_is, number) = match asked.await {
        Ok((now_is, number)) => (now(now_is), number),
        // It is over already.
        Err(error) => {
            debug!(%error, event = "own_call_gone", "A call is not there to ask");
            (Now::Over, String::new())
        }
    };
    match now_is {
        Now::Event(event) => {
            let is_new = told
                .get(&call)
                .is_none_or(|t| t.event != event || t.number != number);
            if is_new {
                tell(state, &MmTelephonyPlugin::packet(event, &number, false)).await;
                told.insert(call, Told { event, number });
            }
        }
        Now::Over => over(state, told, &call).await,
        Now::Other => {}
    }
}

async fn over(state: &AppState, told: &mut HashMap<OwnedObjectPath, Told>, call: &OwnedObjectPath) {
    if let Some(Told { event, number }) = told.remove(call) {
        tell(state, &MmTelephonyPlugin::packet(event, &number, true)).await;
    }
}

async fn tell(state: &AppState, packet: &crate::protocol::types::Packet) {
    let cm = &state.connection_manager;
    for id in cm.connected_device_ids_with(PLUGIN_NAME).await {
        let device = state.registry.get(&id).await;
        if !device.is_ok_and(|d| d.incoming_capabilities.iter().any(|c| c == CALL)) {
            continue;
        }
        if let Err(e) = cm.send_packet_from(PLUGIN_NAME, &id, packet).await {
            debug!(device_id = %id, error = %e, event = "own_call_not_sent", "Could not tell a device about a call");
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::atomic::{AtomicI32, Ordering};

    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::types::{Device, DeviceType};
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::plugins::plugin::Plugin;
    use crate::plugins::systemvolume::backend::{LocalSinkState, MockBackend};
    use crate::protocol::types::Packet;

    struct Ours(Arc<AtomicI32>);

    #[zbus::interface(name = "org.freedesktop.ModemManager1.Call")]
    impl Ours {
        #[zbus(property)]
        fn number(&self) -> &str {
            "+15550100"
        }

        #[zbus(property)]
        fn state(&self) -> i32 {
            self.0.load(Ordering::SeqCst)
        }
    }

    const MODEM: &str = "/org/freedesktop/ModemManager1/Modem/0";
    const ONE: &str = "/org/freedesktop/ModemManager1/Call/1";
    const TWO: &str = "/org/freedesktop/ModemManager1/Call/2";

    #[tokio::test]
    async fn a_computer_hears_of_a_call_and_may_ask_for_quiet() {
        let (state, _dir) = test_state();
        let (peer, _server, _peer_dir) = connect_paired_peer(&state).await;
        let mut device = Device::new(PEER_ID.to_string(), "Desk".into(), DeviceType::Desktop, 8);
        device.incoming_capabilities = vec![CALL.to_string()];
        state.registry.add(device).await.unwrap();

        let sink = LocalSinkState {
            name: "speaker".to_string(),
            ..Default::default()
        };
        let sound = MockBackend::new().with_sinks(vec![sink]);
        state.plugins.pausemusic.set_volume_backend(sound);

        let desktop = Desktop::start().await;
        let (modem, bus) = (desktop.connect().await, desktop.connect().await);
        let ours = bus.clone();
        modem.request_name(MODEMS).await.unwrap();
        let following = tokio::spawn({
            let state = state.clone();
            async move { follow(&state, &bus).await }
        });
        let is = Arc::new(AtomicI32::new(0));
        let is_next = Arc::new(AtomicI32::new(0));
        for (path, is) in [(ONE, &is), (TWO, &is_next)] {
            let call = Ours(is.clone());
            modem.object_server().at(path, call).await.unwrap();
        }
        let path = OwnedObjectPath::try_from(ONE).unwrap();
        let voice = |member: &'static str| {
            let (modem, path) = (modem.clone(), path.clone());
            async move {
                let voice = "org.freedesktop.ModemManager1.Modem.Voice";
                let said = modem.emit_signal(None::<&str>, MODEM, voice, member, &path);
                said.await.unwrap();
            }
        };
        let changes = |path: &'static str, is: &AtomicI32, now: i32| {
            let before = is.swap(now, Ordering::SeqCst);
            let modem = modem.clone();
            async move {
                let call = "org.freedesktop.ModemManager1.Call";
                let said = (before, now, 0u32);
                let said = modem.emit_signal(None::<&str>, path, call, "StateChanged", &said);
                said.await.unwrap();
            }
        };
        let becomes = |now| changes(ONE, &is, now);
        let hears = || async {
            let us = OUR_ID.to_string();
            let packet = tokio::time::timeout(Duration::from_secs(10), peer.recv_packet(&us));
            let packet = packet.await.expect("in time").unwrap();
            assert_eq!(packet.packet_type, CALL);
            assert_eq!(packet.body["phoneNumber"], "+15550100");
            let event = packet.body["event"].as_str().unwrap().to_string();
            (event, packet.body.get("isCancel").is_some())
        };
        let event = |name: &str, over| (name.to_string(), over);

        // Until it listens nothing is heard: it rings when it is new.
        is.store(3, Ordering::SeqCst);
        let mut first = None;
        for _ in 0..50 {
            voice("CallAdded").await;
            let soon = tokio::time::timeout(Duration::from_millis(200), hears()).await;
            first = soon.ok();
            if first.is_some() {
                break;
            }
        }
        assert_eq!(first, Some(event("ringing", false)));

        let asks = serde_json::json!({ "action": "mute" });
        let asks = Packet::new("kdeconnect.telephony.request_mute".to_string(), asks);
        let plugin = &state.plugins.mmtelephony;
        plugin.handle_packet(PEER_ID, asks).await.unwrap();
        let is_silent = || !state.plugins.pausemusic.muted_for(OWN).is_empty();
        until(is_silent).await;

        becomes(4).await;
        assert_eq!(hears().await, event("talking", false));
        until(|| !is_silent()).await;
        // On hold, and back.
        becomes(5).await;
        becomes(4).await;
        becomes(7).await;
        assert_eq!(hears().await, event("talking", true));
        voice("CallDeleted").await;

        // One that nobody answers, from a modem that is unplugged. Each call
        // has a path of its own, and what is said of the last may come late.
        let becomes = |now| changes(TWO, &is_next, now);
        becomes(3).await;
        assert_eq!(hears().await, event("ringing", false));
        modem.release_name(MODEMS).await.unwrap();
        assert_eq!(hears().await, event("ringing", true));

        // The bus goes while it rings without a sound.
        modem.request_name(MODEMS).await.unwrap();
        becomes(3).await;
        assert_eq!(hears().await, event("ringing", false));
        let asks = serde_json::json!({ "action": "mute" });
        let asks = Packet::new("kdeconnect.telephony.request_mute".to_string(), asks);
        plugin.handle_packet(PEER_ID, asks).await.unwrap();
        until(is_silent).await;
        ours.close().await.unwrap();
        assert_eq!(hears().await, event("ringing", true));
        assert!(following.await.unwrap().is_err());
        assert!(!is_silent());
    }

    #[tokio::test]
    async fn no_sound_stays_off_once_the_daemon_stops() {
        let (state, _dir) = test_state();
        let sink = LocalSinkState {
            name: "speaker".to_string(),
            ..Default::default()
        };
        let pausemusic = &state.plugins.pausemusic;
        pausemusic.set_volume_backend(MockBackend::new().with_sinks(vec![sink]));
        pausemusic.change_volume(OWN, CallVolume::Mute, false).await;
        assert!(!pausemusic.muted_for(OWN).is_empty());
        end(&state).await;
        assert!(pausemusic.muted_for(OWN).is_empty());
    }

    /// The loop that waits for it is at something else now and then.
    #[tokio::test]
    async fn a_wish_for_quiet_is_kept_until_it_is_looked_at() {
        let (state, _dir) = test_state();
        let plugin = &state.plugins.mmtelephony;
        let asks = Packet::new(
            "kdeconnect.telephony.request_mute".to_string(),
            serde_json::json!({ "action": "mute" }),
        );
        plugin.handle_packet(PEER_ID, asks).await.unwrap();
        let wanted = tokio::time::timeout(Duration::from_secs(1), plugin.quiet_wanted());
        assert!(wanted.await.is_ok());
    }

    #[test]
    fn only_what_a_device_shows_is_told() {
        let told: Vec<i32> = (0..9).filter(|s| now(*s) != Now::Other).collect();
        assert_eq!(told, [3, 4, 7]);
    }
}
