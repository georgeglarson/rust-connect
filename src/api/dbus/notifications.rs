//! The notifications of a device
//!
//! Single Responsibility: kdeconnect-kde's `notifications` plugin, and each
//! notification as an object of its own.

use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use axum::extract::Path;
use zbus::fdo;

use super::object::{copy, one, Asked, Member, Object, Properties, Said, Value};
use super::{done, texts, Of};
use crate::api::extractors::ApiJson;
use crate::api::handlers;
use crate::api::types::{NotificationActionRequest, ReplyNotificationRequest};
use crate::app::AppState;
use crate::plugins::notification::{escape_markup, NotificationEntry};
use crate::protocol::types::Packet;
use Member::{Method, Property, Signal};

const PLUGIN: &str = crate::plugins::notification::PLUGIN_NAME;

/// The notifications a device has, each the way it is now.
pub(super) fn of(state: &AppState, device: &str) -> BTreeMap<String, NotificationEntry> {
    let history = state.plugins.notification.get_history(None, usize::MAX);
    let here = history.into_iter().filter(|n| n.device_id == device);
    let here = here.filter(|notification| !notification.is_cancel);
    here.map(|n| (n.id.clone(), n)).collect()
}

/// The number each notification goes by on the bus, which is part of its
/// path: what a device calls it may not be.
#[derive(Default)]
pub(super) struct Numbers(HashMap<String, (u64, HashMap<String, u64>)>);

impl Numbers {
    /// Those of `ids`, which are all that `device` has. One that comes back
    /// gets another.
    pub(super) fn give<'a>(
        &mut self,
        device: &str,
        ids: impl Iterator<Item = &'a String>,
    ) -> Vec<(String, u64)> {
        let (last, known) = self.0.entry(device.to_string()).or_default();
        let mut now = HashMap::new();
        for id in ids {
            let number = known.remove(id).unwrap_or_else(|| {
                *last += 1;
                *last
            });
            now.insert(id.clone(), number);
        }
        known.clone_from(&now);
        let mut given: Vec<_> = now.into_iter().collect();
        given.sort_by_key(|(_, number)| *number);
        given
    }

    pub(super) fn of(&self, device: &str) -> Vec<u64> {
        let known = self.0.get(device).into_iter();
        let mut numbers: Vec<_> = known.flat_map(|(_, known)| known.values()).collect();
        numbers.sort();
        numbers.into_iter().copied().collect()
    }

    /// Only of the devices that still show theirs.
    pub(super) fn keep(&mut self, devices: &[String]) {
        self.0.retain(|device, _| devices.contains(device));
    }
}

pub(super) struct Notifications(pub(super) Of);

/// The numbers: for [`Object::changed`].
const ACTIVE: &str = "active";

#[async_trait]
impl Object for Notifications {
    const NAME: &'static str = "org.kde.kdeconnect.device.notifications";
    const MEMBERS: &'static [Member] = &[
        Method("activeNotifications", "", "as"),
        Method("sendAction", "ss", ""),
        Method("sendReply", "ss", ""),
        Signal("notificationPosted", "s"),
        Signal("notificationRemoved", "s"),
        Signal("notificationUpdated", "s"),
        Signal("allNotificationsRemoved", ""),
    ];

    async fn properties(&self) -> Properties {
        let numbers = self.0.shared.numbers().of(&self.0.id);
        let numbers = numbers.iter().map(u64::to_string);
        vec![(ACTIVE, texts(numbers))]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        match method {
            "activeNotifications" => {
                let mut active = self.properties().await;
                Ok(active.pop().map(|(_, numbers)| numbers))
            }
            "sendAction" => {
                let (state, Path(device)) = self.0.at();
                let action = ApiJson(NotificationActionRequest {
                    action: asked.text(1),
                });
                let at = Path((device, asked.text(0)));
                done(handlers::activate_notification_action(state, at, action).await)
            }
            _ => {
                let reply = serde_json::json!({
                    "requestReplyId": asked.text(0),
                    "message": asked.text(1),
                });
                let packet = Packet::new("kdeconnect.notification.reply".to_string(), reply);
                self.0.sends(PLUGIN, &packet).await
            }
        }
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let active = |of| {
            let active = one(of, ACTIVE).and_then(copy);
            let active = active.and_then(|active| Vec::<String>::try_from(active).ok());
            active.unwrap_or_default()
        };
        let (before, now) = (active(before), active(now));
        let gone = before.iter().filter(|number| !now.contains(number));
        let gone = gone.map(|number| ("notificationRemoved", vec![Value::from(number.clone())]));
        let came = now.iter().filter(|number| !before.contains(number));
        let came = came.map(|number| ("notificationPosted", vec![Value::from(number.clone())]));
        gone.chain(came).collect()
    }
}

/// One of them, at its number.
pub(super) struct Notification {
    pub(super) of: Of,
    /// What the device calls it.
    pub(super) id: String,
}

impl Notification {
    fn now(&self) -> Option<NotificationEntry> {
        of(&self.of.state, &self.of.id).remove(&self.id)
    }
}

/// The title and text of a conversation (notification.cpp:167-194, 220-224).
/// KDE's programs show the text as HTML.
fn of_conversation(
    messages: &[serde_json::Value],
    group: Option<&str>,
) -> Option<(String, String)> {
    let text = |message: &serde_json::Value, what: &str| {
        message[what].as_str().unwrap_or_default().to_string()
    };
    let first = text(messages.first()?, "sender");
    let title = group.map_or(first, str::to_string);
    let mut last = title.clone();
    let mut lines = Vec::new();
    for message in messages {
        let sender = text(message, "sender");
        let mut line = String::new();
        if sender != last {
            line = format!("<b>{}</b>\n", escape_markup(&sender));
            last = sender;
        }
        line.push_str(&escape_markup(&text(message, "content")));
        lines.push(line);
    }
    Some((title, lines.join("<br/>")))
}

#[async_trait]
impl Object for Notification {
    const NAME: &'static str = "org.kde.kdeconnect.device.notifications.notification";
    const MEMBERS: &'static [Member] = &[
        Property("internalId", "s"),
        Property("appName", "s"),
        Property("ticker", "s"),
        Property("title", "s"),
        Property("text", "s"),
        Property("groupName", "s"),
        Property("iconPath", "s"),
        Property("dismissable", "b"),
        Property("hasIcon", "b"),
        Property("silent", "b"),
        Property("replyId", "s"),
        Property("isConversation", "b"),
        Property("isGroupConversation", "b"),
        Method("dismiss", "", ""),
        Method("reply", "", ""),
        Method("sendReply", "s", ""),
        Signal("ready", ""),
    ];

    async fn properties(&self) -> Properties {
        let Some(now) = self.now() else {
            return Properties::new();
        };
        let icons = &self.of.state.plugins.notification;
        let icon = now.icon_hash.as_deref();
        let icon = icon.and_then(|hash| icons.icon_path(&self.of.id, hash));
        let icon = icon.map(|icon| icon.display().to_string());
        let group = now.group_name.filter(|group| !group.is_empty());
        let messages = now.conversation.as_ref().and_then(|c| c.as_array());
        let conversation = messages.and_then(|c| of_conversation(c, group.as_deref()));
        let is_conversation = conversation.is_some();
        let (title, text) = conversation.unwrap_or((now.title, now.text));
        vec![
            ("internalId", Value::from(now.id)),
            ("appName", Value::from(now.app_name)),
            ("ticker", Value::from(now.ticker.unwrap_or_default())),
            ("title", Value::from(title)),
            ("text", Value::from(text)),
            ("hasIcon", Value::from(icon.is_some())),
            ("iconPath", Value::from(icon.unwrap_or_default())),
            ("dismissable", Value::from(now.is_clearable)),
            ("silent", Value::from(now.silent)),
            ("replyId", Value::from(now.reply_id.unwrap_or_default())),
            ("isConversation", Value::from(is_conversation)),
            (
                "isGroupConversation",
                Value::from(is_conversation && group.is_some()),
            ),
            ("groupName", Value::from(group.unwrap_or_default())),
        ]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let (state, Path(device)) = self.of.at();
        let at = Path((device, self.id.clone()));
        match method {
            "dismiss" => {
                if !self.now().is_some_and(|now| now.is_clearable) {
                    return Ok(None);
                }
                done(handlers::dismiss_notification(state, at).await)
            }
            // Where it can be written.
            "reply" => {
                if let Some(now) = self.now() {
                    let plugin = &self.of.state.plugins.notification;
                    plugin.open_page("notification", &now).await;
                }
                Ok(None)
            }
            _ => {
                let message = asked.text(0);
                let reply = ApiJson(ReplyNotificationRequest { message });
                done(handlers::reply_notification(state, at, reply).await)
            }
        }
    }

    fn changed(_: &Properties, _: &Properties) -> Vec<Said> {
        vec![("ready", Vec::new())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notification_keeps_its_number_and_one_that_returns_gets_another() {
        let mut numbers = Numbers::default();
        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        let of = |id: &str, number| (id.to_string(), number);
        let given = numbers.give("d", ids(&["a"]).iter());
        assert_eq!(given, [of("a", 1)]);
        let given = numbers.give("d", ids(&["b", "a"]).iter());
        assert_eq!(given, [of("a", 1), of("b", 2)]);
        assert_eq!(numbers.give("d", ids(&["b"]).iter()), [of("b", 2)]);
        let given = numbers.give("d", ids(&["a", "b"]).iter());
        assert_eq!(given, [of("b", 2), of("a", 3)]);
        assert_eq!(numbers.of("d"), [2, 3]);
        numbers.keep(&ids(&["e"]));
        assert!(numbers.of("d").is_empty());
    }

    /// As recorded from kdeconnect-kde.
    #[test]
    fn a_conversation_names_who_speaks_when_it_changes() {
        let message = |sender: &str, content: &str| serde_json::json!({ "sender": sender, "content": content });
        let messages = [
            message("Ann", "a < b"),
            message("Ann", "c"),
            message("Bob", "d"),
        ];
        let of = |group| of_conversation(&messages, group).expect("messages");
        let alone = "a &lt; b<br/>c<br/><b>Bob</b>\nd";
        assert_eq!(of(None), ("Ann".to_string(), alone.to_string()));
        let group = format!("<b>Ann</b>\n{alone}");
        assert_eq!(of(Some("Us")), ("Us".to_string(), group));
        assert!(of_conversation(&[], None).is_none());
    }
}
