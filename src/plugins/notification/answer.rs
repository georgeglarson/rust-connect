//! Answering a phone's notification
//!
//! Single Responsibility: pass on to the phone what the user does with one
//! of its notifications here: a reply, or one of its buttons. Dismissing
//! one is in `desktop_close`.

use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::{popup, NotificationEntry, NotificationPlugin, PLUGIN_NAME};
use crate::config::alerts::Occasion;
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};

/// A server that closes a popup because one of its buttons was pressed
/// does it right away.
const CLOSES_WITHIN: Duration = Duration::from_secs(1);

/// kdeconnect-kde notificationsplugin.cpp:177-183.
pub(crate) fn reply_packet(reply_handle: &str, message: &str) -> Packet {
    Packet::new(
        "kdeconnect.notification.reply".to_string(),
        serde_json::json!({ "requestReplyId": reply_handle, "message": message }),
    )
}

/// kdeconnect-kde notificationsplugin.cpp:185-190.
pub(crate) fn action_packet(notification_id: &str, action: &str) -> Packet {
    Packet::new(
        "kdeconnect.notification.action".to_string(),
        serde_json::json!({ "key": notification_id, "action": action }),
    )
}

/// `text` as a part of a web address: an id has `|` and more in it.
fn escaped(text: &str) -> String {
    let mut escaped = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.".contains(&byte) {
            escaped.push(byte.into());
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

impl NotificationPlugin {
    /// Answer a notification that takes a reply.
    pub async fn send_reply(
        &self,
        device_id: &str,
        notification_id: &str,
        message: &str,
    ) -> Result<()> {
        // The phone keys its pendingIntents map by the handle it minted for
        // this notification, not by the notification id
        // (NotificationsPlugin.kt:261, and :534-535 for the lookup on the
        // way back). With the notification id its lookup misses and the
        // reply is silently dropped.
        let handle = self
            .reply_handle(device_id, notification_id)
            .ok_or_else(|| {
                Error::InvalidRequest(format!(
                    "Notification {notification_id} is not repliable: the device sent no \
                     requestReplyId for it, which means it carried no reply action"
                ))
            })?;
        self.send(device_id, &reply_packet(&handle, message)).await
    }

    /// Press one of the notification's own buttons. A code in its text,
    /// as in "Copy 123456", is copied here as well.
    pub async fn send_action(
        &self,
        device_id: &str,
        notification_id: &str,
        action: &str,
    ) -> Result<()> {
        if !self.has_action(device_id, notification_id, action) {
            return Err(Error::InvalidRequest(format!(
                "Notification {notification_id} does not expose action {action:?}"
            )));
        }
        self.send(device_id, &action_packet(notification_id, action))
            .await?;
        if let Some(code) = popup::code_in_button(action) {
            self.copy(device_id, &code).await;
        }
        Ok(())
    }

    /// In this plugin's name. No plugin declares
    /// `kdeconnect.notification.action`, so a send judged by type would go
    /// out however the plugin's switch is set.
    async fn send(&self, device_id: &str, packet: &Packet) -> Result<()> {
        let Some(connection_manager) = &self.connection_manager else {
            return Err(Error::Internal("no connections".to_string()));
        };
        connection_manager
            .send_packet_from(PLUGIN_NAME, &device_id.to_string(), packet)
            .await
    }

    async fn copy(&self, device_id: &str, code: &str) -> bool {
        match &self.clipboard {
            Some(clipboard) => clipboard.receive_code(device_id, code).await,
            None => false,
        }
    }

    /// The user pressed a button of popup `popup_id`, or clicked it.
    pub(super) async fn on_popup_pressed(&self, popup_id: u32, button: &str) {
        let Some((device_id, note)) = self.popup_note(popup_id).await else {
            return;
        };
        self.pressed_now(popup_id);
        let done = match button {
            popup::CLICKED if popup::is_sms(&note.id) => {
                self.open_page("conversation", &note).await;
                Ok(())
            }
            popup::CLICKED | popup::REPLY => {
                self.open_page("notification", &note).await;
                Ok(())
            }
            popup::COPY => {
                self.copy_and_dismiss(&note).await;
                Ok(())
            }
            _ => match button.strip_prefix(popup::PHONES_BUTTON) {
                Some(action) => self.send_action(&device_id, &note.id, action).await,
                None => Ok(()),
            },
        };
        if let Err(error) = done {
            self.say_not_sent(&note, &error, "").await;
        }
        // The popup closing is read only now, however long that took.
        self.pressed_now(popup_id);
    }

    /// The user wrote a reply in the popup.
    pub(super) async fn on_popup_replied(&self, popup_id: u32, message: &str) {
        let Some((device_id, note)) = self.popup_note(popup_id).await else {
            return;
        };
        self.pressed_now(popup_id);
        if message.trim().is_empty() {
            return;
        }
        if let Err(error) = self.send_reply(&device_id, &note.id, message).await {
            self.say_not_sent(&note, &error, message).await;
        }
        self.pressed_now(popup_id);
    }

    /// The notification a popup is of. One whose phone has left since is
    /// not held any more: the user is told.
    async fn popup_note(&self, popup_id: u32) -> Option<(String, NotificationEntry)> {
        let (device_id, id) = self.shown.find_popup(popup_id)?;
        if let Some(note) = self.entry(&device_id, &id) {
            return Some((device_id, note));
        }
        self.pressed_now(popup_id);
        let summary = |name: &str| tr!("{name} is not connected", name);
        let text = tr!("Its notification can be answered once it is back.");
        self.popups
            .show(&device_id, Occasion::Problem, summary, text)
            .await;
        None
    }

    async fn say_not_sent(&self, note: &NotificationEntry, error: &Error, message: &str) {
        warn!(
            device_id = %note.device_id,
            error = %error,
            event = "notification_answer_not_sent",
            "An answer to a notification could not be sent"
        );
        let summary = |name: &str| tr!("Not sent to {name}", name);
        self.popups
            .show(&note.device_id, Occasion::Problem, summary, message)
            .await;
    }

    /// As GSConnect does it: the code is on the clipboard, and the
    /// notification has served (notification.js:736-741). The phone
    /// answers the dismissal by taking the notification back.
    async fn copy_and_dismiss(&self, note: &NotificationEntry) {
        let Some(code) = popup::one_time_code(note) else {
            return;
        };
        if self.copy(&note.device_id, code).await {
            self.deliver_dismiss(&note.device_id, &note.id).await;
        }
    }

    /// Open the web page at this notification, or at its conversation.
    pub(crate) async fn open_page(&self, what: &str, note: &NotificationEntry) {
        let Some(page) = &self.page else { return };
        let place = format!("{what}={}/{}", note.device_id, escaped(&note.id));
        let address = page.address(&place);
        if !self.opener.open(&address).await {
            debug!(event = "notification_page_not_opened", "No page was opened");
        }
    }

    fn pressed_now(&self, popup_id: u32) {
        let mut pressed = self.pressed.lock().unwrap_or_else(|e| e.into_inner());
        pressed.retain(|_, at| at.elapsed() < CLOSES_WITHIN);
        pressed.insert(popup_id, Instant::now());
    }

    /// Whether `popup_id` closed because the user pressed something on it.
    pub(super) fn was_just_pressed(&self, popup_id: u32) -> bool {
        let pressed = self.pressed.lock().unwrap_or_else(|e| e.into_inner());
        let at = pressed.get(&popup_id);
        at.is_some_and(|at| at.elapsed() < CLOSES_WITHIN)
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    #[test]
    fn test_notification_action_packet_matches_upstream_fixture() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/notification/action_request.json");
        let expected: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("read action fixture"))
                .expect("parse action fixture");

        let packet = action_packet("0|org.thoughtcrime.securesms|42|null|10123", "Mark as read");
        assert_eq!(packet.packet_type, "kdeconnect.notification.action");
        assert_eq!(packet.body, expected);
    }

    #[test]
    fn test_notification_reply_packet_matches_upstream_fixture() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/notification/reply_request.json");
        let expected: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("read reply fixture"))
                .expect("parse reply fixture");

        let packet = reply_packet("11111111-2222-3333-4444-555555555555", "see you soon");
        assert_eq!(packet.packet_type, "kdeconnect.notification.reply");
        assert_eq!(packet.body, expected);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use std::sync::{Arc, Mutex};

    use super::super::desktop_close::watch_once;
    use super::*;
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::plugins::desktop_popup::registry_with;
    use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
    use crate::plugins::{ClipboardPlugin, DesktopPopups, Plugin};
    use crate::protocol::ConnectionManager;

    const PHONE: &str = "0123456789abcdef0123456789abcdef";
    const SMS: &str = "0|com.google.android.apps.messaging|1|a b|10";
    const CHAT: &str = "0|com.signal|1|null|10";
    const ALL: [&str; 3] = ["actions", "body-markup", "inline-reply"];
    const LIST_TAKES: std::time::Duration = std::time::Duration::from_millis(300);

    #[derive(Default)]
    struct Opened(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl crate::plugins::share::UrlOpener for Opened {
        async fn open(&self, url: &str) -> bool {
            self.0.lock().expect("lock").push(url.to_string());
            true
        }
    }

    /// What was copied. A text of nines cannot be.
    #[derive(Default)]
    struct Clipboard(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl crate::plugins::clipboard::ClipboardBackend for Clipboard {
        async fn read(
            &self,
        ) -> crate::utils::errors::Result<Option<crate::plugins::clipboard::Copied>> {
            Ok(None)
        }
        fn name(&self) -> &'static str {
            "test"
        }
        fn set(&self, content: &str) -> Result<()> {
            if content == "999999" {
                return Err(Error::Internal("no clipboard".to_string()));
            }
            self.0.lock().expect("lock").push(content.to_string());
            Ok(())
        }
        fn set_file(&self, _: &std::path::Path) -> crate::utils::errors::Result<()> {
            Ok(())
        }

        fn spawn_watcher(
            &self,
            _: tokio::sync::mpsc::UnboundedSender<crate::plugins::clipboard::Copied>,
        ) -> Result<()> {
            Ok(())
        }
    }

    /// The plugin with a phone at its other end and its popups on a
    /// desktop of its own.
    struct Setup {
        desktop: Desktop,
        plugin: Arc<NotificationPlugin>,
        phone: Arc<ConnectionManager>,
        opened: Arc<Opened>,
        copied: Arc<Clipboard>,
        /// The watch's connection.
        ours: String,
        _certs: tempfile::TempDir,
    }

    impl Setup {
        async fn new(abilities: &[&str], page: bool) -> Self {
            let desktop = Desktop::start().await;
            desktop.can(abilities);
            let (cm, phone, certs) = crate::utils::test_support::live_link_pair(
                "notif-daemon-aaaaaaaaaaaaaaaaaaa",
                PHONE,
            )
            .await;
            let events = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
            let settings = Arc::new(crate::plugins::DeviceSettingsStore::default());
            let careful = settings.change("careful", |s| s.clipboard_send_passwords = false);
            careful.await.expect("set");
            let clipboard = ClipboardPlugin::new(events.clone()).with_device_settings(settings);
            let clipboard = Arc::new(clipboard);
            let copied = Arc::new(Clipboard::default());
            clipboard.set_backend(copied.clone());
            // Its own popups go to the same desktop.
            let popups = Arc::new(DesktopPopups::default());
            desktop
                .show(&popups, registry_with(PHONE, "My phone").await)
                .await;
            let opened = Arc::new(Opened::default());
            let mut plugin = NotificationPlugin::new_without_desktop(events)
                .with_page(page.then(crate::services::web_page::for_tests))
                .with_clipboard(clipboard)
                .with_popups(popups);
            plugin.show_desktop = true;
            plugin.list_takes = LIST_TAKES;
            plugin.connection_manager = Some(cm);
            plugin.opener = opened.clone();
            let plugin = Arc::new(plugin);
            let bus = desktop.connect().await;
            let ours = bus.unique_name().expect("a name").to_string();
            let watched = plugin.clone();
            tokio::spawn(async move { watch_once(&watched, &bus).await });
            until(|| plugin.bus.lock().expect("lock").is_some()).await;
            Self {
                desktop,
                plugin,
                phone,
                opened,
                copied,
                ours,
                _certs: certs,
            }
        }

        async fn arrives(&self, body: serde_json::Value) {
            let packet = Packet::new("kdeconnect.notification".to_string(), body);
            let handled = self.plugin.handle_packet(PHONE, packet).await;
            handled.expect("handled");
            self.plugin.popup_work.settled().await;
        }

        /// The same, while the desktop does not answer.
        async fn arrives_meanwhile(&self, body: serde_json::Value) {
            let packet = Packet::new("kdeconnect.notification".to_string(), body);
            let handled = self.plugin.handle_packet(PHONE, packet);
            let handled = tokio::time::timeout(Duration::from_secs(10), handled).await;
            let handled = handled.expect("it waited for the desktop");
            handled.expect("handled");
        }

        async fn at_the_phone(&self) -> (String, serde_json::Value) {
            let packet = self.phone.recv_packet(&PHONE.to_string()).await;
            let packet = packet.expect("a packet");
            (packet.packet_type, packet.body)
        }
    }

    fn chat() -> serde_json::Value {
        serde_json::json!({
            "id": CHAT, "appName": "Signal", "title": "Alice", "text": "a <b>",
            "requestReplyId": "handle", "actions": ["Mark as read", "Copy 12\u{2063}34"],
        })
    }

    #[tokio::test]
    async fn one_that_went_before_its_icon_came_gets_no_popup() {
        let s = Setup::new(&ALL, true).await;
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let port = port.expect("a port");
        let mut body = chat();
        body["payloadHash"] = "0123456789abcdef0123456789abcdef".into();
        let mut packet = Packet::new("kdeconnect.notification".to_string(), body);
        packet.payload_size = Some(crate::protocol::types::PayloadSize::Known(16));
        let at = port.local_addr().expect("an address").port();
        packet.payload_transfer_info = Some(serde_json::json!({ "port": at }));
        s.plugin
            .handle_packet(PHONE, packet)
            .await
            .expect("handled");
        let icon = port.accept().await.expect("it is fetched");
        let gone = serde_json::json!({ "id": CHAT, "isCancel": true });
        s.arrives_meanwhile(gone).await;
        drop(icon);
        let mut next = chat();
        next["id"] = "another".into();
        next["title"] = "Bob".into();
        s.arrives(next).await;
        assert_eq!(s.desktop.popup(1).await.summary, "Bob");
    }

    #[tokio::test]
    async fn the_popup_has_a_reply_field_and_the_phones_buttons() {
        let s = Setup::new(&ALL, true).await;
        s.arrives(chat()).await;
        let popup = s.desktop.popup(1).await;
        assert_eq!(popup.app, "Signal (My phone)");
        assert_eq!((&*popup.summary, &*popup.body), ("Alice", "a &lt;b&gt;"));
        assert_eq!(
            popup.buttons[..4],
            [
                "inline-reply",
                "Reply",
                "phone:Mark as read",
                "Mark as read"
            ]
        );
        assert_eq!(popup.timeout, 10_000);
        let hint = |name: &str| String::try_from(popup.hints[name].clone()).expect("text");
        assert_eq!(hint("x-kdeconnect-source-device"), PHONE);
        assert_eq!(hint("x-kde-reply-placeholder-text"), "Reply to Alice…");
        assert_eq!(popup.from, s.ours, "only who showed it may be told");

        s.desktop.reply(1, "  ").await;
        s.desktop.reply(1, "see you").await;
        let (kind, body) = s.at_the_phone().await;
        assert_eq!(kind, "kdeconnect.notification.reply");
        assert_eq!(
            body,
            serde_json::json!({ "requestReplyId": "handle", "message": "see you" })
        );

        s.desktop.press(1, "phone:Mark as read").await;
        let (kind, body) = s.at_the_phone().await;
        assert_eq!(kind, "kdeconnect.notification.action");
        assert_eq!(
            body,
            serde_json::json!({ "key": CHAT, "action": "Mark as read" })
        );
        assert!(s.copied.0.lock().expect("lock").is_empty());
        s.desktop.press(1, "phone:Copy 12\u{2063}34").await;
        assert_eq!(s.at_the_phone().await.1["action"], "Copy 12\u{2063}34");
        until(|| *s.copied.0.lock().expect("lock") == ["1234"]).await;
    }

    /// Plasma holds popups while its shell starts. The phone's other packets
    /// wait behind the one that is handled.
    #[tokio::test]
    async fn the_phone_does_not_wait_for_a_desktop_that_does_not_answer() {
        let s = Setup::new(&[], true).await;
        let says = |id: &str, text: &str| serde_json::json!({ "id": id, "appName": "App", "title": "T", "text": text });
        let cancel = |id: &str| serde_json::json!({ "id": id, "isCancel": true });
        s.arrives(says("there", "0")).await;
        let busy = s.desktop.keeps_waiting().await;
        s.arrives_meanwhile(says("shown", "1")).await;
        s.desktop.asked_for(2).await;
        for body in [
            says("gone", "2"),
            says("kept", "3"),
            says("kept", "4"),
            cancel("shown"),
            cancel("gone"),
            cancel("there"),
        ] {
            s.arrives_meanwhile(body).await;
        }
        let kept = s.plugin.get_history(None, 9);
        assert_eq!(kept.len(), 1, "the web page knows already");
        assert_eq!(s.desktop.count(), 1);
        drop(busy);
        s.plugin.popup_work.settled().await;
        // The one that was asked for already is closed again.
        let mut texts = Vec::new();
        for id in 1..=s.desktop.count() {
            let popup = s.desktop.popup(id).await;
            texts.push((popup.body, popup.replaces));
        }
        let text = |text: &str, replaces| (text.to_string(), replaces);
        let expected = [text("0", 0), text("1", 0), text("3", 0), text("4", 3)];
        assert_eq!(texts, expected);
        let mut closed = s.desktop.closed();
        closed.sort_unstable();
        assert_eq!(closed, [1, 2]);
        assert!(s.plugin.shown.find_popup(2).is_none());
        assert!(s.plugin.shown.find_popup(3).is_some());
    }

    #[tokio::test]
    async fn a_popup_without_an_id_goes_with_its_device() {
        let s = Setup::new(&[], true).await;
        let busy = s.desktop.keeps_waiting().await;
        let body = serde_json::json!({ "appName": "App", "title": "T", "text": "x" });
        s.arrives_meanwhile(body).await;
        s.desktop.asked_for(1).await;
        s.plugin.close_all_of(PHONE).await;
        drop(busy);
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [1]);
    }

    #[tokio::test]
    async fn a_popup_is_closed_however_much_waits() {
        let s = Setup::new(&[], true).await;
        s.arrives(chat()).await;
        // More than the queue takes (`in_order::MOST`, 1000). The test's
        // runtime has one thread, so none of it is done before the close is
        // added.
        for _ in 0..2000 {
            s.plugin.popup_work.add(async {});
        }
        s.plugin.close_popup(1);
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [1]);
    }

    #[tokio::test]
    async fn a_close_goes_only_to_the_server_that_showed_the_popup() {
        let s = Setup::new(&[], true).await;
        s.arrives(chat()).await;
        s.plugin.shown.pretend_server(Some("guid :1.9999"));
        s.plugin.close_popup(1);
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [0; 0], "that one is not there");
        s.plugin.shown.pretend_server(None);
        s.plugin.close_popup(1);
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [1]);
    }

    #[tokio::test]
    async fn a_popup_of_an_earlier_server_is_not_closed_on_the_next() {
        let s = Setup::new(&[], true).await;
        s.arrives(chat()).await;
        // Nothing queued runs before the next time this waits.
        s.plugin.close_popup(1);
        s.plugin.shown.forget_popups();
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [0; 0]);
        s.plugin.close_popup(1);
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [1]);
    }

    #[tokio::test]
    async fn what_popped_up_after_the_phone_left_is_remembered() {
        let s = Setup::new(&[], true).await;
        let says =
            |id: &str| serde_json::json!({ "id": id, "appName": "App", "title": "T", "text": "x" });
        let busy = s.desktop.keeps_waiting().await;
        s.arrives_meanwhile(says("asked")).await;
        s.desktop.asked_for(1).await;
        s.arrives_meanwhile(says("waits")).await;
        s.plugin.on_disconnected(PHONE).await;
        drop(busy);
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.count(), 2);
        assert_eq!(s.plugin.dedupe_size(), 0, "only kept for the next time");
        s.arrives(says("asked")).await;
        s.arrives(says("waits")).await;
        assert_eq!(s.desktop.count(), 2, "both are there already");
    }

    /// A server closes the popup once a button is pressed: the phone keeps
    /// its notification. Closing it is something else.
    #[tokio::test]
    async fn a_popup_that_closes_by_its_button_is_not_dismissed() {
        let s = Setup::new(&ALL, true).await;
        s.arrives(chat()).await;
        s.desktop.press(1, "phone:Mark as read").await;
        s.desktop.dismiss(1).await;
        assert_eq!(s.at_the_phone().await.1["action"], "Mark as read");

        // Two at once: neither is closed by the user.
        s.plugin.pressed_now(8);
        s.plugin.pressed_now(9);
        assert!(s.plugin.was_just_pressed(8) && s.plugin.was_just_pressed(9));

        // Something else in it: a popup of its own, and that one is closed.
        let mut body = chat();
        body["text"] = "more".into();
        until(|| s.plugin.shown.find_popup(1).is_none()).await;
        s.arrives(body).await;
        assert_eq!(s.desktop.popup(2).await.replaces, 0);
        s.desktop.press(2, "phone:Mark as read").await;
        let next = s.at_the_phone().await.1;
        assert_eq!(next["action"], "Mark as read", "nothing before it");
        tokio::time::sleep(CLOSES_WITHIN).await;
        s.desktop.dismiss(2).await;
        let (kind, body) = s.at_the_phone().await;
        assert_eq!(kind, "kdeconnect.notification.request");
        assert_eq!(body, serde_json::json!({ "cancel": CHAT }));
    }

    #[tokio::test]
    async fn a_silent_one_only_changes_the_popup_there_is() {
        let s = Setup::new(&[], true).await;
        let says = |text: &str, silent: bool| {
            serde_json::json!({
                "id": CHAT, "appName": "Clock", "title": "Timer", "text": text, "silent": silent,
            })
        };
        s.arrives(says("4", true)).await;
        assert_eq!(s.desktop.count(), 0);
        s.arrives(says("3", false)).await;
        s.arrives(says("2", true)).await;
        let popup = s.desktop.popup(2).await;
        assert_eq!((popup.replaces, &*popup.body), (1, "2"));
        assert!(popup.hints.contains_key("suppress-sound"));
        assert!(popup.buttons.is_empty());
        assert_eq!(popup.timeout, 5_000);

        s.desktop.expire(1).await;
        until(|| s.plugin.shown.find_popup(1).is_none()).await;
        s.arrives(says("1", true)).await;
        s.arrives(says("1", false)).await;
        assert_eq!(s.desktop.count(), 2, "it is gone, and 1 was seen");
        s.arrives(says("0", false)).await;
        assert_eq!(s.desktop.popup(3).await.replaces, 0);
    }

    /// A phone sends all of a messaging app's notifications again with a new
    /// one. GNOME shows only the first few of many, so the new one was not
    /// among them.
    #[tokio::test]
    async fn what_the_phone_had_already_gets_no_popup_when_it_is_sent_again() {
        let s = Setup::new(&[], true).await;
        let says = |id: &str, text: &str, silent: bool| {
            serde_json::json!({
                "id": id, "appName": "Messages", "title": "Ada", "text": text, "silent": silent,
            })
        };
        s.arrives(says("old", "hello", true)).await;
        s.arrives(says("old", "hello", false)).await;
        assert_eq!(s.desktop.count(), 0, "the phone had it already");
        s.arrives(says("new", "hello", false)).await;
        assert_eq!(s.desktop.count(), 1, "another one is news");
        s.arrives(says("old", "hello, again", false)).await;
        assert_eq!(s.desktop.count(), 2, "and so is another text in it");

        // More came while it was away; the list says so without a sound.
        s.desktop.expire(2).await;
        until(|| s.plugin.shown.find_popup(2).is_none()).await;
        s.arrives(says("old", "hello, again and again", true)).await;
        s.arrives(says("old", "hello, again and again", false))
            .await;
        assert_eq!(s.desktop.count(), 2);

        // Gone from the phone and back, it is a new one.
        s.arrives(serde_json::json!({ "id": "old", "isCancel": true }))
            .await;
        s.arrives(says("old", "hello, again and again", false))
            .await;
        assert_eq!(s.desktop.count(), 3);
    }

    /// A timer that was cleared while the phone was away, and runs out again.
    #[tokio::test]
    async fn what_the_phone_had_counts_only_until_it_leaves() {
        let s = Setup::new(&[], true).await;
        let says = |silent: bool| {
            serde_json::json!({
                "id": "timer", "appName": "Clock", "title": "Time is up", "text": "",
                "silent": silent,
            })
        };
        s.arrives(says(true)).await;
        s.plugin.shown.on_disconnected(PHONE);
        s.arrives(says(false)).await;
        assert_eq!(s.desktop.count(), 1);
    }

    #[tokio::test]
    async fn what_is_set_for_notifications_is_for_those_of_the_phone() {
        use crate::config::alerts::{Alert, Alerts};
        let s = Setup::new(&[], true).await;
        let set = |popup| {
            let alert = Alert {
                popup,
                sound: true,
                ..Alert::default()
            };
            let alerts = Alerts::from([(Occasion::Notification, alert)]);
            s.plugin.popups.set_alerts(alerts);
        };
        let says = |id: &str, text: &str, silent: bool| {
            serde_json::json!({
                "id": id, "appName": "Clock", "title": "Timer", "text": text, "silent": silent,
            })
        };
        s.arrives(says("a", "3", false)).await;
        set(true);
        s.arrives(says("a", "2", true)).await;
        assert_eq!((s.desktop.count(), s.plugin.popups.played().len()), (2, 0));
        set(false);
        s.arrives(says("b", "3", false)).await;
        assert_eq!((s.desktop.count(), s.plugin.popups.played().len()), (2, 1));
    }

    /// Dismissed from the web page, which does not touch the desktop.
    #[tokio::test]
    async fn one_dismissed_from_the_page_leaves_the_desktop_too() {
        let s = Setup::new(&[], true).await;
        s.arrives(chat()).await;
        let mut other = chat();
        other["id"] = SMS.into();
        s.arrives(other).await;
        assert!(s.plugin.dismiss(PHONE, CHAT).await);
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [1], "its own popup, not the other");
        assert!(s.plugin.entry(PHONE, SMS).is_some());

        // The phone confirms; there is nothing left to close.
        s.arrives(serde_json::json!({ "id": CHAT, "isCancel": true }))
            .await;
        assert!(!s.plugin.dismiss(PHONE, CHAT).await, "gone already");
        s.plugin.popup_work.settled().await;
        assert_eq!(s.desktop.closed(), [1]);
    }

    /// Every way a notification ends.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum End {
        OnThePhone,
        OnThePage,
        OnTheDesktop,
        CodeCopied,
        WhileAway,
        WhileTheLinkWasReplaced,
        Unpaired,
        UnpairedWhileConnected,
        TurnedOff,
    }

    /// Each way to end it, against each place it is shown in. A new way to
    /// end one belongs here, and so does a new place.
    #[tokio::test]
    async fn one_that_ends_anywhere_is_gone_everywhere() {
        use End::*;
        let ends = [
            OnThePhone,
            OnThePage,
            OnTheDesktop,
            CodeCopied,
            WhileAway,
            WhileTheLinkWasReplaced,
            Unpaired,
            UnpairedWhileConnected,
            TurnedOff,
        ];
        futures::future::join_all(ends.map(gone_everywhere)).await;
    }

    async fn gone_everywhere(end: End) {
        let s = Setup::new(&["actions"], false).await;
        s.arrives(serde_json::json!({
            "id": SMS, "appName": "Messages", "title": "Bank", "text": "Your code is 123456.",
        }))
        .await;
        s.desktop.popup(1).await;
        // Another one, which stays.
        s.arrives(chat()).await;
        s.desktop.popup(2).await;
        let mut events = s.plugin.plugin_events.subscribe();

        let cancel = serde_json::json!({ "id": SMS, "isCancel": true });
        match end {
            End::OnThePhone => s.arrives(cancel.clone()).await,
            End::OnThePage => {
                // The handler tells the phone itself.
                s.plugin.dismiss(PHONE, SMS).await;
            }
            End::OnTheDesktop => s.desktop.dismiss(1).await,
            End::CodeCopied => s.desktop.press(1, "copy").await,
            End::WhileAway => {
                s.plugin.on_disconnected(PHONE).await;
                s.plugin.on_connected(PHONE);
                s.arrives(chat()).await;
            }
            // The phone is back before its old link was seen to be dead:
            // nobody says that it was gone.
            End::WhileTheLinkWasReplaced => {
                s.plugin.on_connected(PHONE);
                s.arrives(chat()).await;
            }
            End::UnpairedWhileConnected => s.plugin.forget(PHONE).await,
            // Two that hear of it on their own, in any order.
            End::Unpaired => {
                s.plugin.forget(PHONE).await;
                s.plugin.on_disconnected(PHONE).await;
            }
            End::TurnedOff => {
                s.plugin.on_disconnected(PHONE).await;
                s.plugin.forget(PHONE).await;
            }
        }

        // The phone.
        if matches!(end, End::OnTheDesktop | End::CodeCopied) {
            let told = s.at_the_phone().await.1;
            assert_eq!(told, serde_json::json!({ "cancel": SMS }), "{end:?}");
        }
        if end == End::CodeCopied {
            // Which answers by taking it back.
            s.arrives(cancel).await;
        }
        // The desktop. The user closed that one themselves.
        let all = matches!(
            end,
            End::Unpaired | End::UnpairedWhileConnected | End::TurnedOff
        );
        if end != End::OnTheDesktop {
            until(|| s.desktop.closed().contains(&1)).await;
        }
        if all {
            // They are closed one after the other.
            until(|| s.desktop.closed().contains(&2)).await;
        }
        assert_eq!(s.desktop.closed().contains(&2), all, "{end:?}: the other");
        // The list the page and the API show.
        until(|| s.plugin.entry(PHONE, SMS).is_none()).await;
        // An open page is told, but for a device that is gone altogether.
        if !matches!(end, End::WhileAway | End::Unpaired | End::TurnedOff) {
            // A copied code has an event of its own first.
            let gone = async {
                loop {
                    let told = events.recv().await.expect("an event");
                    if matches!(told, PluginEvent::Notification { id, is_cancel: true, .. } if id == SMS)
                    {
                        return;
                    }
                }
            };
            let told = tokio::time::timeout(std::time::Duration::from_secs(40), gone).await;
            told.unwrap_or_else(|_| panic!("{end:?}: the page was never told"));
        }
        // Nothing is kept of it that could hold the same one back later.
        until(|| s.plugin.shown.find_popup(1).is_none()).await;
    }

    /// What the phone sends again when it is back stays, changed or not.
    #[tokio::test]
    async fn what_the_phone_still_has_stays() {
        let s = Setup::new(&[], true).await;
        let mut sms = chat();
        sms["id"] = SMS.into();
        s.arrives(chat()).await;
        s.arrives(sms.clone()).await;
        s.plugin.on_disconnected(PHONE).await;
        s.plugin.on_connected(PHONE);
        tokio::time::sleep(LIST_TAKES * 2).await;
        assert!(s.desktop.closed().is_empty(), "it has said nothing yet");
        let mut again = chat();
        again["silent"] = true.into();
        s.arrives(again).await;
        sms["silent"] = true.into();
        sms["text"] = "changed".into();
        s.arrives(sms).await;
        tokio::time::sleep(LIST_TAKES * 2).await;
        assert!(s.desktop.closed().is_empty());
        // A new one much later begins no second look.
        let mut new = chat();
        new["id"] = "new".into();
        s.arrives(new).await;
        tokio::time::sleep(LIST_TAKES * 2).await;
        assert!(s.desktop.closed().is_empty());
    }

    /// It counts from when it came in, however long its icon takes.
    #[tokio::test]
    async fn one_that_is_still_being_read_stays() {
        let s = Setup::new(&[], true).await;
        s.arrives(chat()).await;
        s.plugin.on_connected(PHONE);
        s.plugin.heard_of(PHONE, CHAT);
        tokio::time::sleep(LIST_TAKES * 2).await;
        assert!(s.desktop.closed().is_empty());
        assert!(s.plugin.entry(PHONE, CHAT).is_some());
    }

    /// Right after a restart it is not known yet whose the popups are.
    /// What is known of one is kept until it is.
    #[tokio::test]
    async fn one_whose_popup_is_not_confirmed_yet_is_kept() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("shown.json");
        let before = super::super::shown_memory::ShownMemory::new();
        before.set_path(Some(path.clone()));
        before.verify_server(Some("a server"));
        before.track(PHONE, SMS, 1);
        before.record_shown(PHONE, SMS, 41, 1);
        before.save().expect("save");

        let s = Setup::new(&[], true).await;
        s.plugin.shown.set_path(Some(path));
        s.plugin.shown.load();
        s.plugin.on_connected(PHONE);
        s.arrives(chat()).await;
        tokio::time::sleep(LIST_TAKES * 2).await;
        s.plugin.shown.verify_server(Some("a server"));
        let kept = s.plugin.shown.take_where(PHONE, |id, _| id == SMS);
        assert_eq!(kept, [41]);
    }

    /// Gone again before its list was through: that list says nothing.
    #[tokio::test]
    async fn a_list_that_is_cut_off_closes_nothing() {
        let s = Setup::new(&[], true).await;
        let mut sms = chat();
        sms["id"] = SMS.into();
        s.arrives(chat()).await;
        s.arrives(sms.clone()).await;
        s.plugin.on_disconnected(PHONE).await;
        s.plugin.on_connected(PHONE);
        s.arrives(chat()).await;
        s.plugin.on_disconnected(PHONE).await;
        tokio::time::sleep(LIST_TAKES * 2).await;
        assert!(s.desktop.closed().is_empty());
        // Nor does one of a link that was replaced.
        s.plugin.on_connected(PHONE);
        s.arrives(chat()).await;
        s.plugin.on_connected(PHONE);
        tokio::time::sleep(LIST_TAKES * 2).await;
        assert!(s.desktop.closed().is_empty());
        // The next one counts from its own start.
        s.arrives(sms).await;
        until(|| s.desktop.closed() == [1]).await;
    }

    /// The user closed the popup: it is not closed a second time.
    #[tokio::test]
    async fn one_closed_on_the_desktop_is_not_closed_again() {
        let s = Setup::new(&[], true).await;
        s.arrives(chat()).await;
        s.desktop.dismiss(1).await;
        assert_eq!(
            s.at_the_phone().await.1,
            serde_json::json!({ "cancel": CHAT })
        );
        until(|| s.plugin.entry(PHONE, CHAT).is_none()).await;
        assert!(s.desktop.closed().is_empty());
    }

    /// What the phone does not let go of is not dismissed there.
    #[tokio::test]
    async fn one_that_stays_on_the_phone_is_only_closed_here() {
        let s = Setup::new(&[], true).await;
        let mut body = chat();
        body["isClearable"] = false.into();
        s.arrives(body).await;
        s.desktop.dismiss(1).await;
        until(|| s.plugin.shown.find_popup(1).is_none()).await;
        assert!(s.plugin.entry(PHONE, CHAT).is_some());
        s.plugin
            .send_reply(PHONE, CHAT, "first")
            .await
            .expect("sent");
        assert_eq!(s.at_the_phone().await.1["message"], "first");
    }

    #[tokio::test]
    async fn a_one_time_code_is_copied_and_the_notification_dismissed() {
        let s = Setup::new(&["actions", "x-kde-origin-name"], false).await;
        s.arrives(serde_json::json!({
            "id": SMS, "appName": "Messages", "title": "Bank", "text": "Your code is 123456.",
        }))
        .await;
        let popup = s.desktop.popup(1).await;
        assert_eq!(popup.buttons, ["copy", "Copy 123456"], "there is no page");
        assert_eq!(popup.app, "Messages");
        let origin = popup.hints["x-kde-origin-name"].clone();
        assert_eq!(String::try_from(origin).expect("text"), "My phone");
        s.desktop.press(1, "copy").await;
        assert_eq!(
            s.at_the_phone().await.1,
            serde_json::json!({ "cancel": SMS })
        );
        assert_eq!(*s.copied.0.lock().expect("lock"), ["123456"]);
        let clipboard = s.plugin.clipboard.as_ref().expect("one");
        assert!(clipboard.on_connected("careful").is_empty());
        assert_eq!(clipboard.on_connected("other").len(), 1);

        // One that could not be copied is still there to be read.
        s.arrives(serde_json::json!({
            "id": CHAT, "appName": "Messages", "title": "Bank", "text": "999999", "actions": ["Read"],
        }))
        .await;
        s.desktop.press(2, "copy").await;
        s.desktop.press(2, "phone:Read").await;
        assert_eq!(s.at_the_phone().await.1["action"], "Read");
        let unknown = s.plugin.send_action(PHONE, CHAT, "Delete").await;
        unknown.expect_err("the phone named no such button");
    }

    #[tokio::test]
    async fn the_page_opens_at_the_notification_or_its_conversation() {
        let s = Setup::new(&["actions"], true).await;
        s.arrives(chat()).await;
        let popup = s.desktop.popup(1).await;
        assert_eq!(popup.buttons[..4], ["default", "Open", "reply", "Reply"]);
        let mut sms = chat();
        sms["id"] = SMS.into();
        s.arrives(sms).await;
        s.desktop.press(1, "default").await;
        s.desktop.press(1, "reply").await;
        s.desktop.press(2, "default").await;
        s.desktop.press(2, "reply").await;
        let opened = || s.opened.0.lock().expect("lock").clone();
        until(|| opened().len() == 4).await;
        let chat = "0%7Ccom.signal%7C1%7Cnull%7C10";
        let sms = "0%7Ccom.google.android.apps.messaging%7C1%7Ca%20b%7C10";
        let at =
            |what: &str, id: &str| format!("http://127.0.0.1:9090/ui/#{what}={PHONE}/{id}&signin=");
        let opened = opened().into_iter().map(|address| {
            let code = address.find("signin=").expect("signs in") + "signin=".len();
            address[..code].to_string()
        });
        assert_eq!(
            opened.collect::<Vec<_>>(),
            [
                at("notification", chat),
                at("notification", chat),
                at("conversation", sms),
                at("notification", sms),
            ]
        );
    }

    /// A reply that gets nowhere comes back, so that it is not lost.
    #[tokio::test]
    async fn an_answer_that_was_not_sent_is_told() {
        let s = Setup::new(&ALL, true).await;
        s.arrives(chat()).await;
        // The phone took the reply back meanwhile.
        let mut body = chat();
        body["requestReplyId"] = serde_json::Value::Null;
        s.arrives(body).await;
        let popup = s.desktop.popup(2).await;
        assert_eq!(popup.replaces, 1, "its reply field goes");
        assert!(!popup.buttons.contains(&"Reply".to_string()));
        assert!(popup.hints.contains_key("suppress-sound"), "nothing is new");
        s.desktop.reply(1, "see you").await;
        let popup = s.desktop.popup(3).await;
        assert_eq!(
            (&*popup.summary, &*popup.body),
            ("Not sent to My phone", "see you")
        );

        s.plugin.on_disconnected(PHONE).await;
        s.desktop.reply(1, "see you").await;
        let popup = s.desktop.popup(4).await;
        assert_eq!(popup.summary, "My phone is not connected");
    }

    /// Other buttons alone are no reason to show it again.
    #[tokio::test]
    async fn other_buttons_change_only_a_popup_that_is_there() {
        let s = Setup::new(&ALL, true).await;
        s.arrives(chat()).await;
        let mut body = chat();
        // The phone makes a new handle each time.
        body["requestReplyId"] = "another".into();
        s.arrives(body.clone()).await;
        assert_eq!(s.desktop.count(), 1);
        body["actions"] = serde_json::json!(["Delete"]);
        s.arrives(body.clone()).await;
        assert_eq!(s.desktop.popup(2).await.replaces, 1);
        // Also when the phone was away meanwhile.
        s.plugin.on_disconnected(PHONE).await;
        s.arrives(body.clone()).await;
        assert_eq!(s.desktop.count(), 2);
        body["actions"] = serde_json::json!(["Keep"]);
        s.arrives(body.clone()).await;
        assert_eq!(s.desktop.popup(3).await.replaces, 1);
        s.desktop.expire(1).await;
        until(|| s.plugin.shown.find_popup(1).is_none()).await;
        body["actions"] = serde_json::json!(["Read"]);
        s.arrives(body).await;
        assert_eq!(s.desktop.count(), 3);
    }

    /// Nothing would come of its buttons: which notification it is of is
    /// not known.
    #[tokio::test]
    async fn one_without_an_id_has_no_buttons() {
        let s = Setup::new(&ALL, true).await;
        let mut body = chat();
        body["id"] = "".into();
        s.arrives(body).await;
        let popup = s.desktop.popup(1).await;
        assert!(popup.buttons.is_empty());
        assert!(!popup.hints.contains_key("x-kde-reply-placeholder-text"));
    }
}
