//! Keyboard shortcuts for what can be done with each device
//!
//! Single Responsibility: have the desktop hold them, and do what a pressed
//! one is for.
//!
//! Through the GlobalShortcuts portal: the desktop asks the user which keys,
//! keeps them, and tells of a press. Plasma, GNOME and Hyprland have it.
//! Elsewhere the user binds the commands of this program in the desktop's
//! own settings.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::time::Instant;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, info, warn};
use zbus::wire::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use super::finding::{change, ComputerChange};
use super::tray::{offers, start, Action, Entry};
use crate::app::AppState;
use crate::plugins::events::PluginEvent;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";
/// The name of the installed `.desktop` file: the desktop keeps the keys
/// under it. GNOME takes none without a dot.
const APP_ID: &str = "io.github.georgeglarson.RustConnect";

/// A desktop that has none may be replaced by one that does.
const AGAIN: Duration = Duration::from_secs(60);
/// A device that pairs says several things at once.
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 2000 });

/// The shortcuts, as the API shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Shortcuts {
    pub state: ShortcutsState,
    /// Those that have keys.
    pub keys: Vec<Shortcut>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutsState {
    #[default]
    Off,
    /// The desktop was asked; it may be asking the user.
    Asked,
    On,
    /// The user closed the desktop's dialog.
    Refused,
    /// This desktop takes none from programs.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Shortcut {
    pub does: String,
    /// As the desktop writes them.
    pub keys: String,
}

#[derive(Default)]
pub struct ShortcutsNow(RwLock<Shortcuts>);

impl ShortcutsNow {
    pub(super) fn now(&self) -> Shortcuts {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn are(&self, state: ShortcutsState, keys: Vec<Shortcut>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Shortcuts { state, keys };
    }

    /// Turned on or off just now.
    pub(super) fn wanted(&self, on: bool) {
        let state = if on {
            ShortcutsState::Asked
        } else {
            ShortcutsState::Off
        };
        self.are(state, Vec::new());
    }
}

/// One that is offered to the desktop.
#[derive(Debug, Clone, PartialEq)]
struct Offer {
    /// What the desktop keeps the keys under: the same on every start.
    id: String,
    does: String,
    action: Action,
}

/// Called from the production entry point only: no test asks whoever runs
/// it for keys. The devices are to be loaded: GNOME forgets the keys of what
/// it is not offered.
pub(crate) fn watch(state: &Arc<AppState>, _loaded: &crate::bootstrap::Loaded) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = state.shutdown.cancelled() => {}
            () = keep(&state, zbus::Connection::session, AGAIN) => {}
        }
    });
}

async fn keep<Bus>(state: &Arc<AppState>, connect: impl Fn() -> Bus, again: Duration)
where
    Bus: Future<Output = zbus::Result<zbus::Connection>>,
{
    let mut wanted = state.finding.shortcuts();
    while wanted.wait_for(|wanted| *wanted).await.is_ok() {
        // A connection of its own: the portal knows a program by it, and
        // forgets its shortcuts with it.
        let ended = match connect().await {
            Ok(bus) => {
                let ended = tokio::select! {
                    ended = hold(state, &bus) => ended,
                    _ = wanted.wait_for(|wanted| !wanted) => Ok(Ended::Over),
                };
                let _ = bus.close().await;
                ended
            }
            Err(error) => Err(error),
        };
        if matches!(ended, Ok(Ended::Refused)) {
            turn_off(state).await;
            state.shortcuts.are(ShortcutsState::Refused, Vec::new());
            continue;
        }
        if !*wanted.borrow() {
            state.shortcuts.are(ShortcutsState::Off, Vec::new());
            continue;
        }
        info!(error = ?ended.err(), event = "no_shortcuts", "The desktop holds no shortcuts for this program");
        state.shortcuts.are(ShortcutsState::Unavailable, Vec::new());
        tokio::select! {
            () = tokio::time::sleep(again) => {}
            _ = wanted.wait_for(|wanted| !wanted) => {}
        }
    }
}

enum Ended {
    Over,
    /// The user wants none: they are not asked again on the next start.
    Refused,
}

async fn turn_off(state: &Arc<AppState>) {
    let off = ComputerChange {
        shortcuts: Some(false),
        ..ComputerChange::default()
    };
    if let Err(error) = change(state, off).await {
        warn!(error = %error, event = "shortcuts_not_turned_off", "Could not save that shortcuts are off");
    }
}

/// Until the portal is gone.
async fn hold(state: &Arc<AppState>, bus: &zbus::Connection) -> zbus::Result<Ended> {
    let mut portal = Portal::open(bus).await?;
    let mut events = state.plugin_events.subscribe();
    let mut devices = state.broadcaster.subscribe();
    let mut offered = offer(state).await;
    loop {
        state.shortcuts.are(ShortcutsState::Asked, Vec::new());
        let session = portal.session().await?;
        let bound = match portal.bind(&session, &offered).await {
            Ok(Some(bound)) => bound,
            Ok(None) => return Ok(Ended::Refused),
            // GNOME says no more than this when the user closes the dialog.
            // It would come back each time this is tried again.
            Err(error) => {
                info!(error = %error, event = "shortcuts_not_bound", "The desktop gave this program no shortcuts");
                state.shortcuts.are(ShortcutsState::Unavailable, Vec::new());
                portal.gone.next().await;
                return Ok(Ended::Over);
            }
        };
        show(state, &offered, &bound);
        // A session takes shortcuts once. Others need another.
        let mut look_at = None;
        offered = loop {
            // Not asleep meanwhile: keys are pressed at any time.
            let settled = tokio::time::sleep_until(look_at.unwrap_or_else(Instant::now));
            tokio::select! {
                heard = portal.hears(&session) => match heard? {
                    Heard::Pressed(id) => {
                        if let Some(offer) = offered.iter().find(|offer| offer.id == id) {
                            debug!(id, event = "shortcut_pressed", "A shortcut was pressed");
                            start(state, offer.action.clone());
                        }
                        continue;
                    }
                    Heard::Keys(bound) => {
                        show(state, &offered, &bound);
                        continue;
                    }
                },
                event = events.recv() => match event {
                    Ok(PluginEvent::RemoteCommandsUpdate { .. }) | Err(RecvError::Lagged(_)) => {}
                    Ok(_) => continue,
                    Err(RecvError::Closed) => return Ok(Ended::Over),
                },
                event = devices.recv() => if matches!(event, Err(RecvError::Closed)) {
                    return Ok(Ended::Over);
                },
                () = settled, if look_at.is_some() => {
                    look_at = None;
                    let now = offer(state).await;
                    if now != offered {
                        break now;
                    }
                    continue;
                }
            }
            look_at.get_or_insert_with(|| Instant::now() + SETTLE);
        };
        portal.close(&session).await;
    }
}

fn show(state: &AppState, offered: &[Offer], bound: &Bound) {
    let keys = offered.iter().filter_map(|offer| {
        let (_, about) = bound.iter().find(|(id, _)| *id == offer.id)?;
        let keys = about.get("trigger_description")?.try_clone().ok()?;
        let keys = String::try_from(keys)
            .ok()
            .filter(|keys| !keys.is_empty())?;
        Some(Shortcut {
            does: offer.does.clone(),
            keys,
        })
    });
    state.shortcuts.are(ShortcutsState::On, keys.collect());
}

/// For every paired device, also one that is away: its keys stay.
async fn offer(state: &AppState) -> Vec<Offer> {
    let mut devices = Vec::new();
    for device in state.registry.list().await {
        if state.pairing_handler.is_paired(&device.id).await {
            devices.push(offers(state, &device));
        }
    }
    devices.sort_by_cached_key(|device| (device.name.to_lowercase(), device.id.clone()));
    offers_for(&devices)
}

fn offers_for(devices: &[Entry]) -> Vec<Offer> {
    let mut all = vec![Offer {
        id: "open".to_string(),
        does: tr!("Open Rust Connect").to_string(),
        action: Action::OpenPage,
    }];
    for device in devices {
        let (id, name) = (&device.id, &device.name);
        let mut add = |offered: bool, what: &str, does: String, action: Action| {
            if offered {
                let id = format!("{what}/{id}");
                all.push(Offer { id, does, action });
            }
        };
        let action = Action::Ring(id.clone());
        add(device.ring, "ring", tr!("Ring {name}", name), action);
        let action = Action::SendClipboard(id.clone());
        let does = tr!("Send the clipboard to {name}", name);
        add(device.clipboard, "clipboard", does, action);
        let action = Action::SendFiles(id.clone());
        add(
            device.share,
            "files",
            tr!("Send files to {name}", name),
            action,
        );
        let action = Action::Browse(id.clone());
        let does = tr!("Browse the files of {name}", name);
        add(device.browse, "browse", does, action);
        let action = Action::Messages(id.clone());
        add(
            device.messages,
            "messages",
            tr!("Messages of {name}", name),
            action,
        );
        let action = Action::Control(id.clone());
        add(
            device.control,
            "control",
            tr!("Control {name}", name),
            action,
        );
        for (key, command) in &device.commands {
            let action = Action::Run(id.clone(), key.clone());
            let does = tr!("{command} on {name}", command, name);
            add(true, &format!("run/{key}"), does, action);
        }
    }
    all
}

/// Each shortcut the desktop holds, and what it says of it.
type Bound = Vec<(String, HashMap<String, OwnedVariant>)>;

enum Heard {
    Pressed(String),
    Keys(Bound),
}

struct Portal {
    bus: zbus::Connection,
    /// Only what this one says counts.
    owner: String,
    signals: zbus::MessageStream,
    gone: zbus::fdo::NameOwnerChangedStream,
}

impl Portal {
    async fn open(bus: &zbus::Connection) -> zbus::Result<Self> {
        // It starts with this. Without an installed `.desktop` file it
        // refuses, and may take shortcuts all the same.
        let registry = "org.freedesktop.host.portal.Registry";
        let no_options = HashMap::<&str, Variant<'_>>::new();
        let named = bus
            .call_method(
                Some(PORTAL),
                PATH,
                Some(registry),
                "Register",
                &(APP_ID, no_options),
            )
            .await;
        if let Err(error) = named {
            debug!(error = %error, event = "portal_not_registered", "The portal does not know this program by name");
        }
        let names = zbus::fdo::DBusProxy::new(bus).await?;
        let gone = names
            .receive_name_owner_changed_with_args(&[(0, PORTAL)])
            .await?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(PORTAL)
            .build()?;
        let signals = zbus::MessageStream::for_match_rule(rule, bus, None).await?;
        let owner = names.get_name_owner(PORTAL.try_into()?).await?;
        Ok(Self {
            bus: bus.clone(),
            owner: owner.to_string(),
            signals,
            gone,
        })
    }

    /// The portal's next signal.
    async fn next(&mut self) -> zbus::Result<zbus::Message> {
        let gone = || zbus::Error::Failure("the portal is gone".to_string());
        loop {
            tokio::select! {
                _ = self.gone.next() => return Err(gone()),
                signal = self.signals.next() => {
                    let signal = signal.ok_or_else(gone)??;
                    if signal.header().sender().is_some_and(|s| s.as_str() == self.owner) {
                        return Ok(signal);
                    }
                }
            }
        }
    }

    /// Call `method`, and give back what its request came to: `None` if the
    /// user closed the dialog.
    async fn ask<B>(&mut self, method: &str, body: &B) -> zbus::Result<Option<Results>>
    where
        B: serde::Serialize + zbus::wire::DynamicType,
    {
        let call = self
            .bus
            .call_method(Some(PORTAL), PATH, Some(SHORTCUTS), method, body);
        let request: OwnedObjectPath = call.await?.body().deserialize()?;
        loop {
            let signal = self.next().await?;
            let header = signal.header();
            let is_it = header.path() == Some(&*request)
                && header.interface().is_some_and(|i| i.as_str() == REQUEST)
                && header.member().is_some_and(|m| m.as_str() == "Response");
            if !is_it {
                continue;
            }
            let (code, results): (u32, Results) = signal.body().deserialize()?;
            return match code {
                0 => Ok(Some(results)),
                1 => Ok(None),
                _ => Err(zbus::Error::Failure(format!("{method} was refused"))),
            };
        }
    }

    async fn session(&mut self) -> zbus::Result<OwnedObjectPath> {
        let token = token();
        let options = HashMap::from([
            ("handle_token", Variant::from(token.as_str())),
            ("session_handle_token", Variant::from(token.as_str())),
        ]);
        let results = self.ask("CreateSession", &(options,)).await?;
        let handle = results.and_then(|mut results| results.remove("session_handle"));
        let handle = handle.ok_or_else(|| zbus::Error::Failure("no session".to_string()))?;
        // A string, by an old mistake of the portal's.
        match String::try_from(handle.try_clone()?) {
            Ok(handle) => Ok(OwnedObjectPath::try_from(handle)?),
            Err(_) => Ok(handle.try_into()?),
        }
    }

    async fn bind(
        &mut self,
        session: &OwnedObjectPath,
        offered: &[Offer],
    ) -> zbus::Result<Option<Bound>> {
        let shortcuts: Vec<_> = offered
            .iter()
            .map(|offer| {
                let about = HashMap::from([("description", Variant::from(offer.does.as_str()))]);
                (offer.id.as_str(), about)
            })
            .collect();
        let token = token();
        let options = HashMap::from([("handle_token", Variant::from(token.as_str()))]);
        let body = (ObjectPath::from(session), shortcuts, "", options);
        let Some(mut results) = self.ask("BindShortcuts", &body).await? else {
            return Ok(None);
        };
        let bound = results.remove("shortcuts");
        Ok(Some(bound.as_deref().map(read).unwrap_or_default()))
    }

    async fn hears(&mut self, session: &OwnedObjectPath) -> zbus::Result<Heard> {
        loop {
            let signal = self.next().await?;
            let header = signal.header();
            let body = signal.body();
            let interface = header.interface().map_or("", |name| name.as_str());
            match (interface, header.member().map_or("", |name| name.as_str())) {
                (SESSION, "Closed") if header.path() == Some(&**session) => {
                    let closed = "the desktop ended the shortcuts";
                    return Err(zbus::Error::Failure(closed.to_string()));
                }
                (SHORTCUTS, "Activated") => {
                    let (of, id, _, _): (OwnedObjectPath, String, u64, Results) =
                        body.deserialize()?;
                    if of == *session {
                        return Ok(Heard::Pressed(id));
                    }
                }
                (SHORTCUTS, "ShortcutsChanged") => {
                    let (of, bound): (OwnedObjectPath, Bound) = body.deserialize()?;
                    if of == *session {
                        return Ok(Heard::Keys(bound));
                    }
                }
                _ => {}
            }
        }
    }

    async fn close(&self, session: &OwnedObjectPath) {
        let session = session.as_str();
        let call = self
            .bus
            .call_method(Some(PORTAL), session, Some(SESSION), "Close", &());
        if let Err(error) = call.await {
            debug!(error = %error, event = "shortcuts_not_closed", "The session was gone already");
        }
    }
}

/// The shortcuts in an answer, `a(sa{sv})`.
fn read(shortcuts: &Variant<'_>) -> Bound {
    let Variant::Array(shortcuts) = shortcuts else {
        return Vec::new();
    };
    let one = |shortcut: &Variant<'_>| match shortcut {
        Variant::Structure(shortcut) => match shortcut.fields() {
            [Variant::Str(id), Variant::Dict(about)] => {
                let about = about.try_clone().ok()?.try_into().ok()?;
                Some((id.to_string(), about))
            }
            _ => None,
        },
        _ => None,
    };
    shortcuts.iter().filter_map(one).collect()
}

type Results = HashMap<String, OwnedVariant>;

/// One for each request and session, as the portal wants it.
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("rust_connect_{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::{Device, DeviceType};
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use std::sync::Mutex;

    /// What the portal was asked, and how the user answers.
    #[derive(Default)]
    struct Asked {
        registered: Vec<String>,
        /// Who, last.
        from: String,
        sessions: Vec<OwnedObjectPath>,
        /// Ids and descriptions, of each time.
        bound: Vec<Vec<(String, String)>>,
        closed: usize,
        answer: u32,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Asked>>);

    impl Fake {
        fn asked(&self) -> std::sync::MutexGuard<'_, Asked> {
            self.0.lock().unwrap()
        }
    }

    struct Registry(Fake);

    #[zbus::interface(name = "org.freedesktop.host.portal.Registry")]
    impl Registry {
        fn register(
            &self,
            #[zbus(header)] header: zbus::message::Header<'_>,
            app_id: String,
            _options: Results,
        ) {
            let mut asked = self.0.asked();
            asked.registered.push(app_id);
            asked.from = header.sender().unwrap().to_string();
        }
    }

    struct Session(Fake);

    #[zbus::interface(name = "org.freedesktop.portal.Session")]
    impl Session {
        fn close(&self) {
            self.0.asked().closed += 1;
        }
    }

    fn path(of: &str, options: &Results, token: &str) -> OwnedObjectPath {
        let token = String::try_from(options[token].try_clone().unwrap()).unwrap();
        format!("{PATH}/{of}/1_1/{token}").try_into().unwrap()
    }

    async fn says<B>(bus: &zbus::Connection, path: &str, interface: &str, name: &str, body: &B)
    where
        B: serde::Serialize + zbus::wire::DynamicType,
    {
        let to = None::<&str>;
        bus.emit_signal(to, path, interface, name, body)
            .await
            .unwrap();
    }

    #[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
    impl Fake {
        async fn create_session(
            &self,
            #[zbus(connection)] bus: &zbus::Connection,
            options: Results,
        ) -> OwnedObjectPath {
            let request = path("request", &options, "handle_token");
            let session = path("session", &options, "session_handle_token");
            let objects = bus.object_server();
            objects.at(&session, Session(self.clone())).await.unwrap();
            let results = HashMap::from([("session_handle", Variant::from(session.as_str()))]);
            // Before the call is answered, which may happen.
            says(bus, &request, REQUEST, "Response", &(0u32, results)).await;
            self.asked().sessions.push(session);
            request
        }

        async fn bind_shortcuts(
            &self,
            #[zbus(connection)] bus: &zbus::Connection,
            _session: OwnedObjectPath,
            shortcuts: Bound,
            _parent: String,
            options: Results,
        ) -> OwnedObjectPath {
            let request = path("request", &options, "handle_token");
            let says_of = |about: &Results| {
                String::try_from(about["description"].try_clone().unwrap()).unwrap()
            };
            let asked = shortcuts.iter();
            let asked = asked.map(|(id, about)| (id.clone(), says_of(about)));
            let code = {
                let mut all = self.asked();
                all.bound.push(asked.collect());
                all.answer
            };
            // The user gives a key to the first only.
            let bound: Vec<_> = shortcuts
                .iter()
                .enumerate()
                .map(|(n, (id, _))| {
                    let keys = if n == 0 { "Meta+O" } else { "" };
                    let about = HashMap::from([("trigger_description", Variant::from(keys))]);
                    (id.as_str(), about)
                })
                .collect();
            let results = HashMap::from([("shortcuts", Variant::from(bound))]);
            says(bus, &request, REQUEST, "Response", &(code, results)).await;
            request
        }
    }

    async fn portal(desktop: &Desktop) -> Fake {
        let fake = Fake::default();
        let objects = desktop.server().object_server();
        objects.at(PATH, fake.clone()).await.unwrap();
        objects.at(PATH, Registry(fake.clone())).await.unwrap();
        desktop.server().request_name(PORTAL).await.unwrap();
        fake
    }

    async fn turn(state: &Arc<AppState>, on: bool) {
        state.connection_manager.set_device_identity(OUR_ID, "desk");
        let shortcuts = Some(on);
        let to = ComputerChange {
            shortcuts,
            ..ComputerChange::default()
        };
        change(state, to).await.unwrap();
    }

    async fn phone(state: &AppState, name: &str) {
        let mut phone = Device::new(PEER_ID.to_string(), name.to_string(), DeviceType::Phone, 8);
        let takes = ["kdeconnect.findmyphone.request", "kdeconnect.clipboard"];
        phone.incoming_capabilities = takes.map(String::from).to_vec();
        state.registry.add(phone).await.unwrap();
    }

    fn keeping(state: &Arc<AppState>, desktop: &Desktop) -> tokio::task::JoinHandle<()> {
        let (state, address) = (state.clone(), desktop.address().to_string());
        tokio::spawn(async move {
            let connect = || async {
                let bus = zbus::connection::Builder::address(address.as_str());
                bus.build().await
            };
            keep(&state, connect, Duration::from_millis(20)).await;
        })
    }

    #[tokio::test]
    async fn the_desktop_has_one_for_each_thing_a_device_does_and_a_press_does_it() {
        let (state, _dir) = test_state();
        let (peer, _link, _peer_dir) = connect_paired_peer(&state).await;
        let paired = state.pairing_handler.paired_handle();
        let now = jiff::Timestamp::now();
        paired.write().await.insert(PEER_ID.to_string(), now);
        phone(&state, "S21").await;
        let desktop = Desktop::start().await;
        let fake = portal(&desktop).await;
        let keeps = keeping(&state, &desktop);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(fake.asked().registered.is_empty(), "nobody wanted any");

        turn(&state, true).await;
        let is_on = || state.shortcuts.now().state == ShortcutsState::On;
        until(is_on).await;
        let ring = format!("ring/{PEER_ID}");
        {
            let asked = fake.asked();
            assert_eq!(asked.registered, [APP_ID]);
            let expected = [
                ("open".to_string(), "Open Rust Connect".to_string()),
                (ring.clone(), "Ring S21".to_string()),
                (
                    format!("clipboard/{PEER_ID}"),
                    "Send the clipboard to S21".to_string(),
                ),
            ];
            assert_eq!(asked.bound, [expected.to_vec()]);
        }
        let open = Shortcut {
            does: "Open Rust Connect".to_string(),
            keys: "Meta+O".to_string(),
        };
        assert_eq!(state.shortcuts.now().keys, [open]);

        let session = fake.asked().sessions[0].clone();
        let empty = HashMap::<&str, Variant<'_>>::new();
        let other = OwnedObjectPath::try_from(format!("{PATH}/session/1_1/x")).unwrap();
        // Of another session, and from another program, which tells us alone.
        let pressed = (&other, &ring, 1u64, &empty);
        says(desktop.server(), PATH, SHORTCUTS, "Activated", &pressed).await;
        let (stranger, to) = (desktop.connect().await, fake.asked().from.clone());
        let pressed = (&session, &ring, 1u64, &empty);
        let forged =
            stranger.emit_signal(Some(to.as_str()), PATH, SHORTCUTS, "Activated", &pressed);
        forged.await.unwrap();
        let id = OUR_ID.to_string();
        let comes = peer.recv_packet(&id);
        let comes = tokio::time::timeout(Duration::from_millis(200), comes).await;
        assert!(comes.is_err(), "nobody pressed it");
        let pressed = (&session, &ring, 1u64, &empty);
        says(desktop.server(), PATH, SHORTCUTS, "Activated", &pressed).await;
        let packet = peer.recv_packet(&OUR_ID.to_string()).await.unwrap();
        assert_eq!(packet.packet_type, "kdeconnect.findmyphone.request");

        let about = HashMap::from([("trigger_description", Variant::from("F9"))]);
        let changed = (&session, vec![(ring.as_str(), about)]);
        says(
            desktop.server(),
            PATH,
            SHORTCUTS,
            "ShortcutsChanged",
            &changed,
        )
        .await;
        let keys = || state.shortcuts.now().keys;
        until(|| keys().first().is_some_and(|s| s.keys == "F9")).await;

        // Another name is another description: asked for again.
        let id = PEER_ID.to_string();
        let renamed = state.registry.modify(&id, |device| {
            device.name = "Phone".to_string();
            Ok(())
        });
        renamed.await.unwrap();
        state
            .broadcaster
            .broadcast(crate::device::types::DeviceEvent::Paired {
                device_id: id,
                device_name: "Phone".to_string(),
            });
        until(|| fake.asked().bound.len() == 2 && is_on()).await;
        assert_eq!(fake.asked().bound[1][1].1, "Ring Phone");
        assert_eq!(fake.asked().closed, 1);

        turn(&state, false).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(state.shortcuts.now(), Shortcuts::default());
        keeps.abort();
    }

    #[tokio::test]
    async fn whoever_closes_the_dialog_is_not_asked_again() {
        let (state, _dir) = test_state();
        let desktop = Desktop::start().await;
        let fake = portal(&desktop).await;
        fake.asked().answer = 1;
        let keeps = keeping(&state, &desktop);
        turn(&state, true).await;
        let now = || state.shortcuts.now().state;
        until(|| now() == ShortcutsState::Refused).await;
        assert!(!*state.finding.shortcuts().borrow());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            (fake.asked().bound.len(), now()),
            (1, ShortcutsState::Refused)
        );
        fake.asked().answer = 0;
        turn(&state, true).await;
        until(|| now() == ShortcutsState::On).await;
        keeps.abort();
    }

    /// GNOME says no more than that it failed when the user closes its
    /// dialog. It is not to come back every minute.
    #[tokio::test]
    async fn a_dialog_that_came_to_nothing_comes_back_only_when_asked_for() {
        let (state, _dir) = test_state();
        let desktop = Desktop::start().await;
        let fake = portal(&desktop).await;
        fake.asked().answer = 2;
        let keeps = keeping(&state, &desktop);
        turn(&state, true).await;
        let now = || state.shortcuts.now().state;
        until(|| now() == ShortcutsState::Unavailable).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fake.asked().bound.len(), 1);
        fake.asked().answer = 0;
        turn(&state, false).await;
        until(|| now() == ShortcutsState::Off).await;
        turn(&state, true).await;
        until(|| now() == ShortcutsState::On).await;
        keeps.abort();
    }

    /// GNOME takes none without a dot, and finds the program's name in the
    /// file of that name.
    #[test]
    fn the_desktop_knows_the_program_by_its_launcher() {
        assert!(APP_ID.contains('.'));
        let installs = include_str!("../../packaging/desktop/install.sh");
        assert!(installs.contains(&format!(" applications/{APP_ID}.desktop ")));
    }

    /// As on sway, until another desktop is there.
    #[tokio::test]
    async fn a_desktop_without_them_is_said_to_be_one() {
        let (state, _dir) = test_state();
        let desktop = Desktop::start().await;
        let keeps = keeping(&state, &desktop);
        turn(&state, true).await;
        let now = || state.shortcuts.now().state;
        until(|| now() == ShortcutsState::Unavailable).await;
        let _fake = portal(&desktop).await;
        until(|| now() == ShortcutsState::On).await;
        // It leaves, and is not taken to hold them still.
        desktop.server().release_name(PORTAL).await.unwrap();
        until(|| now() == ShortcutsState::Unavailable).await;
        keeps.abort();
    }
}
