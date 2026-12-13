//! What becomes of the popups: one the user closes on the desktop is
//! cleared on the phone.
//!
//! Single Responsibility: follow the notification server's signals about our
//! popups. The user's presses and replies go on to `answer`; a
//! `NotificationClosed` becomes a dismissal on the phone.
//!
//! The freedesktop notification server emits `NotificationClosed` with
//! the popup's id and why it closed: 1 expired, 2 dismissed by the user,
//! 3 closed by a `CloseNotification` call. Only reason 2 is acted on.
//! Reason 3 is what we cause when the phone clears a notification, so
//! ignoring it keeps the two directions from echoing each other.
//!
//! The popup ids belong to the notification server that handed them
//! out. When that server is replaced (swaync restarted), every id we
//! hold is forgotten, so a new popup that happens to reuse an old id
//! never cancels a phone notification the user did not touch. Only a
//! signal whose sender is the server running now is believed.
//!
//! The ids are kept with the server that handed them out (`server_key`:
//! the bus's GUID and the server's unique name, which the bus never hands
//! out twice). When a watch starts, after a daemon restart or after a
//! watch ended, the ids are used again only if that same server still
//! owns the name; until then nothing uses them.
//!
//! The popups are posted on the watch's own bus connection: some servers
//! (dunst) send these signals only to the client that posted the popup.
//!
//! A server closes a popup when one of its buttons is pressed, and some give
//! that reason 2 as well. It is no dismissal (`was_just_pressed`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt};
use tracing::{debug, info, warn};
use zbus::message::Type;

use super::{NotificationEntry, NotificationPlugin, PLUGIN_NAME};
use crate::protocol::types::Packet;

/// `NotificationClosed` reason: dismissed by the user.
const REASON_DISMISSED: u32 = 2;

/// The first wait before the watch tries the session bus again.
const BACKOFF_START: Duration = Duration::from_millis(500);
/// The longest wait between tries.
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// A watch that ran at least this long was healthy: the next wait starts
/// again from `BACKOFF_START`.
const HEALTHY_RUN: Duration = Duration::from_secs(5);

/// The packet that tells the phone to clear one of its notifications.
///
/// kdeconnect-kde's dismissRequested builds exactly this:
/// `np.set<QString>(QStringLiteral("cancel"), internalId)`
/// (plugins/notifications/notificationsplugin.cpp:142-143). The phone
/// reads it back with `np.getString("cancel")` and clears its own
/// notification (kdeconnect-android
/// .../plugins/notifications/NotificationsPlugin.kt:528-533).
///
/// The id goes out exactly as the phone gave it. No `request` field:
/// Android's handler tests `getBoolean("request")` before
/// `has("cancel")` (NotificationsPlugin.kt:522-533), so sending both
/// would take the resend branch and the dismissal would be ignored.
pub fn dismiss_request_packet(notification_id: &str) -> Packet {
    Packet::new(
        "kdeconnect.notification.request".to_string(),
        serde_json::json!({ "cancel": notification_id }),
    )
}

/// The wait before the next try. `pending` is the wait the last failure
/// earned; `ran_for` is how long the last watch read signals (`None`
/// when it never got that far). A watch that ran for `HEALTHY_RUN` was
/// healthy, and the wait starts over.
fn retry_wait(pending: Duration, ran_for: Option<Duration>) -> Duration {
    if ran_for.is_some_and(|ran| ran >= HEALTHY_RUN) {
        BACKOFF_START
    } else {
        pending
    }
}

/// The wait the next failure earns after waiting `wait`: doubled, up to
/// `BACKOFF_MAX`.
fn grown(wait: Duration) -> Duration {
    (wait * 2).min(BACKOFF_MAX)
}

/// The D-Bus name the notification server owns.
const SERVER_NAME: &str = "org.freedesktop.Notifications";
/// The sender of every message the bus itself sends.
const BUS_NAME: &str = "org.freedesktop.DBus";

/// Act on one message the watch received, in the order the bus sent
/// them. `owner` is the unique name of the notification server running
/// now, kept up to date here.
///
/// - `NameOwnerChanged` for the server's name, from the bus: the server
///   changed. Its popup ids are forgotten when there was one before (a
///   server starting where none ran had no ids to forget).
/// - `NotificationClosed` from the server running now: handled. From
///   anyone else (a directed signal from another client, a server that
///   is gone) it is ignored.
async fn dispatch(
    plugin: &NotificationPlugin,
    bus_guid: &str,
    owner: &mut Option<String>,
    message: &zbus::Message,
) {
    let header = message.header();
    let sender = header.sender().map(|name| name.as_str().to_string());
    let interface = header.interface().map(|name| name.as_str().to_string());
    let member = header.member().map(|name| name.as_str().to_string());
    match (interface.as_deref(), member.as_deref()) {
        (Some(BUS_NAME), Some("NameOwnerChanged")) if sender.as_deref() == Some(BUS_NAME) => {
            let Ok((name, old_owner, new_owner)) =
                message.body().deserialize::<(String, String, String)>()
            else {
                return;
            };
            if name != SERVER_NAME {
                return;
            }
            *owner = Some(new_owner).filter(|owner| !owner.is_empty());
            let server = owner.as_deref().map(|owner| server_key(bus_guid, owner));
            if !old_owner.is_empty() {
                plugin.popup_server_replaced(server.as_deref());
                info!(
                    event = "notification_server_changed",
                    "The notification server changed; forgetting its popup ids"
                );
            } else {
                plugin.popup_server_appeared(server.as_deref());
            }
        }
        (Some(SERVER_NAME), Some("NotificationClosed")) => {
            if owner.is_none() || sender != *owner {
                debug!(
                    event = "desktop_close_from_another_sender",
                    "Ignoring a notification-closed signal not sent by the notification server"
                );
                return;
            }
            match message.body().deserialize::<(u32, u32)>() {
                Ok((popup_id, reason)) => plugin.on_desktop_closed(popup_id, reason).await,
                Err(_) => debug!(
                    event = "desktop_close_read_failed",
                    "A notification-closed signal did not carry an id and a reason"
                ),
            }
        }
        (Some(SERVER_NAME), Some("ActionInvoked")) if owner.is_some() && sender == *owner => {
            if let Ok((popup_id, button)) = message.body().deserialize::<(u32, String)>() {
                plugin.on_popup_pressed(popup_id, &button).await;
            }
        }
        (Some(SERVER_NAME), Some("NotificationReplied")) if owner.is_some() && sender == *owner => {
            if let Ok((popup_id, text)) = message.body().deserialize::<(u32, String)>() {
                plugin.on_popup_replied(popup_id, &text).await;
            }
        }
        _ => {}
    }
}

impl NotificationPlugin {
    /// The (device, notification id) a `NotificationClosed` signal
    /// dismisses on the phone: only for reason 2, and only for a popup
    /// we posted.
    pub(super) fn desktop_closed_target(
        &self,
        popup_id: u32,
        reason: u32,
    ) -> Option<(String, String)> {
        if reason != REASON_DISMISSED || self.was_just_pressed(popup_id) {
            return None;
        }
        self.shown.find_popup(popup_id)
    }

    /// The user dismissed one of our popups: tell the phone, then forget
    /// the notification here.
    ///
    /// A dismissal that cannot be delivered (the phone is not connected,
    /// or the send fails) leaves the notification where it is: the phone
    /// still holds it and re-sends it, and the re-send must suppress
    /// itself rather than post a popup the user already closed.
    pub(super) async fn on_desktop_closed(&self, popup_id: u32, reason: u32) {
        let target = self.desktop_closed_target(popup_id, reason);
        // It is not there any more, whatever took it away.
        self.popup_gone(popup_id);
        let Some((device_id, notification_id)) = target else {
            return;
        };
        // The phone would not let go of it.
        let stays = |note: NotificationEntry| !note.is_clearable;
        if self.entry(&device_id, &notification_id).is_some_and(stays) {
            return;
        }
        if !self.deliver_dismiss(&device_id, &notification_id).await {
            info!(
                device_id = %device_id,
                event = "notification_desktop_dismiss_not_delivered",
                "The desktop dismissal could not reach the device; the notification is kept"
            );
            return;
        }
        // The popup is already gone from the desktop: dismiss() forgets
        // the notification and tells API subscribers, as the API's own
        // dismissal does.
        self.dismiss(&device_id, &notification_id);
        info!(
            device_id = %device_id,
            event = "notification_dismissed_on_desktop",
            "Notification dismissed on the desktop"
        );
    }

    /// Whether the dismissal reached the phone. It does not while the
    /// plugin is turned off for the device: nothing of a plugin that is
    /// off is sent to it.
    pub(super) async fn deliver_dismiss(&self, device_id: &str, notification_id: &str) -> bool {
        let Some(connection_manager) = &self.connection_manager else {
            return false;
        };
        let device = device_id.to_string();
        if !connection_manager.is_connected(&device).await {
            return false;
        }
        // Nothing is attempted, so this is not a failed send: no line.
        if !connection_manager.plugin_enabled(PLUGIN_NAME, &device) {
            return false;
        }
        match connection_manager
            .send_packet_from(
                PLUGIN_NAME,
                &device,
                &dismiss_request_packet(notification_id),
            )
            .await
        {
            Ok(()) => true,
            Err(error) => {
                warn!(
                    error = %error,
                    device_id = %device_id,
                    event = "notification_dismiss_send_failed",
                    "Failed to tell the device about the desktop dismissal"
                );
                false
            }
        }
    }

    /// Start watching the notification server for dismissals. Called
    /// only from `bootstrap.rs` (production wiring): a plugin built in a
    /// test never touches the session bus. Without desktop popups there
    /// is nothing to watch. A second call does nothing.
    pub fn enable_session_backend(self: &Arc<Self>) {
        if !self.show_desktop
            || self
                .desktop_watch_started
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            warn!(
                event = "desktop_close_watch_no_runtime",
                "No tokio runtime in scope; desktop dismissals are not watched"
            );
            return;
        }
        tokio::spawn(watch_supervisor(self.clone()));
    }
}

/// Keep the dismissal watch running: when the session bus is missing or
/// the watch ends, try again after a wait that grows to `BACKOFF_MAX`.
///
/// When a watch ends its popup ids are held back, and the next watch
/// uses them again only if the same server still owns the name: the
/// server may have changed while nobody was watching.
async fn watch_supervisor(plugin: Arc<NotificationPlugin>) {
    let mut pending = BACKOFF_START;
    loop {
        let ran_for = match zbus::Connection::session().await {
            Ok(connection) => watch_once(&plugin, &connection).await,
            Err(error) => {
                debug!(
                    error = %error,
                    event = "desktop_close_watch_unavailable",
                    "No session bus to watch desktop dismissals"
                );
                None
            }
        };
        *plugin.bus.lock().unwrap_or_else(|e| e.into_inner()) = None;
        plugin.suspend_popups();
        let wait = retry_wait(pending, ran_for);
        pending = grown(wait);
        // A watch that ran and ended is news; a host with no session bus
        // retrying every 30 s is not.
        if ran_for.is_some() {
            warn!(
                wait_ms = wait.as_millis() as u64,
                event = "desktop_close_watch_retry",
                "The desktop dismissal watch stopped; trying again"
            );
        } else {
            debug!(
                wait_ms = wait.as_millis() as u64,
                event = "desktop_close_watch_retry",
                "The desktop dismissal watch could not start; trying again"
            );
        }
        tokio::time::sleep(wait).await;
    }
}

/// One run of the watch on one bus connection. Returns how long it read
/// signals, or `None` when it could not start.
///
/// One stream carries both signals, so they are handled in the order the
/// bus sent them: a server change is never handled after a close the new
/// server sent, or before one the old server sent.
pub(super) async fn watch_once(
    plugin: &NotificationPlugin,
    connection: &zbus::Connection,
) -> Option<Duration> {
    let rules = [
        zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(SERVER_NAME)
            .interface(SERVER_NAME)
            .path("/org/freedesktop/Notifications")
            .build(),
        zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BUS_NAME)
            .interface(BUS_NAME)
            .member("NameOwnerChanged")
            .arg(0, SERVER_NAME)
            .build(),
    ];
    let bus = match zbus::fdo::DBusProxy::new(connection).await {
        Ok(bus) => bus,
        Err(error) => {
            warn!(error = %error, event = "desktop_close_watch_unavailable", "No D-Bus proxy");
            return None;
        }
    };
    for rule in rules {
        let added = match rule {
            Ok(rule) => bus.add_match_rule(rule).await,
            Err(error) => Err(error.into()),
        };
        if let Err(error) = added {
            warn!(
                error = %error,
                event = "desktop_close_watch_unavailable",
                "Cannot subscribe to the desktop dismissal signals"
            );
            return None;
        }
    }
    let mut messages = zbus::MessageStream::from(connection);
    // The stream is read while the owner is asked for: left unread, its
    // queue (64 messages) could fill with signals ahead of the reply, and
    // the connection would stop reading the reply. What arrives meanwhile
    // is handled, in order, once the owner is known.
    let owner_query = async {
        match zbus::names::BusName::try_from(SERVER_NAME) {
            Ok(name) => bus
                .get_name_owner(name)
                .await
                .ok()
                .map(|owner| owner.as_str().to_string()),
            Err(_) => None,
        }
    };
    tokio::pin!(owner_query);
    let mut early = Vec::new();
    let mut owner = loop {
        tokio::select! {
            owner = &mut owner_query => break owner,
            message = messages.next() => match message {
                Some(Ok(message)) => early.push(message),
                Some(Err(_)) => {}
                None => return None,
            },
        }
    };
    let bus_guid = connection.server_guid().to_string();
    // Ids held now (restored from the saved file, or kept from a watch
    // that ended) are kept only if they came from the server that owns
    // the name now, and no owner change came while we asked.
    plugin.verify_popup_server(server_to_confirm(&bus_guid, owner.as_deref(), &early).as_deref());
    *plugin.bus.lock().unwrap_or_else(|e| e.into_inner()) = Some(connection.clone());
    info!(
        event = "desktop_close_watch_started",
        "Watching for desktop notification dismissals"
    );
    let started = Instant::now();
    let signals = futures::stream::iter(early)
        .chain(messages.filter_map(|message| async { message.ok() }))
        .filter(|message| std::future::ready(message.message_type() == Type::Signal));
    let (read, mut signals) = read_ahead(signals);
    let handle = async {
        while let Some(message) = signals.recv().await {
            dispatch(plugin, &bus_guid, &mut owner, &message).await;
        }
    };
    tokio::join!(read, handle);
    Some(started.elapsed())
}

/// The most signals that wait while one is handled.
const MAX_WAITING: usize = 1024;

/// What arrives, read on while one of it is handled. Popups are posted on
/// this connection too: their answers come through the same queue, and must
/// not wait until a slow phone has taken a reply.
///
/// Ends when too much waits: the watch then starts again.
fn read_ahead<T>(
    arriving: impl Stream<Item = T>,
) -> (
    impl std::future::Future<Output = ()>,
    tokio::sync::mpsc::Receiver<T>,
) {
    let (tell, told) = tokio::sync::mpsc::channel(MAX_WAITING);
    let read = async move {
        tokio::pin!(arriving);
        while let Some(one) = arriving.next().await {
            if tell.try_send(one).is_err() {
                warn!(
                    event = "desktop_close_watch_behind",
                    "Too many desktop signals are waiting; starting over"
                );
                break;
            }
        }
    };
    (read, told)
}

/// The server the watch confirms at start: the queried owner, unless an
/// owner change was buffered while it asked (then the buffered closes may
/// come from another server, so nothing is confirmed).
fn server_to_confirm(
    bus_guid: &str,
    owner: Option<&str>,
    early: &[zbus::Message],
) -> Option<String> {
    if early.iter().any(changes_the_server) {
        return None;
    }
    owner.map(|owner| server_key(bus_guid, owner))
}

/// Whether a message is the bus announcing a new owner of the
/// notification name.
fn changes_the_server(message: &zbus::Message) -> bool {
    let header = message.header();
    let from_bus = header.sender().map(|name| name.as_str()) == Some(BUS_NAME);
    let is_change = header.interface().map(|name| name.as_str()) == Some(BUS_NAME)
        && header.member().map(|name| name.as_str()) == Some("NameOwnerChanged");
    from_bus
        && is_change
        && message
            .body()
            .deserialize::<(String, String, String)>()
            .is_ok_and(|(name, _, _)| name == SERVER_NAME)
}

/// What names one notification server: the bus it runs on (its GUID, new
/// for every bus daemon) and its unique name there (never reused while
/// that bus runs).
fn server_key(bus_guid: &str, owner: &str) -> String {
    format!("{bus_guid} {owner}")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::super::content_signature;
    use super::super::DesktopAction;
    use super::*;
    use crate::plugins::events::PluginEventBroadcaster;
    use crate::plugins::Plugin;

    const DEV: &str = "devabcdef0123456789abcdef0123aaaa";
    const NOTIF_ID: &str = "0|com.signal|1|null|10203";
    /// The test bus's GUID.
    const GUID: &str = "0123456789abcdef0123456789abcdef";
    /// The notification server that posted the popups, on the test bus.
    const SERVER: &str = "0123456789abcdef0123456789abcdef :1.20";

    fn make_plugin() -> NotificationPlugin {
        NotificationPlugin::new_without_desktop(Arc::new(PluginEventBroadcaster::new(16, "plugin")))
    }

    /// A phone notification, shown as popup `popup_id`.
    async fn shown(plugin: &NotificationPlugin, device_id: &str, popup_id: u32) {
        plugin
            .handle_packet(
                device_id,
                Packet::new(
                    "kdeconnect.notification".to_string(),
                    serde_json::json!({
                        "id": NOTIF_ID, "appName": "Signal", "title": "Alice", "text": "hi",
                    }),
                ),
            )
            .await
            .expect("the notification packet is handled");
        plugin.dedupe_record_shown(
            device_id,
            NOTIF_ID,
            popup_id,
            content_signature("Signal", "Alice", "hi"),
        );
    }

    /// Only reason 2 on a popup we posted names a phone notification.
    #[tokio::test]
    async fn test_signals_are_read_while_one_is_handled_and_keep_their_order() {
        let free = tokio::sync::Semaphore::new(0);
        let arriving = futures::stream::iter(0..200).inspect(|n| {
            if *n == 199 {
                free.add_permits(1);
            }
        });
        let mut handled = Vec::new();
        let (read, mut arrived) = read_ahead(arriving);
        let handle = async {
            while let Some(n) = arrived.recv().await {
                let _permit = free.acquire().await.expect("open");
                handled.push(n);
            }
        };
        let limit = Duration::from_secs(10);
        let both = async { tokio::join!(read, handle) };
        let done = tokio::time::timeout(limit, both).await;
        done.expect("all are read");
        assert_eq!(handled, (0..200).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn test_reading_ends_when_too_many_signals_wait() {
        let (read, mut arrived) = read_ahead(futures::stream::repeat(1));
        let limit = Duration::from_secs(10);
        tokio::time::timeout(limit, read).await.expect("ends");
        let mut waiting = 0;
        while arrived.recv().await.is_some() {
            waiting += 1;
        }
        assert_eq!(waiting, MAX_WAITING);
    }

    #[tokio::test]
    async fn test_only_a_user_dismissal_of_our_popup_has_a_target() {
        let plugin = make_plugin();
        shown(&plugin, DEV, 7).await;
        let target = Some((DEV.to_string(), NOTIF_ID.to_string()));

        assert_eq!(
            plugin.desktop_closed_target(7, 2),
            target,
            "dismissed by the user"
        );
        assert_eq!(plugin.desktop_closed_target(7, 1), None, "expired");
        assert_eq!(
            plugin.desktop_closed_target(7, 3),
            None,
            "closed by our own call"
        );
        assert_eq!(plugin.desktop_closed_target(99, 2), None, "not our popup");
        assert_eq!(plugin.desktop_closed_target(0, 2), None, "id 0 is no popup");

        // A notification tracked but never shown holds popup id 0; id 0
        // still names nothing.
        plugin.dedupe_track(DEV, "never-shown", content_signature("a", "b", "c"));
        assert_eq!(plugin.desktop_closed_target(0, 2), None, "id 0 is no popup");
    }

    /// A popup shown before the phone disconnected is still on screen;
    /// the shadow still knows it.
    #[tokio::test]
    async fn test_a_popup_shown_before_a_disconnect_still_has_a_target() {
        let plugin = make_plugin();
        shown(&plugin, DEV, 7).await;
        plugin.on_disconnected(DEV).await;
        assert_eq!(plugin.dedupe_size(), 0, "the popup is in the shadow only");
        assert_eq!(
            plugin.desktop_closed_target(7, 2),
            Some((DEV.to_string(), NOTIF_ID.to_string()))
        );
    }

    /// After a notification-server change, an old id names nothing: the
    /// new server's popup with that number is not ours. The phone's
    /// cancel finds no popup to close either. What was on screen is kept
    /// as after a restart: an unchanged re-send still shows nothing.
    #[tokio::test]
    async fn test_a_server_change_forgets_every_popup_id() {
        let plugin = make_plugin();
        // One popup shown before the phone dropped (the shadow), one
        // after it came back (the live map).
        shown(&plugin, "devabcdef0123456789abcdef0123bbbb", 5).await;
        plugin
            .on_disconnected("devabcdef0123456789abcdef0123bbbb")
            .await;
        shown(&plugin, DEV, 7).await;
        plugin.shown.forget_popups();
        assert_eq!(plugin.desktop_closed_target(5, 2), None);
        assert_eq!(plugin.desktop_closed_target(7, 2), None);
        let same = content_signature("Signal", "Alice", "hi");
        assert_eq!(
            plugin.dedupe_track(DEV, NOTIF_ID, same),
            DesktopAction::Suppress
        );
        assert_eq!(
            plugin.dedupe_track("devabcdef0123456789abcdef0123bbbb", NOTIF_ID, same),
            DesktopAction::Suppress
        );
        assert_eq!(
            plugin.dedupe_take(DEV, NOTIF_ID),
            Some(0),
            "no popup to close"
        );
    }

    /// The phone cannot be told (no connection here): the notification
    /// stays, so the phone's re-send does not post it again.
    #[tokio::test]
    async fn test_an_undelivered_dismissal_keeps_the_notification() {
        let plugin = make_plugin();
        shown(&plugin, DEV, 7).await;
        plugin.on_desktop_closed(7, 2).await;
        assert_eq!(plugin.get_history(Some(DEV), 10).len(), 1);
        assert_eq!(
            plugin.dedupe_track(DEV, NOTIF_ID, content_signature("Signal", "Alice", "hi")),
            DesktopAction::Suppress,
            "the phone's re-send shows nothing"
        );
    }

    /// The ids were forgotten while the server was answering: the id it
    /// handed back may be the old server's, so it names nothing, and the
    /// popup still counts as on screen.
    #[tokio::test]
    async fn test_an_id_answered_across_a_forget_names_nothing() {
        let plugin = make_plugin();
        let signature = content_signature("Signal", "Alice", "hi");
        assert_eq!(
            plugin.dedupe_track(DEV, NOTIF_ID, signature),
            DesktopAction::Post
        );
        let epoch = plugin.shown.epoch();
        plugin.shown.forget_popups();
        plugin
            .shown
            .record_shown_since(DEV, NOTIF_ID, 7, signature, epoch);
        assert_eq!(plugin.desktop_closed_target(7, 2), None);
        assert_eq!(
            plugin.dedupe_track(DEV, NOTIF_ID, signature),
            DesktopAction::Suppress
        );
    }

    /// The phone is connected: it is told, and the notification is
    /// forgotten here.
    #[tokio::test]
    async fn test_a_delivered_dismissal_clears_the_notification() {
        let device_id = "0123456789abcdef0123456789abcdef";
        let (cm, phone, _certs) = crate::utils::test_support::live_link_pair(
            "notif-daemon-aaaaaaaaaaaaaaaaaaa",
            device_id,
        )
        .await;
        let mut plugin = make_plugin();
        plugin.connection_manager = Some(cm);
        shown(&plugin, device_id, 7).await;

        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            plugin.on_desktop_closed(7, 2).await;
        })
        .await;

        assert!(
            crate::utils::log_capture::has_event(&lines, "notification_dismissed_on_desktop"),
            "{lines:?}"
        );
        assert!(plugin.get_history(Some(device_id), 10).is_empty());
        assert_eq!(plugin.dedupe_size(), 0);
        assert_eq!(plugin.desktop_closed_target(7, 2), None);
        // The far end of the link (the phone) received the dismissal.
        let packet = phone
            .recv_packet(&device_id.to_string())
            .await
            .expect("the phone receives a packet");
        assert_eq!(packet.packet_type, "kdeconnect.notification.request");
        assert_eq!(packet.body, serde_json::json!({ "cancel": NOTIF_ID }));
    }

    /// The plugin turned off for the phone: the dismissal is not
    /// delivered. The phone is not told and nothing is logged as a failed
    /// send; the notification is kept, as for any phone that cannot be
    /// reached. Turned on again, the next dismissal is delivered.
    #[tokio::test]
    async fn test_a_dismissal_is_not_delivered_while_the_plugin_is_off_for_the_phone() {
        use crate::config::settings::PluginsConfig;
        use crate::plugins::PluginSwitches;
        use crate::utils::log_capture::{capture_logs_async, has_event};
        let device_id = "0123456789abcdef0123456789abcdef";
        let (cm, phone, _certs) = crate::utils::test_support::live_link_pair(
            "notif-daemon-aaaaaaaaaaaaaaaaaaa",
            device_id,
        )
        .await;
        // The daemon's index: this plugin alone sends the dismissal's
        // packet type.
        let switches = Arc::new(PluginSwitches::new(&PluginsConfig::default(), None));
        switches.register_outgoing(
            PLUGIN_NAME,
            &[
                "kdeconnect.notification.request".to_string(),
                "kdeconnect.notification.reply".to_string(),
            ],
        );
        switches
            .set(device_id, PLUGIN_NAME, false)
            .await
            .expect("Value expected to be present");
        cm.set_plugin_switches(switches.clone());
        let mut plugin = make_plugin();
        plugin.connection_manager = Some(cm);
        shown(&plugin, device_id, 7).await;

        let lines = capture_logs_async(|| async {
            plugin.on_desktop_closed(7, 2).await;
        })
        .await;

        assert!(
            !has_event(&lines, "notification_dismiss_send_failed"),
            "a switch the user set is not a failed send: {lines:?}"
        );
        assert_eq!(plugin.get_history(Some(device_id), 10).len(), 1, "kept");
        assert!(
            tokio::time::timeout(
                Duration::from_millis(300),
                phone.recv_packet(&device_id.to_string()),
            )
            .await
            .is_err(),
            "the phone is not told"
        );

        switches
            .set(device_id, PLUGIN_NAME, true)
            .await
            .expect("Value expected to be present");
        // A popup of it that is closed now.
        let signature = content_signature("Signal", "Alice", "hi");
        plugin.dedupe_record_shown(device_id, NOTIF_ID, 8, signature);
        plugin.on_desktop_closed(8, 2).await;
        let packet = phone
            .recv_packet(&device_id.to_string())
            .await
            .expect("turned on for the phone, the dismissal is delivered");
        assert_eq!(packet.body, serde_json::json!({ "cancel": NOTIF_ID }));
        assert!(plugin.get_history(Some(device_id), 10).is_empty());
    }

    /// The dismissal is the packet the phone understands: a `cancel`
    /// string and no `request` field.
    #[test]
    fn test_the_dismissal_packet_carries_only_the_cancel_id() {
        let packet = dismiss_request_packet(NOTIF_ID);
        assert_eq!(packet.packet_type, "kdeconnect.notification.request");
        assert_eq!(packet.body, serde_json::json!({ "cancel": NOTIF_ID }));
    }

    #[test]
    fn test_the_retry_wait_doubles_to_a_cap_and_resets_after_a_healthy_run() {
        let short = Some(Duration::from_millis(10));
        // The first failure waits BACKOFF_START, then each doubles.
        assert_eq!(retry_wait(BACKOFF_START, None), BACKOFF_START);
        assert_eq!(grown(BACKOFF_START), BACKOFF_START * 2);
        assert_eq!(grown(Duration::from_secs(20)), BACKOFF_MAX);
        assert_eq!(grown(BACKOFF_MAX), BACKOFF_MAX);
        // A short run, or one that never read a signal however long its
        // setup took, keeps the grown wait.
        assert_eq!(retry_wait(BACKOFF_MAX, short), BACKOFF_MAX);
        assert_eq!(retry_wait(BACKOFF_MAX, None), BACKOFF_MAX);
        // A healthy run starts over.
        assert_eq!(retry_wait(BACKOFF_MAX, Some(HEALTHY_RUN)), BACKOFF_START);
    }

    fn name_owner_changed(sender: &str, old: &str, new: &str) -> zbus::Message {
        zbus::Message::signal("/org/freedesktop/DBus", BUS_NAME, "NameOwnerChanged")
            .sender(sender)
            .build(&(SERVER_NAME, old, new))
            .expect("a NameOwnerChanged message")
    }

    fn notification_closed(sender: &str, popup_id: u32, reason: u32) -> zbus::Message {
        zbus::Message::signal(
            "/org/freedesktop/Notifications",
            SERVER_NAME,
            "NotificationClosed",
        )
        .sender(sender)
        .build(&(popup_id, reason))
        .expect("a NotificationClosed message")
    }

    /// The bus says the server was replaced: its ids are forgotten and
    /// the new owner is the one believed from now on.
    #[tokio::test]
    async fn test_a_server_replaced_on_the_bus_forgets_the_popup_ids() {
        let plugin = make_plugin();
        shown(&plugin, DEV, 7).await;
        let mut owner = Some(":1.20".to_string());
        dispatch(
            &plugin,
            GUID,
            &mut owner,
            &name_owner_changed(BUS_NAME, ":1.20", ":1.99"),
        )
        .await;
        assert_eq!(owner.as_deref(), Some(":1.99"));
        assert_eq!(plugin.desktop_closed_target(7, 2), None);
    }

    /// A server starting where none ran had no ids: nothing is forgotten.
    /// Nor does anyone but the bus get to say the server changed.
    #[tokio::test]
    async fn test_a_server_start_or_a_forged_change_forgets_nothing() {
        let plugin = make_plugin();
        shown(&plugin, DEV, 7).await;
        let mut owner = None;
        dispatch(
            &plugin,
            GUID,
            &mut owner,
            &name_owner_changed(BUS_NAME, "", ":1.99"),
        )
        .await;
        assert_eq!(owner.as_deref(), Some(":1.99"));
        dispatch(
            &plugin,
            GUID,
            &mut owner,
            &name_owner_changed(":1.5", ":1.99", ":1.6"),
        )
        .await;
        assert_eq!(owner.as_deref(), Some(":1.99"));
        assert!(plugin.desktop_closed_target(7, 2).is_some());
    }

    /// Only the server running now may say a popup closed.
    #[tokio::test]
    async fn test_only_the_running_server_may_close_a_popup() {
        let plugin = make_plugin();
        shown(&plugin, DEV, 7).await;
        let handled = |lines: &[String]| {
            crate::utils::log_capture::has_event(
                lines,
                "notification_desktop_dismiss_not_delivered",
            )
        };

        let mut owner = Some(":1.20".to_string());
        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            dispatch(
                &plugin,
                GUID,
                &mut owner,
                &notification_closed(":1.5", 7, 2),
            )
            .await;
        })
        .await;
        assert!(!handled(&lines), "another client: ignored: {lines:?}");

        let mut none = None;
        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            dispatch(
                &plugin,
                GUID,
                &mut none,
                &notification_closed(":1.20", 7, 2),
            )
            .await;
        })
        .await;
        assert!(!handled(&lines), "no server known: ignored: {lines:?}");

        let lines = crate::utils::log_capture::capture_logs_async(|| async {
            dispatch(
                &plugin,
                GUID,
                &mut owner,
                &notification_closed(":1.20", 7, 2),
            )
            .await;
        })
        .await;
        assert!(handled(&lines), "the running server: handled: {lines:?}");
    }

    /// A plugin built the way the tests and `AppState::new` build it
    /// does not watch the session bus: only `enable_session_backend`
    /// starts the watch, and only `bootstrap.rs` calls it.
    #[test]
    fn test_a_new_plugin_does_not_watch_the_session_bus() {
        let plugin = NotificationPlugin::new(Arc::new(PluginEventBroadcaster::new(16, "plugin")));
        assert!(!plugin
            .desktop_watch_started
            .load(std::sync::atomic::Ordering::SeqCst));
    }

    /// Without desktop popups there is nothing to watch.
    #[tokio::test]
    async fn test_no_watch_without_desktop_popups() {
        let plugin = Arc::new(make_plugin());
        plugin.enable_session_backend();
        assert!(!plugin
            .desktop_watch_started
            .load(std::sync::atomic::Ordering::SeqCst));
    }

    /// A plugin that keeps its memory in `path`, as after a daemon start.
    fn plugin_at(path: &std::path::Path) -> NotificationPlugin {
        make_plugin().with_shown_memory(Some(path.to_path_buf()))
    }

    fn key() -> Option<(String, String)> {
        Some((DEV.to_string(), NOTIF_ID.to_string()))
    }

    /// The daemon restarted; the notification server did not. A popup
    /// the old process posted can still be dismissed, once the watch has
    /// checked that the same server owns the name.
    #[tokio::test]
    async fn test_a_restart_under_the_same_server_keeps_a_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shown.json");
        let before = plugin_at(&path);
        before.verify_popup_server(Some(SERVER));
        shown(&before, DEV, 7).await;
        drop(before);

        let after = plugin_at(&path);
        assert_eq!(
            after.desktop_closed_target(7, 2),
            None,
            "not before the owner is checked"
        );
        after.verify_popup_server(Some(SERVER));
        assert_eq!(after.desktop_closed_target(7, 2), key());
    }

    /// Another server owns the name after the restart: the saved ids are
    /// its predecessor's, and name nothing. The popup still counts as
    /// shown.
    #[tokio::test]
    async fn test_a_restart_under_another_server_has_no_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shown.json");
        let before = plugin_at(&path);
        before.verify_popup_server(Some(SERVER));
        shown(&before, DEV, 7).await;
        drop(before);

        let after = plugin_at(&path);
        let other = "0123456789abcdef0123456789abcdef :1.99";
        after.verify_popup_server(Some(other));
        assert_eq!(after.desktop_closed_target(7, 2), None);
        // A later watch restart under that server finds nothing to take
        // back either.
        after.suspend_popups();
        after.verify_popup_server(Some(other));
        assert_eq!(
            after.desktop_closed_target(7, 2),
            None,
            "a forgotten id stays forgotten"
        );
        assert_eq!(
            after.dedupe_track(DEV, NOTIF_ID, content_signature("Signal", "Alice", "hi")),
            DesktopAction::Suppress
        );
    }

    /// The old process never learned the server: nothing was saved to
    /// compare, so the ids are not used.
    #[tokio::test]
    async fn test_a_restart_with_no_saved_server_has_no_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shown.json");
        let before = plugin_at(&path);
        shown(&before, DEV, 7).await;
        drop(before);

        let after = plugin_at(&path);
        // No server runs either: nothing saved and nothing running are
        // not the same server.
        after.verify_popup_server(None);
        assert_eq!(after.desktop_closed_target(7, 2), None);
        after.verify_popup_server(Some(SERVER));
        assert_eq!(after.desktop_closed_target(7, 2), None);
    }

    /// The watch ended and started again on the same bus, with the same
    /// server: the ids are kept; while no watch runs, they name nothing.
    #[tokio::test]
    async fn test_a_watch_restart_under_the_same_server_keeps_a_target() {
        let plugin = make_plugin();
        plugin.verify_popup_server(Some(SERVER));
        shown(&plugin, DEV, 7).await;
        plugin.suspend_popups();
        assert_eq!(plugin.desktop_closed_target(7, 2), None);
        plugin.verify_popup_server(Some(SERVER));
        assert_eq!(plugin.desktop_closed_target(7, 2), key());
    }

    /// A server that took the free name is the one the next restart
    /// compares against.
    #[tokio::test]
    async fn test_a_server_that_appears_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shown.json");
        let before = plugin_at(&path);
        let mut owner = None;
        dispatch(
            &before,
            GUID,
            &mut owner,
            &name_owner_changed(BUS_NAME, "", ":1.20"),
        )
        .await;
        shown(&before, DEV, 7).await;
        drop(before);

        let after = plugin_at(&path);
        after.verify_popup_server(Some(SERVER));
        assert_eq!(after.desktop_closed_target(7, 2), key());
    }

    /// A replacing server is the one the next restart compares against.
    #[tokio::test]
    async fn test_a_replacing_server_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shown.json");
        let before = plugin_at(&path);
        before.verify_popup_server(Some("0123456789abcdef0123456789abcdef :1.5"));
        let mut owner = Some(":1.5".to_string());
        dispatch(
            &before,
            GUID,
            &mut owner,
            &name_owner_changed(BUS_NAME, ":1.5", ":1.20"),
        )
        .await;
        shown(&before, DEV, 7).await;
        drop(before);

        let after = plugin_at(&path);
        after.verify_popup_server(Some(SERVER));
        assert_eq!(after.desktop_closed_target(7, 2), key());
    }

    /// Unique names start over on a new bus, so the same name on another
    /// bus is another server.
    #[test]
    fn test_the_same_unique_name_on_another_bus_is_another_server() {
        assert_eq!(server_key(GUID, ":1.20"), SERVER);
        assert_ne!(
            server_key("fedcba9876543210fedcba9876543210", ":1.20"),
            server_key(GUID, ":1.20")
        );
    }

    /// A popup posted before the watch confirmed the server (after a
    /// restart) has an id from a server nobody checked: once the watch
    /// confirms the saved server, that id still names nothing.
    #[tokio::test]
    async fn test_a_popup_posted_before_the_server_is_confirmed_has_no_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shown.json");
        let before = plugin_at(&path);
        before.verify_popup_server(Some(SERVER));
        shown(&before, DEV, 7).await;
        drop(before);

        let after = plugin_at(&path);
        let changed = content_signature("Signal", "Alice", "bye");
        assert_eq!(
            after.dedupe_track(DEV, NOTIF_ID, changed),
            DesktopAction::Post
        );
        after.dedupe_record_shown(DEV, NOTIF_ID, 9, changed);
        after.verify_popup_server(Some(SERVER));
        assert_eq!(after.desktop_closed_target(9, 2), None);
    }

    /// The same while a watch is down: a popup posted then has no target
    /// when the next watch confirms the same server.
    #[tokio::test]
    async fn test_a_popup_posted_while_no_watch_runs_has_no_target() {
        let plugin = make_plugin();
        plugin.verify_popup_server(Some(SERVER));
        plugin.suspend_popups();
        shown(&plugin, DEV, 9).await;
        plugin.verify_popup_server(Some(SERVER));
        assert_eq!(plugin.desktop_closed_target(9, 2), None);
        // Once confirmed, a popup posted from then on is a target again.
        shown(&plugin, DEV, 11).await;
        assert_eq!(plugin.desktop_closed_target(11, 2), key());
    }

    /// An owner change buffered while the watch asked for the owner means
    /// the buffered closes may come from another server: the watch
    /// forgets instead of confirming.
    #[test]
    fn test_an_owner_change_during_setup_confirms_no_server() {
        let quiet = [notification_closed(":1.20", 7, 2)];
        assert_eq!(
            server_to_confirm(GUID, Some(":1.20"), &quiet),
            Some(SERVER.to_string())
        );
        let changed = [
            name_owner_changed(BUS_NAME, "", ":1.5"),
            notification_closed(":1.5", 7, 2),
            name_owner_changed(BUS_NAME, ":1.5", ":1.20"),
        ];
        assert_eq!(server_to_confirm(GUID, Some(":1.20"), &changed), None);
        let other_name =
            [
                zbus::Message::signal("/org/freedesktop/DBus", BUS_NAME, "NameOwnerChanged")
                    .sender(BUS_NAME)
                    .build(&("org.example.Other", "", ":1.7"))
                    .expect("a NameOwnerChanged message"),
            ];
        assert_eq!(
            server_to_confirm(GUID, Some(":1.20"), &other_name),
            Some(SERVER.to_string()),
            "another name's owner changing is not ours"
        );
        assert_eq!(server_to_confirm(GUID, None, &quiet), None);
    }

    /// A replaced server leaves its new name and none of the old server's
    /// ids. (That the two change in one step, so a concurrent save cannot
    /// pair them, is a lock-scope property this test does not observe.)
    #[tokio::test]
    async fn test_a_replaced_server_labels_only_its_own_ids() {
        let plugin = make_plugin();
        plugin.verify_popup_server(Some("0123456789abcdef0123456789abcdef :1.5"));
        shown(&plugin, DEV, 7).await;
        plugin.popup_server_replaced(Some(SERVER));
        assert_eq!(plugin.shown.server().as_deref(), Some(SERVER));
        assert_eq!(plugin.desktop_closed_target(7, 2), None);
    }

    /// A notification re-sent with changed content before the server is
    /// confirmed is posted beside its old popup, and the new popup's id is
    /// not kept (the server is unconfirmed). Once the same server is
    /// confirmed, the old popup's saved id comes back: of the two popups,
    /// it is the one whose id the confirmed server handed out, so closing
    /// it reaches the phone and a cancel from the phone closes it.
    #[tokio::test]
    async fn test_a_repost_before_the_server_is_confirmed_keeps_the_saved_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shown.json");
        let before = plugin_at(&path);
        before.verify_popup_server(Some(SERVER));
        shown(&before, DEV, 7).await;
        drop(before);

        let after = plugin_at(&path);
        let changed = content_signature("Signal", "Alice", "bye");
        assert_eq!(
            after.dedupe_track(DEV, NOTIF_ID, changed),
            DesktopAction::Post
        );
        after.dedupe_record_shown(DEV, NOTIF_ID, 9, changed);
        after.verify_popup_server(Some(SERVER));
        assert_eq!(after.desktop_closed_target(9, 2), None);
        assert_eq!(after.desktop_closed_target(7, 2), key());
    }

    /// The same while no watch runs: the parked id comes back.
    #[tokio::test]
    async fn test_a_repost_while_no_watch_runs_keeps_the_parked_id() {
        let plugin = make_plugin();
        plugin.verify_popup_server(Some(SERVER));
        shown(&plugin, DEV, 7).await;
        plugin.suspend_popups();
        let changed = content_signature("Signal", "Alice", "bye");
        assert_eq!(
            plugin.dedupe_track(DEV, NOTIF_ID, changed),
            DesktopAction::Post
        );
        plugin.dedupe_record_shown(DEV, NOTIF_ID, 9, changed);
        plugin.verify_popup_server(Some(SERVER));
        assert_eq!(plugin.dedupe_take(DEV, NOTIF_ID), Some(7));
    }
}
