//! The icon in the desktop's tray
//!
//! Single Responsibility: be there with a menu while the desktop has a tray,
//! and do what is chosen in it.
//!
//! The protocol is StatusNotifierItem, with the menu over
//! com.canonical.dbusmenu. GNOME shows such icons with the AppIndicator
//! extension.

mod menu;

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, info};
use zbus::object_server::SignalEmitter;
use zbus::wire::{ObjectPath, OwnedVariant, Variant};

use crate::app::AppState;
use crate::config::alerts::Occasion;
use crate::device::types::{Device, DeviceId};
use crate::device::{DeviceState, DeviceType};
use crate::plugins::desktop_popup::Popup;
use crate::plugins::events::PluginEvent;
use crate::plugins::notification::escape_markup;
use crate::plugins::share::{UrlOpener, XdgOpenUrlOpener};
use crate::plugins::Plugin;
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};
pub(super) use menu::{Action, Entry};
use menu::{Node, Numbers};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ICON_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";

/// The session bus is looked for again after this long.
const AGAIN: Duration = Duration::from_secs(60);
/// A device that connects says several things at once.
const SETTLE: Duration = Duration::from_millis(150);

/// Width, height and colours of each size: ARGB, the highest byte first.
type Pixels = Vec<(i32, i32, Vec<u8>)>;

/// Called from the production entry point only: no test belongs in the tray
/// of whoever runs it.
pub(crate) fn watch(state: &Arc<AppState>) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = state.shutdown.cancelled() => {}
            () = keep_showing(&state, zbus::Connection::session, AGAIN) => {}
        }
    });
}

async fn keep_showing<Bus>(state: &Arc<AppState>, connect: impl Fn() -> Bus, again: Duration)
where
    Bus: Future<Output = zbus::Result<zbus::Connection>>,
{
    let mut said = false;
    let mut wanted = state.finding.tray();
    while wanted.wait_for(|wanted| *wanted).await.is_ok() {
        let ended = match connect().await {
            Ok(bus) => {
                let ended = tokio::select! {
                    ended = show(state, &bus) => ended,
                    _ = wanted.wait_for(|wanted| !wanted) => Ok(()),
                };
                // The icon goes with it.
                let _ = bus.close().await;
                ended
            }
            Err(error) => Err(error),
        };
        if !*wanted.borrow() {
            continue;
        }
        if !std::mem::replace(&mut said, true) {
            info!(error = ?ended.err(), event = "no_tray_icon", "There is no desktop to show an icon on");
        }
        tokio::time::sleep(again).await;
    }
}

/// Until the bus is gone.
async fn show(state: &Arc<AppState>, bus: &zbus::Connection) -> zbus::Result<()> {
    let mut events = state.plugin_events.subscribe();
    let mut devices = state.broadcaster.subscribe();
    let bar = zbus::fdo::DBusProxy::new(bus).await?;
    let mut bars = bar
        .receive_name_owner_changed_with_args(&[(0, WATCHER)])
        .await?;

    let mut shown = look(state).await;
    let objects = bus.object_server();
    let icon = Icon {
        state: state.clone(),
        shown: shown.clone(),
        pixels: pixels(),
    };
    objects.at(ICON_PATH, icon).await?;
    let mut numbers = Numbers::default();
    let menu = Menu {
        state: state.clone(),
        root: Node::root(&shown.items(), &mut numbers),
        numbers,
        revision: 1,
    };
    objects.at(MENU_PATH, menu).await?;
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    bus.request_name(name.as_str()).await?;
    register(bus, &name).await;

    loop {
        tokio::select! {
            bar = bars.next() => {
                let Some(bar) = bar else { return Ok(()) };
                // It starts with the desktop, which may be after this, and
                // with each new one.
                if bar.args()?.new_owner().is_some() {
                    register(bus, &name).await;
                }
                continue;
            }
            event = events.recv() => match event {
                Ok(PluginEvent::Battery { .. }
                    | PluginEvent::ConnectivityUpdate { .. }
                    | PluginEvent::RemoteCommandsUpdate { .. }
                    | PluginEvent::Ringing { .. })
                | Err(RecvError::Lagged(_)) => {}
                Ok(_) => continue,
                Err(RecvError::Closed) => return Ok(()),
            },
            event = devices.recv() => if matches!(event, Err(RecvError::Closed)) {
                return Ok(());
            },
        }
        tokio::time::sleep(SETTLE).await;
        let now = look(state).await;
        if now != shown {
            change(bus, &shown, &now).await?;
            shown = now;
        }
    }
}

async fn register(bus: &zbus::Connection, name: &str) {
    let method = "RegisterStatusNotifierItem";
    let asked = bus
        .call_method(Some(WATCHER), WATCHER_PATH, Some(WATCHER), method, &name)
        .await;
    if let Err(error) = asked {
        debug!(error = %error, event = "no_tray", "This desktop has no tray, or not yet");
    }
}

async fn change(bus: &zbus::Connection, before: &Shown, now: &Shown) -> zbus::Result<()> {
    let objects = bus.object_server();
    let icon = objects.interface::<_, Icon>(ICON_PATH).await?;
    icon.get_mut().await.shown = now.clone();
    let to = icon.signal_emitter();
    if before.status() != now.status() {
        Icon::new_status(to, now.status()).await?;
    }
    if before.about() != now.about() {
        Icon::new_tool_tip(to).await?;
    }
    if before.items() != now.items() {
        let menu = objects.interface::<_, Menu>(MENU_PATH).await?;
        let revision = {
            let mut menu = menu.get_mut().await;
            menu.root = Node::root(&now.items(), &mut menu.numbers);
            menu.revision = menu.revision.wrapping_add(1);
            menu.revision
        };
        Menu::layout_updated(menu.signal_emitter(), revision, 0).await?;
    }
    Ok(())
}

/// What the icon and its menu say.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    devices: Vec<Entry>,
    ringing: bool,
}

impl Shown {
    fn items(&self) -> Vec<menu::Item> {
        menu::items(&self.devices, self.ringing)
    }

    /// Desktops put an icon that is passive out of the way.
    fn status(&self) -> &'static str {
        if self.ringing || self.devices.iter().any(|device| device.asked.is_some()) {
            "NeedsAttention"
        } else if self.devices.is_empty() {
            "Passive"
        } else {
            "Active"
        }
    }

    /// A line per device. Desktops read markup in it.
    fn about(&self) -> String {
        let there = self.devices.iter().filter(|device| device.asked.is_none());
        let lines = there.map(|device| {
            let mut line = vec![device.name.clone()];
            line.extend(device.about.iter().cloned());
            escape_markup(&line.join(", "))
        });
        let lines = lines.collect::<Vec<_>>().join("\n");
        if lines.is_empty() {
            tr!("No device is connected").to_string()
        } else {
            lines
        }
    }
}

async fn look(state: &AppState) -> Shown {
    let mut devices = Vec::new();
    for device in state.registry.list().await {
        let asked = state.pairing_handler.asked(&device.id).await;
        let entry = Entry {
            id: device.id.clone(),
            name: device.name.clone(),
            asked,
            ..Entry::default()
        };
        if entry.asked.is_some() {
            devices.push(entry);
            continue;
        }
        if device.state != DeviceState::Connected
            || !state.pairing_handler.is_paired(&device.id).await
        {
            continue;
        }
        devices.push(Entry {
            about: about(state, &device.id),
            ..offers(state, &device)
        });
    }
    devices.sort_by_cached_key(|device| (device.name.to_lowercase(), device.id.clone()));
    Shown {
        devices,
        ringing: state.plugins.findthisdevice.ringing_for().is_some(),
    }
}

/// What can be done with a paired device.
pub(super) fn offers(state: &AppState, device: &Device) -> Entry {
    let takes = |plugin: &dyn Plugin, packet: &str| {
        state.plugin_switches.is_enabled(plugin.name(), &device.id)
            && device.incoming_capabilities.iter().any(|c| c == packet)
    };
    let plugins = &state.plugins;
    let remote = &plugins.remotecommands;
    let runs = takes(&**remote, "kdeconnect.runcommand.request");
    let is_phone = matches!(device.device_type, DeviceType::Phone | DeviceType::Tablet);
    Entry {
        id: device.id.clone(),
        name: device.name.clone(),
        browse: takes(&*plugins.sftp, "kdeconnect.sftp.request"),
        share: takes(&*plugins.share, "kdeconnect.share.request"),
        clipboard: takes(&*plugins.clipboard, "kdeconnect.clipboard"),
        control: takes(&*plugins.remotekeyboard, "kdeconnect.mousepad.request"),
        messages: is_phone && takes(&*plugins.sms, "kdeconnect.sms.request"),
        ring: takes(&*plugins.findmyphone, "kdeconnect.findmyphone.request"),
        commands: if runs {
            commands(state, &device.id)
        } else {
            Vec::new()
        },
        edit_commands: runs && remote.can_add_command(&device.id),
        ..Entry::default()
    }
}

/// Its battery and signal, where it tells.
fn about(state: &AppState, device_id: &DeviceId) -> Vec<String> {
    let mut about = Vec::new();
    if let Some(battery) = state.plugins.battery.get_battery(device_id) {
        let percent = battery.current_charge;
        about.push(if battery.is_charging {
            tr!("Battery: {percent}%, charging", percent)
        } else {
            tr!("Battery: {percent}%", percent)
        });
    }
    for sim in state
        .plugins
        .connectivity
        .sims(device_id)
        .unwrap_or_default()
    {
        let (bars, network) = (sim.signal_strength, sim.network_type);
        about.push(match (sim.name, bars) {
            (None, 0..) => tr!("Signal: {bars} of 4, {network}", bars, network),
            (None, _) => tr!("Signal: none").to_string(),
            (Some(sim), 0..) => {
                tr!("Signal ({sim}): {bars} of 4, {network}", sim, bars, network)
            }
            (Some(sim), _) => tr!("Signal ({sim}): none", sim),
        });
    }
    about
}

fn commands(state: &AppState, device_id: &DeviceId) -> Vec<(String, String)> {
    let commands = state.plugins.remotecommands.get_commands(device_id);
    let commands = commands.unwrap_or_default().into_iter();
    let mut commands: Vec<_> = commands.map(|(key, command)| (key, command.name)).collect();
    commands.sort_by_cached_key(|(key, name)| (name.to_lowercase(), key.clone()));
    commands
}

struct Icon {
    state: Arc<AppState>,
    shown: Shown,
    pixels: Pixels,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Icon {
    fn activate(&self, _x: i32, _y: i32) {
        start(&self.state, Action::OpenPage);
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {}
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "Communications"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "rust-connect"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Rust Connect"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        self.shown.status()
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        "rust-connect"
    }
    /// For a desktop that does not find the icon by its name.
    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixels {
        self.pixels.clone()
    }
    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        "rust-connect"
    }
    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Pixels {
        self.pixels.clone()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Pixels, String, String) {
        let icon = "rust-connect".to_string();
        (
            icon,
            Vec::new(),
            "Rust Connect".to_string(),
            self.shown.about(),
        )
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    #[zbus(signal)]
    async fn new_status(to: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(to: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Menu {
    state: Arc<AppState>,
    root: Node,
    numbers: Numbers,
    revision: u32,
}

impl Menu {
    fn clicked(&self, number: i32, event: &str) {
        if event == "clicked" {
            if let Some(action) = self.numbers.action(number) {
                start(&self.state, action.clone());
            }
        }
    }
}

type Layout = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(
        &self,
        parent: i32,
        depth: i32,
        names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        let node = self.root.find(parent);
        let gone = || zbus::fdo::Error::InvalidArgs("there is no such item".to_string());
        Ok((self.revision, node.ok_or_else(gone)?.layout(depth, &names)))
    }

    fn get_group_properties(
        &self,
        numbers: Vec<i32>,
        names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedVariant>)> {
        // None named is all of them.
        let found = if numbers.is_empty() {
            self.root.family()
        } else {
            let find = |number: &i32| self.root.find(*number);
            numbers.iter().filter_map(find).collect()
        };
        found
            .into_iter()
            .map(|node| (node.number, node.properties(&names)))
            .collect()
    }

    fn get_property(&self, number: i32, name: String) -> zbus::fdo::Result<OwnedVariant> {
        let node = self.root.find(number);
        let value = node.and_then(|node| node.properties(&[]).remove(&name));
        value.ok_or_else(|| zbus::fdo::Error::InvalidArgs("there is no such property".to_string()))
    }

    fn event(&self, number: i32, event: &str, _data: Variant<'_>, _at: u32) {
        self.clicked(number, event);
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        for (number, event, ..) in events {
            self.clicked(number, &event);
        }
        Vec::new()
    }

    /// Whether it changed for being shown: it is always up to date.
    fn about_to_show(&self, _number: i32) -> bool {
        false
    }
    fn about_to_show_group(&self, _numbers: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(to: &SignalEmitter<'_>, revision: u32, parent: i32)
        -> zbus::Result<()>;
}

/// Do it, and say on the desktop if that did not work.
pub(super) fn start(state: &Arc<AppState>, action: Action) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = act(&state, action).await {
            let popup = Popup {
                summary: tr!("That did not work").to_string(),
                body: crate::l10n::text(&error.to_string()).to_string(),
                about: Some(Occasion::Problem),
                ..Popup::default()
            };
            state.popups.post("", popup).await;
        }
    });
}

async fn act(state: &Arc<AppState>, action: Action) -> Result<()> {
    let send = |plugin: &'static str, device: DeviceId, packet: Packet| async move {
        let cm = &state.connection_manager;
        cm.send_packet_from(plugin, &device, &packet).await
    };
    let plugins = &state.plugins;
    match action {
        Action::OpenPage => open_page(state, "").await,
        Action::Messages(device) => open_page(state, &format!("messages={device}")).await,
        Action::Control(device) => open_page(state, &format!("control={device}")).await,
        Action::StopRinging => {
            plugins.findthisdevice.stop();
            Ok(())
        }
        // These say themselves how it went.
        Action::Browse(device) => {
            ours(vec![
                "open".into(),
                format!("kdeconnect://{device}/").into(),
            ])
            .await;
            Ok(())
        }
        Action::SendFiles(device) => {
            let files = super::folder_chooser::choose_files().await?;
            if !files.is_empty() {
                let mut args = vec!["open".into(), "--device".into(), device.into(), "--".into()];
                args.extend(files.into_iter().map(Into::into));
                ours(args).await;
            }
            Ok(())
        }
        Action::SendClipboard(device) => plugins.clipboard.send_to(&device, None).await,
        Action::Ring(device) => {
            let packet = plugins.findmyphone.ring_request();
            send("findmyphone", device, packet).await
        }
        Action::Run(device, key) => {
            let packet = plugins.remotecommands.run_request(&key);
            send("remotecommands", device, packet).await
        }
        Action::EditCommands(device) => {
            let packet = plugins.remotecommands.edit_request();
            send("remotecommands", device, packet).await
        }
        Action::Accept(device, asked) => super::pairing::accept_shown(state, &device, &asked).await,
        Action::Reject(device, asked) => super::pairing::reject(state, &device, &asked).await,
        Action::Quit => {
            info!(event = "quit_from_tray", "Asked to quit from the tray");
            state.shutdown.cancel();
            Ok(())
        }
    }
}

async fn ours(args: Vec<std::ffi::OsString>) {
    // Never a program on the desktop of whoever runs the tests.
    if !cfg!(any(test, feature = "test-helpers")) {
        crate::utils::outside::run_this_program(args).await;
    }
}

pub(crate) async fn open_page(state: &AppState, place: &str) -> Result<()> {
    let off = || Error::ServiceUnavailable("the web page is turned off in the config".to_string());
    let address = state.page.as_ref().ok_or_else(off)?.address(place);
    if cfg!(any(test, feature = "test-helpers")) || XdgOpenUrlOpener.open(&address).await {
        return Ok(());
    }
    let why = "no program was found to open the page with";
    Err(Error::ServiceUnavailable(why.to_string()))
}

/// The icon itself.
fn pixels() -> Pixels {
    let picture = image::load_from_memory(include_bytes!("tray/icon.png"));
    let Ok(picture) = picture.map(|picture| picture.to_rgba8()) else {
        return Vec::new();
    };
    let (width, height) = picture.dimensions();
    let argb = picture.pixels().flat_map(|p| [p[3], p[0], p[1], p[2]]);
    match (width.try_into(), height.try_into()) {
        (Ok(width), Ok(height)) => vec![(width, height, argb.collect())],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use std::sync::Mutex;

    /// The names that registered.
    struct Bar(Arc<Mutex<Vec<String>>>);

    #[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
    impl Bar {
        fn register_status_notifier_item(&self, name: String) {
            self.0.lock().expect("lock").push(name);
        }
    }

    async fn call<T>(bus: &zbus::Connection, to: &str, method: &str, body: impl Body) -> T
    where
        T: serde::de::DeserializeOwned + zbus::wire::Type,
    {
        let menu = Some("com.canonical.dbusmenu");
        let reply = bus.call_method(Some(to), MENU_PATH, menu, method, &body);
        let reply = reply.await.expect(method);
        reply.body().deserialize().expect("the reply")
    }
    trait Body: serde::Serialize + zbus::wire::DynamicType {}
    impl<T: serde::Serialize + zbus::wire::DynamicType> Body for T {}

    async fn status(bus: &zbus::Connection, to: &str) -> String {
        let icon = zbus::Proxy::new(bus, to, ICON_PATH, "org.kde.StatusNotifierItem").await;
        let icon = icon.expect("a proxy");
        icon.get_property("Status").await.expect("a status")
    }

    #[tokio::test]
    async fn the_icon_is_there_with_its_menu_and_does_what_is_chosen() {
        let (state, _dir) = test_state();
        let desktop = Desktop::start().await;
        let (icon, bus) = (desktop.connect().await, desktop.connect().await);
        let shows = {
            let state = state.clone();
            let connect = move || std::future::ready(Ok(icon.clone()));
            tokio::spawn(async move { keep_showing(&state, connect, AGAIN).await })
        };
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let bus_of = zbus::fdo::DBusProxy::new(&bus).await.expect("the bus");
        let is_there = || async {
            let name = name.as_str().try_into().expect("a name");
            bus_of.name_has_owner(name).await.expect("an answer")
        };
        while !is_there().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // The desktop's bar starts after it, and again.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = desktop.server();
        let bar = Bar(seen.clone());
        server
            .object_server()
            .at(WATCHER_PATH, bar)
            .await
            .expect("serve");
        for times in 1..=2 {
            server.request_name(WATCHER).await.expect("the name");
            until(|| seen.lock().expect("lock").len() >= times).await;
            assert_eq!(seen.lock().expect("lock")[times - 1], name);
            server.release_name(WATCHER).await.expect("released");
        }

        assert_eq!(status(&bus, &name).await, "Passive");
        let layout = |depth: i32| (0i32, depth, Vec::<String>::new());
        let (first, _): (u32, Layout) = call(&bus, &name, "GetLayout", layout(-1)).await;

        let mut changes = zbus::MessageStream::for_match_rule(
            zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .member("LayoutUpdated")
                .build()
                .expect("a rule"),
            &bus,
            None,
        )
        .await
        .expect("a stream");
        let (peer, link, _peer_dir) = connect_paired_peer(&state).await;
        let takes = vec!["kdeconnect.findmyphone.request".to_string()];
        let us = PEER_ID.to_string();
        let phone = "Phone".to_string();
        let mut device = crate::device::Device::new(us.clone(), phone, DeviceType::Phone, 8);
        device.incoming_capabilities = takes;
        device.state = DeviceState::Connected;
        state.registry.add(device).await.expect("added");
        // It says when there is something new, and what.
        let tell = || {
            state.plugin_events.broadcast(PluginEvent::Ringing {
                device_id: us.clone(),
                ringing: false,
            })
        };
        tell();
        let ring = loop {
            let change = changes.next().await.expect("open").expect("a change");
            let (revision, parent): (u32, i32) = change.body().deserialize().expect("a body");
            assert_eq!(parent, 0);
            let (now, all): (u32, Layout) = call(&bus, &name, "GetLayout", layout(-1)).await;
            assert!(now >= revision && revision > first);
            let items = all.2.into_iter().map(|item| {
                <(i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>)>::try_from(item)
                    .expect("an item")
            });
            let ring = items.into_iter().find(|(_, properties, _)| {
                properties
                    .get("label")
                    .is_some_and(|label| **label == Variant::from("Ring it"))
            });
            if let Some((number, ..)) = ring {
                break number;
            }
            tell();
        };
        assert_eq!(status(&bus, &name).await, "Active");
        type Items = Vec<(i32, HashMap<String, OwnedVariant>)>;
        let labels = || vec!["label".to_string()];
        let ask = |numbers: Vec<i32>| call(&bus, &name, "GetGroupProperties", (numbers, labels()));
        let one: Items = ask(vec![ring]).await;
        assert_eq!(one.len(), 1);
        let all: Items = ask(Vec::new()).await;
        assert!(all.len() > 2 && all.iter().any(|(number, _)| *number == ring));

        let no_data = || Variant::from(0i32);
        let _: () = call(&bus, &name, "Event", (ring, "hovered", no_data(), 0u32)).await;
        let _: () = call(&bus, &name, "Event", (ring, "clicked", no_data(), 0u32)).await;
        let asked = peer
            .recv_packet(&OUR_ID.to_string())
            .await
            .expect("a packet");
        assert_eq!(asked.packet_type, "kdeconnect.findmyphone.request");
        link.abort();

        let off = crate::services::finding::ComputerChange {
            tray: Some(false),
            ..Default::default()
        };
        let off = crate::services::finding::change(&state, off);
        assert!(!off.await.expect("saved").tray);
        while is_there().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        shows.abort();
    }

    fn entry(name: &str) -> Entry {
        Entry {
            name: name.to_string(),
            about: vec!["Battery: 5%".to_string()],
            ..Entry::default()
        }
    }

    #[test]
    fn the_tip_names_the_devices() {
        let mut shown = Shown {
            devices: vec![entry("<b>A"), entry("B")],
            ringing: false,
        };
        assert_eq!(shown.about(), "&lt;b&gt;A, Battery: 5%\nB, Battery: 5%");
        assert_eq!(shown.status(), "Active");
        shown.ringing = true;
        assert_eq!(shown.status(), "NeedsAttention");
        shown = Shown {
            devices: Vec::new(),
            ringing: false,
        };
        assert_eq!(
            (shown.about().as_str(), shown.status()),
            ("No device is connected", "Passive")
        );
    }

    #[tokio::test]
    async fn quitting_ends_the_daemon() {
        let (state, _dir) = test_state();
        act(&state, Action::Quit).await.expect("done");
        assert!(state.shutdown.is_cancelled());
    }

    #[test]
    fn the_icon_has_colours() {
        let pixels = pixels();
        let [(48, 48, argb)] = pixels.as_slice() else {
            panic!("one size");
        };
        assert_eq!(argb.len(), 48 * 48 * 4);
        // The arrow is white, and a corner is clear.
        assert_eq!(argb[0], 0);
        assert!(argb.chunks(4).any(|p| p == [255, 255, 255, 255]));
        assert!(argb.chunks(4).any(|p| p == [255, 0, 0xd4, 255]));
    }
}
