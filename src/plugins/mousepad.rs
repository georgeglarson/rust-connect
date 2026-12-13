//! Mousepad plugin
//!
//! Single Responsibility: Handle kdeconnect.mousepad.request packets
//! for remote input (keyboard/mouse) from the phone.
//! Uses Linux uinput via the evdev crate to inject real keyboard/mouse events.

use std::str::FromStr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use evdev::AttributeSet;
use evdev::{AbsoluteAxisCode, EventType, InputEvent, KeyCode, RelativeAxisCode};
use tracing::{debug, info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::plugin::Plugin;

mod layout;

/// Body of a `kdeconnect.mousepad.request` packet.
///
/// Field set and types mirror kdeconnect-kde's reader
/// (plugins/mousepad/x11remoteinput.cpp:92-105, mirrored in
/// waylandremoteinput.cpp:442-456) and kdeconnect-android's senders
/// (plugins/mousepad/MousePadPlugin.kt:77-186 and
/// KeyListenerView.java:129-165).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
// Serialization skips defaults so a produced packet carries only the fields it
// is about, matching upstream's minimal bodies (remotecontrolplugin.cpp:23
// sends {dx,dy}; kdeconnect-android sends one field set per packet,
// MousePadPlugin.kt:77-186). Deserialization is unaffected: every field is
// already `#[serde(default)]`, so a peer omitting them reads identically.
pub struct MousepadRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Android always sends this as an INTEGER code, never a string —
    /// every set site goes through SpecialKeysMap.get() which returns int
    /// (kdeconnect-android KeyListenerView.java:151-154,
    /// MousePadPlugin.kt:132-180). kdeconnect-kde reads it with
    /// np.get<int> (plugins/mousepad/x11remoteinput.cpp:105).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special_key: Option<i32>,
    /// Relative pointer delta (kdeconnect-android MousePadPlugin.kt:77-82).
    /// When `scroll` is set these are wheel deltas instead (:124-130).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dx: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dy: Option<f64>,
    /// Absolute pointer position. Only kdeconnect-kde's
    /// shareinputdevicesremote plugin ever produces these
    /// (plugins/shareinputdevicesremote/shareinputdevicesremoteplugin.cpp:74),
    /// and it hands the packet to its local mousepad plugin in-process
    /// rather than transmitting it — no wire producer exercises this path.
    /// See `absolute_position` for the decision and `scale_abs_coord` for
    /// how the values are mapped onto our synthetic absolute-pointer
    /// device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// The six click booleans, all lowercase on the wire with no camel
    /// humps. kdeconnect-kde reads them at x11remoteinput.cpp:97-102;
    /// kdeconnect-android sends one per packet
    /// (MousePadPlugin.kt:88-122).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub singleclick: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub doubleclick: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub middleclick: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rightclick: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub singlehold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub singlerelease: bool,
    /// Reinterprets dx/dy as wheel deltas
    /// (x11remoteinput.cpp:103, :137-144;
    /// kdeconnect-android MousePadPlugin.kt:124-130).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scroll: bool,
    /// Four INDEPENDENT modifier booleans, not one string
    /// (x11remoteinput.cpp:146-149; KeyListenerView.java:132-149).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ctrl: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alt: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shift: bool,
    /// `super` is a Rust keyword, so the wire name is set explicitly.
    /// An explicit `rename` overrides the container's `rename_all`.
    #[serde(default, rename = "super", skip_serializing_if = "std::ops::Not::not")]
    pub super_key: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_ack: bool,
}

/// Which mouse button a produced click packet names.
///
/// The wire carries one boolean per button, all lowercase with no camel humps
/// (x11remoteinput.cpp:97-102). kdeconnect-android sends exactly one per packet
/// (MousePadPlugin.kt:88-122).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerClick {
    Single,
    Double,
    Middle,
    Right,
    /// Drag start: press without release (x11remoteinput.cpp:132-134).
    Hold,
    /// Drag end (x11remoteinput.cpp:135-136).
    Release,
}

impl MousepadRequest {
    /// Relative pointer motion. kde's remotecontrol sends exactly `{dx, dy}`
    /// (remotecontrolplugin.cpp:23, from a QPoint).
    pub fn move_relative(dx: f64, dy: f64) -> Self {
        Self {
            dx: Some(dx),
            dy: Some(dy),
            ..Default::default()
        }
    }

    /// Absolute pointer position. Note the consume side's own warning: only
    /// kde's shareinputdevicesremote produces these, and it hands the packet to
    /// its local mousepad in-process rather than transmitting it, so no wire
    /// producer exercises this path upstream. Ours is the first.
    pub fn move_absolute(x: f64, y: f64) -> Self {
        Self {
            x: Some(x),
            y: Some(y),
            ..Default::default()
        }
    }

    /// One click/hold/release. Exactly one boolean is set, as upstream sends.
    pub fn click(which: PointerClick) -> Self {
        let mut req = Self::default();
        match which {
            PointerClick::Single => req.singleclick = true,
            PointerClick::Double => req.doubleclick = true,
            PointerClick::Middle => req.middleclick = true,
            PointerClick::Right => req.rightclick = true,
            PointerClick::Hold => req.singlehold = true,
            PointerClick::Release => req.singlerelease = true,
        }
        req
    }

    /// Scroll. `scroll` reinterprets dx/dy as WHEEL deltas rather than pointer
    /// motion (x11remoteinput.cpp:103,:137-144; MousePadPlugin.kt:124-130), so
    /// the same two fields mean something different here.
    pub fn scroll(dx: f64, dy: f64) -> Self {
        Self {
            scroll: true,
            dx: Some(dx),
            dy: Some(dy),
            ..Default::default()
        }
    }

    /// The packet this request produces.
    ///
    /// Built by serializing the SAME struct the consume side deserializes, so
    /// the producer cannot drift from the parser: a field renamed on one side
    /// moves on both.
    pub fn into_packet(self) -> Result<Packet> {
        Ok(Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::to_value(self)?,
        ))
    }
}

/// Modifier keys held around a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Modifiers {
    ctrl: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
}

impl Modifiers {
    fn from_request(req: &MousepadRequest) -> Self {
        Self {
            ctrl: req.ctrl,
            alt: req.alt,
            shift: req.shift,
            super_key: req.super_key,
        }
    }

    /// Modifier keys in the order kdeconnect-kde presses (and releases)
    /// them: ctrl, alt, shift, super — x11remoteinput.cpp:151-158 and
    /// :181-188, mirrored in waylandremoteinput.cpp:486-493 and :511-518.
    /// The LEFT-hand variant is used for each, as upstream does.
    fn keys(self) -> Vec<KeyCode> {
        let mut keys = Vec::new();
        if self.ctrl {
            keys.push(KeyCode::KEY_LEFTCTRL);
        }
        if self.alt {
            keys.push(KeyCode::KEY_LEFTALT);
        }
        if self.shift {
            keys.push(KeyCode::KEY_LEFTSHIFT);
        }
        if self.super_key {
            keys.push(KeyCode::KEY_LEFTMETA);
        }
        keys
    }
}

/// One injectable input event group, decided purely from the packet body.
///
/// Keeping this separate from `InputDevice` is what lets every wire-shape
/// decision be unit-tested without opening `/dev/uinput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputAction {
    /// Press then release once.
    Click(KeyCode),
    /// Press then release twice.
    DoubleClick(KeyCode),
    /// Press and hold (drag start).
    ButtonDown(KeyCode),
    /// Release a held button (drag end).
    ButtonUp(KeyCode),
    /// One wheel notch. `clicks` is signed: +1 is up (or right).
    Wheel { horizontal: bool, clicks: i32 },
    /// A key press with modifiers held around it.
    KeyPress { key: KeyCode, mods: Modifiers },
    /// Relative pointer motion in whole pixels.
    Move { dx: i32, dy: i32 },
}

struct InputDevice {
    device: evdev::uinput::VirtualDevice,
}

impl InputDevice {
    fn new() -> Option<Self> {
        let keys: AttributeSet<KeyCode> = device_keys().into_iter().collect();

        let device = evdev::uinput::VirtualDevice::builder()
            .ok()?
            .name("rust-connect-mousepad")
            .with_keys(&keys)
            .ok()?
            // REL_WHEEL / REL_HWHEEL are required for scroll packets; without
            // them the kernel drops the wheel events silently.
            .with_relative_axes(
                &[
                    RelativeAxisCode::REL_X,
                    RelativeAxisCode::REL_Y,
                    RelativeAxisCode::REL_WHEEL,
                    RelativeAxisCode::REL_HWHEEL,
                ]
                .into_iter()
                .collect::<AttributeSet<RelativeAxisCode>>(),
            )
            .ok()?
            .build()
            .ok()?;

        Some(Self { device })
    }

    /// Executes one planned action. Every action ends with a SYN report so
    /// the kernel delivers it as a complete event group.
    fn apply(&mut self, action: InputAction) {
        match action {
            InputAction::Click(key) => self.emit(vec![
                InputEvent::new(EventType::KEY.0, key.0, 1),
                InputEvent::new(EventType::KEY.0, key.0, 0),
            ]),
            InputAction::DoubleClick(key) => self.emit(vec![
                InputEvent::new(EventType::KEY.0, key.0, 1),
                InputEvent::new(EventType::KEY.0, key.0, 0),
                InputEvent::new(EventType::KEY.0, key.0, 1),
                InputEvent::new(EventType::KEY.0, key.0, 0),
            ]),
            InputAction::ButtonDown(key) => {
                self.emit(vec![InputEvent::new(EventType::KEY.0, key.0, 1)])
            }
            InputAction::ButtonUp(key) => {
                self.emit(vec![InputEvent::new(EventType::KEY.0, key.0, 0)])
            }
            InputAction::Wheel { horizontal, clicks } => {
                let axis = if horizontal {
                    RelativeAxisCode::REL_HWHEEL
                } else {
                    RelativeAxisCode::REL_WHEEL
                };
                self.emit(vec![InputEvent::new(EventType::RELATIVE.0, axis.0, clicks)]);
            }
            InputAction::KeyPress { key, mods } => {
                let mod_keys = mods.keys();
                let mut events = Vec::with_capacity(mod_keys.len() * 2 + 2);
                for m in &mod_keys {
                    events.push(InputEvent::new(EventType::KEY.0, m.0, 1));
                }
                events.push(InputEvent::new(EventType::KEY.0, key.0, 1));
                events.push(InputEvent::new(EventType::KEY.0, key.0, 0));
                for m in &mod_keys {
                    events.push(InputEvent::new(EventType::KEY.0, m.0, 0));
                }
                self.emit(events);
            }
            InputAction::Move { dx, dy } => self.emit(vec![
                InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_X.0, dx),
                InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_Y.0, dy),
            ]),
        }
    }

    fn emit(&mut self, mut events: Vec<InputEvent>) {
        events.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
        if let Err(e) = self.device.emit(&events) {
            warn!(error = %e, event = "mousepad_emit_failed", "Failed to emit input event");
        }
    }
}

/// Pause after each key press. The kernel keeps 128 unread events per
/// reader of this device and throws the backlog away when they overflow; a
/// shifted character is five events, so a sentence sent in one burst lost
/// its start (#199 review). At this pace the desktop can stall for 125 ms
/// before anything is lost.
const KEY_GAP: std::time::Duration = std::time::Duration::from_millis(5);

/// Pause after each pointer action, at most four events each. Moves that
/// waited behind typed text would otherwise leave as one burst and
/// overflow the same buffer. Short enough not to slow a live touchpad.
const POINTER_GAP: std::time::Duration = std::time::Duration::from_millis(2);

/// Text is refused whole if it would make the queue longer than this.
/// Pointer input waits its turn behind typed text (a click that overtook
/// it would send the rest to another window), so this is also how long
/// text can hold the pointer up.
const MAX_WAIT_FOR_TEXT: std::time::Duration = std::time::Duration::from_secs(10);

/// Anything else is refused past this, so a flood cannot grow the queue
/// without end. Well over the text limit: input made while a long text is
/// being typed still gets through.
const MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// How long the writer pauses after `action`.
fn gap_after(action: &InputAction) -> std::time::Duration {
    match action {
        InputAction::KeyPress { .. } => KEY_GAP,
        _ => POINTER_GAP,
    }
}

/// What became of one packet's actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Queued {
    Yes,
    /// Refused: this much was already waiting.
    Full(std::time::Duration),
    /// The input thread has stopped.
    Stopped,
}

/// Owns the input device on its own thread, so paced typing never holds up
/// the async workers. One queue keeps keys, clicks and relative moves in
/// the order the phone sent them. Absolute moves have a device of their
/// own and do not wait here (`inject_absolute`).
struct InputWriter {
    queue: std::sync::mpsc::Sender<Vec<InputAction>>,
    /// The pauses still ahead of the last queued action, in microseconds.
    waiting_us: Arc<AtomicU64>,
}

impl InputWriter {
    /// `None` if the thread cannot be started.
    fn spawn(mut device: InputDevice) -> Option<Self> {
        Self::start(move |action| device.apply(action), std::thread::sleep)
    }

    /// The queue and its thread over any sink, so tests need no device.
    fn start(
        mut apply: impl FnMut(InputAction) + Send + 'static,
        mut pause: impl FnMut(std::time::Duration) + Send + 'static,
    ) -> Option<Self> {
        let (queue, jobs) = std::sync::mpsc::channel::<Vec<InputAction>>();
        let waiting_us = Arc::new(AtomicU64::new(0));
        let waiting = waiting_us.clone();
        std::thread::Builder::new()
            .name("mousepad-input".to_string())
            .spawn(move || {
                for action in jobs.into_iter().flatten() {
                    let gap = gap_after(&action);
                    apply(action);
                    waiting.fetch_sub(gap.as_micros() as u64, Ordering::SeqCst);
                    pause(gap);
                }
            })
            .map_err(|e| {
                warn!(error = %e, event = "mousepad_writer_failed", "Could not start the input thread");
            })
            .ok()?;
        Some(Self { queue, waiting_us })
    }

    /// Queues one packet's actions, all or none. `limit` is the longest
    /// the queue may be with them in it. A button release is always taken:
    /// refusing one would leave the desktop dragging.
    fn send(&self, actions: Vec<InputAction>, limit: std::time::Duration) -> Queued {
        let cost = actions
            .iter()
            .map(gap_after)
            .sum::<std::time::Duration>()
            .as_micros() as u64;
        let must_take = matches!(actions[..], [InputAction::ButtonUp(_)]);
        // Checked and reserved in one step: two phones may type at once.
        // `fetch_update` would do this, but it is renamed in newer Rust and
        // the new name is missing from the oldest version we build with.
        let mut waiting = self.waiting_us.load(Ordering::SeqCst);
        loop {
            let total = waiting + cost;
            if !must_take && u128::from(total) > limit.as_micros() {
                return Queued::Full(std::time::Duration::from_micros(waiting));
            }
            match self.waiting_us.compare_exchange_weak(
                waiting,
                total,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(now) => waiting = now,
            }
        }
        if self.queue.send(actions).is_err() {
            self.waiting_us.fetch_sub(cost, Ordering::SeqCst);
            return Queued::Stopped;
        }
        Queued::Yes
    }
}

/// Every key the virtual keyboard registers. The kernel silently drops an
/// event for a key code the uinput device did not register, so this must
/// hold every key `plan_actions` can press (issue #199: punctuation keys
/// were missing and `.` never arrived).
fn device_keys() -> Vec<KeyCode> {
    vec![
        KeyCode::KEY_A,
        KeyCode::KEY_B,
        KeyCode::KEY_C,
        KeyCode::KEY_D,
        KeyCode::KEY_E,
        KeyCode::KEY_F,
        KeyCode::KEY_G,
        KeyCode::KEY_H,
        KeyCode::KEY_I,
        KeyCode::KEY_J,
        KeyCode::KEY_K,
        KeyCode::KEY_L,
        KeyCode::KEY_M,
        KeyCode::KEY_N,
        KeyCode::KEY_O,
        KeyCode::KEY_P,
        KeyCode::KEY_Q,
        KeyCode::KEY_R,
        KeyCode::KEY_S,
        KeyCode::KEY_T,
        KeyCode::KEY_U,
        KeyCode::KEY_V,
        KeyCode::KEY_W,
        KeyCode::KEY_X,
        KeyCode::KEY_Y,
        KeyCode::KEY_Z,
        KeyCode::KEY_0,
        KeyCode::KEY_1,
        KeyCode::KEY_2,
        KeyCode::KEY_3,
        KeyCode::KEY_4,
        KeyCode::KEY_5,
        KeyCode::KEY_6,
        KeyCode::KEY_7,
        KeyCode::KEY_8,
        KeyCode::KEY_9,
        KeyCode::KEY_ENTER,
        KeyCode::KEY_ESC,
        KeyCode::KEY_BACKSPACE,
        KeyCode::KEY_TAB,
        KeyCode::KEY_SPACE,
        // The US layout's punctuation keys (us_key).
        KeyCode::KEY_GRAVE,
        KeyCode::KEY_MINUS,
        KeyCode::KEY_EQUAL,
        KeyCode::KEY_LEFTBRACE,
        KeyCode::KEY_RIGHTBRACE,
        KeyCode::KEY_BACKSLASH,
        KeyCode::KEY_SEMICOLON,
        KeyCode::KEY_APOSTROPHE,
        KeyCode::KEY_COMMA,
        KeyCode::KEY_DOT,
        KeyCode::KEY_SLASH,
        KeyCode::KEY_LEFT,
        KeyCode::KEY_RIGHT,
        KeyCode::KEY_UP,
        KeyCode::KEY_DOWN,
        KeyCode::KEY_LEFTSHIFT,
        KeyCode::KEY_RIGHTSHIFT,
        KeyCode::KEY_LEFTCTRL,
        KeyCode::KEY_RIGHTCTRL,
        KeyCode::KEY_LEFTALT,
        KeyCode::KEY_RIGHTALT,
        KeyCode::KEY_DELETE,
        KeyCode::KEY_HOME,
        KeyCode::KEY_END,
        KeyCode::KEY_PAGEUP,
        KeyCode::KEY_PAGEDOWN,
        KeyCode::KEY_LINEFEED,
        KeyCode::KEY_SYSRQ,
        KeyCode::KEY_SCROLLLOCK,
        KeyCode::KEY_F1,
        KeyCode::KEY_F2,
        KeyCode::KEY_F3,
        KeyCode::KEY_F4,
        KeyCode::KEY_F5,
        KeyCode::KEY_F6,
        KeyCode::KEY_F7,
        KeyCode::KEY_F8,
        KeyCode::KEY_F9,
        KeyCode::KEY_F10,
        KeyCode::KEY_F11,
        KeyCode::KEY_F12,
        KeyCode::KEY_VOLUMEUP,
        KeyCode::KEY_VOLUMEDOWN,
        KeyCode::KEY_MUTE,
        KeyCode::KEY_PLAYPAUSE,
        KeyCode::KEY_NEXTSONG,
        KeyCode::KEY_PREVIOUSSONG,
        KeyCode::KEY_LEFTMETA,
        KeyCode::BTN_LEFT,
        KeyCode::BTN_RIGHT,
        KeyCode::BTN_MIDDLE,
    ]
}

/// Maps an Android specialKey integer code to an evdev key.
///
/// The code list is defined by kdeconnect-android's SpecialKeysMap
/// (plugins/mousepad/KeyListenerView.java:26-57). The desktop translation
/// table is "to keep in sync within all the implementations" per kdeconnect-kde
/// (plugins/mousepad/x11remoteinput.cpp:27-61, codes 1..32; 17-20 are the
/// four modifier keys, and the validity guard accepts the whole range at
/// x11remoteinput.cpp:106);
/// GSConnect agrees (src/service/plugins/mousepad.js:45-78). Codes with no
/// upstream mapping (0, >32) are ignored, as kdeconnect-kde does
/// (its guard rejects them at x11remoteinput.cpp:106).
fn special_key_code(code: i32) -> Option<KeyCode> {
    match code {
        1 => Some(KeyCode::KEY_BACKSPACE),
        2 => Some(KeyCode::KEY_TAB),
        3 => Some(KeyCode::KEY_LINEFEED),
        4 => Some(KeyCode::KEY_LEFT),
        5 => Some(KeyCode::KEY_UP),
        6 => Some(KeyCode::KEY_RIGHT),
        7 => Some(KeyCode::KEY_DOWN),
        8 => Some(KeyCode::KEY_PAGEUP),
        9 => Some(KeyCode::KEY_PAGEDOWN),
        10 => Some(KeyCode::KEY_HOME),
        11 => Some(KeyCode::KEY_END),
        12 => Some(KeyCode::KEY_ENTER),
        13 => Some(KeyCode::KEY_DELETE),
        14 => Some(KeyCode::KEY_ESC),
        15 => Some(KeyCode::KEY_SYSRQ),
        16 => Some(KeyCode::KEY_SCROLLLOCK),
        // 17-20 are the four modifier keys, not a gap: XK_Control_L,
        // XK_Alt_L, XK_Shift_L, XK_Super_L (x11remoteinput.cpp:45-48).
        // kdeconnect-android sends 20 for its TV Home button
        // (MousePadPlugin.kt:162-167).
        17 => Some(KeyCode::KEY_LEFTCTRL),
        18 => Some(KeyCode::KEY_LEFTALT),
        19 => Some(KeyCode::KEY_LEFTSHIFT),
        20 => Some(KeyCode::KEY_LEFTMETA),
        21 => Some(KeyCode::KEY_F1),
        22 => Some(KeyCode::KEY_F2),
        23 => Some(KeyCode::KEY_F3),
        24 => Some(KeyCode::KEY_F4),
        25 => Some(KeyCode::KEY_F5),
        26 => Some(KeyCode::KEY_F6),
        27 => Some(KeyCode::KEY_F7),
        28 => Some(KeyCode::KEY_F8),
        29 => Some(KeyCode::KEY_F9),
        30 => Some(KeyCode::KEY_F10),
        31 => Some(KeyCode::KEY_F11),
        32 => Some(KeyCode::KEY_F12),
        _ => None,
    }
}

/// The key and shift state that type `ch` on a US keyboard layout.
///
/// A `key` from the phone is text, never a key name: kdeconnect-android
/// sends the already-shifted character a key produced
/// (KeyListenerView.kt:97-114) or a whole string the on-screen keyboard
/// committed (KeyInputConnection.kt:13-16, MousePadPlugin.kt:182-186), and
/// names keys only through `specialKey`. kdeconnect-kde types such text one
/// character at a time through the host keymap and skips what the keymap
/// lacks (waylandremoteinput.cpp:448-452). uinput sends key codes, which
/// the compositor reads through its own layout; this table is the US
/// layout, the layout of the keyboards this runs with. A character
/// outside it is `None` and is skipped.
fn us_key(ch: char) -> Option<(KeyCode, bool)> {
    use KeyCode as K;
    let plain = |k| Some((k, false));
    let shifted = |k| Some((k, true));
    match ch {
        'a'..='z' | 'A'..='Z' => {
            let upper = ch.to_ascii_uppercase();
            KeyCode::from_str(&format!("KEY_{upper}"))
                .ok()
                .map(|k| (k, ch.is_ascii_uppercase()))
        }
        '1'..='9' | '0' => KeyCode::from_str(&format!("KEY_{ch}"))
            .ok()
            .map(|k| (k, false)),
        ' ' => plain(K::KEY_SPACE),
        '\n' => plain(K::KEY_ENTER),
        '\t' => plain(K::KEY_TAB),
        '`' => plain(K::KEY_GRAVE),
        '~' => shifted(K::KEY_GRAVE),
        '!' => shifted(K::KEY_1),
        '@' => shifted(K::KEY_2),
        '#' => shifted(K::KEY_3),
        '$' => shifted(K::KEY_4),
        '%' => shifted(K::KEY_5),
        '^' => shifted(K::KEY_6),
        '&' => shifted(K::KEY_7),
        '*' => shifted(K::KEY_8),
        '(' => shifted(K::KEY_9),
        ')' => shifted(K::KEY_0),
        '-' => plain(K::KEY_MINUS),
        '_' => shifted(K::KEY_MINUS),
        '=' => plain(K::KEY_EQUAL),
        '+' => shifted(K::KEY_EQUAL),
        '[' => plain(K::KEY_LEFTBRACE),
        '{' => shifted(K::KEY_LEFTBRACE),
        ']' => plain(K::KEY_RIGHTBRACE),
        '}' => shifted(K::KEY_RIGHTBRACE),
        '\\' => plain(K::KEY_BACKSLASH),
        '|' => shifted(K::KEY_BACKSLASH),
        ';' => plain(K::KEY_SEMICOLON),
        ':' => shifted(K::KEY_SEMICOLON),
        '\'' => plain(K::KEY_APOSTROPHE),
        '"' => shifted(K::KEY_APOSTROPHE),
        ',' => plain(K::KEY_COMMA),
        '<' => shifted(K::KEY_COMMA),
        '.' => plain(K::KEY_DOT),
        '>' => shifted(K::KEY_DOT),
        '/' => plain(K::KEY_SLASH),
        '?' => shifted(K::KEY_SLASH),
        _ => None,
    }
}

/// One wheel notch per scroll packet, in the sign of the delta.
///
/// kdeconnect-kde's X11 backend emits exactly one wheel button
/// press+release per packet regardless of |dy|: dy > 0 is MouseWheelUp
/// (X11 button 4), dy < 0 is MouseWheelDown (button 5), dy == 0 emits
/// nothing (plugins/mousepad/x11remoteinput.cpp:137-144, buttons
/// enumerated at :22-23). No scaling by magnitude appears anywhere: the
/// sender accumulates and thresholds instead
/// (kdeconnect-android MousePadActivity.java:398-403, :418-423).
/// evdev's REL_WHEEL uses the same sign convention as the packet
/// (positive is away from the user), so the sign passes through.
///
/// Horizontal: the X11 backend ignores dx; the Wayland backend forwards it
/// (waylandremoteinput.cpp:479 -> pointerAxis -> ei_device_scroll_delta at
/// :377). kdeconnect-android only ever sends dx = 0 for scroll
/// (MousePadActivity.java:576 calls sendScroll(0, y);
/// MousePadPlugin.kt:124-130), so this arm serves desktop peers.
fn wheel_actions(dx: f64, dy: f64) -> Vec<InputAction> {
    let mut actions = Vec::new();
    if dy > 0.0 {
        actions.push(InputAction::Wheel {
            horizontal: false,
            clicks: 1,
        });
    } else if dy < 0.0 {
        actions.push(InputAction::Wheel {
            horizontal: false,
            clicks: -1,
        });
    }
    if dx > 0.0 {
        actions.push(InputAction::Wheel {
            horizontal: true,
            clicks: 1,
        });
    } else if dx < 0.0 {
        actions.push(InputAction::Wheel {
            horizontal: true,
            clicks: -1,
        });
    }
    actions
}

/// Upstream's guard, verbatim in shape: any click / scroll / key packet
/// takes the priority chain and never also moves the pointer
/// (x11remoteinput.cpp:113, waylandremoteinput.cpp:458).
fn takes_priority_chain(req: &MousepadRequest) -> bool {
    clicks_or_scrolls(req)
        || req.key.as_deref().is_some_and(|k| !k.is_empty())
        || req.special_key.unwrap_or(0) != 0
}

/// The head of the priority chain: a click, hold, release or scroll is
/// handled before any key, so the packet's keys go unused.
fn clicks_or_scrolls(req: &MousepadRequest) -> bool {
    req.singleclick
        || req.doubleclick
        || req.middleclick
        || req.rightclick
        || req.singlehold
        || req.singlerelease
        || req.scroll
}

/// Decides what to inject for one packet, from the packet alone.
///
/// The branch structure mirrors kdeconnect-kde exactly
/// (x11remoteinput.cpp:113-198, mirrored waylandremoteinput.cpp:458-525):
/// a click / scroll / key packet is handled by a strict-priority chain and
/// NEVER also moves the pointer; only a packet with none of those set is
/// treated as pointer movement.
fn plan_actions(req: &MousepadRequest) -> Vec<InputAction> {
    let has_key = req.key.as_deref().is_some_and(|k| !k.is_empty());
    let special = req.special_key.unwrap_or(0);

    if takes_priority_chain(req) {
        // Strict priority, in upstream's order
        // (x11remoteinput.cpp:118-145).
        if req.singleclick {
            vec![InputAction::Click(KeyCode::BTN_LEFT)]
        } else if req.doubleclick {
            vec![InputAction::DoubleClick(KeyCode::BTN_LEFT)]
        } else if req.middleclick {
            vec![InputAction::Click(KeyCode::BTN_MIDDLE)]
        } else if req.rightclick {
            vec![InputAction::Click(KeyCode::BTN_RIGHT)]
        } else if req.singlehold {
            // Drag start: press without releasing
            // (x11remoteinput.cpp:132-134).
            vec![InputAction::ButtonDown(KeyCode::BTN_LEFT)]
        } else if req.singlerelease {
            // Drag end (x11remoteinput.cpp:135-136).
            vec![InputAction::ButtonUp(KeyCode::BTN_LEFT)]
        } else if req.scroll {
            // dx/dy are wheel deltas, not pointer motion
            // (x11remoteinput.cpp:137-144).
            wheel_actions(req.dx.unwrap_or(0.0), req.dy.unwrap_or(0.0))
        } else {
            key_actions(req, has_key, special)
        }
    } else if req.dx.is_some() || req.dy.is_some() {
        // Upstream truncates toward zero: XWarpPointer takes (int)dx,
        // (int)dy (x11remoteinput.cpp:192-193).
        let dx = req.dx.unwrap_or(0.0) as i32;
        let dy = req.dy.unwrap_or(0.0) as i32;
        if dx == 0 && dy == 0 {
            vec![]
        } else {
            vec![InputAction::Move { dx, dy }]
        }
    } else {
        vec![]
    }
}

/// Fixed logical coordinate range advertised on the absolute-pointer uinput
/// device (`AbsoluteInputDevice`).
///
/// libinput maps a device's declared ABS_X/ABS_Y min/max linearly across
/// the receiving screen's real pixels — the same mechanism
/// `src/plugins/digitizer.rs` already relies on, there with a
/// phone-declared width/height as the range because the digitizer wire
/// protocol negotiates one first (`kdeconnect.digitizer.session`).
/// Mousepad has no such negotiation and, per `absolute_position`'s doc, no
/// live wire producer to observe, so a fixed constant is the only
/// available choice. 65535 matches the convention used by QEMU's
/// usb-tablet device, VNC, and RDP absolute pointers (16-bit range,
/// "0..65535 == 0%..100% of the target screen").
const ABS_RANGE_MAX: i32 = 65535;

/// Maps a wire coordinate onto the fixed `ABS_RANGE_MAX` logical range.
///
/// DIVERGENCE, documented: upstream's x/y are the *sender's* real screen
/// pixel coordinates (kdeconnect-kde XWarpPointer takes them verbatim —
/// x11remoteinput.cpp:196-197 — and `pointerMotionAbsolute` forwards them
/// unchanged to libei/the portal — waylandremoteinput.cpp:394-401,
/// 523-524). That is only meaningful when sender and receiver share a
/// screen, which is true for upstream's sole in-process producer
/// (shareinputdevicesremote) and never true for a real network peer. We
/// have no screen-geometry query in this codebase to scale against even if
/// a peer did send real pixels, so incoming coordinates are rounded and
/// clamped directly into `[0, ABS_RANGE_MAX]` with no separate
/// normalization step. A peer that sends coordinates already within that
/// range lands correctly; no real display exceeds 65535px in either
/// dimension, so clamping there costs nothing in practice.
fn scale_abs_coord(v: f64) -> i32 {
    v.round().clamp(0.0, ABS_RANGE_MAX as f64) as i32
}

/// Absolute pointer coordinates for a packet, when that is ALL the packet
/// carries — mirrors upstream's branch order: the absolute arm is reached
/// only after the click/key chain and only when dx/dy are zero or absent
/// (x11remoteinput.cpp:191-197, waylandremoteinput.cpp:521-524).
fn absolute_position(req: &MousepadRequest) -> Option<(i32, i32)> {
    if (req.x.is_some() || req.y.is_some()) && plan_actions(req).is_empty() {
        Some((
            scale_abs_coord(req.x.unwrap_or(0.0)),
            scale_abs_coord(req.y.unwrap_or(0.0)),
        ))
    } else {
        None
    }
}

/// A second, single-purpose uinput device for absolute pointer positioning.
///
/// Kept separate from `InputDevice` rather than adding ABS axes onto the
/// same virtual device: mixing REL and ABS axes on one uinput device makes
/// kernel/libinput device classification unreliable and version-dependent.
/// `InputDevice` already carries one hard-won classification lesson of its
/// own kind — a device with no EV_KEY buttons at all gets no `mouseN`
/// handler, only a bare `eventN` one, and its motion is silently dropped
/// (see `src/plugins/presenter.rs`'s `InputDevice::new`, "no mouseN
/// handler"). A second device sidesteps the ambiguity rather than risking
/// a second, harder-to-diagnose variant of the same failure mode.
///
/// Created lazily, on the first absolute packet a device sends: most
/// sessions never send one (see `absolute_position`'s doc), so most
/// daemon runs never need a second virtual input device to exist at all.
struct AbsoluteInputDevice {
    device: evdev::uinput::VirtualDevice,
}

impl AbsoluteInputDevice {
    fn new() -> Option<Self> {
        let device = evdev::uinput::VirtualDevice::builder()
            .ok()?
            .name("rust-connect-mousepad-absolute")
            // No click is ever emitted from this device — clicks stay on
            // the primary REL device above — but at least one EV_KEY is
            // required for the kernel to attach a mouseN handler (same
            // finding as InputDevice::new above and presenter.rs).
            .with_keys(
                &[KeyCode::BTN_LEFT]
                    .into_iter()
                    .collect::<AttributeSet<KeyCode>>(),
            )
            .ok()?
            .with_absolute_axis(&evdev::UinputAbsSetup::new(
                AbsoluteAxisCode::ABS_X,
                evdev::AbsInfo::new(0, 0, ABS_RANGE_MAX, 0, 0, 0),
            ))
            .ok()?
            .with_absolute_axis(&evdev::UinputAbsSetup::new(
                AbsoluteAxisCode::ABS_Y,
                evdev::AbsInfo::new(0, 0, ABS_RANGE_MAX, 0, 0, 0),
            ))
            .ok()?
            .build()
            .ok()?;

        Some(Self { device })
    }

    fn move_to(&mut self, x: i32, y: i32) {
        let events = [
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, x),
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, y),
            InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
        ];
        if let Err(e) = self.device.emit(&events) {
            warn!(error = %e, event = "mousepad_abs_emit_failed", "Failed to emit absolute pointer event");
        }
    }
}

/// Key injection with modifiers held around it.
///
/// A valid `specialKey` wins over `key`, as upstream does
/// (x11remoteinput.cpp:160-179: `if (validSpecialKey) { ... } else { ...
/// key ... }`). No real client sends both — kdeconnect-android picks one
/// or the other in a single if/else (KeyListenerView.java:151-163).
fn key_actions(req: &MousepadRequest, has_key: bool, special: i32) -> Vec<InputAction> {
    let mods = Modifiers::from_request(req);

    if let Some(key_code) = special_key_code(special) {
        return vec![InputAction::KeyPress {
            key: key_code,
            mods,
        }];
    }

    if has_key {
        if let Some(ref text) = req.key {
            let untypable = text.chars().filter(|c| us_key(*c).is_none()).count();
            if untypable > 0 {
                // Never the characters: this can be a password.
                warn!(
                    count = untypable,
                    event = "mousepad_untypable",
                    "Left out characters that a US keyboard layout cannot type"
                );
            }
            // Each character is one press; the packet's modifiers are held
            // around every one, and shift also when the character needs it.
            return text
                .chars()
                .filter_map(us_key)
                .map(|(key, needs_shift)| InputAction::KeyPress {
                    key,
                    mods: Modifiers {
                        shift: mods.shift || needs_shift,
                        ..mods
                    },
                })
                .collect();
        }
    }

    vec![]
}

type OpenInput = Box<dyn Fn() -> Option<InputWriter> + Send + Sync>;

pub struct MousepadPlugin {
    events_received: AtomicUsize,
    /// Empty until a uinput device could be opened: see `open_device`.
    input_writer: OnceLock<InputWriter>,
    /// How to open it. `None` for `new_without_input()`, which must never
    /// reach for `/dev/uinput`, the absolute device included.
    open: Option<OpenInput>,
    /// Lazily created on the first absolute-positioning packet — see
    /// `AbsoluteInputDevice`'s doc.
    abs_input_device: Mutex<Option<AbsoluteInputDevice>>,
    /// Whether the lazy `abs_input_device` creation has been tried.
    /// `None` in the cell alone can't distinguish "never tried" from
    /// "tried and failed", and without the distinction a host with no
    /// usable `/dev/uinput` re-opens the device and re-warns on EVERY
    /// absolute packet a peer streams (PR #11 review). One attempt per
    /// plugin instance, made only once the primary device is open.
    abs_device_attempted: std::sync::atomic::AtomicBool,
}

impl Default for MousepadPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl MousepadPlugin {
    pub fn new() -> Self {
        Self::with_opener(Box::new(|| InputDevice::new().and_then(InputWriter::spawn)))
    }

    fn with_opener(open: OpenInput) -> Self {
        let plugin = Self {
            open: Some(open),
            ..Self::new_without_input()
        };
        if !plugin.open_device() {
            warn!(
                event = "mousepad_uinput_unavailable",
                "Could not create uinput device. Mousepad input stays off until /dev/uinput is \
                 accessible; trying again. Before login that is normal; if it lasts, add the \
                 user to the 'input' group."
            );
        }
        plugin
    }

    /// A plugin whose device opens only on try number `nth`.
    #[cfg(test)]
    pub(crate) fn opening_on_try(nth: usize) -> Self {
        let tries = AtomicUsize::new(0);
        Self::with_opener(Box::new(move || {
            (tries.fetch_add(1, Ordering::SeqCst) + 1 == nth)
                .then(|| InputWriter::start(drop, drop))
                .flatten()
        }))
    }

    /// Whether the plugin still waits for a uinput device it may open.
    pub fn needs_device(&self) -> bool {
        self.open.is_some() && self.input_writer.get().is_none()
    }

    /// Opens the uinput device if it is still missing. True when this call
    /// opened it: phones told there is no keyboard can then be told again.
    pub fn open_device(&self) -> bool {
        if !self.needs_device() {
            return false;
        }
        let Some(writer) = self.open.as_ref().and_then(|open| open()) else {
            return false;
        };
        let opened = self.input_writer.set(writer).is_ok();
        if opened {
            info!(
                event = "mousepad_uinput_ready",
                "uinput device created successfully"
            );
        }
        opened
    }

    /// Construct the protocol handler without opening `/dev/uinput`.
    /// Ordinary tests use this explicit seam so fixture packets can never
    /// become real keyboard or pointer events.
    pub fn new_without_input() -> Self {
        Self {
            events_received: AtomicUsize::new(0),
            input_writer: OnceLock::new(),
            open: None,
            abs_input_device: Mutex::new(None),
            abs_device_attempted: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn events_received(&self) -> usize {
        self.events_received.load(Ordering::SeqCst)
    }

    /// Injects an absolute pointer position, creating the second uinput
    /// device on first use. A creation failure is an environment gap —
    /// logged and dropped, exactly like the primary `InputDevice`'s own
    /// unavailable-uinput path in `new()` — not a code gap.
    fn inject_absolute(&self, device_id: &str, x: i32, y: i32) {
        // Without the primary device the one attempt would be wasted.
        if self.open.is_none() || self.input_writer.get().is_none() {
            return;
        }
        let Ok(mut guard) = self.abs_input_device.lock() else {
            return;
        };
        if guard.is_none()
            && !self
                .abs_device_attempted
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            *guard = AbsoluteInputDevice::new();
            if guard.is_some() {
                info!(
                    device_id = %device_id,
                    event = "mousepad_abs_uinput_ready",
                    "Absolute-pointer uinput device created"
                );
            } else {
                warn!(
                    device_id = %device_id,
                    event = "mousepad_abs_uinput_unavailable",
                    "Could not create the absolute-pointer uinput device; \
                     packet dropped. Ensure /dev/uinput is accessible \
                     (add user to 'input' group or run as root)."
                );
            }
        }
        if let Some(ref mut dev) = *guard {
            dev.move_to(x, y);
            // debug!, not info!: continuous motion arrives many times a
            // second, and the relative path's per-move log
            // (mousepad_input) is debug-level too. The info-level
            // lifecycle events (mousepad_abs_uinput_ready/_unavailable)
            // carry the observability.
            debug!(
                device_id = %device_id,
                x = x,
                y = y,
                event = "mousepad_absolute_injected",
                "Injected absolute pointer position"
            );
        }
    }
}

#[async_trait::async_trait]
impl Plugin for MousepadPlugin {
    fn name(&self) -> &str {
        "mousepad"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.mousepad.request".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.mousepad.keyboardstate".to_string()]
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        // kdeconnect-kde announces keyboard availability on connect:
        // MousepadPlugin::connected() sets a `state` bool from
        // hasKeyboardSupport() (plugins/mousepad/mousepadplugin.cpp:63-70;
        // the X11 backend returns true unconditionally,
        // x11remoteinput.cpp:203-206). kdeconnect-android reads it into
        // isKeyboardEnabled and greys out its keyboard button when false
        // (MousePadPlugin.kt:26-29).
        //
        // Divergence, deliberate: upstream omits `state` when no backend
        // loaded and Android defaults it to true (MousePadPlugin.kt:27).
        // We report whether the uinput device actually opened, because a
        // daemon that cannot reach /dev/uinput cannot type.
        let state = self.input_writer.get().is_some();

        debug!(
            device_id = %device_id,
            state = state,
            event = "mousepad_keyboardstate",
            "Announcing keyboard availability"
        );

        vec![Packet::new(
            "kdeconnect.mousepad.keyboardstate".to_string(),
            serde_json::json!({ "state": state }),
        )]
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        // Input: an unusable field refuses the packet (plugins::peer_value).
        // `isAck` only reaches a debug line: display-only, so an unusable
        // one is defaulted, never a reason to drop the clicks and keys.
        let is_ack = super::peer_value::display(
            device_id,
            &packet.body,
            "isAck",
            serde_json::Value::as_bool,
        )
        .unwrap_or(false);
        let mut action_fields = packet.body.clone();
        if let Some(fields) = action_fields.as_object_mut() {
            fields.remove("isAck");
        }
        let mut req: MousepadRequest = super::peer_value::action_body(device_id, &action_fields)?;
        req.is_ack = is_ack;
        // A relative move that does not fit an i32 would saturate in the
        // cast: unusable, refused. Only a plain move casts; a click, key
        // or scroll packet does not use the magnitude.
        let moves = !takes_priority_chain(&req);
        for (key, delta) in [("dx", req.dx), ("dy", req.dy)] {
            if let Some(delta) = delta.filter(|_| moves) {
                if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&delta) {
                    return Err(super::peer_value::refuse(
                        device_id,
                        key,
                        &delta.to_string(),
                    ));
                }
            }
        }
        // 0 is "no special key" (upstream's guard is 0 < code < 33); any
        // other code with no key behind it is unusable, not a fall-through
        // to `key`. A click or scroll comes first in the chain and leaves
        // the keys unused, so it is not refused for them.
        let keys_used = !clicks_or_scrolls(&req);
        if let Some(code) = req.special_key.filter(|code| *code != 0 && keys_used) {
            if special_key_code(code).is_none() {
                return Err(super::peer_value::refuse(
                    device_id,
                    "specialKey",
                    &code.to_string(),
                ));
            }
        }

        self.events_received.fetch_add(1, Ordering::SeqCst);

        if req.is_ack {
            debug!(
                device_id = %device_id,
                event = "mousepad_ack",
                "Received mousepad ACK"
            );
        }

        let actions = plan_actions(&req);

        if let Some((x, y)) = absolute_position(&req) {
            self.inject_absolute(device_id, x, y);
        }

        debug!(
            device_id = %device_id,
            actions = actions.len(),
            event = "mousepad_input",
            "Planned mousepad input actions"
        );

        if actions.is_empty() {
            return Ok(None);
        }

        let Some(writer) = self.input_writer.get() else {
            return Ok(None);
        };
        let keys = actions
            .iter()
            .filter(|a| matches!(a, InputAction::KeyPress { .. }))
            .count();
        let special = req.special_key.unwrap_or(0) != 0;
        let (field, limit) = if keys > 0 && !special {
            ("key", MAX_WAIT_FOR_TEXT)
        } else {
            ("input", MAX_WAIT)
        };
        match writer.send(actions, limit) {
            Queued::Yes => info!(
                device_id = %device_id,
                event = "mousepad_queued",
                "Queued mousepad input"
            ),
            // Lengths only: the text itself never reaches the log.
            Queued::Full(waiting) => {
                return Err(super::peer_value::refuse(
                    device_id,
                    field,
                    &format!(
                        "{keys} keys with {waiting:?} of input waiting, the limit is {limit:?}"
                    ),
                ));
            }
            Queued::Stopped => warn!(
                device_id = %device_id,
                event = "mousepad_writer_gone",
                "The input thread has stopped; input dropped"
            ),
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    // ---- vk #1040: pointer producer wire shapes ----

    fn body(req: MousepadRequest) -> serde_json::Value {
        req.into_packet().expect("serializes").body
    }

    #[test]
    fn test_relative_motion_is_exactly_dx_dy() {
        // kde remotecontrolplugin.cpp:23 sends {dx, dy} and nothing else.
        // Producing every default boolean alongside would be noise no upstream
        // emits, which is why the struct skips defaults on serialize.
        assert_eq!(
            body(MousepadRequest::move_relative(3.0, -4.0)),
            serde_json::json!({"dx": 3.0, "dy": -4.0})
        );
    }

    #[test]
    fn test_absolute_motion_is_exactly_x_y() {
        assert_eq!(
            body(MousepadRequest::move_absolute(10.5, 20.25)),
            serde_json::json!({"x": 10.5, "y": 20.25})
        );
    }

    #[test]
    fn test_each_click_sets_exactly_one_boolean() {
        for (which, field) in [
            (PointerClick::Single, "singleclick"),
            (PointerClick::Double, "doubleclick"),
            (PointerClick::Middle, "middleclick"),
            (PointerClick::Right, "rightclick"),
            (PointerClick::Hold, "singlehold"),
            (PointerClick::Release, "singlerelease"),
        ] {
            let b = body(MousepadRequest::click(which));
            assert_eq!(
                b,
                serde_json::json!({ field: true }),
                "{field} packet must carry only its own flag"
            );
        }
    }

    #[test]
    fn test_scroll_carries_the_flag_and_reuses_dx_dy() {
        // scroll REINTERPRETS dx/dy as wheel deltas (x11remoteinput.cpp:103).
        assert_eq!(
            body(MousepadRequest::scroll(0.0, -1.0)),
            serde_json::json!({"scroll": true, "dx": 0.0, "dy": -1.0})
        );
    }

    #[test]
    fn test_produced_packets_round_trip_through_the_consume_side() {
        // The point of building from the shared struct: what we emit is what
        // the parser reads. Round-trip through plan_actions, the real consumer.
        let moved = body(MousepadRequest::move_relative(7.0, 9.0));
        let parsed: MousepadRequest = serde_json::from_value(moved).expect("parses");
        assert_eq!(
            plan_actions(&parsed),
            vec![InputAction::Move { dx: 7, dy: 9 }]
        );

        let clicked = body(MousepadRequest::click(PointerClick::Right));
        let parsed: MousepadRequest = serde_json::from_value(clicked).expect("parses");
        assert_eq!(
            plan_actions(&parsed),
            vec![InputAction::Click(KeyCode::BTN_RIGHT)]
        );
    }

    #[test]
    fn test_producer_adds_no_new_capability() {
        // remotekeyboard already advertises outgoing kdeconnect.mousepad.request
        // and the registry dedups; double-declaring would be the bug.
        let plugin = MousepadPlugin::new();
        assert!(!plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.mousepad.request".to_string()));
    }

    #[tokio::test]
    async fn test_mousepad_plugin_name() {
        let plugin = MousepadPlugin::new_without_input();
        assert_eq!(plugin.name(), "mousepad");
    }

    #[tokio::test]
    async fn test_mousepad_capabilities() {
        let plugin = MousepadPlugin::new_without_input();
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.mousepad.request".to_string()));
        assert!(plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.mousepad.keyboardstate".to_string()));
    }

    #[tokio::test]
    async fn test_handle_key_press() {
        // Real Android shape: KeyListenerView.java:142-144 sets a bare
        // "shift": true bool next to "key", not a "modifier" string.
        let plugin = MousepadPlugin::new_without_input();
        let packet = Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::json!({
                "key": "a",
                "shift": true
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert_eq!(plugin.events_received(), 1);
    }

    #[tokio::test]
    async fn test_handle_mouse_movement() {
        let plugin = MousepadPlugin::new_without_input();
        let packet = Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::json!({
                "dx": 10.5,
                "dy": -3.2
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert_eq!(plugin.events_received(), 1);
    }

    #[tokio::test]
    async fn test_handle_invented_button_packet_is_inert() {
        // The invented "button" field is gone from MousepadRequest. A
        // packet carrying it must still parse (serde ignores unknown
        // fields) and must inject nothing — asserted structurally in
        // test_plan_ignores_invented_button_field.
        let plugin = MousepadPlugin::new_without_input();
        let packet = Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::json!({
                "button": 1
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert_eq!(plugin.events_received(), 1);
    }

    #[tokio::test]
    async fn test_handle_special_key() {
        // Exact wire body the phone sends for a special key: an INTEGER code
        // (kdeconnect-android KeyListenerView.java:154 — np.set("specialKey",
        // specialKey) where specialKey comes from the int SpecialKeysMap).
        // Code 12 = ENTER (KeyListenerView.java:30, x11remoteinput.cpp:42).
        let plugin = MousepadPlugin::new_without_input();
        let packet = Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::json!({
                "specialKey": 12
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert_eq!(plugin.events_received(), 1);
    }

    /// Fixture: tests/fixtures/upstream-wire/mousepad/presenter_slide_keys.json
    ///   kdeconnect-android@a88f6fa0 PresenterPlugin.kt:53-74 routes these
    ///   through mousepad.request: PAGE_UP=8, PAGE_DOWN=9, F5=25, ESC=14.
    ///   KeyListenerView.java:36-37,48,53 maps the keyEvent keyCodes.
    #[tokio::test]
    async fn test_handle_presenter_slide_keys_exact_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mousepad/presenter_slide_keys.json");
        let bodies: Vec<serde_json::Value> = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read presenter fixture"),
        )
        .expect("parse fixture")
        .as_array()
        .expect("fixture is a JSON array")
        .clone();

        let plugin = MousepadPlugin::new_without_input();
        for body in bodies {
            let code = body["specialKey"].as_i64().unwrap();
            let packet = Packet::new("kdeconnect.mousepad.request".to_string(), body);
            assert!(
                plugin.handle_packet("device1", packet).await.is_ok(),
                "specialKey {code} must parse and be handled"
            );
        }
        assert_eq!(plugin.events_received(), 4);
    }

    #[tokio::test]
    async fn test_special_key_code_mapping_matches_upstream() {
        // Full table, kept in sync with kdeconnect-kde
        // plugins/mousepad/x11remoteinput.cpp:24-58 and GSConnect
        // src/service/plugins/mousepad.js:45-78.
        assert_eq!(special_key_code(1), Some(KeyCode::KEY_BACKSPACE));
        assert_eq!(special_key_code(2), Some(KeyCode::KEY_TAB));
        assert_eq!(special_key_code(3), Some(KeyCode::KEY_LINEFEED));
        assert_eq!(special_key_code(4), Some(KeyCode::KEY_LEFT));
        assert_eq!(special_key_code(5), Some(KeyCode::KEY_UP));
        assert_eq!(special_key_code(6), Some(KeyCode::KEY_RIGHT));
        assert_eq!(special_key_code(7), Some(KeyCode::KEY_DOWN));
        assert_eq!(special_key_code(8), Some(KeyCode::KEY_PAGEUP));
        assert_eq!(special_key_code(9), Some(KeyCode::KEY_PAGEDOWN));
        assert_eq!(special_key_code(10), Some(KeyCode::KEY_HOME));
        assert_eq!(special_key_code(11), Some(KeyCode::KEY_END));
        assert_eq!(special_key_code(12), Some(KeyCode::KEY_ENTER));
        assert_eq!(special_key_code(13), Some(KeyCode::KEY_DELETE));
        assert_eq!(special_key_code(14), Some(KeyCode::KEY_ESC));
        assert_eq!(special_key_code(15), Some(KeyCode::KEY_SYSRQ));
        assert_eq!(special_key_code(16), Some(KeyCode::KEY_SCROLLLOCK));
        assert_eq!(special_key_code(17), Some(KeyCode::KEY_LEFTCTRL));
        assert_eq!(special_key_code(18), Some(KeyCode::KEY_LEFTALT));
        assert_eq!(special_key_code(19), Some(KeyCode::KEY_LEFTSHIFT));
        assert_eq!(special_key_code(20), Some(KeyCode::KEY_LEFTMETA));
        assert_eq!(special_key_code(21), Some(KeyCode::KEY_F1));
        assert_eq!(special_key_code(22), Some(KeyCode::KEY_F2));
        assert_eq!(special_key_code(23), Some(KeyCode::KEY_F3));
        assert_eq!(special_key_code(24), Some(KeyCode::KEY_F4));
        assert_eq!(special_key_code(25), Some(KeyCode::KEY_F5));
        assert_eq!(special_key_code(26), Some(KeyCode::KEY_F6));
        assert_eq!(special_key_code(27), Some(KeyCode::KEY_F7));
        assert_eq!(special_key_code(28), Some(KeyCode::KEY_F8));
        assert_eq!(special_key_code(29), Some(KeyCode::KEY_F9));
        assert_eq!(special_key_code(30), Some(KeyCode::KEY_F10));
        assert_eq!(special_key_code(31), Some(KeyCode::KEY_F11));
        assert_eq!(special_key_code(32), Some(KeyCode::KEY_F12));
    }

    #[tokio::test]
    async fn test_special_key_code_ignores_unmapped_codes() {
        // 0 and anything above 32 fall outside upstream's validity guard
        // (specialKey > 0 && specialKey < 33 — x11remoteinput.cpp:106).
        // 17-20 ARE mapped; see
        // test_special_key_codes_17_to_20_are_modifier_keys.
        for code in [0, 33, -1, 255] {
            assert_eq!(special_key_code(code), None, "code {code} must be unmapped");
        }
        // An unmapped code refuses the packet (plugins::peer_value): the
        // `key` beside it is not typed instead.
        let plugin = MousepadPlugin::new_without_input();
        let packet = Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::json!({ "specialKey": 33, "key": "a" }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_err());
        let packet = Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::json!({ "specialKey": 0, "key": "a" }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
    }

    #[tokio::test]
    async fn test_handle_ack() {
        let plugin = MousepadPlugin::new_without_input();
        let packet = Packet::new(
            "kdeconnect.mousepad.request".to_string(),
            serde_json::json!({
                "isAck": true
            }),
        );
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert_eq!(plugin.events_received(), 1);
    }

    #[tokio::test]
    async fn test_events_counter_increments() {
        let plugin = MousepadPlugin::new_without_input();
        for _ in 0..5 {
            let packet = Packet::new(
                "kdeconnect.mousepad.request".to_string(),
                serde_json::json!({ "key": "x" }),
            );
            plugin
                .handle_packet("device1", packet)
                .await
                .expect("Value expected to be present");
        }
        assert_eq!(plugin.events_received(), 5);
    }

    #[tokio::test]
    async fn test_mousepad_request_defaults() {
        let req: MousepadRequest =
            serde_json::from_value(serde_json::json!({})).expect("Value expected to be present");
        assert!(req.key.is_none());
        assert!(req.special_key.is_none());
        assert!(!req.ctrl);
        assert!(!req.alt);
        assert!(!req.shift);
        assert!(!req.super_key);
        assert!(!req.singleclick);
        assert!(!req.doubleclick);
        assert!(!req.middleclick);
        assert!(!req.rightclick);
        assert!(!req.singlehold);
        assert!(!req.singlerelease);
        assert!(!req.scroll);
        assert!(req.x.is_none());
        assert!(req.y.is_none());
        assert!(req.dx.is_none());
        assert!(req.dy.is_none());
        assert!(!req.is_ack);
    }

    fn request_from(body: serde_json::Value) -> MousepadRequest {
        serde_json::from_value(body).expect("fixture must deserialize")
    }

    /// Typing from the phone, every packet shape kdeconnect-android sends
    /// for text (fixture mousepad/android_typing.json; issue #199). Each
    /// character is one key press on the US layout, shift pressed when the
    /// character needs it or the packet asks.
    #[tokio::test]
    async fn test_android_typing_fixture() {
        let raw = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/upstream-wire/mousepad/android_typing.json"),
        )
        .expect("fixture");
        let cases: Vec<serde_json::Value> = serde_json::from_str(&raw).expect("parses");
        for case in cases {
            let req = request_from(case["body"].clone());
            let want: Vec<InputAction> = case["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| {
                    let mods = k[1].as_str().unwrap();
                    InputAction::KeyPress {
                        key: KeyCode::from_str(k[0].as_str().unwrap()).unwrap(),
                        mods: Modifiers {
                            ctrl: mods.contains("ctrl"),
                            alt: mods.contains("alt"),
                            shift: mods.contains("shift"),
                            super_key: mods.contains("super"),
                        },
                    }
                })
                .collect();
            assert_eq!(plan_actions(&req), want, "{}", case["why"]);
        }
    }

    /// What a recording writer saw: an action applied, or a pause.
    #[derive(Debug, PartialEq)]
    enum Step {
        Did(InputAction),
        Paused(std::time::Duration),
    }

    /// A plugin whose writer reports each step. The writer waits at every
    /// pause until `go` gets a message or is dropped.
    fn recording_plugin() -> (
        MousepadPlugin,
        std::sync::mpsc::Receiver<Step>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (steps, seen) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let pauses = steps.clone();
        let plugin = MousepadPlugin::new_without_input();
        let writer = InputWriter::start(
            move |a| drop(steps.send(Step::Did(a))),
            move |gap| {
                let _ = pauses.send(Step::Paused(gap));
                let _ = wait.recv();
            },
        );
        assert!(plugin.input_writer.set(writer.unwrap()).is_ok());
        (plugin, seen, go)
    }

    fn mousepad_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.mousepad.request".to_string(), body)
    }

    /// Keys, moves and clicks are applied in the order they came, each
    /// followed by its own pause.
    #[tokio::test]
    async fn test_input_keeps_its_order_and_every_action_is_paced() {
        let (plugin, seen, go) = recording_plugin();
        drop(go);
        let bodies = [
            serde_json::json!({"key": "aB"}),
            serde_json::json!({"dx": 1.0, "dy": 0.0}),
            serde_json::json!({"singleclick": true}),
        ];
        let mut want = Vec::new();
        for body in bodies {
            for action in plan_actions(&request_from(body.clone())) {
                let is_key = matches!(action, InputAction::KeyPress { .. });
                want.push(Step::Did(action));
                want.push(Step::Paused(if is_key { KEY_GAP } else { POINTER_GAP }));
            }
            plugin
                .handle_packet("phone", mousepad_packet(body))
                .await
                .unwrap();
        }
        assert_eq!(want.len(), 8);
        drop(plugin);
        assert_eq!(seen.iter().collect::<Vec<_>>(), want);
    }

    /// The text limit covers everything waiting, not each packet alone,
    /// and room comes back as text is typed. Input other than text still
    /// gets through behind a full load of it.
    #[tokio::test]
    async fn test_text_is_refused_while_too_much_is_waiting() {
        let (plugin, seen, go) = recording_plugin();
        let typed = |n: usize| mousepad_packet(serde_json::json!({ "key": "a".repeat(n) }));
        let most = (MAX_WAIT_FOR_TEXT.as_micros() / KEY_GAP.as_micros()) as usize;
        assert_eq!(most, 2000);
        let err = plugin
            .handle_packet("phone", typed(most + 1))
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("aaaa"), "{err}");
        plugin.handle_packet("phone", typed(most)).await.unwrap();
        // The first key is typed and the writer is held at its pause.
        assert!(matches!(seen.recv().unwrap(), Step::Did(_)));
        assert_eq!(seen.recv().unwrap(), Step::Paused(KEY_GAP));
        assert!(plugin.handle_packet("phone", typed(2)).await.is_err());
        assert!(plugin.handle_packet("phone", typed(1)).await.is_ok());
        assert!(plugin.handle_packet("phone", typed(1)).await.is_err());
        for body in [
            serde_json::json!({"singleclick": true}),
            serde_json::json!({"dx": 3.0, "dy": 0.0}),
            serde_json::json!({"specialKey": 1}),
        ] {
            let sent = plugin.handle_packet("phone", mousepad_packet(body)).await;
            assert!(sent.is_ok(), "{sent:?}");
        }
        // Typing three more keys makes room for one, past the 9 ms above.
        for _ in 0..3 {
            go.send(()).unwrap();
            assert!(matches!(seen.recv().unwrap(), Step::Did(_)));
            assert_eq!(seen.recv().unwrap(), Step::Paused(KEY_GAP));
        }
        assert!(plugin.handle_packet("phone", typed(1)).await.is_ok());
    }

    /// A stopped input thread is always reported as that; input it will
    /// never play out does not add up to a full queue.
    #[test]
    fn test_a_stopped_thread_is_never_reported_as_a_full_queue() {
        let (queue, jobs) = std::sync::mpsc::channel();
        drop(jobs);
        let writer = InputWriter {
            queue,
            waiting_us: Arc::new(AtomicU64::new(0)),
        };
        let step = InputAction::Move { dx: 1, dy: 0 };
        for _ in 0..3 {
            let half = vec![step; 6000];
            assert_eq!(writer.send(half, MAX_WAIT), Queued::Stopped);
        }
    }

    /// Pointer input has a limit too, so a flood cannot grow the queue
    /// without end; a button release is taken even then.
    #[test]
    fn test_a_pointer_flood_is_refused_but_a_release_is_not() {
        let (plugin, seen, _go) = recording_plugin();
        let writer = plugin.input_writer.get().unwrap();
        let step = InputAction::Move { dx: 1, dy: 0 };
        let most = (MAX_WAIT.as_micros() / POINTER_GAP.as_micros()) as usize;
        assert_eq!(writer.send(vec![step; most], MAX_WAIT), Queued::Yes);
        assert_eq!(seen.recv().unwrap(), Step::Did(step));
        assert_eq!(seen.recv().unwrap(), Step::Paused(POINTER_GAP));
        assert_eq!(writer.send(vec![step], MAX_WAIT), Queued::Yes);
        assert_eq!(writer.send(vec![step], MAX_WAIT), Queued::Full(MAX_WAIT));
        let release = InputAction::ButtonUp(KeyCode::BTN_LEFT);
        assert_eq!(writer.send(vec![release], MAX_WAIT), Queued::Yes);
    }

    /// A sentence sent in one packet arrives whole on a real uinput device
    /// whose reader stalls for 60 ms at a time, longer than a slow frame.
    /// The device is grabbed before anything is typed, so no key reaches
    /// the desktop.
    #[test]
    #[ignore = "Requires read access to /dev/uinput and /dev/input"]
    fn test_a_long_sentence_survives_a_slow_reader() {
        use std::os::unix::fs::OpenOptionsExt;
        use std::time::{Duration, Instant};
        let mut device = InputDevice::new().expect("uinput");
        let node = device
            .device
            .enumerate_dev_nodes_blocking()
            .unwrap()
            .next()
            .expect("a device node")
            .unwrap();
        // udev grants access to the new node a moment after it appears.
        let start = Instant::now();
        let mut reader = loop {
            let opened = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&node)
                .and_then(evdev::raw_stream::RawDevice::try_from);
            match opened {
                Ok(r) => break r,
                Err(e) => assert!(start.elapsed() < Duration::from_secs(5), "{node:?}: {e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        reader.grab().expect("grab, or the keys reach the desktop");

        let registered = reader.supported_keys().expect("keys");
        for key in device_keys() {
            assert!(registered.contains(key), "{key:?} is not on the device");
        }

        let text = "Can You Send Me The Link Before 5:00 PM? ".repeat(4);
        let req = request_from(serde_json::json!({ "key": text }));
        let want: Vec<KeyCode> = text.chars().map(|c| us_key(c).unwrap().0).collect();
        // Held to the end: dropping it removes the device, unread keys and all.
        let writer = InputWriter::spawn(device).unwrap();
        assert_eq!(writer.send(plan_actions(&req), MAX_WAIT), Queued::Yes);

        let mut got = Vec::new();
        let mut dropped = 0;
        let mut last = Instant::now();
        while got.len() < want.len() && last.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(60));
            // Everything waiting, as a desktop does; one read is 32 events.
            while let Ok(events) = reader.fetch_events() {
                for e in events {
                    last = Instant::now();
                    if e.event_type() == EventType::SYNCHRONIZATION && e.code() == 3 {
                        dropped += 1;
                    }
                    if e.event_type() == EventType::KEY
                        && e.value() == 1
                        && e.code() != KeyCode::KEY_LEFTSHIFT.0
                    {
                        got.push(KeyCode(e.code()));
                    }
                }
            }
        }
        assert_eq!(
            (got.len(), dropped),
            (want.len(), 0),
            "keys arrived, overflows"
        );
        assert_eq!(got, want);
    }

    /// The device registers every key a packet can press: every special
    /// key, every character the US table types, and the modifiers.
    #[test]
    fn test_the_device_registers_every_key_it_can_press() {
        let keys = device_keys();
        for code in 1..=32 {
            let k = special_key_code(code).unwrap();
            assert!(
                keys.contains(&k),
                "specialKey {code} ({k:?}) not registered"
            );
        }
        for ch in (0u8..=127).map(char::from) {
            if let Some((k, _)) = us_key(ch) {
                assert!(keys.contains(&k), "{ch:?} ({k:?}) not registered");
            }
        }
        let all = Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            super_key: true,
        };
        for k in all.keys() {
            assert!(keys.contains(&k), "{k:?} not registered");
        }
    }

    #[tokio::test]
    async fn test_plan_key_with_independent_modifier_bools() {
        // Real Android shape: KeyListenerView.java:132-163 sets "ctrl",
        // "alt", "shift", "super" as four INDEPENDENT booleans alongside
        // "key". kdeconnect-kde reads them the same way
        // (x11remoteinput.cpp:146-149) and presses each one it finds
        // (:151-158). Ctrl+Shift+A is one packet with two bools set.
        let req = request_from(serde_json::json!({
            "key": "a",
            "ctrl": true,
            "shift": true
        }));
        assert_eq!(
            plan_actions(&req),
            vec![InputAction::KeyPress {
                key: KeyCode::KEY_A,
                mods: Modifiers {
                    ctrl: true,
                    alt: false,
                    shift: true,
                    super_key: false,
                },
            }]
        );
    }

    #[tokio::test]
    async fn test_plan_special_key_with_alt_modifier() {
        // Exact body kdeconnect-android sends for its "close window"
        // button: MousePadPlugin.kt:175-180 sets {"alt": true,
        // "specialKey": <F4>}. F4 is code 24 (KeyListenerView.java:52,
        // x11remoteinput.cpp:52).
        let req = request_from(serde_json::json!({
            "alt": true,
            "specialKey": 24
        }));
        assert_eq!(
            plan_actions(&req),
            vec![InputAction::KeyPress {
                key: KeyCode::KEY_F4,
                mods: Modifiers {
                    ctrl: false,
                    alt: true,
                    shift: false,
                    super_key: false,
                },
            }]
        );
    }

    #[tokio::test]
    async fn test_plan_pointer_movement() {
        // kdeconnect-android MousePadPlugin.kt:77-82 — {"dx": f, "dy": f}.
        // kdeconnect-kde warps the pointer by (int)dx, (int)dy
        // (x11remoteinput.cpp:192-193), so the fractional part truncates.
        let req = request_from(serde_json::json!({ "dx": 10.5, "dy": -3.2 }));
        assert_eq!(
            plan_actions(&req),
            vec![InputAction::Move { dx: 10, dy: -3 }]
        );
    }

    #[tokio::test]
    async fn test_plan_ignores_invented_button_field() {
        // Regression guard. No upstream client has ever sent a "button"
        // field in kdeconnect.mousepad.request: `grep -rn
        // 'QStringLiteral("button")' /tmp/kdeconnect-kde` returns nothing,
        // and kdeconnect-android sends clicks as the named booleans
        // (MousePadPlugin.kt:88-122). A packet carrying it must do nothing.
        let req = request_from(serde_json::json!({ "button": 1 }));
        assert!(plan_actions(&req).is_empty());
    }

    #[tokio::test]
    async fn test_plan_click_booleans_exact_android_shapes() {
        // Exact bodies kdeconnect-android sends, one boolean per packet:
        // MousePadPlugin.kt:88-92 (singleclick), :94-98 (doubleclick),
        // :100-104 (middleclick), :106-110 (rightclick), :112-116
        // (singlehold), :118-122 (singlerelease). Button mapping per
        // kdeconnect-kde waylandremoteinput.cpp:459-477.
        let cases: Vec<(serde_json::Value, Vec<InputAction>)> = vec![
            (
                serde_json::json!({ "singleclick": true }),
                vec![InputAction::Click(KeyCode::BTN_LEFT)],
            ),
            (
                serde_json::json!({ "doubleclick": true }),
                vec![InputAction::DoubleClick(KeyCode::BTN_LEFT)],
            ),
            (
                serde_json::json!({ "middleclick": true }),
                vec![InputAction::Click(KeyCode::BTN_MIDDLE)],
            ),
            (
                serde_json::json!({ "rightclick": true }),
                vec![InputAction::Click(KeyCode::BTN_RIGHT)],
            ),
            (
                serde_json::json!({ "singlehold": true }),
                vec![InputAction::ButtonDown(KeyCode::BTN_LEFT)],
            ),
            (
                serde_json::json!({ "singlerelease": true }),
                vec![InputAction::ButtonUp(KeyCode::BTN_LEFT)],
            ),
        ];
        for (body, expected) in cases {
            let req = request_from(body.clone());
            assert_eq!(plan_actions(&req), expected, "body {body}");
        }
    }

    #[tokio::test]
    async fn test_plan_click_never_also_moves_pointer() {
        // A click packet that also carries dx/dy must click and NOT move:
        // upstream's click/key branch and its move branch are mutually
        // exclusive (x11remoteinput.cpp:113 guard vs the :191 else).
        let req = request_from(serde_json::json!({
            "singleclick": true,
            "dx": 40.0,
            "dy": 40.0
        }));
        assert_eq!(
            plan_actions(&req),
            vec![InputAction::Click(KeyCode::BTN_LEFT)]
        );
    }

    #[tokio::test]
    async fn test_plan_scroll_maps_to_wheel_not_movement() {
        // Exact body kdeconnect-android sends when the user two-finger
        // scrolls: MousePadPlugin.kt:124-130 sets {"scroll": true, "dx",
        // "dy"}, and MousePadActivity.java:576 always passes dx = 0.
        // kdeconnect-kde: dy > 0 is wheel-up, dy < 0 is wheel-down
        // (x11remoteinput.cpp:137-144, buttons 4/5 at :22-23), one notch
        // per packet regardless of magnitude. evdev REL_WHEEL uses the
        // same sign (positive = up).
        let up = request_from(serde_json::json!({
            "scroll": true,
            "dx": 0.0,
            "dy": 12.5
        }));
        assert_eq!(
            plan_actions(&up),
            vec![InputAction::Wheel {
                horizontal: false,
                clicks: 1
            }]
        );

        let down = request_from(serde_json::json!({
            "scroll": true,
            "dx": 0.0,
            "dy": -140.0
        }));
        assert_eq!(
            plan_actions(&down),
            vec![InputAction::Wheel {
                horizontal: false,
                clicks: -1
            }],
            "magnitude must not scale the notch count"
        );

        let flat = request_from(serde_json::json!({
            "scroll": true,
            "dx": 0.0,
            "dy": 0.0
        }));
        assert!(plan_actions(&flat).is_empty(), "dy == 0 must emit nothing");
    }

    #[tokio::test]
    async fn test_plan_horizontal_scroll() {
        // kdeconnect-kde's Wayland backend forwards dx for scroll
        // (waylandremoteinput.cpp:479 -> :377). The Android app never
        // sends a nonzero dx here, so this covers desktop peers.
        let req = request_from(serde_json::json!({
            "scroll": true,
            "dx": -8.0,
            "dy": 0.0
        }));
        assert_eq!(
            plan_actions(&req),
            vec![InputAction::Wheel {
                horizontal: true,
                clicks: -1
            }]
        );
    }

    #[tokio::test]
    async fn test_special_key_codes_17_to_20_are_modifier_keys() {
        // kdeconnect-kde maps these four (x11remoteinput.cpp:45-48:
        // XK_Control_L, XK_Alt_L, XK_Shift_L, XK_Super_L) and its validity
        // guard accepts any code in 1..32 (:106). kdeconnect-android
        // assigns the same four (KeyListenerView.java:45-48).
        assert_eq!(special_key_code(17), Some(KeyCode::KEY_LEFTCTRL));
        assert_eq!(special_key_code(18), Some(KeyCode::KEY_LEFTALT));
        assert_eq!(special_key_code(19), Some(KeyCode::KEY_LEFTSHIFT));
        assert_eq!(special_key_code(20), Some(KeyCode::KEY_LEFTMETA));
    }

    #[tokio::test]
    async fn test_plan_android_tv_home_button() {
        // Exact body the TV/bigscreen Home button sends:
        // MousePadPlugin.kt:162-167 sets {"super": true, "specialKey": 20}
        // (code 20 = META_LEFT, KeyListenerView.java:48). This was dropped
        // entirely while 17-20 were treated as unmapped.
        let req = request_from(serde_json::json!({
            "super": true,
            "specialKey": 20
        }));
        assert_eq!(
            plan_actions(&req),
            vec![InputAction::KeyPress {
                key: KeyCode::KEY_LEFTMETA,
                mods: Modifiers {
                    ctrl: false,
                    alt: false,
                    shift: false,
                    super_key: true,
                },
            }]
        );
    }

    #[tokio::test]
    async fn test_absolute_position_packet_reaches_the_backend() {
        // Was test_absolute_position_packet_is_dropped_not_treated_as_movement
        // (vk #1010, Task 1.6, Backend A): absolute positioning is now
        // implemented, so a packet carrying only x/y must produce a
        // position rather than being dropped or mistaken for relative
        // movement. The only upstream producer of x/y is
        // kdeconnect-kde's shareinputdevicesremote plugin
        // (shareinputdevicesremoteplugin.cpp:74), delivered in-process
        // (:75), never over the wire — kdeconnect-android never sends x/y
        // at all — but the wire shape is well-defined regardless.
        let req = request_from(serde_json::json!({ "x": 1920.0, "y": 12.0 }));
        assert!(
            plan_actions(&req).is_empty(),
            "an x/y-only packet must not also plan a relative Move"
        );
        assert_eq!(absolute_position(&req), Some((1920, 12)));
    }

    #[tokio::test]
    async fn test_relative_movement_does_not_produce_absolute_position() {
        // Upstream reaches its absolute branch only when dx/dy are zero or
        // absent (x11remoteinput.cpp:192-197). A normal movement or click
        // packet must not report an absolute position.
        let req = request_from(serde_json::json!({ "dx": 10.5, "dy": -3.2 }));
        assert_eq!(absolute_position(&req), None);

        let click = request_from(serde_json::json!({ "singleclick": true }));
        assert_eq!(absolute_position(&click), None);
    }

    #[tokio::test]
    async fn test_absolute_position_ignores_zero_relative_delta() {
        // dx: 0.0 / dy: 0.0 present-but-zero must not block the absolute
        // arm: upstream's guard is `if (dx || dy)` (C++ truthiness — zero
        // is falsy), not "has the field at all"
        // (x11remoteinput.cpp:191-197). plan_actions already treats an
        // explicit zero delta as no relative motion (see
        // test_plan_scroll_maps_to_wheel_not_movement's sibling coverage
        // of the dx/dy==0 arm), so the same packet's x/y must still reach
        // absolute_position.
        let req = request_from(serde_json::json!({ "dx": 0.0, "dy": 0.0, "x": 500.0, "y": 250.0 }));
        assert!(plan_actions(&req).is_empty());
        assert_eq!(absolute_position(&req), Some((500, 250)));
    }

    #[tokio::test]
    async fn test_scale_abs_coord_rounds_and_clamps() {
        // Pins the fixed-range scaling documented on scale_abs_coord:
        // round-to-nearest, then clamp into [0, ABS_RANGE_MAX].
        assert_eq!(scale_abs_coord(0.0), 0);
        assert_eq!(scale_abs_coord(1920.0), 1920);
        assert_eq!(scale_abs_coord(1920.4), 1920);
        assert_eq!(scale_abs_coord(1920.5), 1921); // round-half-away-from-zero
        assert_eq!(scale_abs_coord(-5.0), 0, "negative coordinates clamp to 0");
        assert_eq!(
            scale_abs_coord(f64::from(ABS_RANGE_MAX) + 100.0),
            ABS_RANGE_MAX,
            "coordinates beyond the fixed range clamp to ABS_RANGE_MAX"
        );
        assert_eq!(scale_abs_coord(f64::MAX), ABS_RANGE_MAX);
        assert_eq!(scale_abs_coord(f64::MIN), 0);
        assert_eq!(
            scale_abs_coord(f64::NAN),
            0,
            "NaN must not panic or escape the clamp"
        );
    }

    #[tokio::test]
    async fn test_on_connected_sends_keyboardstate() {
        // kdeconnect-kde sends this the moment a device connects:
        // MousepadPlugin::connected() builds a
        // kdeconnect.mousepad.keyboardstate packet and sets a "state" bool
        // from hasKeyboardSupport() (plugins/mousepad/mousepadplugin.cpp:63-70).
        // kdeconnect-android reads it into isKeyboardEnabled and greys out
        // its keyboard button when false (MousePadPlugin.kt:26-29).
        //
        // new_without_input() has no uinput device, so it cannot type, so
        // it must report state = false. That is a deliberate divergence:
        // upstream omits the field when it has no backend and Android then
        // defaults to true (MousePadPlugin.kt:27).
        let plugin = MousepadPlugin::new_without_input();
        let packets = plugin.on_connected("device1");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.mousepad.keyboardstate");
        assert_eq!(
            packets[0].body.get("state"),
            Some(&serde_json::Value::Bool(false))
        );
    }
}
