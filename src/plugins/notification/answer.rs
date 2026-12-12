//! Answering a phone's notification
//!
//! Single Responsibility: pass on to the phone what the user does with one
//! of its notifications here: a reply, or one of its buttons. Dismissing
//! one is in `desktop_close`.

use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::{popup, NotificationEntry, NotificationPlugin, PLUGIN_NAME};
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

    /// Like text copied on the phone: it does not go back there.
    async fn copy(&self, device_id: &str, text: &str) -> bool {
        match &self.clipboard {
            Some(clipboard) => clipboard.receive_shared_text(device_id, text).await,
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
    }

    /// The notification a popup is of. One whose phone has left since is
    /// not held any more: the user is told.
    async fn popup_note(&self, popup_id: u32) -> Option<(String, NotificationEntry)> {
        let (device_id, id) = self.shown.find_popup(popup_id)?;
        if let Some(note) = self.entry(&device_id, &id) {
            return Some((device_id, note));
        }
        self.pressed_now(popup_id);
        let summary = |name: &str| format!("{name} is not connected");
        let text = "Its notification can be answered once it is back.";
        self.popups.show(&device_id, summary, text).await;
        None
    }

    async fn say_not_sent(&self, note: &NotificationEntry, error: &Error, message: &str) {
        warn!(
            device_id = %note.device_id,
            error = %error,
            event = "notification_answer_not_sent",
            "An answer to a notification could not be sent"
        );
        let summary = |name: &str| format!("Not sent to {name}");
        self.popups.show(&note.device_id, summary, message).await;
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
    async fn open_page(&self, what: &str, note: &NotificationEntry) {
        let Some(page) = &self.page else { return };
        let address = format!("{page}#{what}={}/{}", note.device_id, escaped(&note.id));
        if !self.opener.open(&address).await {
            debug!(event = "notification_page_not_opened", "No page was opened");
        }
    }

    fn pressed_now(&self, popup_id: u32) {
        let mut pressed = self.pressed.lock().unwrap_or_else(|e| e.into_inner());
        *pressed = Some((popup_id, Instant::now()));
    }

    /// Whether `popup_id` closed because the user pressed something on it.
    pub(super) fn was_just_pressed(&self, popup_id: u32) -> bool {
        let pressed = self.pressed.lock().unwrap_or_else(|e| e.into_inner());
        pressed.is_some_and(|(id, at)| id == popup_id && at.elapsed() < CLOSES_WITHIN)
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
