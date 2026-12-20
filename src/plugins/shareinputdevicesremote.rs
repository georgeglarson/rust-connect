//! Another computer's mouse and keyboard on this one
//!
//! Single Responsibility: where the pointer of a computer that shares its
//! input (`kdeconnect.shareinputdevices.request`) comes in, and when it goes
//! back. `plugins/shareinputdevicesremote` in kdeconnect-kde. What it does
//! in between arrives as `kdeconnect.mousepad.request`, which the mousepad
//! plugin carries out; here only its way is followed.
//!
//! Unlike KDE's, the way ends at the edge of the screens, as the pointer
//! does, so it is never lost beyond them. And who shares its input gets it
//! back at once where nothing can be done with it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde_json::json;
use tracing::{debug, info};

use super::desktop_input::{DesktopInput, InputAction, Queued, FULL_WIDTH, MAX_WAIT};
use super::plugin::Plugin;
use super::PluginSwitches;
use crate::protocol::types::Packet;
use crate::protocol::ConnectionManager;
use crate::utils::errors::Result;
use crate::utils::screens::{self, Screen};

const REQUEST: &str = "kdeconnect.shareinputdevices.request";
const RELEASE: &str = "kdeconnect.shareinputdevices";
const INPUT: &str = "kdeconnect.mousepad.request";

/// A side of a screen, numbered as in Qt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Top = 1,
    Left = 2,
    Right = 4,
    Bottom = 8,
}

impl Edge {
    /// Where one comes in who went out over there.
    fn opposite(left_by: i32) -> Option<Self> {
        match left_by {
            1 => Some(Self::Bottom),
            2 => Some(Self::Right),
            4 => Some(Self::Left),
            8 => Some(Self::Top),
            _ => None,
        }
    }

    /// The screen that is furthest out on this side.
    fn outermost(self, screens: &[Screen]) -> Option<Screen> {
        let out = |screen: &&Screen| match self {
            Self::Top => -i64::from(screen.y),
            Self::Left => -i64::from(screen.x),
            Self::Right => i64::from(screen.right()),
            Self::Bottom => i64::from(screen.bottom()),
        };
        // The first of several.
        screens.iter().rev().max_by_key(out).copied()
    }

    /// What distances are counted from on this side.
    fn corner(self, screen: Screen) -> (f64, f64) {
        let (x, y) = match self {
            Self::Top | Self::Left => (screen.x, screen.y),
            Self::Right => (screen.right(), screen.y),
            Self::Bottom => (screen.x, screen.bottom()),
        };
        (x.into(), y.into())
    }
}

#[derive(Deserialize)]
struct Enter {
    #[serde(rename = "exitEdge")]
    exit_edge: i32,
    #[serde(default)]
    deltax: f64,
    #[serde(default)]
    deltay: f64,
}

/// What of a request to the mousepad plugin moves the pointer.
#[derive(Deserialize)]
struct Movement {
    #[serde(default)]
    dx: Option<f64>,
    #[serde(default)]
    dy: Option<f64>,
    #[serde(default)]
    scroll: bool,
}

/// A pointer that is here.
#[derive(Debug, Clone, Copy)]
struct Guest {
    edge: Edge,
    screen: Screen,
    all: Screen,
    x: f64,
    y: f64,
    /// Where it left the other computer, from the corner of the edge there.
    left: (f64, f64),
}

impl Guest {
    fn enters(edge: Edge, screens: &[Screen], delta: (f64, f64)) -> Option<Self> {
        let screen = edge.outermost(screens)?;
        let (x, y) = edge.corner(screen);
        Some(Self {
            edge,
            screen,
            all: Screen::around(screens)?,
            x: within(x + delta.0, screen.x, screen.right()),
            y: within(y + delta.1, screen.y, screen.bottom()),
            left: delta,
        })
    }

    fn place(&self) -> InputAction {
        let part = |at: f64, start: i32, size: i32| {
            let part = (at - f64::from(start)) / f64::from(size);
            (part * f64::from(FULL_WIDTH)).round() as i32
        };
        InputAction::MoveTo {
            x: part(self.x, self.all.x, self.all.width),
            y: part(self.y, self.all.y, self.all.height),
        }
    }

    /// How far from where it came in it goes back out, once it does.
    fn moves(&mut self, dx: f64, dy: f64) -> Option<(f64, f64)> {
        let (x, y) = (self.x + dx, self.y + dy);
        let is_out = match self.edge {
            Edge::Top => y < self.screen.y.into(),
            Edge::Left => x < self.screen.x.into(),
            Edge::Right => x >= self.screen.right().into(),
            Edge::Bottom => y >= self.screen.bottom().into(),
        };
        if is_out {
            let corner = self.edge.corner(self.screen);
            return Some((x - corner.0, y - corner.1));
        }
        self.x = within(x, self.all.x, self.all.right());
        self.y = within(y, self.all.y, self.all.bottom());
        None
    }
}

/// On the last pixel at the most.
fn within(at: f64, start: i32, end: i32) -> f64 {
    at.max(start.into()).min(f64::from(end) - 1.0)
}

type Find = dyn Fn() -> std::io::Result<Vec<Screen>> + Send + Sync;

pub struct ShareInputDevicesRemotePlugin {
    input: Arc<DesktopInput>,
    /// Whether the mousepad plugin is on for a device.
    switches: Option<Arc<PluginSwitches>>,
    screens: Arc<Find>,
    guests: Mutex<HashMap<String, Guest>>,
    connections: Option<Arc<ConnectionManager>>,
}

impl ShareInputDevicesRemotePlugin {
    pub fn new(input: Arc<DesktopInput>) -> Self {
        Self {
            input,
            switches: None,
            screens: Arc::new(screens::of_this_computer),
            guests: Mutex::default(),
            connections: None,
        }
    }

    pub fn with_connection_manager(mut self, connections: Arc<ConnectionManager>) -> Self {
        self.connections = Some(connections);
        self
    }

    /// Nothing more is done with its input here. A computer that is still
    /// connected gets it back.
    async fn leaves(&self, device_id: &str) {
        let was_here = self.lock().remove(device_id);
        let (Some(connections), Some(guest)) = (&self.connections, was_here) else {
            return;
        };
        let to = device_id.to_string();
        for packet in release(guest.left).into_iter().flatten() {
            let sent = connections.send_farewell(&to, &packet);
            if let Err(e) = sent.await {
                debug!(device_id = %device_id, error = %e, event = "pointer_not_returned", "Could not tell the computer that its pointer is back");
            }
        }
    }

    pub fn with_switches(mut self, switches: Arc<PluginSwitches>) -> Self {
        self.switches = Some(switches);
        self
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Guest>> {
        self.guests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the plugin that carries out its input is on for it.
    fn can_move(&self, device_id: &str) -> bool {
        let switches = self.switches.as_ref();
        switches.is_none_or(|all| all.is_enabled("mousepad", device_id))
    }

    async fn enters(&self, device_id: &str, enter: &Enter) -> Option<Guest> {
        if !self.input.is_ready() || !self.can_move(device_id) {
            return None;
        }
        let edge = Edge::opposite(enter.exit_edge)?;
        let find = self.screens.clone();
        // It waits for the desktop.
        let screens = tokio::task::spawn_blocking(move || find()).await.ok()?;
        let screens = screens
            .inspect_err(|e| info!(error = %e, event = "screens_unknown", "Could not tell the size of the screens"))
            .ok()?;
        let guest = Guest::enters(edge, &screens, (enter.deltax, enter.deltay))?;
        let sent = self.input.send(vec![guest.place()], MAX_WAIT);
        matches!(sent, Queued::Yes).then_some(guest)
    }
}

fn release((x, y): (f64, f64)) -> Option<Vec<Packet>> {
    // Android and this program read whole numbers.
    let body = json!({ "releaseDeltax": x.round() as i32, "releaseDeltay": y.round() as i32 });
    Some(vec![Packet::new(RELEASE.to_string(), body)])
}

#[async_trait::async_trait]
impl Plugin for ShareInputDevicesRemotePlugin {
    fn name(&self) -> &str {
        "shareinputdevicesremote"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![INPUT.to_string(), REQUEST.to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![RELEASE.to_string()]
    }

    async fn on_disconnected(&self, device_id: &str) {
        self.leaves(device_id).await;
    }

    async fn forget(&self, device_id: &str) {
        self.leaves(device_id).await;
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type == REQUEST {
            let enter: Enter = super::peer_value::action_body(device_id, &packet.body)?;
            let guest = self.enters(device_id, &enter).await;
            info!(
                device_id = %device_id,
                exit_edge = enter.exit_edge,
                is_taken = guest.is_some(),
                event = "pointer_entered",
                "The pointer of another computer comes here"
            );
            let mut guests = self.lock();
            return Ok(match guest {
                Some(guest) => {
                    guests.insert(device_id.to_string(), guest);
                    None
                }
                None => {
                    guests.remove(device_id);
                    release((enter.deltax, enter.deltay))
                }
            });
        }
        let mut guests = self.lock();
        let Some(guest) = guests.get_mut(device_id) else {
            return Ok(None);
        };
        if !self.can_move(device_id) {
            let left = guest.left;
            guests.remove(device_id);
            return Ok(release(left));
        }
        // What else is wrong with it is for the mousepad plugin to say.
        let Ok(movement) = serde_json::from_value::<Movement>(packet.body) else {
            return Ok(None);
        };
        if movement.scroll {
            return Ok(None);
        }
        let (dx, dy) = (movement.dx.unwrap_or(0.0), movement.dy.unwrap_or(0.0));
        let Some(delta) = guest.moves(dx, dy) else {
            return Ok(None);
        };
        guests.remove(device_id);
        Ok(release(delta))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::desktop_input::Step;
    use super::*;

    const DESK: &str = "desk";

    const fn screen(x: i32, y: i32, width: i32, height: i32) -> Screen {
        Screen {
            x,
            y,
            width,
            height,
            pixels: (width, height),
        }
    }

    /// The second to the right of the first and lower.
    const TWO: [Screen; 2] = [screen(0, 0, 1000, 1000), screen(1000, 500, 1000, 500)];

    struct Here {
        plugin: ShareInputDevicesRemotePlugin,
        steps: std::sync::mpsc::Receiver<Step>,
    }

    fn here(screens: &'static [Screen]) -> Here {
        let (input, steps, _) = DesktopInput::recording();
        let mut plugin = ShareInputDevicesRemotePlugin::new(Arc::new(input));
        plugin.screens = Arc::new(move || Ok(screens.to_vec()));
        Here { plugin, steps }
    }

    impl Here {
        async fn hears(&self, kind: &str, body: serde_json::Value) -> Option<(i64, i64)> {
            let packet = Packet::new(kind.to_string(), body);
            let answer = self.plugin.handle_packet(DESK, packet).await.unwrap()?;
            assert_eq!(answer[0].packet_type, RELEASE);
            let part = |name: &str| answer[0].body[name].as_i64().unwrap();
            Some((part("releaseDeltax"), part("releaseDeltay")))
        }

        async fn enters(&self, edge: i32, x: f64, y: f64) -> Option<(i64, i64)> {
            let body = json!({ "exitEdge": edge, "deltax": x, "deltay": y });
            self.hears(REQUEST, body).await
        }

        async fn moves(&self, dx: f64, dy: f64) -> Option<(i64, i64)> {
            self.hears(INPUT, json!({ "dx": dx, "dy": dy })).await
        }

        fn went_to(&self) -> (i32, i32) {
            let second = std::time::Duration::from_secs(5);
            loop {
                if let Step::Did(InputAction::MoveTo { x, y }) =
                    self.steps.recv_timeout(second).unwrap()
                {
                    return (x, y);
                }
            }
        }
    }

    #[tokio::test]
    async fn one_whose_plugin_is_turned_off_is_not_here_any_more() {
        let here = here(&TWO);
        assert_eq!(here.enters(2, 0.0, 100.0).await, None);
        here.plugin.forget(DESK).await;
        assert_eq!(here.moves(5000.0, 0.0).await, None);
    }

    /// The switch is off by the time the plugin hears of it.
    #[tokio::test]
    async fn the_other_computer_gets_its_pointer_back_when_this_is_turned_off() {
        use crate::api::handlers::device_tests::{
            connect_paired_peer, test_state, OUR_ID, PEER_ID,
        };
        let (state, _dirs) = test_state();
        let (wire, ..) = connect_paired_peer(&state).await;
        let mut here = here(&TWO);
        here.plugin.connections = Some(state.connection_manager.clone());
        let peer = PEER_ID.to_string();
        let name = here.plugin.name();
        state.plugin_switches.set(&peer, name, false).await.unwrap();
        let enters = json!({ "exitEdge": 2, "deltax": 0.0, "deltay": 1.0 });
        let enters = Packet::new(REQUEST.to_string(), enters);
        assert!(here
            .plugin
            .handle_packet(PEER_ID, enters)
            .await
            .unwrap()
            .is_none());
        here.plugin.on_disconnected(PEER_ID).await;
        // Once is enough.
        here.plugin.forget(PEER_ID).await;
        let end = Packet::new("kdeconnect.ping".to_string(), json!({}));
        state
            .connection_manager
            .send_packet(&peer, &end)
            .await
            .unwrap();
        for want in [RELEASE, "kdeconnect.ping"] {
            let heard = wire.recv_packet(&OUR_ID.to_string()).await.unwrap();
            assert_eq!(heard.packet_type, want);
        }
    }

    /// Anywhere else, GNOME's corner that opens the overview among it, would
    /// be a jump.
    #[tokio::test]
    async fn a_pointer_that_is_not_taken_stays_where_it_left() {
        let none = here(&[]);
        assert_eq!(none.enters(2, 0.0, 412.6).await, Some((0, 413)));
        let mut off = here(&TWO);
        let switches = Arc::new(PluginSwitches::new(&Default::default(), None));
        off.plugin.switches = Some(switches.clone());
        assert_eq!(off.enters(8, 70.0, 0.0).await, None);
        switches.set(DESK, "mousepad", false).await.unwrap();
        assert_eq!(off.moves(1.0, 1.0).await, Some((70, 0)));
    }

    #[tokio::test]
    async fn it_comes_in_on_the_other_side_and_goes_back_over_it() {
        // Left there by which edge, how far along; where that is here, in
        // 2000ths of both screens; and one step back.
        for (edge, along, x, y, back, gone) in [
            (2, (0.0, 100.0), 1999, 1200, (2.0, 0.0), (1, 100)),
            (4, (0.0, 300.0), 0, 600, (-3.0, 1.0), (-3, 301)),
            (1, (200.0, 0.0), 200, 1998, (0.0, 4.0), (200, 3)),
            (8, (200.0, 5.0), 200, 10, (1.0, -9.0), (201, -4)),
        ] {
            let here = here(&TWO);
            assert_eq!(here.enters(edge, along.0, along.1).await, None);
            let at = here.went_to();
            let part = |part: i32| (f64::from(part) * 2000.0 / 65535.0).round() as i32;
            assert_eq!((part(at.0), part(at.1)), (x, y), "{edge}");
            assert_eq!(here.moves(0.0, 0.0).await, None);
            assert_eq!(here.moves(back.0, back.1).await, Some(gone), "{edge}");
            assert_eq!(here.moves(back.0, back.1).await, None, "only once");
        }
    }

    #[tokio::test]
    async fn it_stops_where_the_screens_end() {
        let here = here(&TWO);
        here.enters(4, 0.0, 300.0).await;
        assert_eq!(here.moves(9000.0, -9000.0).await, None);
        // On both screens, with the first one's edge as the way out.
        assert_eq!(here.moves(-1999.0, 10.0).await, None);
        let scroll = json!({ "dx": -5, "dy": 0, "scroll": true });
        assert_eq!(here.hears(INPUT, scroll).await, None);
        assert_eq!(here.hears(INPUT, json!({ "key": "a" })).await, None);
        assert_eq!(here.moves(-1.0, 0.0).await, Some((-1, 10)));
    }

    #[tokio::test]
    async fn it_goes_back_at_once_where_it_can_do_nothing() {
        assert_eq!(here(&[]).enters(4, 0.0, 9.0).await, Some((0, 9)));
        assert_eq!(here(&TWO).enters(3, 0.0, 9.0).await, Some((0, 9)));

        let mut nowhere = here(&TWO);
        nowhere.plugin.input = Arc::default();
        assert_eq!(nowhere.enters(4, 0.0, 9.0).await, Some((0, 9)));

        let only = crate::config::settings::PluginsConfig {
            disable: vec!["mousepad".to_string()],
            ..Default::default()
        };
        let mut off = here(&TWO);
        off.plugin = off
            .plugin
            .with_switches(Arc::new(PluginSwitches::new(&only, None)));
        assert_eq!(off.enters(4, 0.0, 9.0).await, Some((0, 9)));
    }

    /// Wherever it is by then, to where it left: nothing it does arrives
    /// any more.
    #[tokio::test]
    async fn it_goes_back_once_its_input_is_turned_off() {
        let mut here = here(&TWO);
        let switches = Arc::new(PluginSwitches::new(&Default::default(), None));
        here.plugin = here.plugin.with_switches(switches.clone());
        assert_eq!(here.enters(2, 0.0, 100.0).await, None);
        assert_eq!(here.moves(-5.0, 0.0).await, None);
        let off = switches.set(DESK, "mousepad", false).await;
        off.unwrap();
        assert_eq!(here.moves(-5.0, 0.0).await, Some((0, 100)));
        assert_eq!(here.moves(-5.0, 0.0).await, None);
    }

    #[tokio::test]
    async fn one_that_left_is_not_here_any_more() {
        let here = here(&TWO);
        here.enters(4, 0.0, 300.0).await;
        here.plugin.on_disconnected(DESK).await;
        assert_eq!(here.moves(-5.0, 0.0).await, None);
    }

    /// An upstream wire fixture: type and body.
    fn upstream(name: &str) -> serde_json::Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The keys of a JSON object.
    fn keys(body: &serde_json::Value) -> std::collections::BTreeSet<String> {
        body.as_object().unwrap().keys().cloned().collect()
    }

    /// The ask to take the pointer puts it at the edge opposite the one it
    /// left from: left there (exitEdge 2) is at the right edge here.
    #[tokio::test]
    async fn the_request_it_hears_enters_at_the_opposite_edge() {
        let wire = upstream("shareinputdevicesremote/request.json");
        let here = here(&TWO);
        assert_eq!(here.hears(REQUEST, wire["body"].clone()).await, None);
        let at = here.went_to();
        let part = |part: i32| (f64::from(part) * 2000.0 / 65535.0).round() as i32;
        assert_eq!((part(at.0), part(at.1)), (1999, 1600));
    }

    /// The pointer given back once it leaves where it came in is the packet
    /// upstream sends: the same type and the same keys.
    #[tokio::test]
    async fn the_release_it_sends_has_the_upstream_keys() {
        let wire = upstream("shareinputdevicesremote/release.json");
        let here = here(&TWO);
        assert_eq!(here.enters(2, 0.0, 100.0).await, None);
        let back = Packet::new(INPUT.to_string(), json!({ "dx": 2.0, "dy": 0.0 }));
        let answer = here
            .plugin
            .handle_packet(DESK, back)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer[0].packet_type, wire["type"]);
        assert_eq!(keys(&answer[0].body), keys(&wire["body"]));
    }
}
