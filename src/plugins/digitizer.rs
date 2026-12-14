//! Digitizer plugin
//!
//! Single Responsibility: Handle incoming KDE Connect digitizer packets and inject
//! them as absolute input events using Linux uinput.

use std::sync::{Arc, RwLock};

use evdev::{
    uinput::{VirtualDevice, VirtualDeviceBuilder},
    AbsoluteAxisCode, AttributeSet, EventType, InputEvent, KeyCode,
};
use serde::{Deserialize, Serialize};
use tracing::{error, info};

use crate::config::alerts::Occasion;
use crate::plugins::plugin::Plugin;
use crate::plugins::DesktopPopups;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

/// Tool names AS THEY APPEAR ON THE WIRE. Android sends the Kotlin enum's
/// `.name`, which is capitalized: kdeconnect-android
/// .../plugins/digitizer/ToolEvent.kt:17-20 declares `enum class Tool { Pen,
/// Rubber }` and DigitizerPlugin.kt:69 sends `packet["tool"] = it.name`.
/// kdeconnect-kde matches the same literals in
/// plugins/digitizer/toolevent.h:12-13 (TOOL_PEN "Pen", TOOL_RUBBER
/// "Rubber"). Lowercase spellings have never been on the wire; the
/// comparison stays case-SENSITIVE so that stays visible.
const TOOL_PEN: &str = "Pen";
const TOOL_RUBBER: &str = "Rubber";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigitizerEvent {
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub touching: Option<bool>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub pressure: Option<f64>,
}

struct DigitizerSession {
    device: VirtualDevice,
    width: i32,
    height: i32,
}

pub struct DigitizerPlugin {
    sessions: RwLock<std::collections::HashMap<String, DigitizerSession>>,
    popups: Arc<DesktopPopups>,
    /// Where a tablet comes from.
    builder: fn() -> std::io::Result<VirtualDeviceBuilder<'static>>,
}

impl Default for DigitizerPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl DigitizerPlugin {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(std::collections::HashMap::new()),
            popups: Arc::default(),
            builder: VirtualDevice::builder,
        }
    }

    pub fn with_popups(mut self, popups: Arc<DesktopPopups>) -> Self {
        self.popups = popups;
        self
    }

    /// Whoever draws looks at the tablet, and would wonder.
    async fn say_it_failed(&self, device_id: &str) {
        let summary = |name: &str| tr!("Cannot draw here with {name}", name);
        let body = tr!(
            "This program may not make a drawing tablet. See \"The phone's mouse and \
             keyboard do nothing\" in docs/troubleshooting.md."
        );
        self.popups
            .show(device_id, Occasion::Problem, summary, body)
            .await;
    }

    fn start_session(
        &self,
        device_id: &str,
        width: i32,
        height: i32,
        resolution_x: i32,
        resolution_y: i32,
    ) -> Result<()> {
        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::BTN_TOOL_PEN);
        keys.insert(KeyCode::BTN_TOOL_RUBBER);
        keys.insert(KeyCode::BTN_TOUCH);

        let mut abs_axes = AttributeSet::<AbsoluteAxisCode>::new();
        abs_axes.insert(AbsoluteAxisCode::ABS_X);
        abs_axes.insert(AbsoluteAxisCode::ABS_Y);
        abs_axes.insert(AbsoluteAxisCode::ABS_PRESSURE);

        let mut builder = (self.builder)()?;
        let dev_name = format!("rust-connect digitizer ({})", device_id);
        builder = builder.name(&dev_name);
        builder = builder.with_keys(&keys)?;

        let abs_x_info = evdev::UinputAbsSetup::new(
            AbsoluteAxisCode::ABS_X,
            evdev::AbsInfo::new(
                0,
                0,
                (width - 1).clamp(0, 100000),
                0,
                0,
                resolution_x.clamp(0, 100000),
            ),
        );
        let abs_y_info = evdev::UinputAbsSetup::new(
            AbsoluteAxisCode::ABS_Y,
            evdev::AbsInfo::new(
                0,
                0,
                (height - 1).clamp(0, 100000),
                0,
                0,
                resolution_y.clamp(0, 100000),
            ),
        );
        let abs_pressure_info = evdev::UinputAbsSetup::new(
            AbsoluteAxisCode::ABS_PRESSURE,
            evdev::AbsInfo::new(0, 0, 1023, 0, 0, 0),
        );

        builder = builder.with_absolute_axis(&abs_x_info)?;
        builder = builder.with_absolute_axis(&abs_y_info)?;
        builder = builder.with_absolute_axis(&abs_pressure_info)?;

        let virtual_device = builder.build()?;

        let mut sessions = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        sessions.insert(
            device_id.to_string(),
            DigitizerSession {
                device: virtual_device,
                width,
                height,
            },
        );

        info!(device_id = %device_id, "Started digitizer session");
        Ok(())
    }

    /// Nothing without a session.
    fn draws(&self, device_id: &str, body: &serde_json::Value) -> Result<std::io::Result<()>> {
        let mut sessions = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        let Some(session) = sessions.get_mut(device_id) else {
            return Ok(Ok(()));
        };
        let events = build_digitizer_events(device_id, body, session.width, session.height)?;
        if events.is_empty() {
            return Ok(Ok(()));
        }
        Ok(session.device.emit(&events))
    }

    fn end_session(&self, device_id: &str) {
        let mut sessions = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        if sessions.remove(device_id).is_some() {
            info!(device_id = %device_id, "Ended digitizer session");
        }
    }
}

/// Read a peer-supplied integer field as an i32.
///
/// Absent (or null) reads as `None`. A present value that is not an
/// integer inside i32 is a bad packet body: `as i32` used to wrap it
/// (i32::MAX + 1 became i32::MIN), and the clamp into the session bounds
/// then turned that wrap into a plausible-looking coordinate.
///
/// Digitizer values drive input, so an unusable one refuses the packet
/// (plugins::peer_value).
fn peer_i32(device_id: &str, body: &serde_json::Value, key: &str) -> Result<Option<i32>> {
    super::peer_value::action(device_id, body, key, super::peer_value::as_i32)
}

/// Build the uinput event batch for one `kdeconnect.digitizer` body.
///
/// Pure on purpose: no session, no `/dev/uinput`, so the wire-shape mapping
/// is testable on any machine. Returns an empty vec when the body carries
/// nothing actionable; a non-empty batch always ends with SYN_REPORT.
pub(super) fn build_digitizer_events(
    device_id: &str,
    body: &serde_json::Value,
    width: i32,
    height: i32,
) -> Result<Vec<InputEvent>> {
    use super::peer_value::action as read;
    use serde_json::Value;
    let mut events = Vec::new();

    let active = read(device_id, body, "active", Value::as_bool)?;

    if active == Some(false) {
        // A release reads nothing else, so no other bad value can stop
        // the release: the pen would stay down.
        events.push(InputEvent::new(
            EventType::KEY.0,
            KeyCode::BTN_TOOL_PEN.0,
            0,
        ));
        events.push(InputEvent::new(
            EventType::KEY.0,
            KeyCode::BTN_TOOL_RUBBER.0,
            0,
        ));
        events.push(InputEvent::new(EventType::KEY.0, KeyCode::BTN_TOUCH.0, 0));
        events.push(InputEvent::new(
            EventType::ABSOLUTE.0,
            AbsoluteAxisCode::ABS_PRESSURE.0,
            0,
        ));
        events.push(InputEvent::new(
            EventType::ABSOLUTE.0,
            AbsoluteAxisCode::ABS_X.0,
            0,
        ));
        events.push(InputEvent::new(
            EventType::ABSOLUTE.0,
            AbsoluteAxisCode::ABS_Y.0,
            0,
        ));
    } else {
        let touching = read(device_id, body, "touching", Value::as_bool)?;
        let tool = read(device_id, body, "tool", |v| {
            v.as_str().filter(|t| *t == TOOL_PEN || *t == TOOL_RUBBER)
        })?;
        // Pressure is only read while touching: a lift (`touching: false`)
        // must release whatever else the packet carries. Android may report
        // a little over 1.0 (clamped below, as before); a negative one is
        // unusable and refuses the packet.
        let pressure = if touching == Some(false) {
            None
        } else {
            read(device_id, body, "pressure", |v| {
                v.as_f64().filter(|p| *p >= 0.0)
            })?
        };
        let x = peer_i32(device_id, body, "x")?.map(|v| v.clamp(0, width - 1));
        let y = peer_i32(device_id, body, "y")?.map(|v| v.clamp(0, height - 1));
        if let Some(touching) = touching {
            if touching {
                events.push(InputEvent::new(EventType::KEY.0, KeyCode::BTN_TOUCH.0, 1));
            } else {
                events.push(InputEvent::new(EventType::KEY.0, KeyCode::BTN_TOUCH.0, 0));
                events.push(InputEvent::new(
                    EventType::ABSOLUTE.0,
                    AbsoluteAxisCode::ABS_PRESSURE.0,
                    0,
                ));
            }
        }

        if let Some(tool) = tool {
            events.push(InputEvent::new(
                EventType::KEY.0,
                KeyCode::BTN_TOOL_PEN.0,
                i32::from(tool == TOOL_PEN),
            ));
            events.push(InputEvent::new(
                EventType::KEY.0,
                KeyCode::BTN_TOOL_RUBBER.0,
                i32::from(tool == TOOL_RUBBER),
            ));
        }

        if let Some(x) = x {
            events.push(InputEvent::new(
                EventType::ABSOLUTE.0,
                AbsoluteAxisCode::ABS_X.0,
                x,
            ));
        }

        if let Some(y) = y {
            events.push(InputEvent::new(
                EventType::ABSOLUTE.0,
                AbsoluteAxisCode::ABS_Y.0,
                y,
            ));
        }

        if touching.unwrap_or(true) {
            if let Some(pressure) = pressure {
                let pressure_val = (pressure * 1023.0).clamp(0.0, 1023.0) as i32;
                events.push(InputEvent::new(
                    EventType::ABSOLUTE.0,
                    AbsoluteAxisCode::ABS_PRESSURE.0,
                    pressure_val,
                ));
            }
        }
    }

    if !events.is_empty() {
        events.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
    }
    Ok(events)
}

#[async_trait::async_trait]
impl Plugin for DigitizerPlugin {
    fn name(&self) -> &str {
        "digitizer"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![
            "kdeconnect.digitizer.session".to_string(),
            "kdeconnect.digitizer".to_string(),
        ]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![]
    }

    async fn on_disconnected(&self, device_id: &str) {
        self.end_session(device_id);
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        let body = &packet.body;

        if packet.packet_type == "kdeconnect.digitizer.session" {
            let action = super::peer_value::action(device_id, body, "action", |v| {
                v.as_str().filter(|a| *a == "start" || *a == "end")
            })?;
            if let Some(action) = action {
                if action == "start" {
                    let width = peer_i32(device_id, body, "width")?.unwrap_or(0);
                    let height = peer_i32(device_id, body, "height")?.unwrap_or(0);
                    let resolution_x = peer_i32(device_id, body, "resolutionX")?.unwrap_or(0);
                    let resolution_y = peer_i32(device_id, body, "resolutionY")?.unwrap_or(0);

                    if width > 0 && height > 0 {
                        if let Err(e) =
                            self.start_session(device_id, width, height, resolution_x, resolution_y)
                        {
                            error!(device_id = %device_id, error = %e, "Failed to start digitizer session");
                            self.say_it_failed(device_id).await;
                        }
                    }
                } else if action == "end" {
                    self.end_session(device_id);
                }
            }
        } else if packet.packet_type == "kdeconnect.digitizer" {
            if let Err(e) = self.draws(device_id, body)? {
                error!(device_id = %device_id, error = %e, "Failed to emit digitizer events");
                // As upstream (linuxdigitizerimpl.cpp:163-173): one popup,
                // not one for each movement.
                self.end_session(device_id);
                self.say_it_failed(device_id).await;
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[tokio::test]
    async fn a_tablet_that_cannot_be_made_is_said_so() {
        use crate::plugins::desktop_popup::registry_with;
        let mut plugin = DigitizerPlugin::new();
        plugin.builder = || Err(std::io::ErrorKind::PermissionDenied.into());
        plugin.popups.enable(registry_with("phone", "Tablet").await);
        let start = serde_json::json!({
            "action": "start", "width": 100, "height": 100, "resolutionX": 1, "resolutionY": 1,
        });
        let start = Packet::new("kdeconnect.digitizer.session".to_string(), start);
        plugin.handle_packet("phone", start).await.expect("heard");
        let draw = serde_json::json!({ "active": true, "x": 1, "y": 1 });
        let draw = Packet::new("kdeconnect.digitizer".to_string(), draw);
        plugin.handle_packet("phone", draw).await.expect("heard");
        let shown = plugin.popups.shown.lock().unwrap().clone();
        assert_eq!(shown.len(), 1, "once, not for each movement");
        assert_eq!(shown[0].0, "Cannot draw here with Tablet");
    }

    /// Value of a KEY event with this code, or None when the batch omits it.
    fn key_value(events: &[InputEvent], code: u16) -> Option<i32> {
        events
            .iter()
            .find(|e| e.event_type().0 == EventType::KEY.0 && e.code() == code)
            .map(|e| e.value())
    }

    /// Value of an ABSOLUTE event with this code, or None when omitted.
    fn abs_value(events: &[InputEvent], code: u16) -> Option<i32> {
        events
            .iter()
            .find(|e| e.event_type().0 == EventType::ABSOLUTE.0 && e.code() == code)
            .map(|e| e.value())
    }

    /// EXACT body a tablet sends for a pen stroke: `tool` is the Kotlin enum
    /// name, capitalized (kdeconnect-android .../digitizer/ToolEvent.kt:17-20,
    /// DigitizerPlugin.kt:69). The values come from the upstream-derived
    /// fixture tests/fixtures/upstream-wire/digitizer/pen_stroke.json.
    #[tokio::test]
    async fn test_capitalized_pen_activates_pen_tool() {
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/digitizer/pen_stroke.json"),
            )
            .expect("digitizer/pen_stroke.json"),
        )
        .expect("digitizer/pen_stroke.json parses");
        let events = build_digitizer_events("d", &body, 1000, 1000).expect("digitizer events");
        assert_eq!(key_value(&events, KeyCode::BTN_TOOL_PEN.0), Some(1));
        assert_eq!(key_value(&events, KeyCode::BTN_TOOL_RUBBER.0), Some(0));
    }

    /// The eraser end of the stylus (ToolEvent.kt:19 `Rubber`; kdeconnect-kde
    /// plugins/digitizer/toolevent.h:13 TOOL_RUBBER "Rubber"). Values from
    /// tests/fixtures/upstream-wire/digitizer/rubber_stroke.json.
    #[tokio::test]
    async fn test_capitalized_rubber_activates_rubber_tool() {
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/digitizer/rubber_stroke.json"),
            )
            .expect("digitizer/rubber_stroke.json"),
        )
        .expect("digitizer/rubber_stroke.json parses");
        let events = build_digitizer_events("d", &body, 1000, 1000).expect("digitizer events");
        assert_eq!(key_value(&events, KeyCode::BTN_TOOL_PEN.0), Some(0));
        assert_eq!(key_value(&events, KeyCode::BTN_TOOL_RUBBER.0), Some(1));
    }

    /// Regression: lowercase "pen" is what this plugin used to compare
    /// against, and it has never appeared on the wire. It must activate
    /// nothing, so a future "let's accept both" edit has to argue for
    /// itself. A tool outside "Pen"/"Rubber" is unusable: the packet is
    /// refused and emits nothing (plugins::peer_value).
    #[tokio::test]
    async fn test_lowercase_pen_activates_nothing() {
        let body = serde_json::json!({ "touching": true, "tool": "pen" });
        assert!(build_digitizer_events("d", &body, 1000, 1000).is_err());
    }

    /// `active: false` ends the stroke: every button released, axes zeroed.
    #[tokio::test]
    async fn test_active_false_releases_everything() {
        let body = serde_json::json!({ "active": false });
        let events = build_digitizer_events("d", &body, 1000, 1000).expect("digitizer events");
        assert_eq!(key_value(&events, KeyCode::BTN_TOOL_PEN.0), Some(0));
        assert_eq!(key_value(&events, KeyCode::BTN_TOOL_RUBBER.0), Some(0));
        assert_eq!(key_value(&events, KeyCode::BTN_TOUCH.0), Some(0));
        assert_eq!(
            abs_value(&events, AbsoluteAxisCode::ABS_PRESSURE.0),
            Some(0)
        );
    }

    /// Coordinates are clamped into the session the phone declared with
    /// `kdeconnect.digitizer.session` (DigitizerPlugin.kt:45-53).
    #[tokio::test]
    async fn test_coordinates_clamped_to_session_bounds() {
        let body = serde_json::json!({ "tool": "Pen", "x": 99999, "y": -5 });
        let events = build_digitizer_events("d", &body, 800, 600).expect("digitizer events");
        assert_eq!(abs_value(&events, AbsoluteAxisCode::ABS_X.0), Some(799));
        assert_eq!(abs_value(&events, AbsoluteAxisCode::ABS_Y.0), Some(0));
    }

    /// A coordinate that FITS in i32 but sits far below the screen is
    /// clamped, not refused: the range check is about the width of the
    /// number, the clamp is about where the pen is.
    #[tokio::test]
    async fn test_coordinate_at_i32_min_is_clamped_not_refused() {
        let body = serde_json::json!({ "x": i32::MIN });
        let events = build_digitizer_events("d", &body, 800, 600).expect("digitizer events");
        assert_eq!(abs_value(&events, AbsoluteAxisCode::ABS_X.0), Some(0));
    }

    /// A body with nothing actionable produces no batch, hence no SYN.
    #[tokio::test]
    async fn test_empty_body_produces_no_events() {
        let events = build_digitizer_events("d", &serde_json::json!({}), 800, 600)
            .expect("digitizer events");
        assert!(events.is_empty());
    }

    /// A coordinate outside i32 is a bad packet body, not something to
    /// wrap: `as i32` turned i32::MAX + 1 into i32::MIN, and the clamp
    /// into the session bounds then turned that wrap into a plausible 0.
    #[tokio::test]
    async fn test_coordinate_outside_i32_is_refused() {
        for (key, field) in [("x", "x"), ("y", "y")] {
            let body = serde_json::json!({ key: i32::MAX as i64 + 1 });
            let error = build_digitizer_events("d", &body, 1000, 1000)
                .expect_err("a coordinate outside i32 must be refused");
            let message = error.to_string();
            assert!(
                message.contains(&format!(
                    "unusable value for {field:?}: {}",
                    i32::MAX as i64 + 1
                )),
                "error must name the offending field and value: {message}"
            );
        }
    }

    /// A release (`active: false`) does not use the coordinates, so a bad
    /// one must not stop it: the pen and touch buttons would stay down.
    #[tokio::test]
    async fn test_release_with_a_bad_coordinate_still_releases() {
        let body = serde_json::json!({ "active": false, "x": i32::MAX as i64 + 1 });
        let events =
            build_digitizer_events("d", &body, 1000, 1000).expect("the release goes through");
        assert!(
            events
                .iter()
                .any(|e| e.code() == KeyCode::BTN_TOUCH.0 && e.value() == 0),
            "BTN_TOUCH is released"
        );
    }

    /// A present coordinate that is not an integer (a float, a string, an
    /// unsigned value past i64) is refused, not read as absent.
    #[tokio::test]
    async fn test_coordinate_of_the_wrong_type_is_refused() {
        for value in [
            serde_json::json!(1.5),
            serde_json::json!("12"),
            serde_json::json!(u64::MAX),
        ] {
            let body = serde_json::json!({ "x": value });
            assert!(
                build_digitizer_events("d", &body, 1000, 1000).is_err(),
                "x = {value} must be refused"
            );
        }
    }

    /// The same for the session dimensions: a width outside i32 used to
    /// wrap to a negative number, which silently skipped the session
    /// start instead of saying why.
    #[tokio::test]
    async fn test_session_dimension_outside_i32_is_refused() {
        for (key, field) in [
            ("width", "width"),
            ("height", "height"),
            ("resolutionX", "resolutionX"),
            ("resolutionY", "resolutionY"),
        ] {
            let plugin = DigitizerPlugin::new();
            let packet = Packet::new(
                "kdeconnect.digitizer.session".to_string(),
                serde_json::json!({
                    "action": "start",
                    "width": 800,
                    "height": 600,
                    key: i32::MAX as i64 + 1,
                }),
            );
            let error = plugin
                .handle_packet("dev-1", packet)
                .await
                .expect_err("a session dimension outside i32 must be refused");
            let message = error.to_string();
            assert!(
                message.contains(&format!(
                    "unusable value for {field:?}: {}",
                    i32::MAX as i64 + 1
                )),
                "error must name the offending field and value: {message}"
            );
        }
    }

    #[tokio::test]
    async fn test_digitizer_capabilities() {
        let plugin = DigitizerPlugin::new();
        assert_eq!(plugin.name(), "digitizer");
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.digitizer".to_string()));
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.digitizer.session".to_string()));
        assert!(plugin.outgoing_capabilities().is_empty());
    }

    /// Whatever of a session there is goes with the connection, through the
    /// builder seam the neighbouring tests use and without a real uinput device.
    #[tokio::test]
    async fn a_session_ends_with_the_connection() {
        use crate::plugins::desktop_popup::registry_with;
        let mut plugin = DigitizerPlugin::new();
        plugin.builder = || Err(std::io::ErrorKind::PermissionDenied.into());
        plugin.popups.enable(registry_with("phone", "Tablet").await);
        let start = serde_json::json!({
            "action": "start", "width": 100, "height": 100, "resolutionX": 1, "resolutionY": 1,
        });
        let start = Packet::new("kdeconnect.digitizer.session".to_string(), start);
        plugin.handle_packet("phone", start).await.expect("heard");

        plugin.on_disconnected("phone").await;
        assert!(
            plugin.sessions.read().unwrap().is_empty(),
            "no session is left behind"
        );

        let draw = serde_json::json!({ "active": true, "x": 1, "y": 1 });
        let draw = Packet::new("kdeconnect.digitizer".to_string(), draw);
        let shown_before = plugin.popups.shown.lock().unwrap().len();
        plugin.handle_packet("phone", draw).await.expect("heard");
        assert_eq!(
            plugin.popups.shown.lock().unwrap().len(),
            shown_before,
            "an event for a device without a session produces nothing"
        );
    }
}
