//! Mousepad plugin
//!
//! Single Responsibility: Handle kdeconnect.mousepad.request packets
//! for remote input (keyboard/mouse) from the phone.
//! What is to be done goes to `desktop_input`, which does it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use evdev::KeyCode;
use tracing::{debug, info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;

use super::desktop_input::{DesktopInput, InputAction, Modifiers, Queued, FULL_WIDTH, MAX_WAIT};
use super::plugin::Plugin;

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
    /// See `move_to` for the decision and `scale_abs_coord` for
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

impl Modifiers {
    fn from_request(req: &MousepadRequest) -> Self {
        Self {
            ctrl: req.ctrl,
            alt: req.alt,
            shift: req.shift,
            super_key: req.super_key,
        }
    }
}

/// Text is refused whole if it would make the queue longer than this.
/// Pointer input waits its turn behind typed text (a click that overtook
/// it would send the rest to another window), so this is also how long
/// text can hold the pointer up.
const MAX_WAIT_FOR_TEXT: Duration = Duration::from_secs(10);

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
            move_to(req)
        } else {
            vec![InputAction::Move { dx, dy }]
        }
    } else {
        move_to(req)
    }
}

/// The absolute pointer position, when that is ALL the packet carries: in
/// upstream's order this comes only after the click/key chain, and only when
/// dx/dy are zero or absent (x11remoteinput.cpp:191-197,
/// waylandremoteinput.cpp:521-524).
fn move_to(req: &MousepadRequest) -> Vec<InputAction> {
    if req.x.is_none() && req.y.is_none() {
        return vec![];
    }
    vec![InputAction::MoveTo {
        x: scale_abs_coord(req.x.unwrap_or(0.0)),
        y: scale_abs_coord(req.y.unwrap_or(0.0)),
    }]
}

/// Maps a wire coordinate onto the fixed `FULL_WIDTH` logical range.
///
/// DIVERGENCE, documented: upstream's x/y are the *sender's* real screen
/// pixel coordinates (kdeconnect-kde XWarpPointer takes them verbatim —
/// x11remoteinput.cpp:196-197 — and `pointerMotionAbsolute` forwards them
/// unchanged to libei/the portal — waylandremoteinput.cpp:394-401,
/// 523-524). That is only meaningful when sender and receiver share a
/// screen, which is true for upstream's sole in-process producer
/// (shareinputdevicesremote) and never true for a real network peer. Even
/// if one did send real pixels, nothing says of which screen, so incoming coordinates are rounded and
/// clamped directly into `[0, FULL_WIDTH]` with no separate
/// normalization step. A peer that sends coordinates already within that
/// range lands correctly; no real display exceeds 65535px in either
/// dimension, so clamping there costs nothing in practice.
fn scale_abs_coord(v: f64) -> i32 {
    v.round().clamp(0.0, FULL_WIDTH as f64) as i32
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
            // A `key` from the phone is text, never a key name:
            // kdeconnect-android sends the already-shifted character a key
            // produced (KeyListenerView.kt:97-114) or a whole string the
            // on-screen keyboard committed (KeyInputConnection.kt:13-16,
            // MousePadPlugin.kt:182-186), and names keys only through
            // `specialKey`. kdeconnect-kde types such text one character at
            // a time too (waylandremoteinput.cpp:448-452).
            let typed = |ch| InputAction::Type { ch, mods };
            return text.chars().map(typed).collect();
        }
    }

    vec![]
}

#[derive(Default)]
pub struct MousepadPlugin {
    events_received: AtomicUsize,
    input: Arc<DesktopInput>,
    /// The devices that hold the left button down.
    dragging: Mutex<HashSet<String>>,
}

impl MousepadPlugin {
    pub fn new(input: Arc<DesktopInput>) -> Self {
        Self {
            events_received: AtomicUsize::new(0),
            input,
            dragging: Mutex::default(),
        }
    }

    fn dragging(&self) -> MutexGuard<'_, HashSet<String>> {
        self.dragging.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The device can no longer let go of the button itself.
    fn lets_go(&self, device_id: &str) {
        let mut dragging = self.dragging();
        if dragging.remove(device_id) && dragging.is_empty() {
            self.input
                .send(vec![InputAction::ButtonUp(KeyCode::BTN_LEFT)], MAX_WAIT);
        }
    }

    pub fn events_received(&self) -> usize {
        self.events_received.load(Ordering::SeqCst)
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
        vec![
            "kdeconnect.mousepad.keyboardstate".to_string(),
            "kdeconnect.mousepad.echo".to_string(),
        ]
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
        // We report whether there is a way to the desktop, because without
        // one we cannot type.
        let state = self.input.is_ready();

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

    async fn on_disconnected(&self, device_id: &str) {
        self.lets_go(device_id);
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
        // 0 is "no special key" (upstream's guard is 0 < code < 33), and so
        // is the -1 that `kdeconnect-cli --send-keys` puts beside its text.
        // Any other code with no key behind it is unusable, not a
        // fall-through to `key`. A click or scroll comes first in the chain
        // and leaves the keys unused, so it is not refused for them.
        let has_text = req.key.as_deref().is_some_and(|text| !text.is_empty());
        let is_none = |code| code == 0 || (code == -1 && has_text);
        let keys_used = !clicks_or_scrolls(&req);
        if let Some(code) = req.special_key.filter(|code| !is_none(*code) && keys_used) {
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

        debug!(
            device_id = %device_id,
            actions = actions.len(),
            event = "mousepad_input",
            "Planned mousepad input actions"
        );

        if actions.is_empty() {
            return Ok(None);
        }

        let types =
            |a: &InputAction| matches!(a, InputAction::Type { .. } | InputAction::KeyPress { .. });
        let confirmed = actions.iter().any(types).then(|| echo(&packet.body));
        let keys = actions
            .iter()
            .filter(|a| matches!(a, InputAction::Type { .. }))
            .count();
        let (field, limit) = if keys > 0 {
            ("key", MAX_WAIT_FOR_TEXT)
        } else {
            ("input", MAX_WAIT)
        };
        let drags = match actions[..] {
            [InputAction::ButtonDown(_)] => Some(true),
            [InputAction::ButtonUp(_)] => Some(false),
            _ => None,
        };
        match self.input.send(actions, limit) {
            Queued::Yes => {
                match drags {
                    Some(true) => drop(self.dragging().insert(device_id.to_string())),
                    Some(false) => drop(self.dragging().remove(device_id)),
                    None => {}
                }
                info!(
                    device_id = %device_id,
                    event = "mousepad_queued",
                    "Queued mousepad input"
                );
                return Ok(confirmed.flatten().map(|echo| vec![echo]));
            }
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
            Queued::Nowhere => {}
        }

        Ok(None)
    }
}

/// Keys confirmed to a device that asks for it, which shows them as typed.
/// In the form both Android and GSConnect send; KDE Connect leaves out one
/// without `key`.
fn echo(request: &serde_json::Value) -> Option<Packet> {
    if request["sendAck"] != true {
        return None;
    }
    let mut body = serde_json::json!({ "key": "", "isAck": true });
    for field in ["key", "specialKey", "shift", "ctrl", "alt", "super"] {
        if let Some(value) = request.get(field) {
            body[field] = value.clone();
        }
    }
    let kind = "kdeconnect.mousepad.echo".to_string();
    Some(Packet::new(kind, body))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::plugins::desktop_input::{on_us_keys, registers, Step, KEY_GAP, POINTER_GAP};
    use std::str::FromStr;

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
        let plugin = MousepadPlugin::default();
        assert!(!plugin
            .outgoing_capabilities()
            .contains(&"kdeconnect.mousepad.request".to_string()));
    }

    #[tokio::test]
    async fn test_mousepad_plugin_name() {
        let plugin = MousepadPlugin::default();
        assert_eq!(plugin.name(), "mousepad");
    }

    #[tokio::test]
    async fn test_mousepad_capabilities() {
        let plugin = MousepadPlugin::default();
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
        let plugin = MousepadPlugin::default();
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
        let plugin = MousepadPlugin::default();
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
        let plugin = MousepadPlugin::default();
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
        let plugin = MousepadPlugin::default();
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

        let plugin = MousepadPlugin::default();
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
    }

    #[tokio::test]
    async fn test_text_beside_no_special_key_is_typed() {
        let handle = |body| async {
            let kind = "kdeconnect.mousepad.request".to_string();
            let plugin = MousepadPlugin::default();
            plugin
                .handle_packet("device1", Packet::new(kind, body))
                .await
        };
        // `kdeconnect-cli --send-keys` sends -1 for none (kdeconnect-cli.cpp).
        for code in [-1, 0] {
            let body = serde_json::json!({ "specialKey": code, "key": "a" });
            let req: MousepadRequest = serde_json::from_value(body.clone()).unwrap();
            let mods = Modifiers::from_request(&req);
            assert_eq!(plan_actions(&req), [InputAction::Type { ch: 'a', mods }]);
            assert!(handle(body).await.is_ok(), "code {code}");
        }
        let (plugin, seen, go) = recording_plugin();
        drop(go);
        let body = serde_json::json!({ "specialKey": -1, "key": "a" });
        let handled = plugin.handle_packet("device1", mousepad_packet(body));
        handled.await.unwrap();
        drop(plugin);
        let typed = |step| matches!(step, Step::Did(InputAction::Type { ch: 'a', .. }));
        assert!(seen.iter().any(typed));
        // Unusable (plugins::peer_value): the `key` beside it is not typed.
        for body in [
            serde_json::json!({ "specialKey": 33 }),
            serde_json::json!({ "specialKey": 33, "key": "a" }),
            serde_json::json!({ "specialKey": -1, "key": "" }),
        ] {
            assert!(handle(body).await.is_err());
        }
    }

    #[tokio::test]
    async fn test_handle_ack() {
        let plugin = MousepadPlugin::default();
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
        let plugin = MousepadPlugin::default();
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
            let want: Vec<(KeyCode, Modifiers)> = case["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| {
                    let mods = k[1].as_str().unwrap();
                    let mods = Modifiers {
                        ctrl: mods.contains("ctrl"),
                        alt: mods.contains("alt"),
                        shift: mods.contains("shift"),
                        super_key: mods.contains("super"),
                    };
                    (KeyCode::from_str(k[0].as_str().unwrap()).unwrap(), mods)
                })
                .collect();
            let keys = plan_actions(&req).into_iter().filter_map(on_us_keys);
            assert_eq!(keys.collect::<Vec<_>>(), want, "{}", case["why"]);
        }
    }

    /// A plugin whose input reports each step.
    fn recording_plugin() -> (
        MousepadPlugin,
        std::sync::mpsc::Receiver<Step>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (input, seen, go) = DesktopInput::recording();
        (MousepadPlugin::new(Arc::new(input)), seen, go)
    }

    fn mousepad_packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.mousepad.request".to_string(), body)
    }

    /// A drag ends with the device that began it.
    #[tokio::test]
    async fn a_button_is_let_go_when_the_device_is_gone() {
        let (plugin, seen, go) = recording_plugin();
        drop(go);
        let hold = || mousepad_packet(serde_json::json!({ "singlehold": true }));
        let release = || mousepad_packet(serde_json::json!({ "singlerelease": true }));
        plugin.handle_packet("a", hold()).await.unwrap();
        plugin.handle_packet("b", hold()).await.unwrap();
        // The other one still holds it, and one that let go does nothing.
        plugin.on_disconnected("a").await;
        plugin.on_disconnected("a").await;
        plugin.on_disconnected("b").await;
        plugin.handle_packet("a", hold()).await.unwrap();
        plugin.handle_packet("a", release()).await.unwrap();
        plugin.on_disconnected("a").await;
        drop(plugin);
        let did = seen.iter().filter_map(|step| match step {
            Step::Did(action) => Some(action),
            Step::Paused(_) => None,
        });
        let (down, up) = (
            InputAction::ButtonDown(KeyCode::BTN_LEFT),
            InputAction::ButtonUp(KeyCode::BTN_LEFT),
        );
        let want = [&down, &down, &up, &down, &up];
        assert_eq!(did.collect::<Vec<_>>().iter().collect::<Vec<_>>(), want);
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
                let is_key = matches!(action, InputAction::Type { .. });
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

    #[tokio::test]
    async fn test_keys_are_confirmed_to_who_asks() {
        let (input, _seen, _go) = DesktopInput::recording();
        let plugin = MousepadPlugin::new(Arc::new(input));
        let answer = |body| plugin.handle_packet("phone", mousepad_packet(body));
        let asks = serde_json::json!({ "key": "a", "shift": true, "ctrl": false, "sendAck": true });
        let echo = answer(asks).await.unwrap().expect("an echo");
        assert_eq!(echo.len(), 1);
        assert_eq!(echo[0].packet_type, "kdeconnect.mousepad.echo");
        let expected =
            serde_json::json!({ "key": "a", "shift": true, "ctrl": false, "isAck": true });
        assert_eq!(echo[0].body, expected);
        let special = serde_json::json!({ "specialKey": 12, "sendAck": true });
        let echo = answer(special).await.unwrap().expect("an echo");
        let expected = serde_json::json!({ "key": "", "specialKey": 12, "isAck": true });
        assert_eq!(echo[0].body, expected);
        for silent in [
            serde_json::json!({ "key": "a" }),
            serde_json::json!({ "key": "a", "sendAck": false }),
            serde_json::json!({ "singleclick": true, "sendAck": true }),
            serde_json::json!({ "dx": 1.0, "dy": 1.0, "sendAck": true }),
            serde_json::json!({ "key": "", "sendAck": true }),
        ] {
            assert!(answer(silent.clone()).await.unwrap().is_none(), "{silent}");
        }

        // Nothing was typed.
        let nowhere = MousepadPlugin::default();
        let asks = mousepad_packet(serde_json::json!({ "key": "a", "sendAck": true }));
        assert!(nowhere
            .handle_packet("phone", asks)
            .await
            .unwrap()
            .is_none());
    }

    /// The device registers every special key, or the kernel drops it.
    #[test]
    fn test_the_device_registers_every_special_key() {
        for code in 1..=32 {
            let k = special_key_code(code).unwrap();
            assert!(registers(k), "specialKey {code} ({k:?}) not registered");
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
            vec![InputAction::Type {
                ch: 'a',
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
        assert_eq!(plan_actions(&req), [InputAction::MoveTo { x: 1920, y: 12 }]);
    }

    #[tokio::test]
    async fn test_relative_movement_does_not_produce_absolute_position() {
        // Upstream reaches its absolute branch only when dx/dy are zero or
        // absent (x11remoteinput.cpp:192-197). A normal movement or click
        // packet must not report an absolute position.
        let req = request_from(serde_json::json!({ "dx": 10.5, "dy": -3.2, "x": 1.0 }));
        assert_eq!(plan_actions(&req), [InputAction::Move { dx: 10, dy: -3 }]);

        let click = request_from(serde_json::json!({ "singleclick": true, "x": 1.0 }));
        let left = InputAction::Click(KeyCode::BTN_LEFT);
        assert_eq!(plan_actions(&click), [left]);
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
        // the absolute arm.
        let req = request_from(serde_json::json!({ "dx": 0.0, "dy": 0.0, "x": 500.0, "y": 250.0 }));
        assert_eq!(plan_actions(&req), [InputAction::MoveTo { x: 500, y: 250 }]);
    }

    #[tokio::test]
    async fn test_scale_abs_coord_rounds_and_clamps() {
        // Pins the fixed-range scaling documented on scale_abs_coord:
        // round-to-nearest, then clamp into [0, FULL_WIDTH].
        assert_eq!(scale_abs_coord(0.0), 0);
        assert_eq!(scale_abs_coord(1920.0), 1920);
        assert_eq!(scale_abs_coord(1920.4), 1920);
        assert_eq!(scale_abs_coord(1920.5), 1921); // round-half-away-from-zero
        assert_eq!(scale_abs_coord(-5.0), 0, "negative coordinates clamp to 0");
        assert_eq!(
            scale_abs_coord(f64::from(FULL_WIDTH) + 100.0),
            FULL_WIDTH,
            "coordinates beyond the fixed range clamp to FULL_WIDTH"
        );
        assert_eq!(scale_abs_coord(f64::MAX), FULL_WIDTH);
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
        // The default has no way to the desktop, so it cannot type, so
        // it must report state = false. That is a deliberate divergence:
        // upstream omits the field when it has no backend and Android then
        // defaults to true (MousePadPlugin.kt:27).
        let plugin = MousepadPlugin::default();
        let packets = plugin.on_connected("device1");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet_type, "kdeconnect.mousepad.keyboardstate");
        assert_eq!(
            packets[0].body.get("state"),
            Some(&serde_json::Value::Bool(false))
        );
    }
}
