//! Desktop dismissal: a popup the user closes on the desktop is cleared
//! on the phone.
//!
//! Single Responsibility: turn the notification server's
//! `NotificationClosed` signals into dismissals on the phone.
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
//! never cancels a phone notification the user did not touch.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use tracing::{debug, info, warn};

use super::NotificationPlugin;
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

/// The wait before the next try, given the last wait and how long the
/// last watch ran: doubled up to `BACKOFF_MAX`, and back to
/// `BACKOFF_START` after a healthy run.
fn next_backoff(last: Duration, ran_for: Duration) -> Duration {
    if ran_for >= HEALTHY_RUN {
        BACKOFF_START
    } else {
        (last * 2).min(BACKOFF_MAX)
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
        if reason != REASON_DISMISSED {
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
        let Some((device_id, notification_id)) = self.desktop_closed_target(popup_id, reason)
        else {
            return;
        };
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

    /// Whether the dismissal reached the phone.
    async fn deliver_dismiss(&self, device_id: &str, notification_id: &str) -> bool {
        let Some(connection_manager) = &self.connection_manager else {
            return false;
        };
        let device = device_id.to_string();
        if !connection_manager.is_connected(&device).await {
            return false;
        }
        match connection_manager
            .send_packet(&device, &dismiss_request_packet(notification_id))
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
/// Each time the watch ends, the popup ids are forgotten: the
/// notification server may have changed while nobody was watching.
async fn watch_supervisor(plugin: Arc<NotificationPlugin>) {
    let mut backoff = BACKOFF_START;
    loop {
        let started = Instant::now();
        match zbus::Connection::session().await {
            Ok(connection) => {
                watch_once(&plugin, &connection).await;
                plugin.forget_popups();
            }
            Err(error) => {
                debug!(
                    error = %error,
                    event = "desktop_close_watch_unavailable",
                    "No session bus to watch desktop dismissals"
                );
            }
        }
        backoff = next_backoff(backoff, started.elapsed());
        warn!(
            backoff_ms = backoff.as_millis() as u64,
            event = "desktop_close_watch_retry",
            "The desktop dismissal watch stopped; trying again"
        );
        tokio::time::sleep(backoff).await;
    }
}

/// One run of the watch on one bus connection. Returns when the bus
/// drops either subscription or one cannot be made.
async fn watch_once(plugin: &NotificationPlugin, connection: &zbus::Connection) {
    let closed_rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.Notifications")
        .and_then(|builder| builder.interface("org.freedesktop.Notifications"))
        .and_then(|builder| builder.path("/org/freedesktop/Notifications"))
        .and_then(|builder| builder.member("NotificationClosed"))
        .map(|builder| builder.build());
    let owner_rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|builder| builder.interface("org.freedesktop.DBus"))
        .and_then(|builder| builder.member("NameOwnerChanged"))
        .and_then(|builder| builder.arg(0, "org.freedesktop.Notifications"))
        .map(|builder| builder.build());
    let (closed_rule, owner_rule) = match (closed_rule, owner_rule) {
        (Ok(closed), Ok(owner)) => (closed, owner),
        (Err(error), _) | (_, Err(error)) => {
            warn!(
                error = %error,
                event = "desktop_close_watch_unavailable",
                "Cannot build the desktop dismissal match rules"
            );
            return;
        }
    };
    // The server-change watch is subscribed first: a change that lands
    // while the dismissal watch is being set up is still seen.
    let mut owners = match zbus::MessageStream::for_match_rule(owner_rule, connection, None).await {
        Ok(stream) => stream,
        Err(error) => {
            warn!(
                error = %error,
                event = "desktop_close_watch_unavailable",
                "Cannot watch for a notification server change"
            );
            return;
        }
    };
    let mut closes = match zbus::MessageStream::for_match_rule(closed_rule, connection, None).await
    {
        Ok(stream) => stream,
        Err(error) => {
            warn!(
                error = %error,
                event = "desktop_close_watch_unavailable",
                "Cannot watch for desktop dismissals"
            );
            return;
        }
    };
    info!(
        event = "desktop_close_watch_started",
        "Watching for desktop notification dismissals"
    );
    loop {
        tokio::select! {
            message = closes.next() => {
                let Some(message) = message else { return };
                let Ok(message) = message else { continue };
                match message.body().deserialize::<(u32, u32)>() {
                    Ok((popup_id, reason)) => plugin.on_desktop_closed(popup_id, reason).await,
                    Err(_) => debug!(
                        event = "desktop_close_read_failed",
                        "A notification-closed signal did not carry an id and a reason"
                    ),
                }
            }
            change = owners.next() => {
                let Some(_) = change else { return };
                // The notification server changed: its ids went with it.
                plugin.forget_popups();
                info!(
                    event = "notification_server_changed",
                    "The notification server changed; forgetting its popup ids"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::super::content_signature;
    use super::*;
    use crate::plugins::events::PluginEventBroadcaster;
    use crate::plugins::Plugin;

    const DEV: &str = "devabcdef0123456789abcdef0123aaaa";
    const NOTIF_ID: &str = "0|com.signal|1|null|10203";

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
        assert_eq!(
            plugin.desktop_closed_target(7, 2),
            Some((DEV.to_string(), NOTIF_ID.to_string()))
        );
    }

    /// After a notification-server change, an old id names nothing: the
    /// new server's popup with that number is not ours. The phone's
    /// cancel finds no popup to close either.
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
        plugin.forget_popups();
        assert_eq!(plugin.desktop_closed_target(5, 2), None);
        assert_eq!(plugin.desktop_closed_target(7, 2), None);
        assert_eq!(plugin.dedupe_take(DEV, NOTIF_ID), None);
        assert_eq!(plugin.dedupe_size(), 0);
        assert_eq!(plugin.dedupe_shadow_size(), 0);
    }

    /// The phone cannot be told (no connection here): the notification
    /// stays, so the phone's re-send does not post it again.
    #[tokio::test]
    async fn test_an_undelivered_dismissal_keeps_the_notification() {
        let plugin = make_plugin();
        shown(&plugin, DEV, 7).await;
        plugin.on_desktop_closed(7, 2).await;
        assert_eq!(plugin.get_history(Some(DEV), 10).len(), 1);
        assert_eq!(plugin.dedupe_size(), 1);
    }

    /// The phone is connected: it is told, and the notification is
    /// forgotten here.
    #[tokio::test]
    async fn test_a_delivered_dismissal_clears_the_notification() {
        let device_id = "0123456789abcdef0123456789abcdef";
        let (cm, _server, _certs) =
            crate::utils::test_support::live_link("notif-daemon-aaaaaaaaaaaaaaaaaaa", device_id)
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
        let short = Duration::from_millis(10);
        assert_eq!(next_backoff(BACKOFF_START, short), BACKOFF_START * 2);
        assert_eq!(next_backoff(BACKOFF_MAX, short), BACKOFF_MAX);
        assert_eq!(next_backoff(Duration::from_secs(20), short), BACKOFF_MAX);
        assert_eq!(next_backoff(BACKOFF_MAX, HEALTHY_RUN), BACKOFF_START);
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
}
