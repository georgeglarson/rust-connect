//! What works a device from here
//!
//! Single Responsibility: kdeconnect-kde's remote commands, remote control,
//! remote keyboard and remote volume plugins.

use async_trait::async_trait;
use axum::extract::Path;
use zbus::fdo;
use zbus::wire::Variant;

use super::device::known_as;
use super::object::{copy, number, one, Asked, Member, Object, Properties, Said, Value};
use super::{done, Of};
use crate::api::extractors::ApiJson;
use crate::api::handlers::{self, SendKeypressRequest};
use crate::plugins::systemvolume::SinkState;
use crate::protocol::types::Packet;
use Member::{Method, Property, Signal};

pub(super) struct RemoteCommands(pub(super) Of);

#[async_trait]
impl Object for RemoteCommands {
    const NAME: &'static str = "org.kde.kdeconnect.device.remotecommands";
    const MEMBERS: &'static [Member] = &[
        Property("commands", "ay"),
        Property("deviceId", "s"),
        Property("canAddCommand", "b"),
        Method("triggerCommand", "s", ""),
        Method("editCommands", "", ""),
        Signal("commandsChanged", "ay"),
    ];

    async fn properties(&self) -> Properties {
        let plugin = &self.0.state.plugins.remotecommands;
        let commands = plugin.get_commands(&self.0.id).unwrap_or_default();
        // Sorted, as Qt writes it.
        let commands: std::collections::BTreeMap<_, _> = commands.into_iter().collect();
        let commands = serde_json::to_vec(&commands).unwrap_or_default();
        let can_add = plugin.can_add_command(&self.0.id);
        vec![
            ("commands", Value::from(commands)),
            ("deviceId", Value::from(known_as(&self.0.id))),
            ("canAddCommand", Value::from(can_add)),
        ]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let (state, Path(device)) = self.0.at();
        if method == "editCommands" {
            return done(handlers::edit_remotecommands(state, Path(device)).await);
        }
        let command = Path((device, asked.text(0)));
        done(handlers::trigger_remotecommand(state, command).await)
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let told = [("commands", "commandsChanged")];
        let told = super::object::differing(before, now, &told).into_iter();
        told.map(|(signal, value)| (signal, vec![value])).collect()
    }
}

/// What moves the pointer and types on a device.
const INPUT: &str = "kdeconnect.mousepad.request";

pub(super) struct RemoteControl(pub(super) Of);

#[async_trait]
impl Object for RemoteControl {
    const NAME: &'static str = "org.kde.kdeconnect.device.remotecontrol";
    const MEMBERS: &'static [Member] = &[
        Method("moveCursor", "(ii)", ""),
        Method("sendCommand", "a{sv}", ""),
    ];

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let given = asked.value(0);
        let body = match (method, given) {
            ("moveCursor", Some(Variant::Structure(point))) => {
                let mut by = point.fields().iter().filter_map(number);
                serde_json::json!({ "dx": by.next(), "dy": by.next() })
            }
            // Called as if it took two numbers.
            ("moveCursor", _) => {
                serde_json::json!({ "dx": asked.number(0), "dy": asked.number(1) })
            }
            (_, given) => given.map(json).unwrap_or_default(),
        };
        if body.as_object().is_none_or(serde_json::Map::is_empty) {
            return Ok(None);
        }
        let packet = Packet::new(INPUT.to_string(), body);
        self.0.sends("remotekeyboard", &packet).await
    }
}

/// As Qt makes JSON of what D-Bus carries.
fn json(value: &Variant<'_>) -> serde_json::Value {
    match value {
        Variant::Bool(yes) => (*yes).into(),
        Variant::F64(n) => (*n).into(),
        Variant::Str(text) => text.as_str().into(),
        Variant::Variant(inner) => json(inner),
        Variant::Array(all) => all.iter().map(json).collect::<Vec<_>>().into(),
        Variant::Dict(all) => {
            let named = all.iter().filter_map(|(name, value)| {
                let name = String::try_from(copy(name)?).ok()?;
                Some((name, json(value)))
            });
            serde_json::Value::Object(named.collect())
        }
        other => number(other).into(),
    }
}

/// It says `keyPressReceived` with [`super::plugin_news`].
pub(super) struct RemoteKeyboard(pub(super) Of);

const SHIFT: i64 = 0x0200_0000;
const CONTROL: i64 = 0x0400_0000;
const ALT: i64 = 0x0800_0000;
const META: i64 = 0x1000_0000;

const BACKTAB: i64 = 0x0100_0002;
const TAB: i64 = 0x0100_0001;

impl RemoteKeyboard {
    pub(super) const ECHO: &'static str = "keyPressReceived";

    async fn press(&self, key: SendKeypressRequest) -> fdo::Result<Option<Value>> {
        let (state, device) = self.0.at();
        done(handlers::send_remotekeyboard_keypress(state, device, ApiJson(key)).await)
    }
}

/// The number phones have for a key that types nothing, of the one Qt has
/// (remotekeyboardplugin.cpp:18-53), or 0.
fn special_key(qt: i64) -> i32 {
    let nth = |from: i64, first: i32| i32::try_from(qt - from).unwrap_or(0) + first;
    match qt {
        0x0100_0003 => 1,                                  // Backspace
        TAB => 2,                                          // Tab
        0x0100_0012..=0x0100_0015 => nth(0x0100_0012, 4),  // Left, Up, Right, Down
        0x0100_0016 | 0x0100_0017 => nth(0x0100_0016, 8),  // Page Up, Page Down
        0x0100_0010 | 0x0100_0011 => nth(0x0100_0010, 10), // Home, End
        0x0100_0004 | 0x0100_0005 => 12,                   // Return, Enter
        0x0100_0007 => 13,                                 // Delete
        0x0100_0000 => 14,                                 // Escape
        0x0100_000a => 15,                                 // SysRq
        0x0100_0026 => 16,                                 // Scroll Lock
        0x0100_0030..=0x0100_003b => nth(0x0100_0030, 21), // F1 to F12
        _ => 0,
    }
}

/// A key as Qt describes it: `key`, `modifiers` and `text`
/// (remotekeyboardplugin.cpp:102-128).
fn of_qt(event: &serde_json::Value, send_ack: bool) -> Option<SendKeypressRequest> {
    let mut key = event.get("key")?.as_i64()?;
    let mut held = event["modifiers"].as_i64().unwrap_or(0);
    if key == BACKTAB {
        (key, held) = (TAB, held | SHIFT);
    }
    let mut text = event["text"].as_str().unwrap_or_default().to_string();
    // With Ctrl held the text is a control character, and no letter.
    let is_held = held & CONTROL != 0 && text.is_empty();
    if is_held || text.starts_with(char::is_control) {
        let letter = u32::try_from(key).ok().filter(|_| special_key(key) == 0);
        let letter = letter.and_then(char::from_u32);
        text = letter
            .map(|l| l.to_lowercase().collect())
            .unwrap_or_default();
    }
    Some(SendKeypressRequest {
        key: text,
        special_key: special_key(key),
        shift: held & SHIFT != 0,
        ctrl: held & CONTROL != 0,
        alt: held & ALT != 0,
        super_key: held & META != 0,
        send_ack,
    })
}

#[async_trait]
impl Object for RemoteKeyboard {
    const NAME: &'static str = "org.kde.kdeconnect.device.remotekeyboard";
    const MEMBERS: &'static [Member] = &[
        Property("remoteState", "b"),
        Method("sendKeyPress", "sibbbbb", ""),
        Method("sendKeyPress", "sibbbb", ""),
        Method("sendKeyPress", "sibbb", ""),
        Method("sendKeyPress", "sibb", ""),
        Method("sendKeyPress", "sib", ""),
        Method("sendKeyPress", "si", ""),
        Method("sendKeyPress", "s", ""),
        Method("sendQKeyEvent", "a{sv}b", ""),
        Method("sendQKeyEvent", "a{sv}", ""),
        Method("translateQtKey", "i", "i"),
        Signal(Self::ECHO, "sibbbb"),
        Signal("remoteStateChanged", "b"),
    ];

    async fn properties(&self) -> Properties {
        let keyboard = &self.0.state.plugins.remotekeyboard;
        vec![("remoteState", Value::from(keyboard.takes_keys(&self.0.id)))]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        // Asked for if it is left out.
        let acknowledged = |at| asked.value(at).is_none() || asked.flag(at);
        match method {
            "translateQtKey" => {
                let key = special_key(asked.number(0).unwrap_or(0));
                Ok(Some(Value::from(key)))
            }
            "sendQKeyEvent" => {
                let event = asked.value(0).map(json).unwrap_or_default();
                match of_qt(&event, acknowledged(1)) {
                    Some(key) => self.press(key).await,
                    None => Ok(None),
                }
            }
            _ => {
                let special_key = asked.number(1).and_then(|key| i32::try_from(key).ok());
                self.press(SendKeypressRequest {
                    key: asked.text(0),
                    special_key: special_key.unwrap_or(0),
                    shift: asked.flag(2),
                    ctrl: asked.flag(3),
                    alt: asked.flag(4),
                    super_key: asked.flag(5),
                    send_ack: acknowledged(6),
                })
                .await
            }
        }
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let told = [("remoteState", "remoteStateChanged")];
        let told = super::object::differing(before, now, &told).into_iter();
        told.map(|(signal, value)| (signal, vec![value])).collect()
    }
}

pub(super) struct RemoteVolume(pub(super) Of);

fn sinks(properties: &Properties) -> Vec<SinkState> {
    let sinks = one(properties, "sinks").and_then(copy);
    let sinks = sinks.and_then(|sinks| Vec::<u8>::try_from(sinks).ok());
    let sinks = sinks.and_then(|sinks| serde_json::from_slice(&sinks).ok());
    sinks.unwrap_or_default()
}

#[async_trait]
impl Object for RemoteVolume {
    const NAME: &'static str = "org.kde.kdeconnect.device.remotesystemvolume";
    const MEMBERS: &'static [Member] = &[
        Property("sinks", "ay"),
        Property("deviceId", "s"),
        Method("sendVolume", "si", ""),
        Method("sendMuted", "sb", ""),
        Signal("sinksChanged", ""),
        Signal("volumeChanged", "si"),
        Signal("mutedChanged", "sb"),
    ];

    async fn properties(&self) -> Properties {
        let sinks = self.0.state.plugins.systemvolume.get_sinks(&self.0.id);
        let sinks = serde_json::to_vec_pretty(&sinks).unwrap_or_default();
        vec![
            ("sinks", Value::from(sinks)),
            ("deviceId", Value::from(known_as(&self.0.id))),
        ]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let name = asked.text(0);
        let body = match method {
            "sendMuted" => serde_json::json!({ "name": name, "muted": asked.flag(1) }),
            _ => serde_json::json!({ "name": name, "volume": asked.number(1) }),
        };
        let packet = Packet::new("kdeconnect.systemvolume.request".to_string(), body);
        self.0.sends("systemvolume", &packet).await
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let (before, now) = (sinks(before), sinks(now));
        let mut said = Vec::new();
        for sink in &now {
            let Some(was) = before.iter().find(|was| was.name == sink.name) else {
                continue;
            };
            let name = || Value::from(sink.name.clone());
            let volume = sink.volume.filter(|_| was.volume != sink.volume);
            if let Some(volume) = volume.and_then(|volume| i32::try_from(volume).ok()) {
                said.push(("volumeChanged", vec![name(), Value::from(volume)]));
            }
            if let Some(muted) = sink.muted.filter(|_| was.muted != sink.muted) {
                said.push(("mutedChanged", vec![name(), Value::from(muted)]));
            }
        }
        // Others than before, or not called the same.
        let what = |sinks: &[SinkState]| -> Vec<_> {
            let known = sinks.iter();
            known
                .map(|s| {
                    (
                        s.name.clone(),
                        s.description.clone(),
                        s.enabled,
                        s.max_volume,
                    )
                })
                .collect()
        };
        if what(&before) != what(&now) {
            said.push(("sinksChanged", Vec::new()));
        }
        said
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_qt_are_those_of_phones() {
        // Backspace, Up, Page Down, End, Enter, F1, F12 and a letter.
        for (qt, phone) in [
            (0x0100_0003, 1),
            (0x0100_0013, 5),
            (0x0100_0015, 7),
            (0x0100_0017, 9),
            (0x0100_0011, 11),
            (0x0100_0005, 12),
            (0x0100_0030, 21),
            (0x0100_003b, 32),
            (0x41, 0),
        ] {
            assert_eq!(special_key(qt), phone, "{qt:x}");
        }
        for (key, modifiers, text, typed, special, shift, ctrl) in [
            (0x41, 0, "a", "a", 0, false, false),
            (0x20, 0, " ", " ", 0, false, false),
            (0x43, CONTROL, "\u{3}", "c", 0, false, true),
            (0x21, SHIFT, "!", "!", 0, true, false),
            (0, 0, "\u{1f600}", "\u{1f600}", 0, false, false),
            (0x32, 0, "@", "@", 0, false, false),
            (0x43, CONTROL, "", "c", 0, false, true),
            (0x0102_0000, SHIFT, "", "", 0, true, false),
            (0x0100_0004, 0, "\r", "", 12, false, false),
            (BACKTAB, 0, "", "", 2, true, false),
        ] {
            let event = serde_json::json!({ "key": key, "modifiers": modifiers, "text": text });
            let key = of_qt(&event, true).expect("a key");
            assert_eq!(
                (key.key.as_str(), key.special_key, key.shift, key.ctrl),
                (typed, special, shift, ctrl)
            );
            assert!(key.send_ack && !key.alt && !key.super_key);
        }
        assert!(of_qt(&serde_json::json!({ "text": "a" }), true).is_none());
    }

    #[test]
    fn a_sink_that_changes_is_told_from_one_that_comes() {
        let sinks = |sinks: serde_json::Value| {
            let sinks = serde_json::to_vec(&sinks).expect("json");
            vec![("sinks", Value::from(sinks))]
        };
        let one = sinks(serde_json::json!([{ "name": "a", "volume": 5, "muted": false }]));
        let louder = sinks(serde_json::json!([{ "name": "a", "volume": 6, "muted": true }]));
        let both = sinks(
            serde_json::json!([{ "name": "a", "volume": 5, "muted": false }, { "name": "b" }]),
        );
        let a = || Value::from("a");
        let said = RemoteVolume::changed(&one, &louder);
        let expected = vec![
            ("volumeChanged", vec![a(), Value::from(6)]),
            ("mutedChanged", vec![a(), Value::from(true)]),
        ];
        assert_eq!(said, expected);
        assert_eq!(
            RemoteVolume::changed(&one, &both),
            [("sinksChanged", Vec::new())]
        );
    }
}
