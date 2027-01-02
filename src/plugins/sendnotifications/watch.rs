//! What is shown on this desktop, and what becomes of it.
//!
//! Single Responsibility: listen on the session bus as a monitor, and have
//! each notification sent, changed or taken back on the devices. Two kinds
//! are heard: those of `org.freedesktop.Notifications`, and those GTK
//! programs give GNOME directly (`org.gtk.Notifications`).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use tracing::{debug, warn};
use zbus::message::Type;
use zbus::wire::Variant;
use zbus::Connection;

use super::quiet::Quiet;
use super::sent::{OnDesktop, Sent};
use super::{Notice, Sender};
use crate::plugins::desktop_entry::{self, DesktopEntry};
use crate::plugins::notification_icon::{self, Icon};
use crate::plugins::notifying_apps::NotifyingApps;
use crate::utils::errors::Result;

const SERVER: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const GTK: &str = "org.gtk.Notifications";
const GTK_PATH: &str = "/org/gtk/Notifications";

/// Asked for and not answered yet. A server answers at once; the oldest of
/// more than this never will be.
const MOST_WAITING: usize = 1000;

/// Why a notification was closed, as the specification numbers it. One that
/// has only run out may still be in the desktop's list, unread.
const DISMISSED: u32 = 2;
const CLOSED_BY_PROGRAM: u32 = 3;

/// What this desktop shows of what was sent.
pub(super) struct Shown {
    sent: Mutex<Sent>,
    /// The server that numbered what is in `sent`: the bus it is on, and its
    /// name there. Neither is ever used again for another.
    server: Mutex<Option<(String, String)>>,
    /// For asking, while the desktop is watched.
    bus: Mutex<Option<Connection>>,
}

impl Default for Shown {
    fn default() -> Self {
        Self {
            sent: Mutex::new(Sent::new()),
            server: Mutex::default(),
            bus: Mutex::default(),
        }
    }
}

impl Shown {
    fn sent(&self) -> std::sync::MutexGuard<'_, Sent> {
        self.sent.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bus(&self) -> Option<Connection> {
        let bus = self.bus.lock().unwrap_or_else(|e| e.into_inner());
        bus.clone()
    }

    fn set_bus(&self, bus: Option<Connection>) {
        *self.bus.lock().unwrap_or_else(|e| e.into_inner()) = bus;
    }

    pub(super) fn is_watched(&self) -> bool {
        self.bus().is_some()
    }

    /// Who has the server's name now. It may have changed while nobody
    /// watched, and another one starts its numbers again.
    fn served_by(&self, server: Option<(String, String)>) {
        let mut known = self.server.lock().unwrap_or_else(|e| e.into_inner());
        if known.is_some() && *known != server {
            self.sent().server_left();
        }
        *known = server;
    }

    /// The device dismissed what it got under this number: it goes here too.
    /// The other devices hear of it when it is gone. Whether there was one
    /// that could be closed: GNOME lets only the program that showed it.
    pub(super) async fn dismissed_by(&self, device_id: &str, number: &str) -> bool {
        // Before the number is looked up: on a bus connected to since then, it
        // can be that of another notification.
        let bus = self.bus();
        let here = self.sent().dismissed_by(device_id, number);
        let Some((here, bus)) = here.zip(bus) else {
            return false;
        };
        let closed = match &here {
            OnDesktop::Server(id) => {
                let method = "CloseNotification";
                bus.call_method(Some(SERVER), PATH, Some(SERVER), method, id)
                    .await
            }
            OnDesktop::Gtk(app, id) => {
                let method = "RemoveNotification";
                bus.call_method(Some(GTK), GTK_PATH, Some(GTK), method, &(app, id))
                    .await
            }
        };
        if let Err(error) = &closed {
            // Gone already, say some servers.
            debug!(
                device_id,
                error = %error,
                event = "sendnotifications_close_failed",
                "Could not close a notification a device dismissed"
            );
        }
        closed.is_ok()
    }
}

pub(super) struct Watcher {
    sender: Sender,
    apps: Arc<NotifyingApps>,
    shown: Arc<Shown>,
    bus: Connection,
    quiet: Quiet,
    /// Where programs are installed.
    data_dirs: Vec<PathBuf>,
    /// Who has the server's name.
    server: Option<String>,
    waiting: VecDeque<Waiting>,
}

/// A call to `Notify` without its answer.
struct Waiting {
    caller: String,
    serial: u32,
    notice: Notice,
}

impl Watcher {
    /// `bus` is for asking; a connection that listens can only listen.
    pub(super) fn new(
        sender: Sender,
        apps: Arc<NotifyingApps>,
        shown: Arc<Shown>,
        bus: Connection,
    ) -> Self {
        Self {
            sender,
            apps,
            shown,
            quiet: Quiet::new(bus.clone()),
            bus,
            data_dirs: crate::plugins::findthisdevice::data_dirs(),
            server: None,
            waiting: VecDeque::new(),
        }
    }

    /// Listen on `monitor` until it ends. How long that was, or why it
    /// could not.
    pub(super) async fn watch(mut self, monitor: Connection) -> Result<Duration> {
        let guid = monitor.server_guid().to_string();
        let shown = self.shown.clone();
        let bus = "org.freedesktop.DBus";
        let rules = [
            format!("type='method_call',interface='{SERVER}',member='Notify'"),
            format!("type='method_return',sender='{SERVER}'"),
            format!("type='error',sender='{SERVER}'"),
            format!("type='signal',interface='{SERVER}',member='NotificationClosed'"),
            format!("type='signal',sender='{bus}',member='NameOwnerChanged',arg0='{SERVER}'"),
            format!("type='method_call',interface='{GTK}'"),
        ];
        monitor
            .call_method(
                Some(bus),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Monitoring"),
                "BecomeMonitor",
                &(rules.as_slice(), 0u32),
            )
            .await?;
        let mut heard = zbus::MessageStream::from(monitor);
        let since = Instant::now();
        // Asked now that a change would be heard.
        let owner = zbus::fdo::DBusProxy::new(&self.bus)
            .await?
            .get_name_owner(zbus::names::BusName::from_static_str(SERVER)?)
            .await;
        self.server = owner.ok().map(|owner| owner.to_string());
        let server = |name: &Option<String>| name.clone().map(|name| (guid.clone(), name));
        self.shown.served_by(server(&self.server));
        self.shown.set_bus(Some(self.bus.clone()));
        let asks = self.bus.clone();
        let listen = async {
            while let Some(message) = heard.next().await {
                match message {
                    Ok(message) => {
                        self.hear(&message).await;
                        self.shown.served_by(server(&self.server));
                    }
                    Err(e) => warn!(error = %e, "Error reading from monitor stream"),
                }
            }
        };
        // Either can be dropped alone, and is of no use without the other.
        tokio::select! {
            () = listen => {}
            () = asks.closed() => {}
        }
        shown.set_bus(None);
        Ok(since.elapsed())
    }

    async fn hear(&mut self, message: &zbus::Message) {
        let header = message.header();
        let interface = header.interface().map(|i| i.as_str()).unwrap_or_default();
        let member = header.member().map(|m| m.as_str()).unwrap_or_default();
        match (header.message_type(), interface, member) {
            (Type::MethodCall, SERVER, "Notify") => self.asked(message).await,
            (Type::MethodReturn, ..) => self.answered(message).await,
            // It is not shown.
            (Type::Error, ..) => drop(self.was_waiting(&header)),
            (Type::Signal, SERVER, "NotificationClosed") => {
                if !self.is_of_the_server(&header) {
                    return;
                }
                let Ok((id, reason)) = message.body().deserialize::<(u32, u32)>() else {
                    return;
                };
                if matches!(reason, DISMISSED | CLOSED_BY_PROGRAM) {
                    self.gone(&OnDesktop::Server(id)).await;
                }
            }
            (Type::Signal, _, "NameOwnerChanged") => {
                let Ok((_, old, new)) = message.body().deserialize::<(String, String, String)>()
                else {
                    return;
                };
                self.server = Some(new).filter(|new| !new.is_empty());
                // The first one may have been started by a call that waits.
                if !old.is_empty() {
                    self.waiting.clear();
                    self.shown.sent().server_left();
                }
            }
            (Type::MethodCall, GTK, "AddNotification") => {
                let Some((app, id, notice)) = read_gtk(message, &self.data_dirs).await else {
                    return;
                };
                let app_id = app.clone();
                self.show(Some(OnDesktop::Gtk(app, id)), notice, Some(&app_id))
                    .await;
            }
            (Type::MethodCall, GTK, "RemoveNotification") => {
                if let Ok((app, id)) = message.body().deserialize::<(String, String)>() {
                    self.gone(&OnDesktop::Gtk(app, id)).await;
                }
            }
            _ => {}
        }
    }

    /// Whether the call is to the server. GNOME's passes it on to the shell
    /// in a second one like it.
    fn is_for_the_server(&self, header: &zbus::message::Header<'_>) -> bool {
        let to = header.destination().map(|to| to.as_str());
        to == Some(SERVER) || (to.is_some() && to == self.server.as_deref())
    }

    /// Whether the server says it, or is told it: GNOME's passes on what the
    /// shell says only while the program that sent the notification runs.
    fn is_of_the_server(&self, header: &zbus::message::Header<'_>) -> bool {
        let from = header.sender().map(|from| from.as_str());
        let to = header.destination().map(|to| to.as_str());
        let server = self.server.as_deref();
        server.is_some() && (from == server || to == server)
    }

    async fn asked(&mut self, message: &zbus::Message) {
        let header = message.header();
        if !self.is_for_the_server(&header) {
            return;
        }
        let Some((replaces, notice)) = read_notify(message, &self.data_dirs).await else {
            return;
        };
        // One that rust-connect or KDE Connect shows for a device goes back
        // to none.
        if notice.from_a_device {
            return;
        }
        let primary = header.primary();
        if primary
            .flags()
            .contains(zbus::message::Flags::NO_REPLY_EXPECTED)
        {
            let app_id = notice.app_id.clone();
            // One that is changed keeps its number.
            let here = (replaces != 0).then_some(OnDesktop::Server(replaces));
            self.show(here, notice, app_id.as_deref()).await;
            return;
        }
        if self.waiting.len() == MOST_WAITING {
            self.waiting.pop_front();
        }
        self.waiting.push_back(Waiting {
            caller: header.sender().map(ToString::to_string).unwrap_or_default(),
            serial: primary.serial_num().get(),
            notice,
        });
    }

    /// The call this is the answer to.
    fn was_waiting(&mut self, answer: &zbus::message::Header<'_>) -> Option<Waiting> {
        let serial = answer.reply_serial()?.get();
        let caller = answer.destination()?.as_str();
        let is_it = |w: &Waiting| w.serial == serial && w.caller == caller;
        let at = self.waiting.iter().position(is_it)?;
        self.waiting.remove(at)
    }

    /// The server says which number the notification has.
    async fn answered(&mut self, message: &zbus::Message) {
        let Some(Waiting { notice, .. }) = self.was_waiting(&message.header()) else {
            return;
        };
        let here = message.body().deserialize().ok().map(OnDesktop::Server);
        let app_id = notice.app_id.clone();
        self.show(here, notice, app_id.as_deref()).await;
    }

    /// It is on this desktop now, or was changed there.
    async fn show(&mut self, here: Option<OnDesktop>, notice: Notice, app_id: Option<&str>) {
        self.apps.add(&notice.app).await;
        if self.quiet.keeps(app_id).await {
            return;
        }
        let (number, is_new) = {
            let mut sent = self.shown.sent();
            match &here {
                Some(here) => sent.number(here),
                None => (sent.next_number(), true),
            }
        };
        let targets = self.sender.targets(&notice, number).await;
        // Before they have it, and can dismiss it.
        if let Some(here) = &here {
            let devices = targets.iter().map(|target| target.device_id.clone());
            self.shown.sent().goes_to(here, number, devices);
        }
        self.sender.send(notice, targets, is_new).await;
    }

    async fn gone(&mut self, here: &OnDesktop) {
        let gone = self.shown.sent().gone(here);
        if let Some((number, devices)) = gone {
            self.sender.take_back(number, devices).await;
        }
    }
}

/// What is installed under the application's id.
async fn installed(app_id: Option<String>, data_dirs: &[PathBuf]) -> DesktopEntry {
    let Some(app_id) = app_id else {
        return DesktopEntry::default();
    };
    let data_dirs = data_dirs.to_vec();
    let look = move || desktop_entry::find(&app_id, &data_dirs);
    let found = tokio::task::spawn_blocking(look).await;
    found.ok().flatten().unwrap_or_default()
}

/// The call to `Notify` in `message`: the notification it is in place of, or
/// 0, and what it says.
async fn read_notify(message: &zbus::Message, data_dirs: &[PathBuf]) -> Option<(u32, Notice)> {
    let body = message.body();
    // D-Bus signature: (susssasa{sv}i)
    type Arguments<'a> = (
        String,
        u32,
        String,
        String,
        String,
        Vec<String>,
        HashMap<String, Variant<'a>>,
        i32,
    );
    let (mut app, replaces, app_icon, summary, text, _, hints, expire_timeout) =
        body.deserialize::<Arguments<'_>>().ok()?;
    let app_id = match hints.get("desktop-entry") {
        Some(Variant::Str(id)) if !id.is_empty() => Some(id.to_string()),
        _ => None,
    };
    let urgency = match hints.get("urgency") {
        Some(Variant::U8(n)) => (*n).into(),
        Some(Variant::I32(n)) => (*n).into(),
        Some(Variant::U32(n)) => (*n).into(),
        // kdeconnect-kde sends one that names none whatever is set
        // (dbusnotificationslistener.cpp:295-306), which for "critical
        // only" is most of what should stay here.
        _ => 1,
    };
    let from_a_device = hints.contains_key("x-kdeconnect-source-device");
    let mut icons = notification_icon::candidates(&app_icon, &hints);
    drop(hints);
    if app.is_empty() || icons.is_empty() {
        let entry = installed(app_id.clone(), data_dirs).await;
        if app.is_empty() {
            app = entry.name.unwrap_or_default();
        }
        if icons.is_empty() {
            icons.extend(entry.icon.map(Icon::Named));
        }
    }
    let notice = Notice {
        app,
        app_id,
        from_a_device,
        urgency,
        icons,
        summary,
        text,
        expire_timeout,
    };
    Some((replaces, notice))
}

/// The application, the id and the notification of a call to
/// `AddNotification` (GLib gio/gnotification.c, `g_notification_serialize`).
async fn read_gtk(
    message: &zbus::Message,
    data_dirs: &[PathBuf],
) -> Option<(String, String, Notice)> {
    let body = message.body();
    let (app, id, says) = body
        .deserialize::<(String, String, HashMap<String, Variant<'_>>)>()
        .ok()?;
    let text = |name: &str| match says.get(name) {
        Some(Variant::Str(text)) => text.to_string(),
        _ => String::new(),
    };
    let urgency = match text("priority").as_str() {
        "low" => 0,
        "urgent" => 2,
        _ => 1,
    };
    let mut icons = says
        .get("icon")
        .map(notification_icon::of_gtk)
        .unwrap_or_default();
    let (summary, body_text) = (text("title"), text("body"));
    drop(says);
    let entry = installed(Some(app.clone()), data_dirs).await;
    icons.extend(entry.icon.map(Icon::Named));
    let notice = Notice {
        app: entry.name.unwrap_or_else(|| app.clone()),
        app_id: Some(app.clone()),
        from_a_device: false,
        urgency,
        icons,
        summary,
        text: body_text,
        // It is there until it is dealt with.
        expire_timeout: -1,
    };
    Some((app, id, notice))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::send_targets_tests::{arrived, pair, state_with_phone, ON, OUR_ID, PHONE};
    use super::*;
    use crate::app::AppState;
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::plugins::plugin::Plugin;
    use crate::protocol::types::Packet;
    use crate::protocol::ConnectionManager;
    use crate::utils::test_support::link_from;

    const OTHER: &str = "sendtargets-other-aaaaaaaaaaaaaaaa";

    type Call<'a> = (
        &'a str,
        u32,
        &'a str,
        &'a str,
        &'a str,
        Vec<&'a str>,
        HashMap<&'a str, &'a Variant<'a>>,
        i32,
    );

    /// What `Notify` is called with.
    fn arguments<'a>(
        app: &'a str,
        replaces: u32,
        title: &'a str,
        hints: &'a [(&'a str, Variant<'a>)],
    ) -> Call<'a> {
        let hints = hints.iter().map(|(name, value)| (*name, value)).collect();
        (app, replaces, "", title, "text", vec!["default"], hints, -1)
    }

    /// Stands for GNOME Shell.
    #[derive(Default, Clone)]
    struct GtkServer(Arc<Mutex<Vec<(String, String)>>>);

    #[zbus::interface(name = "org.gtk.Notifications")]
    impl GtkServer {
        fn add_notification(&self, _app: String, _id: String, _says: HashMap<String, Variant<'_>>) {
        }
        fn remove_notification(&self, app: String, id: String) {
            self.0.lock().unwrap().push((app, id));
        }
    }

    /// A desktop that is watched, and two devices that get what it shows.
    struct Setup {
        desktop: Desktop,
        program: Connection,
        gtk: GtkServer,
        state: Arc<AppState>,
        phone: Arc<ConnectionManager>,
        other: Arc<ConnectionManager>,
        _temp: tempfile::TempDir,
        _link: tokio::task::JoinHandle<()>,
        _watching: tokio::task::JoinHandle<Result<Duration>>,
    }

    impl Setup {
        async fn new() -> Self {
            let desktop = Desktop::start().await;
            let gtk = GtkServer::default();
            let server = desktop.server();
            server
                .object_server()
                .at(GTK_PATH, gtk.clone())
                .await
                .unwrap();
            server.request_name(GTK).await.unwrap();
            let (state, phone, temp) = state_with_phone(ON()).await;
            let (other, link) = link_from(&state.connection_manager, OUR_ID, OTHER).await;
            pair(&state, OTHER).await;
            let plugin = &state.plugins.sendnotifications;
            let watcher = Watcher::new(
                plugin.sender().unwrap(),
                plugin.apps.clone(),
                plugin.shown.clone(),
                desktop.connect().await,
            );
            let monitor = desktop.connect().await;
            let watching = tokio::spawn(watcher.watch(monitor));
            let setup = Self {
                program: desktop.connect().await,
                desktop,
                gtk,
                phone,
                other,
                _temp: temp,
                _link: link,
                state,
                _watching: watching,
            };
            // Heard once it is listening. A notification without a title
            // is sent to nobody.
            while !setup.names().contains("Warm-up") {
                setup.notify("Warm-up", 0, "", &[]).await;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            setup
        }

        /// One that hears only what the test tells it.
        async fn watcher(&self) -> Watcher {
            let plugin = &self.state.plugins.sendnotifications;
            let bus = self.desktop.connect().await;
            Watcher::new(
                plugin.sender().unwrap(),
                plugin.apps.clone(),
                plugin.shown.clone(),
                bus,
            )
        }

        fn names(&self) -> std::collections::BTreeSet<String> {
            self.state.plugins.sendnotifications.apps().names()
        }

        async fn notify(
            &self,
            app: &str,
            replaces: u32,
            title: &str,
            hints: &[(&str, Variant<'_>)],
        ) -> u32 {
            let body = arguments(app, replaces, title, hints);
            let call = self
                .program
                .call_method(Some(SERVER), PATH, Some(SERVER), "Notify", &body);
            call.await.unwrap().body().deserialize().unwrap()
        }

        async fn at(device: &ConnectionManager, id: &str) -> serde_json::Value {
            let packet = device.recv_packet(&id.to_string()).await.unwrap();
            assert_eq!(packet.packet_type, "kdeconnect.notification");
            packet.body
        }

        /// What both devices get next, which is the same.
        async fn at_both(&self) -> serde_json::Value {
            let body = Self::at(&self.phone, PHONE).await;
            assert_eq!(Self::at(&self.other, OTHER).await, body);
            body
        }

        async fn phone_dismisses(&self, id: &serde_json::Value) {
            let body = serde_json::json!({ "cancel": id });
            let packet = Packet::new("kdeconnect.notification.request".to_string(), body);
            let plugin = &self.state.plugins.sendnotifications;
            plugin.handle_packet(PHONE, packet).await.unwrap();
        }
    }

    fn cancel(id: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "id": id, "isCancel": true })
    }

    /// The bus can drop a connection for a message it does not take.
    #[tokio::test]
    async fn a_watch_that_loses_the_bus_is_started_again() {
        let desktop = Arc::new(Desktop::start().await);
        let (state, phone, _temp) = state_with_phone(ON()).await;
        let plugin = &state.plugins.sendnotifications;
        let made: Arc<Mutex<Vec<Connection>>> = Arc::default();
        let away = Arc::new(tokio::sync::Mutex::new(()));
        let connect = {
            let (desktop, made, away) = (desktop.clone(), made.clone(), away.clone());
            move || {
                let (desktop, made, away) = (desktop.clone(), made.clone(), away.clone());
                async move {
                    drop(away.lock().await);
                    let both = [desktop.connect().await, desktop.connect().await];
                    made.lock().unwrap().extend(both.clone());
                    Ok(both)
                }
            }
        };
        let (apps, shown) = (plugin.apps.clone(), plugin.shown.clone());
        let watching = tokio::spawn(super::super::keep_watching(
            plugin.sender().unwrap(),
            apps,
            shown,
            connect,
        ));
        let program = desktop.connect().await;
        let notify = |title: &'static str, replaces: u32| {
            let (program, phone) = (&program, &phone);
            async move {
                let body = arguments("Signal", replaces, title, &[]);
                let call = program.call_method(Some(SERVER), PATH, Some(SERVER), "Notify", &body);
                let number = call.await.unwrap().body().deserialize::<u32>().unwrap();
                (number, Setup::at(phone, PHONE).await)
            }
        };
        assert!(!plugin.is_backend_available(), "nothing is watched yet");
        until(|| plugin.is_backend_available()).await;
        let (here, sent) = notify("one", 0).await;
        assert_eq!(sent["title"], "one");

        // Each of the two can be dropped alone.
        for dropped in [1, 0] {
            let both = std::mem::take(&mut *made.lock().unwrap());
            both[dropped].clone().close().await.unwrap();
            until(|| !plugin.is_backend_available()).await;
            until(|| plugin.is_backend_available()).await;
            assert_eq!(notify("two", 0).await.1["title"], "two");
        }
        // The same server still shows the one from before.
        desktop.dismiss(here).await;
        assert_eq!(Setup::at(&phone, PHONE).await, cancel(&sent["id"]));

        // Another server comes while nothing is watched: its numbers are not
        // those of the one before.
        let (here, sent) = notify("three", 0).await;
        let gone = away.lock().await;
        let both = std::mem::take(&mut *made.lock().unwrap());
        both[0].clone().close().await.unwrap();
        until(|| !plugin.is_backend_available()).await;
        let other = desktop.connect().await;
        let _serves = Desktop::serve_on(&other).await;
        desktop.server().release_name(SERVER).await.unwrap();
        other.request_name(SERVER).await.unwrap();
        drop(gone);
        until(|| plugin.is_backend_available()).await;
        assert_ne!(notify("four", here).await.1["id"], sent["id"]);
        watching.abort();
    }

    #[test]
    fn another_server_has_numbers_of_its_own() {
        let shown = Shown::default();
        let server = |bus: &str, name: &str| Some((bus.to_string(), name.to_string()));
        let one = OnDesktop::Server(1);
        let is_known = |after: Option<(String, String)>| {
            shown.served_by(server("bus", ":1.5"));
            let (number, _) = shown.sent().number(&one);
            let device = [PHONE.to_string()];
            shown.sent().goes_to(&one, number, device.into_iter());
            shown.served_by(after);
            let (_, is_new) = shown.sent().number(&one);
            !is_new
        };
        assert!(is_known(server("bus", ":1.5")));
        assert!(!is_known(server("bus", ":1.6")));
        assert!(!is_known(server("another bus", ":1.5")));
        assert!(!is_known(None));
    }

    #[tokio::test]
    async fn what_is_gone_here_goes_on_the_devices() {
        let s = Setup::new().await;
        let here = s.notify("Signal", 0, "one", &[]).await;
        let sent = s.at_both().await;
        assert_eq!(
            (&sent["title"], &sent["appName"]),
            (&"one".into(), &"Signal".into())
        );
        // Changed, also after it has run out: still the same one.
        s.desktop.expire(here).await;
        s.notify("Signal", here, "two", &[]).await;
        let changed = s.at_both().await;
        assert_eq!(
            (&changed["title"], &changed["id"]),
            (&"two".into(), &sent["id"])
        );
        s.desktop.dismiss(here).await;
        assert_eq!(s.at_both().await, cancel(&sent["id"]));

        // That one is over; the number here may come again.
        s.notify("Signal", here, "three", &[]).await;
        let again = s.at_both().await;
        assert_ne!(again["id"], sent["id"]);
        s.desktop.withdraw(here).await;
        assert_eq!(s.at_both().await, cancel(&again["id"]));
    }

    /// GNOME's server passes on what the shell says only while the program
    /// that sent it runs. What the shell tells the server is heard as well.
    #[tokio::test]
    async fn what_is_closed_after_its_program_has_ended_goes_too() {
        let s = Setup::new().await;
        let kept = s.notify("Script", 0, "kept", &[]).await;
        let kept_id = s.at_both().await["id"].clone();
        let here = s.notify("Script", 0, "done", &[]).await;
        let id = s.at_both().await["id"].clone();
        let shell = s.desktop.connect().await;
        let closed = |to: &zbus::Connection, number: u32| {
            let to = to.unique_name().unwrap().to_string();
            let shell = shell.clone();
            async move {
                let body = (number, DISMISSED);
                let to = Some(to.as_str());
                let said = shell.emit_signal(to, PATH, SERVER, "NotificationClosed", &body);
                said.await.unwrap();
            }
        };
        // What is told to some other program says nothing of the server's.
        closed(&s.program, kept).await;
        closed(s.desktop.server(), here).await;
        assert_eq!(s.at_both().await, cancel(&id));
        s.desktop.dismiss(kept).await;
        assert_eq!(s.at_both().await, cancel(&kept_id));
    }

    #[tokio::test]
    async fn a_device_no_longer_paired_is_told_nothing() {
        let s = Setup::new().await;
        let here = s.notify("Signal", 0, "one", &[]).await;
        let sent = s.at_both().await;
        let paired = s.state.pairing_handler.paired_handle();
        paired.write().await.remove(OTHER);
        s.desktop.dismiss(here).await;
        assert_eq!(Setup::at(&s.phone, PHONE).await, cancel(&sent["id"]));
        assert_eq!(arrived(&s.other, OTHER).await, None);
    }

    #[tokio::test]
    async fn what_a_device_dismisses_goes_here_and_on_the_others() {
        let s = Setup::new().await;
        let kept = s.notify("Signal", 0, "kept", &[]).await;
        let kept_id = s.at_both().await["id"].clone();
        let here = s.notify("Signal", 0, "read", &[]).await;
        let id = s.at_both().await["id"].clone();
        for nothing in [serde_json::json!("1"), serde_json::json!("x")] {
            s.phone_dismisses(&nothing).await;
        }
        s.phone_dismisses(&id).await;
        s.phone_dismisses(&id).await;
        assert_eq!(s.desktop.closed(), [here], "once, and no other");
        s.desktop.withdraw(here).await;
        assert_eq!(Setup::at(&s.other, OTHER).await, cancel(&id));
        // The phone knows already: the next it hears of is another.
        s.desktop.withdraw(kept).await;
        assert_eq!(s.at_both().await, cancel(&kept_id));
    }

    #[tokio::test]
    async fn gtk_programs_are_heard_too() {
        let s = Setup::new().await;
        let add = |id: &'static str, title: &'static str| {
            let says = HashMap::from([
                ("title", Variant::from(title)),
                ("body", "text".into()),
                ("priority", "urgent".into()),
            ]);
            let body = ("org.x.Mail", id, says);
            let program = s.program.clone();
            async move {
                let call =
                    program.call_method(Some(GTK), GTK_PATH, Some(GTK), "AddNotification", &body);
                call.await.unwrap();
            }
        };
        add("7", "one").await;
        let sent = s.at_both().await;
        assert_eq!(sent["appName"], "org.x.Mail", "it is not installed");
        assert_eq!(sent["ticker"], "one: text");
        assert_eq!(sent["isClearable"], true);
        add("7", "two").await;
        assert_eq!(s.at_both().await["id"], sent["id"]);
        add("8", "other").await;
        assert_ne!(s.at_both().await["id"], sent["id"]);

        s.phone_dismisses(&sent["id"]).await;
        assert_eq!(Setup::at(&s.other, OTHER).await, cancel(&sent["id"]));
        let removed = [("org.x.Mail".to_string(), "7".to_string())];
        assert_eq!(*s.gtk.0.lock().unwrap(), removed);
        s.program
            .call_method(
                Some(GTK),
                GTK_PATH,
                Some(GTK),
                "RemoveNotification",
                &("org.x.Mail", "8"),
            )
            .await
            .unwrap();
        assert_eq!(s.at_both().await["isCancel"], true);
    }

    #[tokio::test]
    async fn only_what_this_desktop_shows_itself_is_sent_once() {
        let s = Setup::new().await;
        let from_device = [("x-kdeconnect-source-device", "a".into())];
        s.notify("KDE Connect", 0, "from a phone", &from_device)
            .await;
        // GNOME's server calls the shell for each, which answers likewise.
        let shell = s.desktop.connect().await;
        let behind = Desktop::serve_on(&shell).await;
        let call = |to: &zbus::Connection, title: &'static str| {
            let to = to.unique_name().unwrap().to_string();
            let program = s.program.clone();
            async move {
                let body = arguments("Signal", 0, title, &[]);
                let call =
                    program.call_method(Some(to.as_str()), PATH, Some(SERVER), "Notify", &body);
                call.await.unwrap();
            }
        };
        call(&shell, "twice").await;
        assert_eq!(behind.count(), 1);
        let name = shell.unique_name().unwrap().to_string();
        let proxy = zbus::Proxy::new(&s.program, name.as_str(), PATH, SERVER).await;
        let body = arguments("Signal", 0, "twice", &[]);
        proxy.unwrap().call_noreply("Notify", &body).await.unwrap();
        until(|| behind.count() == 2).await;
        // The server by its own name is the server.
        call(s.desktop.server(), "direct").await;
        assert_eq!(s.at_both().await["title"], "direct");
        // Some do not wait for the answer.
        let proxy = zbus::Proxy::new(&s.program, SERVER, PATH, SERVER).await;
        let body = arguments("Script", 0, "no answer", &[]);
        let proxy = proxy.unwrap();
        proxy.call_noreply("Notify", &body).await.unwrap();
        assert_eq!(s.at_both().await["title"], "no answer");
        // What they change is changed there too, and goes when it goes here.
        let here = s.notify("Script", 0, "10%", &[]).await;
        let first = s.at_both().await["id"].clone();
        let body = arguments("Script", here, "20%", &[]);
        proxy.call_noreply("Notify", &body).await.unwrap();
        let changed = s.at_both().await;
        assert_eq!((&changed["title"], &changed["id"]), (&"20%".into(), &first));
        assert!(!s.names().contains("KDE Connect"));
    }

    #[tokio::test]
    async fn do_not_disturb_is_for_the_devices_too() {
        let s = Setup::new().await;
        let here = s.notify("Signal", 0, "before", &[]).await;
        let id = s.at_both().await["id"].clone();
        s.desktop.is("Plasma", "KDE", true);
        s.notify("Quiet", 0, "meanwhile", &[]).await;
        until(|| s.names().contains("Quiet")).await;
        // What is gone goes there as well, whatever is set.
        s.desktop.dismiss(here).await;
        assert_eq!(s.at_both().await, cancel(&id));
        s.desktop.is("Plasma", "KDE", false);
        s.notify("Signal", 0, "after", &[]).await;
        assert_eq!(s.at_both().await["title"], "after");
    }

    #[tokio::test]
    async fn another_server_starts_its_numbers_again() {
        let s = Setup::new().await;
        let here = s.notify("Signal", 0, "one", &[]).await;
        let id = s.at_both().await["id"].clone();
        s.desktop.server().release_name(SERVER).await.unwrap();
        s.desktop.server().request_name(SERVER).await.unwrap();
        s.notify("Signal", here, "another", &[]).await;
        assert_ne!(s.at_both().await["id"], id);
    }

    /// The first call starts the server, and one the server refuses is not
    /// shown.
    #[tokio::test]
    async fn a_call_waits_for_its_own_answer() {
        let s = Setup::new().await;
        let mut watcher = s.watcher().await;
        let call = |title| {
            zbus::Message::method_call(PATH, "Notify")
                .destination(SERVER)
                .sender(":1.7")
                .interface(SERVER)
                .build(&arguments("Signal", 0, title, &[]))
                .unwrap()
        };
        let owner = |old: &str, new: &str| {
            let signal = zbus::Message::signal(PATH, "org.freedesktop.DBus", "NameOwnerChanged");
            signal.build(&(SERVER, old, new)).unwrap()
        };
        let (first, refused, lost) = (call("first"), call("refused"), call("lost"));
        watcher.hear(&first).await;
        watcher.hear(&refused).await;
        watcher.hear(&owner("", ":1.9")).await;
        assert_eq!(watcher.server.as_deref(), Some(":1.9"));
        let error = "org.freedesktop.DBus.Error.Failed";
        let no = zbus::Message::error(&refused.header(), error);
        watcher.hear(&no.build(&"no").unwrap()).await;
        assert_eq!(watcher.waiting.len(), 1);
        let shown = zbus::Message::method_return(&first.header());
        watcher.hear(&shown.build(&7u32).unwrap()).await;
        assert_eq!(s.at_both().await["title"], "first");
        watcher.hear(&lost).await;
        watcher.hear(&owner(":1.9", "")).await;
        assert!(watcher.waiting.is_empty() && watcher.server.is_none());
    }

    #[tokio::test]
    async fn one_the_server_does_not_close_is_not_called_closed() {
        let s = Setup::new().await;
        let shown = &s.state.plugins.sendnotifications.shown;
        s.notify("Signal", 0, "one", &[]).await;
        let id = s.at_both().await["id"].as_str().unwrap().to_string();
        assert!(shown.dismissed_by(PHONE, &id).await);
        let server = s.desktop.server();
        server
            .object_server()
            .remove::<GtkServer, _>(GTK_PATH)
            .await
            .unwrap();
        let body = (
            "org.x.Mail",
            "7",
            HashMap::from([("title", Variant::from("two"))]),
        );
        let program = &s.program;
        let added = program.call_method(Some(GTK), GTK_PATH, Some(GTK), "AddNotification", &body);
        added.await.unwrap_err();
        let id = s.at_both().await["id"].as_str().unwrap().to_string();
        assert!(!shown.dismissed_by(PHONE, &id).await);
    }

    /// `Notify` as `notify-send` calls it.
    #[tokio::test]
    async fn a_call_to_notify_is_read() {
        let read = |hints: &[(&'static str, Variant<'static>)]| {
            let hints: HashMap<_, _> = hints.iter().map(|(k, v)| (*k, v)).collect();
            let call = zbus::Message::method_call(PATH, "Notify");
            let call = call
                .build(&(
                    "",
                    7u32,
                    "signal",
                    "Camille",
                    "hi",
                    &["default"][..],
                    hints,
                    5000i32,
                ))
                .unwrap();
            async move {
                let (replaces, notice) = read_notify(&call, &[]).await.unwrap();
                assert_eq!(replaces, 7);
                notice
            }
        };
        let plain = read(&[]).await;
        assert_eq!((&*plain.summary, &*plain.text), ("Camille", "hi"));
        assert_eq!((plain.urgency, plain.expire_timeout), (1, 5000));
        assert_eq!(plain.icons, [Icon::Named("signal".to_string())]);
        assert!(!plain.from_a_device && plain.app_id.is_none());
        for (urgency, expected) in [
            (Variant::U8(0), 0),
            (Variant::I32(2), 2),
            (Variant::U32(2), 2),
            ("high".into(), 1),
        ] {
            assert_eq!(read(&[("urgency", urgency)]).await.urgency, expected);
        }
        let named = read(&[("desktop-entry", "org.x.Mail".into())]).await;
        assert_eq!(named.app_id.as_deref(), Some("org.x.Mail"));
    }

    /// The name and the icon are those of the installed program.
    #[tokio::test]
    async fn a_gtk_notification_is_read() {
        let data = tempfile::tempdir().unwrap();
        let applications = data.path().join("applications");
        std::fs::create_dir(&applications).unwrap();
        let entry = "[Desktop Entry]\nType=Application\nName=Mail\nIcon=mail-app\n";
        std::fs::write(applications.join("org.x.Mail.desktop"), entry).unwrap();
        let data_dirs = [data.path().to_path_buf()];
        let read = |priority: &'static str| {
            let says: HashMap<&str, Variant<'_>> = HashMap::from([
                ("title", "Camille".into()),
                ("body", "hi".into()),
                ("icon", "mail-unread".into()),
                ("priority", priority.into()),
            ]);
            let call = zbus::Message::method_call(GTK_PATH, "AddNotification");
            let call = call.build(&("org.x.Mail", "7", says)).unwrap();
            let data_dirs = data_dirs.clone();
            async move { read_gtk(&call, &data_dirs).await.unwrap() }
        };
        // Those of one that says neither come from there as well.
        let hints = [("desktop-entry", "org.x.Mail".into())];
        let call = zbus::Message::method_call(PATH, "Notify");
        let call = call.build(&arguments("", 0, "hi", &hints)).unwrap();
        let (_, bare) = read_notify(&call, &data_dirs).await.unwrap();
        assert_eq!(bare.app, "Mail");
        assert_eq!(bare.icons, [Icon::Named("mail-app".to_string())]);
        let (app, id, notice) = read("high").await;
        assert_eq!((&*app, &*id), ("org.x.Mail", "7"));
        assert_eq!((&*notice.app, &*notice.summary), ("Mail", "Camille"));
        assert_eq!((&*notice.text, notice.expire_timeout), ("hi", -1));
        let icons = ["mail-unread", "mail-app"].map(|name| Icon::Named(name.to_string()));
        assert_eq!(notice.icons, icons);
        for (priority, urgency) in [("low", 0), ("normal", 1), ("high", 1), ("urgent", 2)] {
            assert_eq!(read(priority).await.2.urgency, urgency, "{priority}");
        }

        // One of the other kind that does not say its name.
        let hints = [("desktop-entry", "org.x.Mail".into())];
        let call = zbus::Message::method_call(PATH, "Notify");
        let call = call.build(&arguments("", 0, "Camille", &hints)).unwrap();
        assert_eq!(read_notify(&call, &data_dirs).await.unwrap().1.app, "Mail");
    }

    #[tokio::test]
    async fn nothing_is_taken_back_on_a_device_that_is_not_paired_any_more() {
        let s = Setup::new().await;
        let here = s.notify("Signal", 0, "one", &[]).await;
        let id = s.at_both().await["id"].clone();
        let pairing = &s.state.pairing_handler;
        pairing.unpair(&PHONE.to_string()).await.unwrap();
        s.desktop.dismiss(here).await;
        assert_eq!(Setup::at(&s.other, OTHER).await, cancel(&id));
        while let Some(packet) = arrived(&s.phone, PHONE).await {
            assert_ne!(packet, "kdeconnect.notification");
        }
    }
}
