//! Desktop popups
//!
//! Single Responsibility: tell the user on the desktop what a device did,
//! and hear which of the popup's buttons they press. Phone notifications
//! have their own path (`notification`), which also replaces, remembers
//! and closes them.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use futures::StreamExt;
use tracing::{debug, warn};
use zbus::names::OwnedUniqueName;
use zbus::wire::Variant;

use super::alert_sound::AlertSounds;
use super::notification::escape_markup;
use super::notification_icon::Picture;
use super::sendnotifications::Quiet;
use crate::config::alerts::{Alert, Alerts, Occasion};
use crate::device::DeviceRegistry;
use crate::utils::in_order::InOrder;

/// A popup shows the start of a text, not all of it.
const MAX_BODY_CHARS: usize = 300;

/// How long a popup with nothing to answer is on screen.
const SHORT: i32 = 5000;

const SERVER: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// What to show.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Popup {
    pub(crate) summary: String,
    /// Plain text, or the start of it.
    pub(crate) body: String,
    /// The buttons, by the name [`Shown::answer`] gives back.
    pub(crate) buttons: Vec<(&'static str, &'static str)>,
    pub(crate) picture: Option<Picture>,
    pub(crate) stays: Stays,
    /// What the user set for events of this kind. One of none is always
    /// shown, and never heard.
    pub(crate) about: Option<Occasion>,
    /// News of something that was heard before.
    pub(crate) silent: bool,
}

/// How long a popup is there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Stays {
    /// A few seconds.
    #[default]
    Shortly,
    /// As long as the server keeps one.
    AsUsual,
    /// Until it is closed, here or by the user.
    UntilClosed,
    /// The same, without drawing attention to it.
    Quietly,
    /// The same, and it is on screen all that time: servers that move a
    /// popup into a list after a while keep an urgent one.
    OnScreen,
}

/// Shows nothing until [`Self::enable`].
#[derive(Default)]
pub struct DesktopPopups {
    devices: OnceLock<Arc<DeviceRegistry>>,
    /// One connection for all: a server may send a popup's signals only to
    /// the connection that showed it. Opened with the first popup.
    bus: tokio::sync::Mutex<Option<zbus::Connection>>,
    alerts: RwLock<Alerts>,
    sounds: AlertSounds,
    /// The popups nobody waits for.
    waiting: InOrder,
    /// What test builds show where no test bus is set: summary and body.
    #[cfg(any(test, feature = "test-helpers"))]
    pub(crate) shown: std::sync::Mutex<Vec<(String, String)>>,
}

/// A popup on the screen.
pub(crate) struct Shown {
    id: u32,
    /// The server that showed it, the only one whose signals count.
    server: Option<OwnedUniqueName>,
    bus: zbus::Connection,
    signals: zbus::MessageStream,
}

impl DesktopPopups {
    /// Called from the production entry point only, so that no test pops
    /// anything up on the desktop of whoever runs it.
    pub fn enable(&self, devices: Arc<DeviceRegistry>) {
        let _ = self.devices.set(devices);
    }

    /// Show popups on this bus.
    #[cfg(test)]
    pub(crate) async fn enable_on(&self, devices: Arc<DeviceRegistry>, bus: zbus::Connection) {
        self.enable(devices);
        *self.bus.lock().await = Some(bus);
    }

    pub(crate) fn set_alerts(&self, alerts: Alerts) {
        *self.alerts.write().unwrap_or_else(|e| e.into_inner()) = alerts;
    }

    pub(crate) fn alert(&self, about: Occasion) -> Alert {
        let alerts = self.alerts.read().unwrap_or_else(|e| e.into_inner());
        alerts.get(&about).cloned().unwrap_or_default()
    }

    /// Play the sound of such an event, if it has one and the desktop is not
    /// to be disturbed.
    pub(super) async fn sound(&self, device_id: &str, about: Occasion) {
        let alert = self.alert(about);
        if !alert.sound {
            return;
        }
        if let Ok(bus) = self.connection().await {
            if Quiet::new(bus).keeps(None).await {
                return;
            }
        }
        // Only what was heard counts as heard just now.
        if self.sounds.is_due(about, device_id) {
            self.sounds.play(about, alert.sound_file);
        }
    }

    /// What was played, in a test build.
    #[cfg(test)]
    pub(crate) fn played(&self) -> Vec<(Occasion, String)> {
        let played = self.sounds.played.lock();
        played.unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Show `body` under what `summary` makes of the device's name, once the
    /// desktop can: it may not be there yet, and the device has more to say.
    pub(crate) async fn show(
        self: &Arc<Self>,
        device_id: &str,
        about: Occasion,
        summary: impl FnOnce(&str) -> String,
        body: &str,
    ) {
        let Some(name) = self.device_name(device_id).await else {
            return;
        };
        let popup = Popup {
            summary: summary(&name),
            body: body.to_string(),
            about: Some(about),
            ..Popup::default()
        };
        self.note(&popup);
        let (popups, device_id) = (self.clone(), device_id.to_string());
        self.waiting.add(async move {
            popups.deliver(&device_id, popup).await;
        });
    }

    /// The device's name for a popup, or `None` while there are none.
    pub(crate) async fn device_name(&self, device_id: &str) -> Option<String> {
        let device = self.devices.get()?.get(&device_id.to_string()).await;
        Some(device.map_or_else(|_| "a device".to_string(), |device| device.name))
    }

    /// Show a popup about the device until `closed`, and give back the
    /// button pressed, if one was.
    pub(crate) async fn ask(
        &self,
        device_id: &str,
        popup: Popup,
        closed: tokio_util::sync::CancellationToken,
    ) -> Option<String> {
        // Over before it was shown: it would only flash and ring.
        if closed.is_cancelled() {
            return None;
        }
        let mut shown = self.post(device_id, popup).await?;
        tokio::select! {
            () = closed.cancelled() => {
                shown.close().await;
                None
            }
            button = shown.answer() => button,
        }
    }

    /// Show a popup about the device.
    pub(crate) async fn post(&self, device_id: &str, popup: Popup) -> Option<Shown> {
        self.devices.get()?;
        self.note(&popup);
        self.deliver(device_id, popup).await
    }

    /// For the tests that have no desktop.
    #[cfg(any(test, feature = "test-helpers"))]
    fn note(&self, popup: &Popup) {
        if popup.about.is_none_or(|about| self.alert(about).popup) {
            let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
            shown.push((popup.summary.clone(), shown_body(&popup.body)));
        }
    }

    #[cfg(not(any(test, feature = "test-helpers")))]
    #[allow(clippy::unused_self)]
    fn note(&self, _: &Popup) {}

    async fn deliver(&self, device_id: &str, popup: Popup) -> Option<Shown> {
        if let Some(about) = popup.about {
            if !popup.silent {
                self.sound(device_id, about).await;
            }
            if !self.alert(about).popup {
                return None;
            }
        }
        let shown = match self.try_post(device_id, &popup).await {
            // The bus may have been restarted since the last popup. One that
            // answered is there, and may have shown it.
            Err(e) if !matches!(e, zbus::Error::MethodError(..)) => {
                self.try_post(device_id, &popup).await
            }
            shown => shown,
        };
        match shown {
            Ok(shown) => {
                debug!(device_id = %device_id, event = "desktop_popup_shown", "Showed a desktop popup");
                Some(shown)
            }
            Err(e) => {
                warn!(
                    device_id = %device_id,
                    error = %e,
                    event = "desktop_popup_failed",
                    "Failed to show a desktop popup"
                );
                None
            }
        }
    }

    /// After a failure the next try has a new connection.
    async fn try_post(&self, device_id: &str, popup: &Popup) -> zbus::Result<Shown> {
        let bus = self.connection().await?;
        let shown = Shown::post(&bus, device_id, popup).await;
        if shown.is_err() {
            *self.bus.lock().await = None;
        }
        shown
    }

    async fn connection(&self) -> zbus::Result<zbus::Connection> {
        let mut bus = self.bus.lock().await;
        if let Some(bus) = &*bus {
            return Ok(bus.clone());
        }
        // Never the desktop of whoever runs the tests.
        if cfg!(any(test, feature = "test-helpers")) {
            return Err(zbus::Error::Failure("no test bus".to_string()));
        }
        Ok(bus.insert(zbus::Connection::session().await?).clone())
    }
}

/// The text as the server gets it, which reads markup in it.
fn shown_body(body: &str) -> String {
    let mut start: String = body.chars().take(MAX_BODY_CHARS).collect();
    if start.len() < body.len() {
        start.push('…');
    }
    escape_markup(&start)
}

impl Shown {
    async fn post(bus: &zbus::Connection, device_id: &str, popup: &Popup) -> zbus::Result<Self> {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(SERVER)
            .interface(SERVER)
            .path(PATH)
            .build()?;
        // Before the popup is there to be answered.
        let signals = zbus::MessageStream::for_match_rule(rule, bus, None).await?;
        let reply = Self::notify(bus, SERVER, device_id, popup, 0).await?;
        Ok(Self {
            id: reply.body().deserialize()?,
            server: reply.header().sender().map(|name| name.to_owned().into()),
            bus: bus.clone(),
            signals,
        })
    }

    /// Show this in its place.
    pub(crate) async fn change(&self, device_id: &str, popup: &Popup) {
        let shown = Self::notify(&self.bus, self.server(), device_id, popup, self.id);
        if let Err(e) = shown.await {
            debug!(error = %e, event = "desktop_popup_not_changed", "Could not change a popup");
        }
    }

    /// The one that showed it. After a restart the same number is another
    /// popup, or none.
    fn server(&self) -> &str {
        self.server.as_ref().map_or(SERVER, |name| name.as_str())
    }

    async fn notify(
        bus: &zbus::Connection,
        server: &str,
        device_id: &str,
        popup: &Popup,
        replaces: u32,
    ) -> zbus::Result<zbus::Message> {
        let buttons: Vec<&str> = popup.buttons.iter().flat_map(|(k, l)| [*k, *l]).collect();
        // Keeps sendnotifications from sending it back to the phones.
        let mut hints = HashMap::from([("x-kdeconnect-source-device", Variant::from(device_id))]);
        match popup.stays {
            Stays::OnScreen => hints.insert("urgency", Variant::U8(2)),
            Stays::Quietly => hints.insert("urgency", Variant::U8(0)),
            Stays::Shortly | Stays::AsUsual | Stays::UntilClosed => None,
        };
        if let Some(picture) = &popup.picture {
            hints.insert("image-data", picture.hint());
        }
        let timeout = match popup.stays {
            Stays::Shortly => SHORT,
            Stays::AsUsual => -1,
            Stays::OnScreen | Stays::Quietly | Stays::UntilClosed => 0,
        };
        bus.call_method(
            Some(server),
            PATH,
            Some(SERVER),
            "Notify",
            &(
                "Rust Connect",
                replaces,
                "",
                popup.summary.as_str(),
                shown_body(&popup.body),
                buttons,
                hints,
                timeout,
            ),
        )
        .await
    }

    /// The button pressed, or `None` once the popup is gone.
    pub(crate) async fn answer(&mut self) -> Option<String> {
        while let Some(message) = self.signals.next().await {
            let Ok(message) = message else { continue };
            let header = message.header();
            let from_server = header.sender().map(|name| name.as_str())
                == self.server.as_ref().map(|name| name.as_str());
            if !from_server {
                continue;
            }
            let body = message.body();
            match header.member().map(|name| name.as_str()) {
                Some("ActionInvoked") => match body.deserialize::<(u32, String)>() {
                    Ok((id, button)) if id == self.id => return Some(button),
                    _ => {}
                },
                Some("NotificationClosed") => match body.deserialize::<(u32, u32)>() {
                    Ok((id, _)) if id == self.id => return None,
                    _ => {}
                },
                _ => {}
            }
        }
        None
    }

    pub(crate) async fn close(self) {
        let closed = self
            .bus
            .call_method(
                Some(self.server()),
                PATH,
                Some(SERVER),
                "CloseNotification",
                &self.id,
            )
            .await;
        if let Err(e) = closed {
            debug!(error = %e, event = "desktop_popup_not_closed", "The popup was already gone");
        }
    }
}

#[cfg(test)]
pub(crate) async fn registry_with(device_id: &str, name: &str) -> Arc<DeviceRegistry> {
    let registry = Arc::new(DeviceRegistry::new());
    let device = crate::device::types::Device::new(
        device_id.to_string(),
        name.to_string(),
        crate::device::DeviceType::Phone,
        8,
    );
    #[allow(clippy::expect_used)]
    registry.add(device).await.expect("add");
    registry
}

/// A notification server on a bus of its own.
#[cfg(test)]
pub(crate) mod fake {
    #![allow(clippy::expect_used)]
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use zbus::wire::OwnedVariant;

    use super::{DesktopPopups, PATH, SERVER};
    use crate::device::DeviceRegistry;

    #[derive(Debug, Clone)]
    pub(crate) struct Notified {
        pub(crate) summary: String,
        pub(crate) body: String,
        pub(crate) buttons: Vec<String>,
        pub(crate) hints: HashMap<String, OwnedVariant>,
        pub(crate) timeout: i32,
        pub(crate) app: String,
        pub(crate) replaces: u32,
        /// Who asked for it.
        pub(crate) from: String,
    }

    /// Every popup asked for, its id being its place counted from 1 or that
    /// of the one it replaces, and the ids of those closed by the caller.
    #[derive(Default)]
    struct Seen {
        notified: Vec<Notified>,
        closed: Vec<u32>,
        abilities: Vec<String>,
        about: (String, String),
        inhibited: bool,
        /// Those who ask wait while this is locked.
        busy: Arc<tokio::sync::Mutex<()>>,
        asked: usize,
    }

    struct Server(Arc<std::sync::Mutex<Seen>>);

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl Server {
        #[allow(clippy::too_many_arguments)]
        async fn notify(
            &self,
            #[zbus(header)] header: zbus::message::Header<'_>,
            app: String,
            replaces: u32,
            _icon: String,
            summary: String,
            body: String,
            buttons: Vec<String>,
            hints: HashMap<String, OwnedVariant>,
            timeout: i32,
        ) -> u32 {
            let busy = {
                let mut seen = self.0.lock().expect("lock");
                seen.asked += 1;
                seen.busy.clone()
            };
            drop(busy.lock().await);
            let mut seen = self.0.lock().expect("lock");
            seen.notified.push(Notified {
                summary,
                body,
                buttons,
                hints,
                timeout,
                app,
                replaces,
                from: header.sender().expect("a sender").to_string(),
            });
            if replaces != 0 {
                return replaces;
            }
            u32::try_from(seen.notified.len()).expect("few")
        }

        fn get_capabilities(&self) -> Vec<String> {
            self.0.lock().expect("lock").abilities.clone()
        }

        fn get_server_information(&self) -> (String, String, String, String) {
            let about = self.0.lock().expect("lock").about.clone();
            let version = || "1".to_string();
            (about.0, about.1, version(), version())
        }

        #[zbus(property)]
        fn inhibited(&self) -> bool {
            self.0.lock().expect("lock").inhibited
        }

        fn close_notification(&self, id: u32) {
            self.0.lock().expect("lock").closed.push(id);
        }
    }

    /// What the second server was asked for.
    pub(crate) struct Behind(Arc<std::sync::Mutex<Seen>>);

    impl Behind {
        pub(crate) fn count(&self) -> usize {
            self.0.lock().expect("lock").notified.len()
        }
    }

    pub(crate) struct Desktop {
        seen: Arc<std::sync::Mutex<Seen>>,
        server: zbus::Connection,
        address: String,
        daemon: std::process::Child,
        /// Where the popups come from.
        shows: std::sync::OnceLock<zbus::names::OwnedUniqueName>,
        _dir: tempfile::TempDir,
    }

    impl Drop for Desktop {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    impl Desktop {
        pub(crate) async fn start() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("bus");
            let address = format!("unix:path={}", socket.display());
            // Without service folders, so that it cannot start programs on
            // the real desktop, as a session bus does.
            let config = dir.path().join("bus.conf");
            let allow = "<allow send_destination='*' eavesdrop='true'/><allow eavesdrop='true'/><allow own='*'/>";
            let policy = format!(
                "<busconfig><type>session</type><listen>{address}</listen>\
                 <policy context='default'>{allow}</policy></busconfig>"
            );
            std::fs::write(&config, policy).expect("bus.conf");
            let daemon = std::process::Command::new("dbus-daemon")
                .arg("--nofork")
                .arg("--config-file")
                .arg(&config)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("this test needs dbus-daemon");
            // Its file is there before it listens.
            until(|| std::os::unix::net::UnixStream::connect(&socket).is_ok()).await;
            let server = connect(&address).await;
            let seen = Arc::default();
            server
                .object_server()
                .at(PATH, Server(Arc::clone(&seen)))
                .await
                .expect("serve");
            server.request_name(SERVER).await.expect("name");
            Self {
                seen,
                server,
                address,
                daemon,
                shows: std::sync::OnceLock::new(),
                _dir: dir,
            }
        }

        /// A second server on `bus`, under another name.
        pub(crate) async fn serve_on(bus: &zbus::Connection) -> Behind {
            let behind = Behind(Arc::default());
            let server = Server(Arc::clone(&behind.0));
            bus.object_server().at(PATH, server).await.expect("serve");
            // Until it has a name, calls may go unanswered (zbus,
            // `Connection::object_server`).
            bus.request_name("org.gnome.Shell").await.expect("name");
            behind
        }

        pub(crate) fn address(&self) -> &str {
            &self.address
        }

        /// Another connection to this desktop's bus.
        pub(crate) async fn connect(&self) -> zbus::Connection {
            connect(&self.address).await
        }

        /// Have these popups shown here.
        pub(crate) async fn show(&self, popups: &DesktopPopups, devices: Arc<DeviceRegistry>) {
            let bus = connect(&self.address).await;
            let _ = self.shows.set(bus.unique_name().expect("a name").clone());
            popups.enable_on(devices, bus).await;
        }

        /// The popup with this number, once it is there.
        pub(crate) async fn popup(&self, id: usize) -> Notified {
            until(|| self.count() >= id).await;
            self.seen.lock().expect("lock").notified[id - 1].clone()
        }

        pub(crate) fn count(&self) -> usize {
            self.seen.lock().expect("lock").notified.len()
        }

        pub(crate) fn closed(&self) -> Vec<u32> {
            self.seen.lock().expect("lock").closed.clone()
        }

        /// Until this is dropped, whoever wants a popup waits: so does the
        /// bus of Plasma while its shell starts.
        pub(crate) async fn keeps_waiting(&self) -> tokio::sync::OwnedMutexGuard<()> {
            let busy = self.seen.lock().expect("lock").busy.clone();
            busy.lock_owned().await
        }

        /// Until so many popups were asked for, shown or not.
        pub(crate) async fn asked_for(&self, count: usize) {
            until(|| self.seen.lock().expect("lock").asked >= count).await;
        }

        /// What this server says it can do.
        pub(crate) fn can(&self, abilities: &[&str]) {
            self.seen.lock().expect("lock").abilities =
                abilities.iter().map(ToString::to_string).collect();
        }

        /// Which server this is, and whether it says to be quiet.
        pub(crate) fn is(&self, name: &str, vendor: &str, inhibited: bool) {
            let mut seen = self.seen.lock().expect("lock");
            seen.about = (name.to_string(), vendor.to_string());
            seen.inhibited = inhibited;
        }

        /// The server's connection, to serve more on.
        pub(crate) fn server(&self) -> &zbus::Connection {
            &self.server
        }

        /// The program that showed it closes it.
        pub(crate) async fn withdraw(&self, id: u32) {
            signal(&self.server, None, "NotificationClosed", &(id, 3u32)).await;
        }

        /// The user writes in the popup's reply field.
        pub(crate) async fn reply(&self, id: u32, text: &str) {
            signal(&self.server, None, "NotificationReplied", &(id, text)).await;
        }

        /// The popup went by itself.
        pub(crate) async fn expire(&self, id: u32) {
            signal(&self.server, None, "NotificationClosed", &(id, 1u32)).await;
        }

        pub(crate) async fn press(&self, id: u32, button: &str) {
            signal(&self.server, None, "ActionInvoked", &(id, button)).await;
        }

        /// The user closes the popup.
        pub(crate) async fn dismiss(&self, id: u32) {
            signal(&self.server, None, "NotificationClosed", &(id, 2u32)).await;
        }

        /// Another program claims that a button was pressed. It says so to
        /// us alone: the bus passes that on whatever we listen for.
        pub(crate) async fn forge(&self, id: u32, button: &str) {
            let other = connect(&self.address).await;
            let to = self.shows.get().map(|name| name.as_str());
            signal(&other, to, "ActionInvoked", &(id, button)).await;
            // The bus answers in order: the claim has gone out by now.
            let bus = "org.freedesktop.DBus";
            other
                .call_method(Some(bus), "/org/freedesktop/DBus", Some(bus), "GetId", &())
                .await
                .expect("bus");
        }
    }

    async fn connect(address: &str) -> zbus::Connection {
        let builder = zbus::connection::Builder::address(address);
        builder.build().await.expect("connect")
    }

    async fn signal<B>(bus: &zbus::Connection, to: Option<&str>, name: &str, body: &B)
    where
        B: serde::Serialize + zbus::wire::Type,
    {
        bus.emit_signal(to, PATH, SERVER, name, body)
            .await
            .expect("signal");
    }

    pub(crate) async fn until(mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "it never happened");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::fake::Desktop;
    use super::*;

    async fn shown_on(desktop: &Desktop) -> Arc<DesktopPopups> {
        let popups = Arc::new(DesktopPopups::default());
        desktop
            .show(&popups, registry_with("phone", "My phone").await)
            .await;
        popups
    }

    fn question() -> Popup {
        Popup {
            summary: "Well?".to_string(),
            body: "a <b>".to_string(),
            buttons: vec![("yes", "Yes, do"), ("no", "No")],
            stays: Stays::OnScreen,
            ..Popup::default()
        }
    }

    /// The device's other packets wait behind the one that is told of.
    #[tokio::test]
    async fn nobody_waits_for_a_desktop_that_does_not_answer() {
        let desktop = Desktop::start().await;
        let popups = shown_on(&desktop).await;
        let busy = desktop.keeps_waiting().await;
        let summary = |name: &str| name.to_string();
        for text in ["one", "two", "three"] {
            let told = popups.show("phone", Occasion::Ping, summary, text);
            let told = tokio::time::timeout(std::time::Duration::from_secs(10), told);
            told.await.expect("it waited for the desktop");
        }
        assert_eq!(desktop.count(), 0);
        drop(busy);
        for (id, text) in ["one", "two", "three"].iter().enumerate() {
            assert_eq!(desktop.popup(id + 1).await.body, *text);
        }
    }

    #[tokio::test]
    async fn what_is_over_already_is_not_shown() {
        let desktop = Desktop::start().await;
        let popups = DesktopPopups::default();
        desktop
            .show(&popups, registry_with("p", "Phone").await)
            .await;
        let closed = tokio_util::sync::CancellationToken::new();
        closed.cancel();
        let over = popups.ask("p", Popup::default(), closed).await;
        assert_eq!((over, desktop.count()), (None, 0));
    }

    #[tokio::test]
    async fn a_popup_says_which_device_it_is_about_and_goes_by_itself() {
        let desktop = Desktop::start().await;
        let popups = shown_on(&desktop).await;
        popups
            .show("phone", Occasion::Ping, |name| name.to_string(), "hi")
            .await;
        let popup = desktop.popup(1).await;
        assert_eq!(
            (popup.summary.as_str(), popup.body.as_str()),
            ("My phone", "hi")
        );
        assert!(popup.buttons.is_empty());
        assert_eq!(popup.timeout, SHORT);
        assert!(!popup.hints.contains_key("urgency"));
        let source = popup.hints["x-kdeconnect-source-device"].clone();
        assert_eq!(String::try_from(source).expect("text"), "phone");
    }

    /// Its number is another popup's after a restart.
    #[tokio::test]
    async fn another_server_is_not_asked_to_change_the_popup() {
        let desktop = Desktop::start().await;
        let popups = shown_on(&desktop).await;
        let popup = Popup {
            summary: "Receiving".to_string(),
            ..Popup::default()
        };
        let shown = popups.post("phone", popup.clone()).await.expect("shown");
        desktop.server().release_name(SERVER).await.expect("gone");
        let next = desktop.connect().await;
        let seen = Desktop::serve_on(&next).await;
        next.request_name(SERVER).await.expect("name");
        shown.change("phone", &popup).await;
        shown.close().await;
        assert_eq!(seen.count(), 0);
    }

    /// Set for pings only: what another event does stays as it was.
    #[tokio::test]
    async fn each_kind_of_event_is_shown_and_heard_as_it_is_set() {
        let desktop = Desktop::start().await;
        let popups = shown_on(&desktop).await;
        let set = |popup, sound| {
            let sound_file = "/a.ogg".to_string();
            let alert = Alert {
                popup,
                sound,
                sound_file,
            };
            popups.set_alerts(Alerts::from([(Occasion::Ping, alert)]));
        };
        let ping = async |device: &'static str| {
            let summary = |name: &str| name.to_string();
            popups.show(device, Occasion::Ping, summary, "hi").await;
            popups.waiting.settled().await;
        };
        let heard = (Occasion::Ping, "/a.ogg".to_string());
        ping("phone").await;
        assert_eq!((desktop.count(), popups.played()), (1, vec![]));
        set(false, true);
        ping("phone").await;
        assert_eq!((desktop.count(), popups.played()), (1, vec![heard.clone()]));
        let summary = |name: &str| name.to_string();
        popups.show("phone", Occasion::Lock, summary, "x").await;
        popups.waiting.settled().await;
        assert_eq!((desktop.count(), popups.played().len()), (2, 1));
        set(true, true);
        let silent = Popup {
            about: Some(Occasion::Ping),
            silent: true,
            ..Popup::default()
        };
        popups.post("tablet", silent).await.expect("shown");
        assert_eq!((desktop.count(), popups.played().len()), (3, 1));
        desktop.is("Plasma", "KDE", true);
        ping("other").await;
        assert_eq!((desktop.count(), popups.played().len()), (4, 1));
    }

    #[tokio::test]
    async fn a_question_stays_until_its_own_answer() {
        let desktop = Desktop::start().await;
        let popups = shown_on(&desktop).await;
        let mut first = popups.post("phone", question()).await.expect("shown");
        let popup = desktop.popup(1).await;
        assert_eq!(popup.buttons, ["yes", "Yes, do", "no", "No"]);
        assert_eq!(popup.body, "a &lt;b&gt;");
        assert_eq!(popup.timeout, 0);
        assert_eq!(
            u8::try_from(popup.hints["urgency"].clone()).expect("a byte"),
            2
        );

        let mut second = popups.post("phone", question()).await.expect("shown");
        desktop.forge(1, "yes").await;
        desktop.press(2, "yes").await;
        desktop.dismiss(2).await;
        desktop.press(1, "no").await;
        assert_eq!(first.answer().await.as_deref(), Some("no"));
        assert_eq!(second.answer().await.as_deref(), Some("yes"));
        assert_eq!(second.answer().await, None);
        first.close().await;
        assert_eq!(desktop.closed(), [1]);
    }
}
