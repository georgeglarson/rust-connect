//! Presenter plugin
//!
//! Single Responsibility: Handle kdeconnect.presenter packets from the phone
//! (laser-pointer style relative movement): as a pointer drawn over the
//! screen (`pointer`), or as motion of the mouse through `desktop_input`, in
//! one queue with that of the mousepad plugin.
//!
//! Wire shape (upstream-verified against the Android app, the oracle):
//! - Pointer: `{"dx": <float>, "dy": <float>}` — fractions of the screen
//!   dimension. kdeconnect-android PresenterPlugin.kt:77-82
//!   (`np["dx"] = xDelta.toDouble(); np["dy"] = yDelta.toDouble()`).
//! - Stop: `{"stop": true}` — kdeconnect-android PresenterPlugin.kt:84-88.
//!
//! There are NO next/previous/fullscreen fields in kdeconnect.presenter
//! packets (the pre-cut implementation invented them as booleans). The
//! Android presenter sends slide navigation as `kdeconnect.mousepad.request`
//! packets with an integer `specialKey` (PAGE_DOWN=next, PAGE_UP=previous,
//! F5=fullscreen, ESC=end) — kdeconnect-android PresenterPlugin.kt:53-74 —
//! which the mousepad plugin handles.
//!
//! What desktops do with each action:
//! - dx/dy: GSConnect moves the real pointer by (dx*1000, dy*1000)
//!   (gsconnect src/service/plugins/presenter.js:40-44); kdeconnect-kde
//!   accumulates them into a 0..1 overlay position
//!   (kdeconnect-kde plugins/presenter/presenterplugin.cpp:92-93). Which of
//!   the two it is here is a setting of each device.
//! - stop: kdeconnect-kde destroys its overlay (presenterplugin.cpp:69-73);
//!   GSConnect ignores it (presenter.js:45-48).
//!
//! Capability honesty: incoming-only. kdeconnect-kde declares
//! SupportedPacketType=["kdeconnect.presenter"], OutgoingPacketType=[]
//! (kdeconnect_presenter.json); GSConnect likewise (presenter.js:15-16).
//! We never send presenter packets, so we must not advertise it outgoing.

mod pointer;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::{debug, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;
use crate::utils::overlay;

use super::desktop_input::{DesktopInput, InputAction, Queued, MAX_WAIT};
use super::plugin::Plugin;
use super::{DeviceSettingsStore, PresenterPointer};
use pointer::{Look, Pointer, Told};

/// Pixels of pointer travel per full-screen fraction of dx/dy.
/// GSConnect uses dx*1000 (gsconnect src/service/plugins/presenter.js:42-43).
const POINTER_SCALE: f64 = 1000.0;

/// Body of a kdeconnect.presenter packet.
/// Field names/types per kdeconnect-android PresenterPlugin.kt:77-88.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PresenterRequest {
    #[serde(default)]
    pub dx: Option<f64>,
    #[serde(default)]
    pub dy: Option<f64>,
    #[serde(default)]
    pub stop: bool,
}

/// Converts a fractional delta into whole pixels, carrying the sub-pixel
/// remainder across calls so small movements accumulate instead of
/// rounding away to zero.
fn scaled_pixels(delta: f64, remainder: &mut f64) -> i32 {
    // B2 (2026-09-02 audit, corrected 09-03): the remainder is shared by
    // every device, so an infinite `total`
    // would turn every later movement from any device into a
    // max-magnitude jump until a `stop`. serde_json never yields a
    // non-finite f64 (`1e400`, `NaN`, `Infinity` are all parse errors),
    // but a finite `1e308` parses and overflows once scaled, so the
    // check has to sit on the scaled sum, not on the raw delta.
    let total = delta * POINTER_SCALE + *remainder;
    if !total.is_finite() {
        return 0;
    }
    let whole = total.round() as i32;
    *remainder = total - f64::from(whole);
    whole
}

/// The part of a pixel that is left of the movements so far.
#[derive(Default)]
struct Remainder {
    x: f64,
    y: f64,
}

/// The mouse, moved by parts of the screen.
#[derive(Default)]
struct Mouse {
    remainder: Mutex<Remainder>,
    input: Arc<DesktopInput>,
}

impl Mouse {
    fn remainder(&self) -> MutexGuard<'_, Remainder> {
        self.remainder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn moves(&self, dx: f64, dy: f64) -> Queued {
        let (dx, dy) = {
            let mut remainder = self.remainder();
            (
                scaled_pixels(dx, &mut remainder.x),
                scaled_pixels(dy, &mut remainder.y),
            )
        };
        if (dx, dy) == (0, 0) {
            return Queued::Yes;
        }
        let movement = vec![InputAction::Move { dx, dy }];
        self.input.send(movement, MAX_WAIT)
    }
}

#[derive(Default)]
pub struct PresenterPlugin {
    events_received: AtomicUsize,
    mouse: Arc<Mouse>,
    device_settings: Arc<DeviceSettingsStore>,
    /// `None` where nothing may be drawn over the screen.
    pointer: Option<Pointer>,
}

impl PresenterPlugin {
    pub fn new(input: Arc<DesktopInput>) -> Self {
        Self {
            mouse: Arc::new(Mouse {
                input,
                ..Mouse::default()
            }),
            ..Self::default()
        }
    }

    pub fn with_device_settings(mut self, settings: Arc<DeviceSettingsStore>) -> Self {
        self.device_settings = settings;
        self
    }

    /// Draw over the screen of this computer. Never over that of whoever
    /// runs the tests.
    pub fn with_pointer_on_screen(self) -> Self {
        if cfg!(any(test, feature = "test-helpers")) {
            return self;
        }
        self.with_pointer(Box::new(overlay::on_this_screen))
    }

    fn with_pointer(mut self, open: Box<pointer::Open>) -> Self {
        let mouse = self.mouse.clone();
        let instead = move |dx, dy| {
            let _ = mouse.moves(dx, dy);
        };
        self.pointer = Pointer::new(open, Box::new(instead))
            .inspect_err(|e| warn!(error = %e, event = "presenter_pointer_unavailable", "Could not start the thread of the pointer"))
            .ok();
        self
    }

    /// What the device moves, if not the mouse.
    fn pointer_of(&self, device_id: &str) -> Option<(&Pointer, Look)> {
        let look = match self.device_settings.get(device_id).presenter_pointer {
            PresenterPointer::RedDot => Look::RedDot,
            PresenterPointer::Electric => Look::Electric,
            PresenterPointer::Mouse => return None,
        };
        Some((self.pointer.as_ref()?, look))
    }

    fn stop(&self, device_id: &str) {
        *self.mouse.remainder() = Remainder::default();
        if let Some(pointer) = &self.pointer {
            let device_id = device_id.to_string();
            pointer.tell(Told::Stop { device_id });
        }
    }

    pub fn events_received(&self) -> usize {
        self.events_received.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Plugin for PresenterPlugin {
    fn name(&self) -> &str {
        "presenter"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec!["kdeconnect.presenter".to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![]
    }

    /// The sub-pixel remainder is shared by every device on the single
    /// uinput handle; a device that vanishes mid-gesture must not leave
    /// its fraction behind for the next one (2026-09-02 audit, B2).
    async fn on_disconnected(&self, device_id: &str) {
        self.stop(device_id);
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        // Input: an unusable field refuses the packet (plugins::peer_value).
        let req: PresenterRequest = super::peer_value::action_body(device_id, &packet.body)?;
        // A delta whose scaled pixels do not fit an i32 is unusable: refused
        // before it can reach the movement remainder every device shares.
        for (key, delta) in [("dx", req.dx), ("dy", req.dy)] {
            if let Some(delta) = delta {
                let scaled = delta * POINTER_SCALE;
                // One pixel of headroom: the carried remainder (under one
                // pixel) is added before the cast.
                if !(scaled.is_finite() && scaled.abs() <= f64::from(i32::MAX) - 1.0) {
                    return Err(super::peer_value::refuse(
                        device_id,
                        key,
                        &delta.to_string(),
                    ));
                }
            }
        }

        self.events_received.fetch_add(1, Ordering::SeqCst);

        if req.stop {
            debug!(
                device_id = %device_id,
                event = "presenter_stop",
                "Presenter: pointer mode stopped"
            );
            self.stop(device_id);
        } else if req.dx.is_some() || req.dy.is_some() {
            let dx = req.dx.unwrap_or(0.0);
            let dy = req.dy.unwrap_or(0.0);
            debug!(
                device_id = %device_id,
                dx = dx,
                dy = dy,
                event = "presenter_pointer",
                "Presenter: pointer movement"
            );
            if let Some((pointer, look)) = self.pointer_of(device_id) {
                pointer.tell(Told::Move {
                    device_id: device_id.to_string(),
                    look,
                    dx,
                    dy,
                });
            } else if let Queued::Full(waiting) = self.mouse.moves(dx, dy) {
                let waiting = format!("a movement with {waiting:?} of input waiting");
                return Err(super::peer_value::refuse(device_id, "dx", &waiting));
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::super::desktop_input::Step;
    use super::*;

    #[tokio::test]
    async fn test_presenter_plugin_name() {
        let plugin = PresenterPlugin::default();
        assert_eq!(plugin.name(), "presenter");
    }

    #[tokio::test]
    async fn test_presenter_capabilities() {
        let plugin = PresenterPlugin::default();
        // Incoming-only, matching kdeconnect-kde (kdeconnect_presenter.json)
        // and GSConnect (presenter.js:15-16): we never send presenter packets.
        assert!(plugin
            .incoming_capabilities()
            .contains(&"kdeconnect.presenter".to_string()));
        assert!(plugin.outgoing_capabilities().is_empty());
    }

    #[tokio::test]
    async fn test_handle_pointer_exact_android_shape() {
        // Upstream wire literal — see fixture provenance
        // tests/fixtures/upstream-wire/provenance.yaml: presenter/pointer.json
        // cited against kdeconnect-android PresenterPlugin.kt:77-82.
        let plugin = PresenterPlugin::default();
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/presenter/pointer.json"),
            )
            .expect("presenter/pointer.json"),
        )
        .expect("presenter/pointer.json parses");
        let packet = Packet::new("kdeconnect.presenter".to_string(), body);
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert_eq!(plugin.events_received(), 1);
    }

    #[tokio::test]
    async fn test_handle_stop_exact_android_shape() {
        // Upstream wire literal — see fixture provenance
        // tests/fixtures/upstream-wire/provenance.yaml: presenter/stop.json
        // cited against kdeconnect-android PresenterPlugin.kt:84-88.
        let plugin = PresenterPlugin::default();
        let body: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/upstream-wire/presenter/stop.json"),
            )
            .expect("presenter/stop.json"),
        )
        .expect("presenter/stop.json parses");
        let packet = Packet::new("kdeconnect.presenter".to_string(), body);
        assert!(plugin.handle_packet("device1", packet).await.is_ok());
        assert_eq!(plugin.events_received(), 1);
    }

    /// Each device has its own pointer, which is the mouse if that is set.
    #[tokio::test]
    async fn a_device_moves_what_is_set_for_it() {
        let (input, steps, _) = DesktopInput::recording();
        let (tell, seen) = std::sync::mpsc::channel();
        let settings = Arc::new(DeviceSettingsStore::default());
        let mouse = PresenterPointer::Mouse;
        let set = settings.change("b", |s| s.presenter_pointer = mouse);
        set.await.expect("set");
        let plugin = PresenterPlugin::new(Arc::new(input))
            .with_device_settings(settings)
            .with_pointer(Box::new(move || {
                tell.send(()).expect("told");
                Err(std::io::ErrorKind::Unsupported.into())
            }));
        let second = std::time::Duration::from_secs(5);
        for (device_id, is_drawn) in [("b", false), ("a", true), ("b", false)] {
            let body = serde_json::json!({ "dx": 0.01, "dy": 0.0 });
            let packet = Packet::new("kdeconnect.presenter".to_string(), body);
            plugin.handle_packet(device_id, packet).await.expect("ok");
            // Here both end up as the mouse: nothing can be drawn.
            let step = loop {
                match steps.recv_timeout(second).expect("moved") {
                    Step::Did(action) => break action,
                    Step::Paused(_) => {}
                }
            };
            assert_eq!(step, InputAction::Move { dx: 10, dy: 0 });
            assert_eq!(seen.try_recv().is_ok(), is_drawn, "{device_id}");
        }
    }

    #[tokio::test]
    async fn test_bogus_legacy_fields_are_ignored() {
        // The pre-cut implementation invented {"next": true} / {"previous": true}
        // bodies. No upstream version of the Android app has ever sent those in
        // a kdeconnect.presenter packet (slide navigation goes through
        // kdeconnect.mousepad.request specialKey — PresenterPlugin.kt:53-74).
        // Unknown fields must parse cleanly and inject nothing.
        let plugin = PresenterPlugin::default();
        for body in [
            serde_json::json!({ "next": true }),
            serde_json::json!({ "previous": true }),
            serde_json::json!({}),
        ] {
            let packet = Packet::new("kdeconnect.presenter".to_string(), body);
            assert!(plugin.handle_packet("device1", packet).await.is_ok());
        }
        assert_eq!(plugin.events_received(), 3);
    }

    #[tokio::test]
    async fn test_presenter_request_defaults() {
        let req: PresenterRequest =
            serde_json::from_value(serde_json::json!({})).expect("Value expected to be present");
        assert!(req.dx.is_none());
        assert!(req.dy.is_none());
        assert!(!req.stop);
    }

    /// B2 (2026-09-02 audit, corrected 09-03): the sub-pixel remainder is
    /// shared by every device, so one poisoned
    /// value turns every later movement from any device into a
    /// max-magnitude jump until a `stop`. The wire cannot deliver a
    /// non-finite float (serde_json rejects `1e400`, `NaN`, and `Infinity`),
    /// but it delivers `1e308` fine, and `1e308 * POINTER_SCALE` overflows
    /// to infinity after a raw-delta finite check. The guard has to sit on
    /// the scaled sum.
    #[tokio::test]
    async fn test_scaled_pixels_survives_finite_delta_that_overflows_when_scaled() {
        let wire: serde_json::Result<PresenterRequest> = serde_json::from_str(r#"{"dx": 1e400}"#);
        assert!(
            wire.is_err(),
            "serde_json accepted 1e400; the non-finite gate is live after all"
        );
        let wire: PresenterRequest =
            serde_json::from_str(r#"{"dx": 1e308}"#).expect("1e308 is a valid JSON number");
        let delta = wire.dx.expect("dx present");
        assert!(delta.is_finite());

        let mut rem = 0.0;
        let _ = scaled_pixels(delta, &mut rem);
        assert!(
            rem.is_finite(),
            "remainder poisoned by a finite delta: {rem}"
        );
        assert_eq!(scaled_pixels(0.0123, &mut rem), 12);
    }

    /// Boundary case for the same guard: not reachable from the wire (see
    /// above), kept so the guard's contract is stated for direct callers.
    #[tokio::test]
    async fn test_scaled_pixels_ignores_non_finite_delta() {
        let mut rem = 0.0;
        assert_eq!(scaled_pixels(f64::INFINITY, &mut rem), 0);
        assert_eq!(scaled_pixels(f64::NAN, &mut rem), 0);
        assert!(rem.is_finite(), "remainder poisoned: {rem}");
        assert_eq!(scaled_pixels(0.0123, &mut rem), 12);
    }

    #[tokio::test]
    async fn test_scaled_pixels_basic() {
        let mut rem = 0.0;
        // 0.0123 of a screen at 1000px/screen (GSConnect scale) = 12.3px → 12.
        assert_eq!(scaled_pixels(0.0123, &mut rem), 12);
        // Negative direction.
        assert_eq!(scaled_pixels(-0.0456, &mut 0.0), -46);
    }

    #[tokio::test]
    async fn test_scaled_pixels_accumulates_subpixel_remainder() {
        // 0.0004 of a screen = 0.4px per event. Each event alone rounds to 0
        // or 1, but over 5 events the emitted total must be 2px (5 * 0.4)
        // instead of losing the motion to rounding.
        let mut rem = 0.0;
        let emitted: Vec<i32> = (0..5).map(|_| scaled_pixels(0.0004, &mut rem)).collect();
        assert_eq!(emitted[0], 0);
        assert_eq!(emitted.iter().sum::<i32>(), 2);
    }

    /// What is left of a move is not kept for the next device once the
    /// connection ends.
    #[tokio::test]
    async fn what_is_left_of_a_move_ends_with_the_connection() {
        let (input, _steps, _) = DesktopInput::recording();
        let plugin = PresenterPlugin::new(Arc::new(input));
        let body = serde_json::json!({ "dx": 0.0004, "dy": 0.0004 });
        let packet = Packet::new("kdeconnect.presenter".to_string(), body);
        plugin.handle_packet("device1", packet).await.expect("ok");
        {
            let rem = plugin.mouse.remainder();
            assert!(rem.x != 0.0, "a move of 0.0004 leaves part of a pixel");
            assert!(rem.y != 0.0, "a move of 0.0004 leaves part of a pixel");
        }
        plugin.on_disconnected("device1").await;
        let rem = plugin.mouse.remainder();
        let default = Remainder::default();
        assert_eq!((rem.x, rem.y), (default.x, default.y));
    }
}
