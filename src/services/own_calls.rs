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
use zbus::OwnedVariant;

use crate::app::AppState;
use crate::plugins::mmtelephony::{MmTelephonyPlugin, CALL, PLUGIN_NAME};
use crate::plugins::CallVolume;

const MODEMS: &str = "org.freedesktop.ModemManager1";
const ALL: &str = "/org/freedesktop/ModemManager1";
const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const CALLS: &str = "org.freedesktop.ModemManager1.Call";

/// The bus is looked for again after this long.
const AGAIN: Duration = Duration::from_secs(60);

/// Whose call it is, for what changes the volume for calls.
const OWN: &str = "this computer";

#[zbus::proxy(
    interface = "org.freedesktop.ModemManager1.Call",
    default_service = "org.freedesktop.ModemManager1"
)]
trait Call {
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
        let _watched = state.plugins.mmtelephony.watched.lock().await;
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

/// The daemon stops, so nobody hears any more how a call ends. Not before
/// [`watch`] has ended: it may be at muting one.
pub(crate) async fn end(state: &AppState) {
    let _ended = state.plugins.mmtelephony.watched.lock().await;
    state.plugins.pausemusic.call_over(OWN).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Now {
    Event(&'static str),
    Over,
    /// Dialing, and other things no device shows.
    Other,
}

/// `MMCallState`. One on hold was answered.
fn now(state: i32) -> Now {
    match state {
        3 => Now::Event("ringing"),
        4 | 5 => Now::Event("talking"),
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
    let calls = of_modems().interface(VOICE);
    let changes = of_modems().interface(CALLS);
    // The number may be known later than the call.
    let values = of_modems()
        .interface("org.freedesktop.DBus.Properties")
        .arg(0, CALLS);
    let mut calls = zbus::MessageStream::for_match_rule(calls.build()?, bus, None).await?;
    let changes = zbus::MessageStream::for_match_rule(changes.build()?, bus, None).await?;
    let values = zbus::MessageStream::for_match_rule(values.build()?, bus, None).await?;
    let mut changes = futures::stream::select(changes, values);
    let daemon = zbus::fdo::DBusProxy::new(bus).await?;
    let mut gone = daemon
        .receive_name_owner_changed_with_args(&[(0, MODEMS)])
        .await?;
    // Asking would start it.
    if daemon.name_has_owner(MODEMS.try_into()?).await? {
        for call in there_already(bus).await {
            look(state, bus, told, call).await;
        }
    }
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
                let member = header.member().map(|member| member.as_str());
                let is_news = matches!(member, Some("StateChanged" | "PropertiesChanged"));
                if let Some(path) = header.path().filter(|_| is_news) {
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

async fn there_already(bus: &zbus::Connection) -> Vec<OwnedObjectPath> {
    let asked = async {
        let all = zbus::fdo::ObjectManagerProxy::new(bus, MODEMS, ALL).await?;
        zbus::Result::Ok(all.get_managed_objects().await?)
    };
    let objects = asked.await.unwrap_or_else(|error| {
        debug!(%error, event = "no_modems", "No modem manager to ask for calls");
        HashMap::new()
    });
    let of = |modem: HashMap<_, HashMap<String, OwnedVariant>>| {
        let voice = modem.into_iter().find(|(name, _)| *name == VOICE)?.1;
        Vec::<OwnedObjectPath>::try_from(voice.get("Calls")?.try_clone().ok()?).ok()
    };
    objects.into_values().filter_map(of).flatten().collect()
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
        Ok(answer) => answer,
        // If it is over, that is said as well.
        Err(error) => {
            debug!(%error, event = "own_call_unknown", "A call does not say how it is");
            return;
        }
    };
    match now(now_is) {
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
    use std::sync::Mutex;

    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::types::{Device, DeviceType};
    use crate::plugins::desktop_popup::fake::Desktop;
    use crate::plugins::plugin::Plugin;
    use crate::plugins::systemvolume::backend::{LocalSinkState, MockBackend};
    use crate::protocol::types::Packet;

    struct Ours(Arc<AtomicI32>, Arc<Mutex<&'static str>>);

    struct Voice;

    #[zbus::interface(name = "org.freedesktop.ModemManager1.Modem.Voice")]
    impl Voice {
        #[zbus(property)]
        fn calls(&self) -> Vec<OwnedObjectPath> {
            vec![ONE.try_into().unwrap()]
        }
    }

    #[zbus::interface(name = "org.freedesktop.ModemManager1.Call")]
    impl Ours {
        #[zbus(property)]
        fn number(&self) -> &str {
            *self.1.lock().unwrap()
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
        // One rings already, from a number that is not known yet.
        let is = Arc::new(AtomicI32::new(3));
        let is_next = Arc::new(AtomicI32::new(3));
        let number = Arc::new(Mutex::new(""));
        for (path, is) in [(ONE, &is), (TWO, &is_next)] {
            let call = Ours(is.clone(), number.clone());
            modem.object_server().at(path, call).await.unwrap();
        }
        modem.object_server().at(MODEM, Voice).await.unwrap();
        let manager = zbus::fdo::ObjectManager;
        modem.object_server().at(ALL, manager).await.unwrap();
        modem.request_name(MODEMS).await.unwrap();
        let following = tokio::spawn({
            let state = state.clone();
            async move { follow(&state, &bus).await }
        });
        let voice = |member: &'static str, path: &'static str| {
            let modem = modem.clone();
            let path = OwnedObjectPath::try_from(path).unwrap();
            async move {
                let said = modem.emit_signal(None::<&str>, MODEM, VOICE, member, &path);
                said.await.unwrap();
            }
        };
        let changes = |path: &'static str, is: &AtomicI32, now: i32| {
            let before = is.swap(now, Ordering::SeqCst);
            let modem = modem.clone();
            async move {
                let said = (before, now, 0u32);
                let said = modem.emit_signal(None::<&str>, path, CALLS, "StateChanged", &said);
                said.await.unwrap();
            }
        };
        let becomes = |now| changes(ONE, &is, now);
        let hears = || async {
            let us = OUR_ID.to_string();
            let packet = tokio::time::timeout(Duration::from_secs(10), peer.recv_packet(&us));
            let packet = packet.await.expect("in time").unwrap();
            assert_eq!(packet.packet_type, CALL);
            assert_eq!(packet.body["phoneNumber"], *number.lock().unwrap());
            let event = packet.body["event"].as_str().unwrap().to_string();
            (event, packet.body.get("isCancel").is_some())
        };
        let event = |name: &str, over| (name.to_string(), over);

        assert_eq!(hears().await, event("ringing", false));
        *number.lock().unwrap() = "+15550100";
        let server = modem.object_server();
        let call = server.interface::<_, Ours>(ONE).await.unwrap();
        let call_of = call.signal_emitter().clone();
        call.get().await.number_changed(&call_of).await.unwrap();
        assert_eq!(hears().await, event("ringing", false));

        let asks = serde_json::json!({ "action": "mute" });
        let asks = Packet::new("kdeconnect.telephony.request_mute".to_string(), asks);
        let plugin = &state.plugins.mmtelephony;
        plugin.handle_packet(PEER_ID, asks).await.unwrap();
        let becomes_silent = |wanted: bool| {
            let pausemusic = &state.plugins.pausemusic;
            async move {
                let silent = async {
                    while pausemusic.muted_for(OWN).await.is_empty() == wanted {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                let silent = tokio::time::timeout(Duration::from_secs(40), silent);
                silent.await.expect("it never happened");
            }
        };
        becomes_silent(true).await;

        // Answered and on hold before anyone looked.
        becomes(5).await;
        assert_eq!(hears().await, event("talking", false));
        becomes_silent(false).await;
        becomes(4).await;
        // It does not answer once, and goes on.
        server.remove::<Ours, _>(ONE).await.unwrap();
        becomes(4).await;
        // Known to be looked at by now: the next comes after it.
        voice("CallAdded", TWO).await;
        assert_eq!(hears().await, event("ringing", false));
        is_next.store(7, Ordering::SeqCst);
        voice("CallDeleted", TWO).await;
        assert_eq!(hears().await, event("ringing", true));
        voice("CallDeleted", ONE).await;
        assert_eq!(hears().await, event("talking", true));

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
        becomes_silent(true).await;
        ours.close().await.unwrap();
        assert_eq!(hears().await, event("ringing", true));
        assert!(following.await.unwrap().is_err());
        assert!(state.plugins.pausemusic.muted_for(OWN).await.is_empty());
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
        // The one that mutes is not done yet.
        let watching = state.plugins.mmtelephony.watched.lock().await;
        let mut ending = std::pin::pin!(end(&state));
        assert!(futures::poll!(ending.as_mut()).is_pending());
        pausemusic.change_volume(OWN, CallVolume::Mute, false).await;
        assert!(!pausemusic.muted_for(OWN).await.is_empty());
        drop(watching);
        ending.await;
        assert!(pausemusic.muted_for(OWN).await.is_empty());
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
        assert_eq!(told, [3, 4, 5, 7]);
    }
}
