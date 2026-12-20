//! The desktop popup of a phone's notification
//!
//! Single Responsibility: say what the popup shows and which buttons it
//! has, and put it on the desktop.

use std::collections::HashMap;

use zbus::wire::Variant;

use super::{escape_markup, NotificationEntry};

pub(super) const SERVER: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// How long a popup is on screen, and one with something to press.
const SHORT: i32 = 5_000;
const WITH_BUTTONS: i32 = 10_000;

/// The names of our own buttons. The phone's are named by their text after
/// [`PHONES_BUTTON`], so that none of them can pass for one of ours.
pub(super) const CLICKED: &str = "default";
pub(super) const REPLY: &str = "reply";
pub(super) const COPY: &str = "copy";
pub(super) const PHONES_BUTTON: &str = "phone:";
/// The server's own reply field, where it has one (Plasma, swaync).
const REPLY_FIELD: &str = "inline-reply";

/// What a notification says, as plain text.
#[derive(Debug, PartialEq)]
pub(super) struct Words {
    pub(super) title: String,
    lines: Vec<Line>,
}

#[derive(Debug, PartialEq)]
enum Line {
    Sender(String),
    Text(String),
}

impl Words {
    /// A chat goes message by message, each sender named once in a row
    /// and not again after the title; what has neither title nor text
    /// shows its ticker (kdeconnect-kde notification.cpp:103-104,147-171).
    pub(super) fn of(note: &NotificationEntry, ticker: &str) -> Self {
        let title = [note.group_name.as_deref().unwrap_or(""), &note.title]
            .into_iter()
            .find(|title| !title.is_empty())
            .unwrap_or(&note.app_name)
            .to_string();
        let mut lines = Vec::new();
        let mut last = title.as_str();
        for (sender, content) in messages(note) {
            if sender != last && !sender.is_empty() {
                lines.push(Line::Sender(sender.to_string()));
                last = sender;
            }
            lines.push(Line::Text(content.to_string()));
        }
        if lines.is_empty() {
            let nothing = note.title.is_empty() && note.text.is_empty();
            let text = if nothing { ticker } else { &note.text };
            lines.push(Line::Text(text.to_string()));
        }
        Self { title, lines }
    }

    pub(super) fn plain(&self) -> String {
        self.text(|sender| format!("{sender}:"), str::to_string)
    }

    fn markup(&self) -> String {
        self.text(
            |sender| format!("<b>{}</b>", escape_markup(sender)),
            escape_markup,
        )
    }

    fn text(&self, sender: impl Fn(&str) -> String, text: impl Fn(&str) -> String) -> String {
        let lines: Vec<String> = self
            .lines
            .iter()
            .map(|line| match line {
                Line::Sender(name) => sender(name),
                Line::Text(content) => text(content),
            })
            .collect();
        lines.join("\n")
    }
}

/// The messages of a chat: who wrote each, and what.
fn messages(note: &NotificationEntry) -> impl Iterator<Item = (&str, &str)> {
    let messages = note.conversation.as_ref().and_then(|c| c.as_array());
    messages.into_iter().flatten().filter_map(|message| {
        let content = message.get("content")?.as_str()?;
        let sender = message.get("sender").and_then(|sender| sender.as_str());
        (!content.is_empty()).then_some((sender.unwrap_or(""), content))
    })
}

/// The one-time code in a notification: six digits on their own (GSConnect
/// src/service/plugins/notification.js:601).
pub(super) fn one_time_code(note: &NotificationEntry) -> Option<&str> {
    [&note.title, &note.text]
        .into_iter()
        .flat_map(|text| text.split_whitespace())
        .map(|word| word.strip_suffix('.').unwrap_or(word))
        .find(|word| word.len() == 6 && word.bytes().all(|b| b.is_ascii_digit()))
}

/// The code a button of the phone's copies: four to ten digits in its text.
/// Android puts an invisible separator between them (kdeconnect-kde
/// notificationsplugin.cpp:197-219).
pub(super) fn code_in_button(text: &str) -> Option<String> {
    let text = text.replace('\u{2063}', "");
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .find(|word| (4..=10).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_string)
}

/// Whether a notification is that of an SMS (GSConnect
/// src/service/plugins/notification.js:79-129, without the messengers whose
/// chats are not among the phone's SMS).
pub(super) fn is_sms(id: &str) -> bool {
    const APPS: [&str; 12] = [
        "com.android.messaging",
        "com.google.android.apps.messaging",
        "com.samsung.android.messaging",
        "com.textra",
        "xyz.klinker.messenger",
        "com.calea.echo",
        "com.moez.QKSMS",
        "rpkandrodev.yaata",
        "com.concentriclivers.mms.com.android.mms",
        "fr.slvn.mms",
        "com.promessage.message",
        "com.htc.sense.mms",
    ];
    const SIGNAL: &str = "org.thoughtcrime.securesms";
    let is_signal = id.contains(SIGNAL);
    !is_signal && (id.contains("sms") || APPS.iter().any(|app| id.contains(app)))
}

/// Which buttons its popup has. The handle of a reply is another one each
/// time the phone tells of the notification.
pub(super) fn buttons_signature(note: &NotificationEntry) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    let buttons = (&note.actions, note.reply_id.is_some(), one_time_code(note));
    buttons.hash(&mut hash);
    hash.finish()
}

/// What the notification server can do.
#[derive(Debug, Default)]
pub(super) struct Abilities(Vec<String>);

impl Abilities {
    pub(super) async fn of(bus: &zbus::Connection) -> zbus::Result<Self> {
        let reply = bus
            .call_method(Some(SERVER), PATH, Some(SERVER), "GetCapabilities", &())
            .await?;
        Ok(Self(reply.body().deserialize()?))
    }

    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|ability| ability == name)
    }
}

/// The popup's buttons, each a name and its text. `page`: there is a web
/// page to answer on.
fn buttons(note: &NotificationEntry, abilities: &Abilities, page: bool) -> Vec<(String, String)> {
    if !abilities.has("actions") {
        return Vec::new();
    }
    let field = abilities.has(REPLY_FIELD);
    let repliable = note.reply_id.is_some();
    let mut buttons = Vec::new();
    let mut add = |name: &str, text: &str| buttons.push((name.to_string(), text.to_string()));
    if page && (is_sms(&note.id) || repliable && !field) {
        add(CLICKED, tr!("Open"));
    }
    if repliable && field {
        add(REPLY_FIELD, tr!("Reply"));
    } else if repliable && page {
        add(REPLY, tr!("Reply"));
    }
    let phones = note
        .actions
        .iter()
        .flatten()
        .filter(|text| !text.is_empty());
    for text in phones.clone() {
        add(&format!("{PHONES_BUTTON}{text}"), text);
    }
    // Not next to a button of the phone's that copies it too.
    if let Some(code) = one_time_code(note) {
        if !phones
            .clone()
            .any(|text| code_in_button(text).as_deref() == Some(code))
        {
            add(COPY, &tr!("Copy {code}", code));
        }
    }
    buttons
}

/// A popup about to be shown.
pub(super) struct Popup<'a> {
    pub(super) note: &'a NotificationEntry,
    pub(super) words: &'a Words,
    pub(super) icon: Option<&'a str>,
    /// The device's name, where it is known.
    pub(super) device: Option<&'a str>,
    /// The popup it takes the place of, or 0.
    pub(super) replaces: u32,
    pub(super) page: bool,
    /// What is pressed on it reaches us, and we know which notification it
    /// is of.
    pub(super) answerable: bool,
    pub(super) quiet: bool,
}

impl Popup<'_> {
    /// Show it, and give back the server's number for it.
    pub(super) async fn show(&self, bus: &zbus::Connection) -> zbus::Result<u32> {
        let note = self.note;
        let abilities = Abilities::of(bus).await?;
        let buttons = if self.answerable {
            buttons(note, &abilities, self.page)
        } else {
            Vec::new()
        };
        let body = if abilities.has("body-markup") {
            self.words.markup()
        } else {
            self.words.plain()
        };
        // Keeps sendnotifications from sending it back to the phones.
        let mut hints = HashMap::from([(
            "x-kdeconnect-source-device",
            Variant::from(note.device_id.as_str()),
        )]);
        if let Some(icon) = self.icon {
            hints.insert("image-path", Variant::from(icon));
        }
        if self.quiet {
            hints.insert("suppress-sound", Variant::from(true));
        }
        // Which phone it came from: Plasma has a place for that, the
        // others show it with the application's name.
        let mut app = note.app_name.clone();
        if let Some(device) = self.device {
            if abilities.has("x-kde-origin-name") {
                hints.insert("x-kde-origin-name", Variant::from(device));
            } else {
                app = format!("{app} ({device})");
            }
        }
        let placeholder = tr!("Reply to {name}…", name = self.words.title);
        if buttons.iter().any(|(name, _)| name == REPLY_FIELD) {
            let name = "x-kde-reply-placeholder-text";
            hints.insert(name, Variant::from(placeholder.as_str()));
        }
        let timeout = if buttons.is_empty() {
            SHORT
        } else {
            WITH_BUTTONS
        };
        let buttons: Vec<&str> = buttons
            .iter()
            .flat_map(|(name, text)| [name.as_str(), text.as_str()])
            .collect();
        let shown = bus
            .call_method(
                Some(SERVER),
                PATH,
                Some(SERVER),
                "Notify",
                &(
                    app.as_str(),
                    self.replaces,
                    "",
                    // Plain text by the specification, whatever the server
                    // does with the body.
                    self.words.title.as_str(),
                    body.as_str(),
                    buttons,
                    hints,
                    timeout,
                ),
            )
            .await?;
        shown.body().deserialize()
    }
}

/// Have `server` take a popup off the desktop. One that is gone already is
/// no error.
pub(super) async fn close(bus: &zbus::Connection, server: &str, popup_id: u32) -> zbus::Result<()> {
    bus.call_method(
        Some(server),
        PATH,
        Some(SERVER),
        "CloseNotification",
        &popup_id,
    )
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(body: serde_json::Value) -> NotificationEntry {
        let text = |name: &str| body[name].as_str().unwrap_or("").to_string();
        NotificationEntry {
            device_id: "phone".to_string(),
            id: text("id"),
            app_name: "App".to_string(),
            title: text("title"),
            text: text("text"),
            ticker: None,
            is_cancel: false,
            silent: false,
            is_clearable: true,
            actions: body["actions"].as_array().map(|actions| {
                let actions = actions.iter().filter_map(|a| a.as_str());
                actions.map(str::to_string).collect()
            }),
            conversation: body.get("conversation").cloned(),
            group_name: body["groupName"].as_str().map(str::to_string),
            reply_id: None,
            icon_hash: None,
            icon_url: None,
            received_at: jiff::Timestamp::UNIX_EPOCH,
        }
    }

    #[test]
    fn a_chat_goes_message_by_message() {
        let said = |sender: &str, content: &str| serde_json::json!({ "sender": sender, "content": content });
        let messages = [
            said("Ann", "one"),
            said("Ann", "<two>"),
            said("Ann", ""),
            said("B<b>", "three"),
            serde_json::json!(7),
            said("Ann", "four"),
        ];
        let group = note(serde_json::json!({
            "title": "x", "text": "Ann: four", "groupName": "Friends", "conversation": messages,
        }));
        let words = Words::of(&group, "");
        assert_eq!(words.title, "Friends");
        assert_eq!(words.plain(), "Ann:\none\n<two>\nB<b>:\nthree\nAnn:\nfour");
        assert_eq!(
            words.markup(),
            "<b>Ann</b>\none\n&lt;two&gt;\n<b>B&lt;b&gt;</b>\nthree\n<b>Ann</b>\nfour"
        );
        // Who the title names is not named again.
        let two = note(serde_json::json!({
            "title": "Ann", "text": "four", "conversation": [said("Ann", "one"), said("Me", "ok")],
        }));
        assert_eq!(Words::of(&two, "").plain(), "one\nMe:\nok");
        let none = note(serde_json::json!({ "title": "Ann", "text": "t", "conversation": [] }));
        assert_eq!(Words::of(&none, "ticker").plain(), "t");
    }

    #[test]
    fn the_ticker_stands_in_for_title_and_text() {
        let shown = |body| {
            let words = Words::of(&note(body), "ticker");
            (words.title.clone(), words.plain())
        };
        let both = |title: &str, text: &str| (title.to_string(), text.to_string());
        assert_eq!(shown(serde_json::json!({})), both("App", "ticker"));
        assert_eq!(shown(serde_json::json!({ "title": "t" })), both("t", ""));
        assert_eq!(shown(serde_json::json!({ "text": "x" })), both("App", "x"));
    }

    #[test]
    fn codes_are_found() {
        let code = |title: &str, text: &str| {
            let note = note(serde_json::json!({ "title": title, "text": text }));
            one_time_code(&note).map(str::to_string)
        };
        assert_eq!(code("", "123456 is it").as_deref(), Some("123456"));
        assert_eq!(code("654321", "").as_deref(), Some("654321"));
        assert_eq!(code("", "it is 123456.").as_deref(), Some("123456"));
        assert_eq!(code("", "call 1234567 or 12345, $123456,"), None);
        assert_eq!(code_in_button("Copy \"1234\"").as_deref(), Some("1234"));
        assert_eq!(code_in_button("Copy 123"), None);
        assert_eq!(code_in_button("Copy 12345678901"), None);
        assert_eq!(code_in_button("Copy A12345"), None);
    }

    /// The phone copies it too: one button is enough.
    #[test]
    fn a_code_the_phone_copies_gets_no_second_button() {
        let abilities = Abilities(vec!["actions".to_string()]);
        let names = |action: &str| {
            let note = note(serde_json::json!({ "text": "123456", "actions": [action, ""] }));
            let buttons = buttons(&note, &abilities, true);
            buttons
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("Copy 123456"), ["phone:Copy 123456"]);
        assert_eq!(names("Read"), ["phone:Read", "copy"]);
        let note = note(serde_json::json!({ "text": "123456", "actions": ["Read"] }));
        let shows_none = Abilities(vec!["body-markup".to_string()]);
        assert_eq!(buttons(&note, &shows_none, true), []);
    }

    #[test]
    fn sms_are_told_from_other_chats() {
        assert!(is_sms("0|com.samsung.android.messaging|1|null|10"));
        assert!(is_sms("0|some.sms.app|1|null|10"));
        assert!(!is_sms("0|org.thoughtcrime.securesms|1|null|10"));
        assert!(!is_sms("0|com.signal|1|null|10"));
    }
}
