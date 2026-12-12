//! Send Notifications plugin
//!
//! Single Responsibility: Monitor local desktop notifications via D-Bus and
//! send them to connected devices.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::StreamExt;
use sha2::Digest;
use tracing::{debug, error, info, warn};
use zbus::wire::Variant;
use zbus::Connection;

use crate::plugins::device_settings::{DeviceSettings, DeviceSettingsStore, Urgency};
use crate::plugins::events::PluginEventBroadcaster;
use crate::plugins::notification_icon;
use crate::plugins::notifying_apps::NotifyingApps;
use crate::plugins::plugin::Plugin;
use crate::protocol::payload_transfer::PayloadTransfer;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

/// The name `Plugin::name` returns — what the per-device switch is keyed
/// by, and the plugin this one's sends name.
pub const PLUGIN_NAME: &str = "sendnotifications";

/// Body of an inbound `kdeconnect.notification.request`.
///
/// `cancel` is the id of a notification the peer dismissed, as a **string**.
/// kdeconnect-kde writes it with
/// `np.set<QString>(QStringLiteral("cancel"), internalId)`
/// (plugins/notifications/notificationsplugin.cpp:143) and kdeconnect-android
/// reads it with `np.getString("cancel")`
/// (.../plugins/notifications/NotificationsPlugin.kt:529). It is never a bool.
///
/// `request` is the resend-everything flag (notificationsplugin.cpp:29,
/// ReceiveNotificationsPlugin.kt:39-41).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct NotificationRequest {
    #[serde(default)]
    pub request: Option<bool>,
    #[serde(default, deserialize_with = "cancel_notification_id")]
    pub cancel: Option<String>,
}

/// `cancel` is a non-empty string id. rust-connect used to emit
/// `"cancel": false` on its own on-connect packet, so a peer on an older
/// build can still send that: it means no cancel, quietly, like null.
/// Anything else is unusable: an error, which display_body turns into a
/// warning and the default (no cancel).
fn cancel_notification_id<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    match value {
        serde_json::Value::String(id) if !id.is_empty() => Ok(Some(id)),
        serde_json::Value::Null | serde_json::Value::Bool(false) => Ok(None),
        _ => Err(serde::de::Error::custom("cancel is not a notification id")),
    }
}

pub struct SendNotificationsPlugin {
    _plugin_events: Arc<PluginEventBroadcaster>,
    pairing_handler: Arc<crate::protocol::pairing::PairingHandler>,
    connection_manager: Option<Arc<crate::protocol::ConnectionManager>>,
    watcher_started: Arc<AtomicBool>,
    device_settings: Arc<DeviceSettingsStore>,
    apps: Arc<NotifyingApps>,
    /// Places for pictures that wait to be fetched.
    pictures: Arc<tokio::sync::Semaphore>,
}

/// A picture nobody fetches holds one of the 26 ports that files are sent
/// from too, until the wait for the device ends. More pictures than this at
/// once are left out.
const PICTURES_AT_ONCE: usize = 8;

impl SendNotificationsPlugin {
    pub fn new(
        _plugin_events: Arc<PluginEventBroadcaster>,
        pairing_handler: Arc<crate::protocol::pairing::PairingHandler>,
    ) -> Self {
        Self {
            _plugin_events,
            pairing_handler,
            connection_manager: None,
            watcher_started: Arc::new(AtomicBool::new(false)),
            device_settings: Arc::default(),
            apps: Arc::default(),
            pictures: Arc::new(tokio::sync::Semaphore::new(PICTURES_AT_ONCE)),
        }
    }

    pub fn with_device_settings(mut self, settings: Arc<DeviceSettingsStore>) -> Self {
        self.device_settings = settings;
        self
    }

    pub fn with_notifying_apps(mut self, apps: Arc<NotifyingApps>) -> Self {
        self.apps = apps;
        self
    }

    /// The applications that have notified on this computer.
    pub fn apps(&self) -> &NotifyingApps {
        &self.apps
    }

    pub fn with_connection_manager(mut self, cm: Arc<crate::protocol::ConnectionManager>) -> Self {
        self.connection_manager = Some(cm);
        self
    }

    pub fn enable_session_backend(&self) {
        self.try_start_watcher();
    }

    fn sender(&self) -> Option<Sender> {
        Some(Sender {
            cm: self.connection_manager.clone()?,
            pairing_handler: self.pairing_handler.clone(),
            device_settings: self.device_settings.clone(),
            pictures: self.pictures.clone(),
        })
    }

    fn try_start_watcher(&self) {
        if self.watcher_started.load(Ordering::SeqCst) {
            return;
        }
        let Some(sender) = self.sender() else {
            return;
        };

        if tokio::runtime::Handle::try_current().is_err() {
            warn!(
                event = "sendnotifications_watcher_no_runtime",
                "No tokio runtime in scope; sendnotifications watcher not started"
            );
            return;
        }

        let watcher_started = self.watcher_started.clone();
        let apps = self.apps.clone();
        tokio::spawn(async move {
            if let Err(e) = monitor_notifications(sender, &apps).await {
                error!(
                    error = %e,
                    event = "sendnotifications_watcher_failed",
                    "Notification monitor failed"
                );
                watcher_started.store(false, Ordering::SeqCst);
            }
        });
        self.watcher_started.store(true, Ordering::SeqCst);
    }
}

/// A desktop notification, as `Notify` was called with it.
struct Notice {
    app: String,
    app_icon: String,
    summary: String,
    text: String,
    expire_timeout: i32,
    hints: HashMap<String, Variant<'static>>,
    /// The notification this one takes the place of, or 0.
    replaces_id: u32,
}

impl Notice {
    /// The `urgency` hint. Normal if it names none: kdeconnect-kde sends
    /// those whatever is set (dbusnotificationslistener.cpp:295-306), which
    /// for "critical only" is most of what should stay here.
    fn urgency(&self) -> i64 {
        match self.hints.get("urgency") {
            Some(Variant::U8(n)) => (*n).into(),
            Some(Variant::I32(n)) => (*n).into(),
            Some(Variant::U32(n)) => (*n).into(),
            _ => 1,
        }
    }

    /// The `kdeconnect.notification` body for a device with `settings`, or
    /// none when it does not want this notification.
    ///
    /// What is left out, and the fields, are kdeconnect-kde's
    /// (plugins/sendnotifications/dbusnotificationslistener.cpp:260-329):
    /// - `ticker` is the summary, then `": "` + the text when there is one.
    ///   Android renders ONLY the ticker
    ///   (kdeconnect-android .../receivenotifications/ReceiveNotificationsPlugin.kt:80,82,88
    ///   read `ticker` for content text, ticker and big-text; nothing in that
    ///   file reads `text`), so a text left out of the ticker never reaches
    ///   the phone.
    /// - `isClearable` is `timeout == -1`: the notification that never
    ///   expires on its own is the one the user can dismiss.
    /// - `text` is set only when there is one.
    fn body_for(&self, settings: &DeviceSettings, id: u32) -> Option<serde_json::Value> {
        // With no summary there is nothing for the phone to render.
        if self.summary.is_empty() || (settings.notify_lasting_only && self.expire_timeout > 0) {
            return None;
        }
        let least = match settings.notify_min_urgency {
            Urgency::Low => 0,
            Urgency::Normal => 1,
            Urgency::Critical => 2,
        };
        if self.urgency() < least {
            return None;
        }
        let text = if settings.notify_text {
            self.text.as_str()
        } else {
            ""
        };
        let ticker = ticker(&self.summary, text);
        if let Some(app) = settings.notify_apps.get(&self.app) {
            // Checked when it was set. One that no longer parses holds
            // everything back, not nothing. It looks at the text even where
            // only the title is sent.
            // The three as a phone may show them: `^` and `$` fit each.
            let whole = crate::plugins::sendnotifications::ticker(&self.summary, &self.text);
            let shown = [&self.summary, &self.text, &whole];
            let excepted = |except: &String| {
                regex::Regex::new(except).map_or(true, |except| {
                    let mut shown = shown.iter().filter(|shown| !shown.is_empty());
                    shown.any(|shown| except.is_match(shown))
                })
            };
            if !app.send || app.except.as_ref().is_some_and(excepted) {
                return None;
            }
        }
        let mut body = serde_json::json!({
            "id": id.to_string(),
            "appName": self.app,
            "ticker": ticker,
            "title": self.summary,
            "isClearable": self.expire_timeout == -1,
            "silent": false
        });
        if !text.is_empty() {
            body["text"] = text.into();
        }
        Some(body)
    }
}

/// The `ticker` of an outgoing `kdeconnect.notification`: the summary,
/// then `": "` and the text when there is one
/// (kdeconnect-kde dbusnotificationslistener.cpp:301-304). Android shows
/// only the ticker, so this is all the phone displays. Shared by the
/// desktop watcher and `POST /api/v1/devices/{id}/notification`.
pub(crate) fn ticker(summary: &str, text: &str) -> String {
    if text.is_empty() {
        summary.to_string()
    } else {
        format!("{summary}: {text}")
    }
}

async fn monitor_notifications(sender: Sender, apps: &NotifyingApps) -> Result<()> {
    // create a private/dedicated connection for monitoring
    let conn = Connection::session().await?;

    // Become a monitor
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus.Monitoring"),
        "BecomeMonitor",
        &(
            vec!["type='method_call',interface='org.freedesktop.Notifications',member='Notify'"],
            0u32,
        ),
    )
    .await?;

    let mut stream = zbus::MessageStream::from(conn);
    let mut fake_id_counter: u32 = 1000;

    while let Some(msg) = stream.next().await {
        let msg = match msg {
            Ok(m) => m,
            Err(e) => {
                warn!(error = %e, "Error reading from monitor stream");
                continue;
            }
        };
        let Some(notice) = read_notify(&msg) else {
            continue;
        };
        // Drop notifications that rust-connect created from a remote device, to avoid echoing them back
        if notice.hints.contains_key("x-kdeconnect-source-device") {
            continue;
        }
        apps.add(&notice.app).await;

        // Just use replaces_id if > 0, otherwise invent one
        let id = if notice.replaces_id > 0 {
            notice.replaces_id
        } else {
            fake_id_counter = fake_id_counter.wrapping_add(1);
            fake_id_counter
        };
        sender.send(notice, id).await;
    }

    Ok(())
}

/// The call to `Notify` in `msg`, if it is one.
fn read_notify(msg: &zbus::Message) -> Option<Notice> {
    let header = msg.header();
    if header.interface().map(|i| i.as_str()) != Some("org.freedesktop.Notifications")
        || header.member().map(|m| m.as_str()) != Some("Notify")
    {
        return None;
    }
    let body = msg.body();
    // DBus signature: (susssasa{sv}i)
    let (app, replaces_id, app_icon, summary, text, _actions, hints, expire_timeout) = body
        .deserialize::<(
            String,
            u32,
            String,
            String,
            String,
            Vec<String>,
            HashMap<String, Variant>,
            i32,
        )>()
        .ok()?;
    Some(Notice {
        app,
        app_icon,
        summary,
        text,
        expire_timeout,
        hints: hints
            .into_iter()
            .filter_map(|(name, value)| Some((name, value.try_to_owned().ok()?.into())))
            .collect(),
        replaces_id,
    })
}

/// Sends what is shown on this desktop to the devices that want it.
struct Sender {
    cm: Arc<crate::protocol::ConnectionManager>,
    pairing_handler: Arc<crate::protocol::pairing::PairingHandler>,
    device_settings: Arc<DeviceSettingsStore>,
    pictures: Arc<tokio::sync::Semaphore>,
}

impl Sender {
    /// Send `notice` to every connected device that is paired, has this
    /// plugin turned on and is not set to leave it out. The targets come
    /// from the plugin's own switch and each send is made in the plugin's
    /// name (`ConnectionManager::send_packet_from`), so a device the plugin
    /// is off for is never attempted.
    async fn send(&self, notice: Notice, id: u32) {
        let mut targets = Vec::new();
        for device_id in self.cm.connected_device_ids_with(PLUGIN_NAME).await {
            if !self.pairing_handler.is_paired(&device_id).await {
                continue;
            }
            // Not known what was set: it may be not to send this.
            let Some(settings) = self.device_settings.known(&device_id) else {
                continue;
            };
            if let Some(body) = notice.body_for(&settings, id) {
                targets.push((device_id, body, settings.notify_icon));
            }
        }
        // The first time only: an update is the same picture
        // (dbusnotificationslistener.cpp:331).
        let wanted = notice.replaces_id == 0 && targets.iter().any(|(_, _, icon)| *icon);
        let picture = if wanted {
            picture_of(&notice).await
        } else {
            None
        };
        for (device_id, body, icon) in targets {
            let packet = Packet::new("kdeconnect.notification".to_string(), body);
            let picture = picture.as_ref().filter(|_| icon);
            if let Err(e) = self.send_to(&device_id, packet, picture).await {
                warn!(
                    device_id = %device_id,
                    error = %e,
                    event = "sendnotifications_send_failed",
                    "Failed to send notification packet"
                );
            }
        }
    }

    /// Send `packet`, with `picture` for the device to fetch. A picture that
    /// cannot be offered does not hold the notification back.
    async fn send_to(
        &self,
        device_id: &String,
        packet: Packet,
        picture: Option<&Arc<Picture>>,
    ) -> Result<()> {
        let mut packet = packet;
        let Some((held, offer)) = self.offer(device_id, picture).await else {
            return self
                .cm
                .send_packet_from(PLUGIN_NAME, device_id, &packet)
                .await;
        };
        let (size, info, transfer) = offer;
        packet.body["payloadHash"] = held.0.hash.clone().into();
        let packet = packet
            .with_payload_size(size)
            .with_payload_transfer_info(info);
        let sent = self
            .cm
            .send_packet_from(PLUGIN_NAME, device_id, &packet)
            .await;
        if sent.is_err() {
            transfer.abort();
            return sent;
        }
        let device_id = device_id.clone();
        tokio::spawn(async move {
            let done = transfer.await;
            drop(held);
            // A device may leave the picture where it is.
            if let Ok(Err(error)) = done {
                debug!(
                    device_id = %device_id,
                    error = %error,
                    event = "sendnotifications_picture_not_fetched",
                    "The device did not fetch the picture of a notification"
                );
            }
        });
        Ok(())
    }

    async fn offer(
        &self,
        device_id: &String,
        picture: Option<&Arc<Picture>>,
    ) -> Option<(Held, Offer)> {
        let picture = picture?.clone();
        let place = self.pictures.clone().try_acquire_owned().ok()?;
        let local_ip = self.cm.get_local_addr(device_id).await?.ip();
        let transfer = PayloadTransfer::new(self.cm.cert_manager.clone(), device_id.clone());
        let offer = async {
            let size = tokio::fs::metadata(picture.file.path()).await?.len();
            let (info, handle) = transfer.send_file(picture.file.path(), local_ip).await?;
            Ok::<_, crate::utils::errors::Error>((size, serde_json::to_value(info)?, handle))
        };
        match offer.await {
            Ok(offer) => Some(((picture, place), offer)),
            Err(error) => {
                warn!(
                    device_id = %device_id,
                    error = %error,
                    event = "sendnotifications_picture_not_offered",
                    "Sending a notification without its picture"
                );
                None
            }
        }
    }
}

/// A picture as a PNG file, which is gone when this is dropped.
struct Picture {
    file: tempfile::NamedTempFile,
    /// The name the device keeps it under. Android sends an MD5; another
    /// rust-connect or KDE Connect takes any 32 hex digits for the same
    /// picture and fetches none without (kdeconnect-kde
    /// plugins/notifications/notification.cpp:194-213).
    hash: String,
}

/// What an offered picture needs until it is fetched or given up.
type Held = (Arc<Picture>, tokio::sync::OwnedSemaphorePermit);

/// The size of a picture, where to fetch it, and the task that hands it out.
type Offer = (u64, serde_json::Value, tokio::task::JoinHandle<Result<()>>);

/// The picture of `notice`.
async fn picture_of(notice: &Notice) -> Option<Arc<Picture>> {
    let icons = notification_icon::candidates(&notice.app_icon, &notice.hints);
    if icons.is_empty() {
        return None;
    }
    let written = tokio::task::spawn_blocking(move || {
        let png = notification_icon::png(icons, &super::findthisdevice::data_dirs())?;
        let written = tempfile::NamedTempFile::new().and_then(|mut file| {
            std::io::Write::write_all(&mut file, &png)?;
            let digest = sha2::Sha256::digest(&png);
            let hash = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
            Ok(Picture { file, hash })
        });
        written
            .map_err(|error| {
                warn!(
                    error = %error,
                    event = "sendnotifications_picture_not_written",
                    "Could not write the picture of a notification"
                );
            })
            .ok()
    });
    written.await.ok().flatten().map(Arc::new)
}

#[async_trait::async_trait]
impl Plugin for SendNotificationsPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.notification.request".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.notification".to_string()]
    }

    // Task 1.7: this plugin has no swappable Option<Arc<dyn Backend>> the
    // way clipboard/mpris/systemvolume/pausemusic/screensaver_inhibit do —
    // watcher_started IS the availability signal, set true only once
    // try_start_watcher has a connection_manager AND a tokio runtime, and
    // reset false if the spawned D-Bus monitor task fails.
    fn is_backend_available(&self) -> bool {
        self.watcher_started.load(Ordering::SeqCst)
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type != "kdeconnect.notification.request" {
            return Ok(None);
        }
        // Nothing here acts on this machine: a cancel and a resend request
        // are only logged (see below). So an unusable field takes its
        // default, with a warning (plugins::peer_value), and a good field
        // beside it is still recorded.
        let req: NotificationRequest = super::peer_value::display_body(device_id, &packet.body)?;

        if let Some(dismissed_id) = req.cancel.as_deref() {
            // The peer dismissed a notification we sent it. kdeconnect-android
            // answers this by closing its local copy —
            // `service.cancelNotification(dismissedId)`,
            // .../plugins/notifications/NotificationsPlugin.kt:528-533.
            //
            // We deliberately stop at logging. Two reasons, both checked:
            //
            //  1. No upstream desktop implements the close, and no upstream
            //     client sends the packet. kdeconnect-kde's
            //     SendNotificationsPlugin declares this type incoming
            //     (plugins/sendnotifications/kdeconnect_sendnotifications.json)
            //     and has no receivePacket override at all
            //     (sendnotificationsplugin.cpp, 43 lines). The only upstream
            //     code that could send us one, Android's
            //     ReceiveNotificationsPlugin, puts nothing but `request: true`
            //     on it (ReceiveNotificationsPlugin.kt:37-43).
            //
            //  2. The ids we transmit are not org.freedesktop.Notifications
            //     server ids, so closing by them would close the wrong popup.
            //     `monitor_notifications` monitors Notify METHOD CALLS (see
            //     BecomeMonitor above); it never sees the reply carrying the
            //     server-assigned id, so when `replaces_id` is 0 it invents one
            //     from `fake_id_counter`. Those invented numbers collide with
            //     real ids belonging to unrelated notifications.
            //
            // Logging the id makes a peer that does start sending these visible
            // before anyone writes the close path.
            info!(
                device_id = %device_id,
                notification_id = ?dismissed_id,
                event = "notification_cancel_received",
                "Peer dismissed a notification we sent; no local popup handle to close"
            );
        } else if req.request.unwrap_or(false) {
            // kdeconnect-kde does not re-send on request either; its
            // sendnotifications plugin has no receive path.
            info!(
                device_id = %device_id,
                event = "notification_resend_requested",
                "Peer asked for current notifications; not implemented, matching kdeconnect-kde"
            );
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    fn notice(summary: &str, text: &str, expire_timeout: i32) -> Notice {
        Notice {
            app: "Signal".to_string(),
            app_icon: String::new(),
            summary: summary.to_string(),
            text: text.to_string(),
            expire_timeout,
            hints: HashMap::new(),
            replaces_id: 0,
        }
    }

    /// The body for a device nothing was set for.
    fn build_notification_body(
        id: u32,
        app: &str,
        summary: &str,
        text: &str,
        expire_timeout: i32,
    ) -> serde_json::Value {
        let notice = Notice {
            app: app.to_string(),
            ..notice(summary, text, expire_timeout)
        };
        notice
            .body_for(&DeviceSettings::default(), id)
            .expect("sent")
    }

    fn sent(notice: &Notice, set: impl FnOnce(&mut DeviceSettings)) -> Option<serde_json::Value> {
        let mut settings = DeviceSettings::default();
        set(&mut settings);
        notice.body_for(&settings, 1)
    }

    /// dbusnotificationslistener.cpp:265-297: each setting leaves out what
    /// it names and nothing else.
    #[test]
    fn test_each_setting_leaves_out_what_it_names() {
        let short = notice("Camille", "on my way", 5000);
        for lasting in [0, -1] {
            let lasting = notice("Camille", "", lasting);
            assert!(sent(&lasting, |s| s.notify_lasting_only = true).is_some());
        }
        assert!(sent(&short, |s| s.notify_lasting_only = true).is_none());
        assert!(sent(&notice("", "text", -1), |_| ()).is_none());

        let urgent = |urgency: Variant<'static>| {
            let mut notice = notice("Camille", "", -1);
            notice.hints.insert("urgency".to_string(), urgency);
            [Urgency::Low, Urgency::Normal, Urgency::Critical]
                .map(|least| sent(&notice, |s| s.notify_min_urgency = least).is_some())
        };
        assert_eq!(urgent(Variant::U8(0)), [true, false, false]);
        assert_eq!(urgent(Variant::U8(1)), [true, true, false]);
        assert_eq!(urgent(Variant::I32(2)), [true, true, true]);
        // None, or one that cannot be read, is a normal one.
        assert_eq!(urgent(Variant::from("high")), [true, true, false]);
        assert!(sent(&short, |s| s.notify_min_urgency = Urgency::Normal).is_some());
        assert!(sent(&short, |s| s.notify_min_urgency = Urgency::Critical).is_none());
    }

    #[test]
    fn test_without_its_text_only_the_title_is_sent() {
        let body = sent(&notice("Camille", "on my way", -1), |s| {
            s.notify_text = false
        })
        .unwrap();
        assert!(!body.to_string().contains("on my way"), "{body}");
        assert_eq!(field(&body, "ticker"), Some("Camille"));
    }

    #[test]
    fn test_an_application_can_be_left_out_or_in_part() {
        use crate::plugins::NotifyApp;
        let with = |app: &str, send, except: Option<&str>| {
            let set = NotifyApp {
                send,
                except: except.map(str::to_string),
            };
            let app = app.to_string();
            sent(&notice("Code", "is 1234", -1), |s| {
                s.notify_apps.insert(app, set);
            })
            .is_some()
        };
        assert!(with("Firefox", false, Some(".")));
        assert!(!with("Signal", false, None));
        assert!(with("Signal", true, None));
        assert!(!with("Signal", true, Some(r"^Code: is \d{4}$")));
        assert!(!with("Signal", true, Some("^Code$")));
        assert!(!with("Signal", true, Some("^is")));
        assert!(with("Signal", true, Some("code")));
        // A text that is not there fits nothing.
        let only_title = sent(&notice("Meeting", "", -1), |s| {
            let app = NotifyApp {
                send: true,
                except: Some(r"^\d*$".to_string()),
            };
            s.notify_apps.insert("Signal".to_string(), app);
        });
        assert!(only_title.is_some());
        // Nothing says what this was to hold back.
        assert!(!with("Signal", true, Some("(")));
        // The text counts also where only the title would be sent.
        let hidden = sent(&notice("Code", "is 1234", -1), |s| {
            s.notify_text = false;
            let app = NotifyApp {
                send: true,
                except: Some("1234".to_string()),
            };
            s.notify_apps.insert("Signal".to_string(), app);
        });
        assert!(hidden.is_none());
    }

    /// `Notify` as `notify-send` calls it.
    #[test]
    fn test_a_call_to_notify_is_read() {
        let call = |member: &str| {
            let hints = HashMap::from([("urgency", Variant::U8(2))]);
            zbus::Message::method_call("/org/freedesktop/Notifications", member)
                .interface("org.freedesktop.Notifications")
                .build(&(
                    "Signal",
                    7u32,
                    "signal-desktop",
                    "Camille",
                    "on my way",
                    vec!["default"],
                    hints,
                    5000i32,
                ))
                .unwrap()
        };
        let read = read_notify(&call("Notify")).unwrap();
        assert_eq!((read.app.as_str(), read.replaces_id), ("Signal", 7));
        assert_eq!(read.app_icon, "signal-desktop");
        assert_eq!(
            (read.summary.as_str(), read.text.as_str()),
            ("Camille", "on my way")
        );
        assert_eq!((read.urgency(), read.expire_timeout), (2, 5000));
        assert!(read_notify(&call("CloseNotification")).is_none());
    }

    fn field<'a>(body: &'a serde_json::Value, key: &str) -> Option<&'a str> {
        body.get(key).and_then(|v| v.as_str())
    }

    /// Loads the upstream-derived fixture literal at
    /// tests/fixtures/upstream-wire/sendnotifications/outgoing.json (cited
    /// against kdeconnect-kde dbusnotificationslistener.cpp:317-329) and
    /// asserts the rust plugin's body matches it field-for-field.
    #[tokio::test]
    async fn test_ticker_carries_summary_and_body() {
        let expected: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/sendnotifications/outgoing.json"),
            )
            .expect("sendnotifications/outgoing.json"),
        )
        .expect("sendnotifications/outgoing.json parses");

        let body = build_notification_body(42, "Signal", "Camille", "on my way", 5000);
        assert_eq!(body, expected);
        assert_eq!(field(&body, "ticker"), Some("Camille: on my way"));
        assert_eq!(field(&body, "title"), Some("Camille"));
        assert_eq!(field(&body, "text"), Some("on my way"));
    }

    #[tokio::test]
    async fn test_ticker_is_summary_alone_when_body_empty() {
        let body = build_notification_body(42, "Signal", "Camille", "", 5000);
        assert_eq!(field(&body, "ticker"), Some("Camille"));
    }

    /// Upstream only sets `text` when the body is non-empty
    /// (dbusnotificationslistener.cpp:327-329).
    #[tokio::test]
    async fn test_text_omitted_when_body_empty() {
        let body = build_notification_body(42, "Signal", "Camille", "", 5000);
        assert!(body.get("text").is_none());
    }

    /// isClearable is `timeout == -1` (dbusnotificationslistener.cpp:322):
    /// a notification that never expires on its own is the dismissible one.
    #[tokio::test]
    async fn test_is_clearable_true_only_for_never_expiring() {
        let never = build_notification_body(1, "app", "s", "b", -1);
        assert_eq!(
            never.get("isClearable").and_then(|v| v.as_bool()),
            Some(true)
        );

        let timed = build_notification_body(1, "app", "s", "b", 5000);
        assert_eq!(
            timed.get("isClearable").and_then(|v| v.as_bool()),
            Some(false)
        );

        let server_default = build_notification_body(1, "app", "s", "b", 0);
        assert_eq!(
            server_default.get("isClearable").and_then(|v| v.as_bool()),
            Some(false)
        );
    }

    /// `id` goes out as a STRING (dbusnotificationslistener.cpp:319 wraps it
    /// in QString::number); Android parses it back with toInt
    /// (ReceiveNotificationsPlugin.kt:91-92).
    #[tokio::test]
    async fn test_id_is_a_string() {
        let body = build_notification_body(4242, "app", "s", "b", -1);
        assert_eq!(field(&body, "id"), Some("4242"));
    }

    #[tokio::test]
    async fn test_app_name_and_silent_flag() {
        let body = build_notification_body(1, "Thunderbird", "s", "b", -1);
        assert_eq!(field(&body, "appName"), Some("Thunderbird"));
        assert_eq!(body.get("silent").and_then(|v| v.as_bool()), Some(false));
    }
}

#[cfg(test)]
mod notification_request_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::protocol::crypto::CertificateManager;
    use crate::protocol::pairing::PairingHandler;

    fn make_plugin() -> (SendNotificationsPlugin, tempfile::TempDir) {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let cert_manager = Arc::new(CertificateManager::new(temp_dir.path().to_path_buf()));
        cert_manager.init().expect("cert init");
        let plugin = SendNotificationsPlugin::new(
            Arc::new(PluginEventBroadcaster::new(16, "plugin")),
            Arc::new(PairingHandler::new(cert_manager)),
        );
        (plugin, temp_dir)
    }

    /// Task 1.7: is_backend_available must reflect watcher_started, not
    /// the Plugin trait's default `true` — this plugin has no injectable
    /// backend mock (unlike clipboard/mpris/systemvolume/pausemusic/
    /// screensaver_inhibit), so the field is driven directly rather than
    /// starting the real watcher (which touches a live D-Bus connection
    /// this test must not depend on).
    #[test]
    fn test_is_backend_available_reflects_watcher_started() {
        let (plugin, _temp) = make_plugin();
        assert!(!plugin.is_backend_available());

        plugin.watcher_started.store(true, Ordering::SeqCst);
        assert!(plugin.is_backend_available());
    }

    /// `cancel` carries a notification id as a STRING. kdeconnect-kde writes it
    /// with `np.set<QString>(QStringLiteral("cancel"), internalId)`
    /// (plugins/notifications/notificationsplugin.cpp:143) and kdeconnect-android
    /// reads it with `np.getString("cancel")`
    /// (.../plugins/notifications/NotificationsPlugin.kt:529). The id below is
    /// the upstream-derived fixture literal at
    /// tests/fixtures/upstream-wire/sendnotifications/cancel_string.json.
    #[test]
    fn test_cancel_parses_as_string_notification_id() {
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/sendnotifications/cancel_string.json"),
            )
            .expect("sendnotifications/cancel_string.json"),
        )
        .expect("sendnotifications/cancel_string.json parses");
        let packet = Packet::new("kdeconnect.notification.request".to_string(), body);
        let req: NotificationRequest = packet.body_as("notification request").unwrap();
        assert_eq!(
            req.cancel.as_deref(),
            Some("0|com.sec.android.daemonapp|5|null|10203")
        );
        assert_eq!(req.request, None);
    }

    /// The resend-everything flag. kdeconnect-kde notificationsplugin.cpp:29 and
    /// ReceiveNotificationsPlugin.kt:39-41 both send exactly this body. Fixture
    /// at tests/fixtures/upstream-wire/sendnotifications/request_flag.json.
    #[test]
    fn test_request_flag_parses_with_no_cancel() {
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/sendnotifications/request_flag.json"),
            )
            .expect("sendnotifications/request_flag.json"),
        )
        .expect("sendnotifications/request_flag.json parses");
        let packet = Packet::new("kdeconnect.notification.request".to_string(), body);
        let req: NotificationRequest = packet.body_as("notification request").unwrap();
        assert_eq!(req.request, Some(true));
        assert_eq!(req.cancel, None);
    }

    /// rust-connect used to put `"cancel": false` on its own on-connect packet.
    /// A peer running that build is still out there, so a bool under this key
    /// must be ignored rather than failing the whole packet parse.
    #[test]
    fn test_legacy_bool_cancel_is_ignored_not_a_parse_error() {
        let packet = Packet::new(
            "kdeconnect.notification.request".to_string(),
            serde_json::json!({ "request": true, "cancel": false }),
        );
        let req: NotificationRequest = packet
            .body_as("notification request")
            .expect("a bool cancel must not fail the packet");
        assert_eq!(req.cancel, None, "a bool is not a notification id");
        assert_eq!(req.request, Some(true));
    }

    /// An empty string (or any non-string but the legacy `false`) is not a
    /// notification id: it is unusable, so the plugin's read drops it with a
    /// warning and keeps the rest of the packet.
    #[test]
    fn test_unusable_cancel_is_dropped_and_the_rest_kept() {
        for cancel in [serde_json::json!(""), serde_json::json!(7)] {
            let body = serde_json::json!({ "cancel": cancel, "request": true });
            let mut req = None;
            let lines = crate::utils::log_capture::capture_logs(|| {
                req = Some(
                    crate::plugins::peer_value::display_body::<NotificationRequest>("dev", &body)
                        .expect("kept"),
                );
            });
            let req = req.expect("ran");
            assert_eq!(req.cancel, None);
            assert_eq!(req.request, Some(true), "the good field beside it is kept");
            assert!(
                crate::utils::log_capture::has_event(&lines, "peer_value_defaulted"),
                "{lines:?}"
            );
        }
    }

    /// This plugin is the sole receiver of the packet type after the ownership
    /// split — kdeconnect-kde plugins/sendnotifications/kdeconnect_sendnotifications.json
    /// `X-KdeConnect-SupportedPacketType: ["kdeconnect.notification.request"]`.
    #[tokio::test]
    async fn test_owns_the_request_capability() {
        let (plugin, _temp) = make_plugin();
        assert_eq!(
            plugin.incoming_capabilities(),
            vec!["kdeconnect.notification.request".to_string()]
        );
    }

    /// A real cancel is accepted and handled without error. We log it and stop;
    /// see the decision note in `handle_packet` for why nothing is closed.
    #[tokio::test]
    async fn test_handle_cancel_packet_is_accepted() {
        let (plugin, _temp) = make_plugin();
        let packet = Packet::new(
            "kdeconnect.notification.request".to_string(),
            serde_json::json!({ "cancel": "0|org.thoughtcrime.securesms|42|null|10123" }),
        );
        assert!(matches!(
            plugin
                .handle_packet("devabcdef0123456789abcdef01234567", packet)
                .await,
            Ok(None)
        ));
    }
}

#[cfg(test)]
mod send_targets_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::app::AppState;
    use crate::config::settings::{AppSettings, PluginsConfig};
    use crate::utils::test_support::{link_from, pin_link};
    use std::time::Duration;

    const OUR_ID: &str = "notifier-aaaaaaaaaaaaaaaaaaaaaaaa";
    const PHONE: &str = "sendtargets-phone-aaaaaaaaaaaaaaaa";

    /// Long enough for a packet on a loopback link; short enough that
    /// three of them do not slow the suite.
    const SILENCE: Duration = Duration::from_millis(300);

    fn notice(app_icon: &str, replaces_id: u32) -> Notice {
        Notice {
            app: "Signal".to_string(),
            app_icon: app_icon.to_string(),
            summary: "Camille".to_string(),
            text: "on my way".to_string(),
            expire_timeout: 5000,
            hints: HashMap::new(),
            replaces_id,
        }
    }

    /// A daemon-shaped state with `PHONE` connected over a live link and
    /// paired. Every plugin is loaded, as in the daemon.
    async fn state_with_phone(
        plugins: PluginsConfig,
    ) -> (
        Arc<AppState>,
        Arc<crate::protocol::ConnectionManager>,
        tempfile::TempDir,
    ) {
        let temp = tempfile::TempDir::new().unwrap();
        let mut settings = AppSettings::new_with_data_dir(temp.path().to_path_buf());
        settings.plugins = plugins;
        let state = Arc::new(AppState::new_without_input(settings).unwrap());
        state.initialize().await.unwrap();
        let phone = link_from(&state.connection_manager, OUR_ID, PHONE).await;
        pair(&state, PHONE).await;
        (state, phone.0, temp)
    }

    async fn pair(state: &AppState, device_id: &str) {
        pin_link(&state.connection_manager, device_id).await;
        state
            .pairing_handler
            .paired_handle()
            .write()
            .await
            .insert(device_id.to_string(), jiff::Timestamp::now());
    }

    async fn send(state: &AppState) {
        send_notice(state, notice("", 0)).await;
    }

    /// As the watcher of `state`'s daemon does.
    async fn send_notice(state: &AppState, notice: Notice) {
        let plugin = &state.plugins.sendnotifications;
        plugin.sender().unwrap().send(notice, 7).await;
    }

    /// Read what `device` received, or `None` when nothing arrives.
    async fn arrived(
        device: &crate::protocol::ConnectionManager,
        device_id: &str,
    ) -> Option<String> {
        tokio::time::timeout(SILENCE, device.recv_packet(&device_id.to_string()))
            .await
            .ok()
            .and_then(|result| result.ok())
            .map(|packet| packet.packet_type)
    }

    /// "sendnotifications ... off by default" (README, CHANGELOG). With
    /// the default config a paired, connected phone is sent no desktop
    /// notification; turned on for that phone, it is sent them.
    #[tokio::test]
    async fn a_paired_connected_phone_is_sent_no_desktop_notifications_by_default() {
        let (state, phone, _temp) = state_with_phone(PluginsConfig::default()).await;

        send(&state).await;
        assert_eq!(
            arrived(&phone, PHONE).await,
            None,
            "sendnotifications is off by default: nothing reaches the phone"
        );

        state
            .plugin_switches
            .set(PHONE, PLUGIN_NAME, true)
            .await
            .unwrap();
        send(&state).await;

        let received = phone
            .recv_packet(&PHONE.to_string())
            .await
            .expect("turned on for the phone, the notification reaches it");
        assert_eq!(received.packet_type, "kdeconnect.notification");
        assert_eq!(received.body["ticker"], "Camille: on my way");
    }

    /// The plugin's switch picks the targets. Of two paired phones it is
    /// on for one only: that one is sent to, the other is not attempted —
    /// and so is not logged as a failed send.
    #[tokio::test]
    async fn only_the_paired_phones_the_plugin_is_on_for_are_sent_to() {
        use crate::utils::log_capture::{capture_logs_async, has_event};
        const OTHER: &str = "sendtargets-other-aaaaaaaaaaaaaaaa";
        let (state, off_phone, _temp) = state_with_phone(PluginsConfig::default()).await;
        let (on_phone, _link) = link_from(&state.connection_manager, OUR_ID, OTHER).await;
        pair(&state, OTHER).await;
        state
            .plugin_switches
            .set(OTHER, PLUGIN_NAME, true)
            .await
            .unwrap();

        let lines = capture_logs_async(|| async {
            send(&state).await;
            let received = on_phone
                .recv_packet(&OTHER.to_string())
                .await
                .expect("the phone the plugin is on for is sent to");
            assert_eq!(received.packet_type, "kdeconnect.notification");
            assert_eq!(arrived(&off_phone, PHONE).await, None, "off for this phone");
        })
        .await;

        assert!(
            !has_event(&lines, "sendnotifications_send_failed"),
            "a switch the user set is not a failed send: {lines:?}"
        );
    }

    /// Paired devices only, as before: an unpaired device is not sent to
    /// even where the plugin is on for it.
    #[tokio::test]
    async fn an_unpaired_device_is_never_sent_to() {
        const UNPAIRED: &str = "sendtargets-unpaired-aaaaaaaaaaa";
        let on_everywhere = PluginsConfig {
            enable: vec![PLUGIN_NAME.to_string()],
            disable: Vec::new(),
        };
        let (state, paired_phone, _temp) = state_with_phone(on_everywhere).await;
        let (unpaired, _link) = link_from(&state.connection_manager, OUR_ID, UNPAIRED).await;

        send(&state).await;

        assert_eq!(arrived(&unpaired, UNPAIRED).await, None, "not paired");
        assert_eq!(
            arrived(&paired_phone, PHONE).await,
            Some("kdeconnect.notification".to_string()),
            "the paired phone is sent to"
        );
    }

    const ON: fn() -> PluginsConfig = || PluginsConfig {
        enable: vec![PLUGIN_NAME.to_string()],
        disable: Vec::new(),
    };

    /// The picture goes to the phones that want it, the first time.
    #[tokio::test]
    async fn the_picture_is_offered_once_and_only_where_it_is_wanted() {
        const PLAIN: &str = "sendtargets-plain-aaaaaaaaaaaaaaaa";
        let (state, phone, temp) = state_with_phone(ON()).await;
        let (plain, _link) = link_from(&state.connection_manager, OUR_ID, PLAIN).await;
        pair(&state, PLAIN).await;
        let no_picture = |s: &mut DeviceSettings| s.notify_icon = false;
        state
            .device_settings
            .change(PLAIN, no_picture)
            .await
            .unwrap();

        let file = temp.path().join("icon.png");
        image::RgbaImage::new(48, 48).save(&file).unwrap();
        let file = file.to_str().unwrap();
        send_notice(&state, notice(file, 0)).await;
        let offered = phone.recv_packet(&PHONE.to_string()).await.unwrap();
        // KDE Connect fetches a picture only by its hash.
        let hash = offered.body["payloadHash"].as_str().expect("a hash");
        assert!(hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
        let info = offered.payload_transfer_info.expect("a picture");
        let size = offered
            .payload_size
            .and_then(|s| s.known())
            .expect("a size");
        let got = temp.path().join("got");
        let from_us = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
        PayloadTransfer::new(phone.cert_manager.clone(), OUR_ID.to_string())
            .with_link_peer(Some(from_us))
            .receive_file(&serde_json::from_value(info).unwrap(), size, &got)
            .await
            .unwrap();
        let picture = image::load_from_memory(&std::fs::read(&got).unwrap()).unwrap();
        assert_eq!((picture.width(), picture.height()), (48, 48));
        let without = plain.recv_packet(&PLAIN.to_string()).await.unwrap();
        assert_eq!(without.payload_transfer_info, None);

        // An update is the same picture; one that cannot be read is none.
        for notice in [notice(file, 7), notice("/no/such.png", 0)] {
            send_notice(&state, notice).await;
            let again = phone.recv_packet(&PHONE.to_string()).await.unwrap();
            assert_eq!(again.payload_transfer_info, None);
        }
    }

    /// Pictures that nobody fetches do not use up the ports files need.
    #[tokio::test]
    async fn only_so_many_pictures_wait_at_once() {
        let (state, phone, temp) = state_with_phone(ON()).await;
        let file = temp.path().join("icon.png");
        image::RgbaImage::new(48, 48).save(&file).unwrap();
        let file = file.to_str().unwrap();
        for sent in 0..=PICTURES_AT_ONCE {
            send_notice(&state, notice(file, 0)).await;
            let packet = phone.recv_packet(&PHONE.to_string()).await.unwrap();
            let offered = packet.payload_transfer_info.is_some();
            assert_eq!(offered, sent < PICTURES_AT_ONCE, "{sent}");
        }
    }

    /// The daemon's own plugin goes by the daemon's settings, and sends
    /// nothing while they cannot be read: one may say not to.
    #[tokio::test]
    async fn a_device_is_sent_only_what_its_settings_allow() {
        let (state, phone, temp) = state_with_phone(ON()).await;
        let set = |s: &mut DeviceSettings| s.notify_lasting_only = true;
        state.device_settings.change(PHONE, set).await.unwrap();
        send(&state).await;
        assert_eq!(arrived(&phone, PHONE).await, None);
        state
            .device_settings
            .change(PHONE, |s| *s = DeviceSettings::default())
            .await
            .unwrap();
        send(&state).await;
        assert!(arrived(&phone, PHONE).await.is_some());

        let broken = temp.path().join("broken.json");
        std::fs::write(&broken, "{").unwrap();
        let sender = Sender {
            device_settings: Arc::new(DeviceSettingsStore::new(broken)),
            ..state.plugins.sendnotifications.sender().unwrap()
        };
        sender.send(notice("", 0), 7).await;
        assert_eq!(arrived(&phone, PHONE).await, None);
    }
}
