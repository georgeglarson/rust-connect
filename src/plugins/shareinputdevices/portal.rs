//! Portal half of the ShareInputDevices producer (M2).
//!
//! Single Responsibility: drive the v1 InputCapture portal session
//! lifecycle over D-Bus and surface activation/deactivation/zones-
//! changed signals back to the M1 wire-shape planners.
//!
//! **D-Bus binding: raw zbus 6** (mirrors the mpris plugin's
//! `zbus_backend.rs`), **NOT ashpd**. Decision recorded in the M2
//! final message. Two reasons drove the call:
//!
//! 1. **Testability of the exact call sequence.** The brief mandates
//!    asserting `CreateSession caps=3 -> ConnectToEIS -> GetZones ->
//!    SetPointerBarriers -> Enable` with `ConnectToEIS strictly
//!    before Enable`. With raw zbus we own the call ordering inside
//!    `PortalSession::start`, and a fake D-Bus service on a private
//!    bus records the calls as they arrive. An ashpd wrapper would
//!    bundle the calls inside its `create_session`/`connect_to_eis`/
//!    `enable` methods, leaving the test to assert "did the wrapper
//!    drive these calls" — a layer further from the wire than the
//!    brief asks for.
//! 2. **Dependency weight.** ashpd 0.13 pulls in many additional
//!    transitive crates (screen-cast, secret-portal, etc.) for the
//!    ONE feature we need; the project explicitly minimises deps
//!    (`docs/functional-coverage.md` records this discipline).
//!    zbus is already in the tree for the mpris plugin.
//!
//! Upstream producer implementation cited throughout:
//! kdeconnect-kde `plugins/shareinputdevices/inputcapturesession.cpp`,
//! pinned f5ed3ed8 in the M1 provenance. Spec citations are to
//! `/usr/share/dbus-1/interfaces/org.freedesktop.portal.InputCapture.xml`
//! (v1 of the interface; of v2 only `CreateSession2` and `Start` are used).
//!
//! **v1 sequence** (`inputcapturesession.cpp:91-263`):
//!   1. CreateSession("", {handle_token, session_handle_token,
//!      capabilities:3}) → reply is the Request object path; the
//!      Response signal carries the actual results
//!      (session_handle = `o`), once the user has answered
//!      (`utils::portal::ask`). On v2 of the interface it is
//!      CreateSession2 and Start, which remembers the answer.
//!   2. ConnectToEIS(session_handle, {}) → `h` (fd). MUST precede
//!      Enable (spec InputCapture.xml:359-360). M2 stashes the fd
//!      into `PortalSession::_ei_fd`; M3 will wrap it in a libei /
//!      reis receiver.
//!   3. GetZones(session_handle, {handle_token}) → request → Response
//!      with results.zones = `a(uuii)`, results.zone_set = `u`.
//!   4. Compute the one barrier (pure: `barrier::plan_barrier`),
//!      then SetPointerBarriers(session_handle, {handle_token},
//!      [{barrier_id:1, position:(x1,y1,x2,y2) as `(iiii)`}], zone_set) →
//!      request → Response with results.failed_barriers = `au`. Empty
//!      ⇒ success; non-empty ⇒ portal refused; upstream logs and still
//!      enables (inputcapturesession.cpp:248-251); this code
//!      deliberately does not: log loudly, return an error, no Enable.
//!   5. Enable(session_handle, {}). Now capture is armed.
//!
//! **Signals** we listen on the InputCapture interface (one stream,
//! filtered by path/iface/member):
//! - `Activated(o, a{sv})` → options carry `activation_id u` +
//!   `cursor_position (dd)` + `barrier_id u`. Forward
//!   `(cursor_position - barrier.p1())` to the M1 planner seam —
//!   that's what becomes the wire's exitEdge/deltax/deltay
//!   (inputcapturesession.cpp:295-296). The M1 planner already
//!   knows the configured edge so the caller composes the final
//!   `ShareInputDevicesRequest` body.
//! - `Deactivated(o, a{sv})` → log; no wire side-effect on M2.
//! - `Disabled(o, a{sv})` → deactivate the plugin's session through
//!   the `on_disabled` callback, or set the pending-disabled latch
//!   when no callback is installed yet.
//! - `ZonesChanged(o, a{sv})` → Disable + re-GetZones +
//!   re-SetPointerBarriers + Enable. Upstream re-gets zones on
//!   ZonesChanged (inputcapturesession.cpp:321-329) and enables after
//!   every barrier set; the Disable is ours, for mutter (see
//!   `rearm_barriers`).
//!   The portal says zones may be invalidated by a monitor change;
//!   the cpp's only filter is `options.zone_set >= m_currentZoneSet`
//!   (we follow the same: discard if stale). portal-gnome sends no
//!   `zone_set`, so on GNOME the stale filter never applies.
//!
//! **Release path** (inputcapturesession.cpp:275-279): the M1
//! release callback invokes `PortalSession::release(deltax, deltay)`
//! which calls `Release(session_handle, {activation_id, cursor_position:
//! barrier.p1() + (deltax, deltay)})`. The cpp sends the position
//! only; the number keeps a later capture from being released.
//!
//! **Teardown** (inputcapturesession.cpp:116-124): Session.Close +
//! ei_unref. M2 does Close only; ei_unref is M3. M4 owns the receiver
//! across the dedicated-thread boundary; the disconnect watcher flips
//! `backend_available=false` but does NOT close the session (mirrors
//! the cpp's `~InputCaptureSession` keeping `m_session` alive across
//! EI death).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Late-binding slot for the portal's `Disabled` signal callback
/// (panel M4 round 2 fix — P2). The signal handler reads this and
/// invokes the closure if set; production wires
/// `mod.rs::do_deactivate`'s path here, tests leave it `None`.
pub(crate) type DisabledCallbackSlot = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};
use zbus::names::InterfaceName;
use zbus::wire::{Fd, OwnedObjectPath, OwnedVariant, Variant};
use zbus::{Connection, MessageStream};

use crate::plugins::shareinputdevices::barrier::{self, Barrier, Zone};
use crate::plugins::shareinputdevices::ei::EiReceiver;
use crate::plugins::shareinputdevices::Edge;
use crate::utils::errors::{Error, Result};
use crate::utils::portal;

fn internal(msg: impl Into<String>) -> Error {
    Error::Internal(msg.into())
}

/// Portal destination service name (the desktop multiplexer) and
/// object path. Mirrors the kdeconnect-kde `portalName()` /
/// `portalPath()` at `inputcapturesession.cpp:27-35`.
pub(crate) const PORTAL_DESTINATION: &str = "org.freedesktop.portal.Desktop";
pub(crate) const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub(crate) const INPUT_CAPTURE_IFACE: &str = "org.freedesktop.portal.InputCapture";
pub(crate) const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
pub(crate) const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

const KEYBOARD_AND_POINTER: u32 = 3;

/// How many portal signals may wait to be read.
const SIGNAL_QUEUE: std::num::NonZeroUsize = std::num::NonZeroUsize::new(16).unwrap();

/// Probe the portal at startup: interface present +
/// `SupportedCapabilities` has keyboard|pointer (bitmask 1|2) +
/// `version` >= 1. Returns true on the gate, false otherwise. This
/// is the gate the M1 plugin waited for: the plugin is
/// loader-registered unconditionally, and this probe's result (via
/// `backend_available`) is what gates the outgoing
/// `kdeconnect.shareinputdevices.request` advertisement.
///
/// Pure against a `Connection` (no `Arc`, no `Mutex`) so a fake
/// portal fixture (used by tests) can be probed with the same code
/// path. The brief's probe gate (lines 129-136) is the only caller.
pub async fn probe_portal_available(conn: &Connection) -> bool {
    portal::introduce(conn).await;
    // 1. version >= 1.
    let version = match read_property_u32(
        conn,
        PORTAL_DESTINATION,
        PORTAL_PATH,
        INPUT_CAPTURE_IFACE,
        "version",
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            warn!(
                error = %e,
                event = "shareinputdevices_portal_unavailable",
                "InputCapture portal: interface or version property unreadable; \
                 shareinputdevices plugin stays inert"
            );
            return false;
        }
    };
    if version < 1 {
        warn!(
            version,
            event = "shareinputdevices_portal_unavailable",
            "InputCapture portal reports version < 1; shareinputdevices plugin stays inert"
        );
        return false;
    }

    // 2. SupportedCapabilities bitmask has keyboard (1) | pointer (2).
    let caps = match read_property_u32(
        conn,
        PORTAL_DESTINATION,
        PORTAL_PATH,
        INPUT_CAPTURE_IFACE,
        "SupportedCapabilities",
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            warn!(
                error = %e,
                event = "shareinputdevices_portal_unavailable",
                "InputCapture portal: SupportedCapabilities unreadable; \
                 shareinputdevices plugin stays inert"
            );
            return false;
        }
    };
    if caps & 0b11 != 0b11 {
        warn!(
            capabilities = caps,
            event = "shareinputdevices_portal_unavailable",
            "InputCapture portal: SupportedCapabilities missing keyboard (1) or pointer (2); \
                 shareinputdevices plugin stays inert"
        );
        return false;
    }
    info!(
        version,
        capabilities = caps,
        event = "shareinputdevices_portal_available",
        "InputCapture portal probe passed; shareinputdevices plugin may advertise"
    );
    true
}

/// Read a single u32 D-Bus property via the standard
/// org.freedesktop.DBus.Properties.Get call. The reply body is a
/// D-Bus variant `v` per the spec; we unwrap it to u32. Raw zbus
/// keeps this self-contained — no `#[zbus::proxy]` macro required.
async fn read_property_u32(
    conn: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    property: &str,
) -> Result<u32> {
    let body: (String, String) = (interface.to_string(), property.to_string());
    let msg = conn
        .call_method(
            Some(destination),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &body,
        )
        .await
        .map_err(|e| internal(format!("Properties.Get({interface}.{property}): {e}")))?;
    // Spec: reply is a D-Bus variant. Unwrap it, then try to coerce
    // to u32 (covers u and possibly i).
    let v: zbus::wire::OwnedVariant = msg.body().deserialize().map_err(|e| {
        internal(format!(
            "Properties.Get({interface}.{property}) reply not a variant: {e}"
        ))
    })?;
    u32::try_from(v).map_err(|e| {
        internal(format!(
            "Properties.Get({interface}.{property}) variant not u32: {e}"
        ))
    })
}

/// A vardict option for InputCapture method calls. Outgoing only;
/// we build `a{sv}` directly. Keyed by owned `String` and carrying
/// `Variant<'static>` (so the body type is `HashMap<String, Variant<'static>>`
/// — no lifetime headaches at the call site).
///
/// The portal's vardicts carry a small fixed key set per call:
/// `handle_token` (s), `session_handle_token` (s), `capabilities`
/// (u), `cursor_position` ((dd)), `activation_id` (u). Keeping the
/// shape explicit at the type level means a regression in the wire
/// signature fails the test, not just the runtime.
#[derive(Debug, Clone, Default)]
pub(crate) struct Options {
    pairs: Vec<(String, Variant<'static>)>,
}

impl Options {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert_str(mut self, key: &str, value: &str) -> Self {
        self.pairs
            .push((key.to_string(), Variant::from(value.to_string())));
        self
    }
    pub fn insert_u32(mut self, key: &str, value: u32) -> Self {
        self.pairs.push((key.to_string(), Variant::U32(value)));
        self
    }
    /// `(dd)` shape — a tuple of two f64s. The portal's
    /// `cursor_position` is exactly this (spec
    /// InputCapture.xml:337-345, cpp :278 with `QPointF`).
    ///
    /// Built from the Rust tuple, NOT via `StructureBuilder`: that
    /// route wraps each field in a variant and puts `(vv)` on the
    /// wire, which a real portal rejects when it decodes the field
    /// as a `(dd)`. The barrier `position` field hit the same class
    /// of trap with the wrong aggregate shape — it now goes out as
    /// the spec's `(iiii)` struct; see `barrier_position`.
    pub fn insert_doubles(mut self, key: &str, x: f64, y: f64) -> Self {
        self.pairs.push((key.to_string(), Variant::from((x, y))));
        self
    }
    pub(crate) fn into_body(self) -> HashMap<String, Variant<'static>> {
        let mut m = HashMap::with_capacity(self.pairs.len());
        for (k, v) in self.pairs {
            m.insert(k, v);
        }
        m
    }
}

/// Wait for the Response signal for a SPECIFIC request path on the
/// shared `stream` (which has a portal-wide Response match rule
/// pre-registered; see `start()`). The match rule is path-less
/// because the request path is unknown until the method call
/// returns its Request object, and the portal emits the Response
/// signal INLINE inside the method handler — by the time we have
/// the path, the signal has already gone out. Registering a
/// path-specific rule after `call_method` would miss it.
///
/// Filters by path/iface/member in the loop. Returns the
/// `(response_code, results_vardict)` pair when the matching
/// Response signal arrives, or an Err when the wait times out.
async fn await_request_response(
    stream: &mut MessageStream,
    request_path: &str,
    timeout: Duration,
) -> Result<(u32, HashMap<String, OwnedVariant>)> {
    let iface: InterfaceName<'static> = REQUEST_IFACE
        .try_into()
        .map_err(|e| internal(format!("InterfaceName parse: {e}")))?;
    let member: zbus::names::MemberName<'static> = "Response"
        .try_into()
        .map_err(|e| internal(format!("MemberName parse: {e}")))?;
    let request_path = zbus::wire::ObjectPath::from_string_unchecked(request_path.to_string());
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(internal(format!(
                "Request Response timeout on {request_path}"
            )));
        }
        let remaining = deadline - now;
        let next = tokio::time::timeout(remaining, stream.next()).await;
        let msg = match next {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => return Err(internal(format!("MessageStream: {e}"))),
            Ok(None) => return Err(internal("MessageStream closed")),
            Err(_) => {
                return Err(internal(format!(
                    "Request Response timeout on {request_path}"
                )))
            }
        };
        let header = msg.header();
        if header.path().map(|p| p != &request_path).unwrap_or(true) {
            continue;
        }
        if header.interface().map(|i| i != &iface).unwrap_or(true) {
            continue;
        }
        if header.member().map(|m| m != &member).unwrap_or(true) {
            continue;
        }
        // Body: (u response, a{sv} results). Use OwnedVariant so the
        // results outlive the body — we drop the body at the end of
        // the loop iteration and the caller still needs the map.
        let body = msg.body();
        let (code, results): (u32, HashMap<String, OwnedVariant>) = body
            .deserialize()
            .map_err(|e| internal(format!("Request.Response body deserialize: {e}")))?;
        return Ok((code, results));
    }
}

/// Decode the `a(uuii)` zones vardict from a Response.results map.
///
/// The D-Bus signature is `(uuii)` per zone, which zvariant decodes
/// as a 4-element tuple `(width, height, x_offset, y_offset)`. We
/// re-pack it into the planner's `(x, y, width, height)` order.
fn decode_zones(results: &HashMap<String, OwnedVariant>) -> Result<Zones> {
    let zone_set = results
        .get("zone_set")
        .ok_or_else(|| internal("GetZones Response: missing zone_set"))?;
    let zone_set = u32::try_from(
        zone_set
            .try_clone()
            .map_err(|e| internal(format!("GetZones Response: zone_set try_clone: {e}")))?,
    )
    .map_err(|e| internal(format!("GetZones Response: zone_set is not u32: {e}")))?;
    let zones_v = results
        .get("zones")
        .ok_or_else(|| internal("GetZones Response: missing zones"))?
        .try_clone()
        .map_err(|e| internal(format!("GetZones Response: zones try_clone: {e}")))?;
    // zones is an array of `(uuii)` tuples — we decode as Vec<(u32,u32,i32,i32)>.
    let raw: Vec<(u32, u32, i32, i32)> = Vec::try_from(zones_v)
        .map_err(|e| internal(format!("GetZones Response: zones is not a(uuii): {e}")))?;
    let zones = raw
        .into_iter()
        .map(|(width, height, x, y)| Zone::new(x, y, width, height))
        .collect();
    Ok(Zones { zone_set, zones })
}

/// The `position` vardict value of a barrier entry: the `(iiii)`
/// struct `[x1, y1, x2, y2]`.
///
/// The spec and the impl spec both declare `position (iiii)` — a
/// struct, not an array. Mutter decodes it with
/// `g_variant_get(position, "(iiii)", ...)`
/// (meta-input-capture-session.c:890) and rejects an `ai`. Upstream
/// kdeconnect-kde sends `ai` (inputcapturesession.cpp:230) and works
/// on KDE only because Qt's demarshaller does not check aggregate type
/// (qdbusdemarshaller.cpp:340-353).
///
/// Audit: `docs/audits/shareinputdevices-producer-audit-2026-09-20.md`,
/// FINDING 1.
fn barrier_position(rect: &barrier::Barrier) -> Variant<'static> {
    Variant::from((rect.x1, rect.y1, rect.x2, rect.y2))
}

/// The portal's failure code for a non-zero Response is a u32:
/// 0 = success, 1 = user cancelled, 2 = "other". The cpp logs and
/// continues at non-zero (inputcapturesession.cpp:128-131, :169-172,
/// :243-246); we mirror — log loudly, do NOT advance the lifecycle.
fn require_success(code: u32, where_: &str) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(internal(format!(
            "{where_} Response non-zero: {code} (1=user-cancelled, 2=other)"
        )))
    }
}

/// Decode the `failed_barriers` key of a SetPointerBarriers Response
/// and leave out the barriers it refused; with none left the call failed.
///
/// A value that is not the spec's `au` is an ERROR, not an empty
/// list — the pre-fix decode (`unwrap_or_default`) turned a malformed
/// answer into "no barrier failed" and the caller carried on to
/// Enable while the portal had refused the barrier.
///
/// An absent key is read as "none failed", as before this change.
/// GNOME (inputcapture.c:1043-1090) and KDE always send the key, so
/// this only matters for a portal that leaves it out.
///
/// `where_` names the call the answer belongs to ("SetPointerBarriers"
/// or "SetPointerBarriers(rearm)") and goes into every message.
fn armed_barriers(
    mut planned: BTreeMap<Edge, Barrier>,
    results: &HashMap<String, OwnedVariant>,
    where_: &str,
) -> Result<BTreeMap<Edge, Barrier>> {
    let failed_v = results
        .get("failed_barriers")
        .map(|v| v.try_clone())
        .transpose()
        .map_err(|e| internal(format!("{where_} failed_barriers try_clone: {e}")))?;
    let failed: Vec<u32> = match failed_v {
        Some(v) => Vec::<u32>::try_from(v)
            .map_err(|e| internal(format!("{where_} failed_barriers decode: {e}")))?,
        None => Vec::new(),
    };
    if !failed.is_empty() {
        warn!(
            failed_barriers = ?failed,
            context = where_,
            event = "shareinputdevices_barriers_failed",
            "Portal refused one or more barriers"
        );
        planned.retain(|edge, _| !failed.contains(&barrier_id(*edge)));
        if planned.is_empty() {
            return Err(internal(format!(
                "{where_} reported failed_barriers={failed:?}"
            )));
        }
    }
    Ok(planned)
}

/// The id a barrier has with the portal: its edge, so that a crossing
/// names the edge whatever was armed before it.
fn barrier_id(edge: Edge) -> u32 {
    edge as u32
}

/// One barrier per edge.
fn plan_barriers(zones: &[Zone], edges: &BTreeSet<Edge>) -> Result<BTreeMap<Edge, Barrier>> {
    let planned: BTreeMap<_, _> = edges
        .iter()
        .filter_map(|edge| Some((*edge, barrier::plan_barrier(zones, *edge)?)))
        .collect();
    if planned.is_empty() {
        return Err(internal("no edge to put a barrier on"));
    }
    Ok(planned)
}

/// The `barriers` argument of `SetPointerBarriers`.
fn barrier_entries(planned: &BTreeMap<Edge, Barrier>) -> Vec<HashMap<String, Variant<'static>>> {
    let entry = |(edge, barrier): (&Edge, &Barrier)| {
        HashMap::from([
            ("barrier_id".to_string(), Variant::U32(barrier_id(*edge))),
            ("position".to_string(), barrier_position(barrier)),
        ])
    };
    planned.iter().map(entry).collect()
}

/// The barriers the portal watches, and the one the pointer went through
/// if it is not back.
struct Barriers {
    armed: BTreeMap<Edge, Barrier>,
    crossed: Option<Crossing>,
}

/// The pointer left this screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Crossing {
    activation_id: u32,
    edge: Edge,
    /// The top left of the barrier, which the positions from and for the
    /// other device are relative to (inputcapturesession.cpp:295-296,
    /// shareinputdevicesplugin.cpp:137).
    origin: (i32, i32),
    /// The devices it went to, once they are told.
    devices: Option<Vec<String>>,
}

impl Crossing {
    /// Where the pointer comes back: the other device counts from the
    /// barrier's origin, and may send any number.
    ///
    /// It comes back inside the screen. On the barrier itself, GNOME takes
    /// each move away from it for another crossing and keeps the pointer
    /// there.
    fn comes_back_at(&self, deltax: i32, deltay: i32) -> (f64, f64) {
        let (left, top) = self.origin;
        let (x, y) = (left.saturating_add(deltax), top.saturating_add(deltay));
        let (x, y) = match self.edge {
            Edge::Left => (x.max(left.saturating_add(1)), y),
            Edge::Right => (x.min(left.saturating_sub(1)), y),
            Edge::Top => (x, y.max(top.saturating_add(1))),
            Edge::Bottom => (x, y.min(top.saturating_sub(1))),
        };
        (f64::from(x), f64::from(y))
    }
}

impl Barriers {
    /// The pointer crossed the barrier with this id. An id of 0 is a
    /// barrier the portal could not tell, and no id a capture that no
    /// barrier began (InputCapture.xml, `Activated`). The first is the
    /// barrier nearest to the pointer, if one is. `None`: it leads to no
    /// device, as a barrier that is not there any more does.
    fn cross(
        &mut self,
        activation_id: u32,
        id: Option<u32>,
        (x, y): (f64, f64),
    ) -> Option<&Crossing> {
        let distance = |barrier: &Barrier| {
            let nearest_x = x.clamp(f64::from(barrier.x1), f64::from(barrier.x2));
            let nearest_y = y.clamp(f64::from(barrier.y1), f64::from(barrier.y2));
            (x - nearest_x).hypot(y - nearest_y)
        };
        let mut by_distance: Vec<_> = self
            .armed
            .iter()
            .map(|(edge, barrier)| (distance(barrier), *edge))
            .collect();
        by_distance.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        let edge = match (id?, &by_distance[..]) {
            (0, [(_, only)]) => *only,
            (0, [(near, edge), (next, _), ..]) if next - near >= 1.0 => *edge,
            (0, _) => return None,
            (id, _) => *self.armed.keys().find(|edge| barrier_id(**edge) == id)?,
        };
        let barrier = self.armed.get(&edge)?;
        Some(self.crossed.insert(Crossing {
            activation_id,
            edge,
            origin: (barrier.x1, barrier.y1),
            devices: None,
        }))
    }
}

/// Generate a unique-per-call token. The portal uses this as the
/// last segment of the Request object's path, so collisions would
/// race two callers' subscriptions onto one object. Random u64
/// suffices — collision probability is ~2^-64 per call.
fn unique_token() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let v: u64 = rng.gen();
    format!("rustconnect_shareinputdevices_{v:x}")
}

#[derive(Debug, Clone)]
pub struct Zones {
    pub zone_set: u32,
    pub zones: Vec<Zone>,
}

/// The v1 session. Created by `PortalSession::start`; drives the
/// full CreateSession → ConnectToEIS → GetZones → SetPointerBarriers
/// → Enable sequence, then arms a signal-handling task that feeds
/// Activated/Deactivated/Disabled/ZonesChanged back into the M1
/// planners. Drop closes the session via Session.Close.
///
/// `#[allow(dead_code)]` covers the resources stashed for the
/// signal-handler task's lifetime — the task owns its own
/// clones (Arc / clone of the sender), so the struct's own
/// copies are unused after `start()` returns. Keeping them on
/// the struct makes the resource ownership visible at the
/// type level — they live as long as the session does.
#[allow(dead_code)]
pub struct PortalSession {
    conn: Connection,
    session_handle: OwnedObjectPath,
    /// Held while a capture that is nobody's is ended, so that it is done
    /// once. If that fails, the next input tries again.
    letting_go: tokio::sync::Mutex<()>,
    /// Set by `close()` so Drop's best-effort Close doesn't fire a
    /// second time (the explicit path already Disabled + Closed).
    closed: bool,
    /// The current zone_set id, kept for the stale-discard filter on
    /// ZonesChanged (inputcapturesession.cpp:326).
    current_zone_set: Arc<Mutex<u32>>,
    /// The fd returned by ConnectToEIS. M4 moves ownership into the
    /// `EiReceiver` via `take_ei_fd()`; before that call the field
    /// is `Some` and the fd is alive (dropping the OwnedFd would
    /// close the socket and break the EI receiver the caller is
    /// about to install). After `take_ei_fd` returns, the field is
    /// `None`; the receiver owns the fd for the rest of its life.
    ei_fd: Option<std::os::unix::io::OwnedFd>,
    /// Late-binding slot for the M4 EI receiver. The signal handler
    /// reads it on every `Activated` and drains the gate if it is
    /// populated; until populate-time (activate_portal_session
    /// constructs the receiver from the fd) the slot is `None` and
    /// the drain step is a no-op. **The empty-slot window is NOT
    /// safe** — it is closed by `pending_activation_id` + the
    /// populate-time replay below. Without the replay, an
    /// `Activated` arriving between `PortalSession::start`'s
    /// `Enable` and the caller's `populate_ei_receiver` call
    /// (panel M4 panel round 1 — the portal CAN emit `Activated`
    /// immediately on `Enable`, and we arm the barrier before we
    /// hold an `EiReceiver`) would drop the id on the floor:
    /// `should_queue()` stays true, queued EI input never drains
    /// for that cycle, and the next `Activated` carries a NEW id
    /// that lets the gate drain stale events at the wrong start
    /// position. The `std::sync::Mutex` is held only long enough
    /// to clone the `Arc`; the async `handle_activated` runs
    /// without the guard (the M3 lock-ordering contract —
    /// `ei::EiReceiver::handle_activated` is self-contained once
    /// the `Arc` is in hand).
    ei_receiver_slot: Arc<Mutex<Option<Arc<EiReceiver>>>>,
    /// Holds the most recent `Activated` activation_id the signal
    /// handler saw while `ei_receiver_slot` was `None`. Popped
    /// and replayed by `populate_ei_receiver` immediately after
    /// the receiver Arc lands, closing the Enable-before-
    /// populate window described on `ei_receiver_slot`. The
    /// `std::sync::Mutex` is held only long enough to read/
    /// replace the `Option`; the async `handle_activated` runs
    /// without the guard.
    pending_activation_id: Arc<Mutex<Option<u32>>>,
    /// The edges to watch. The signal handler arms what is set here.
    edges: watch::Sender<BTreeSet<Edge>>,
    /// Sender for Activated events. The owner translates each into
    /// the M1 planner's `ShareInputDevicesRequest` body and pushes
    /// it as a `kdeconnect.shareinputdevices.request` packet to the
    /// peer.
    activated_tx: mpsc::UnboundedSender<ActivatedEvent>,
    /// Shutdown signal — the signal-handling task exits when this
    /// sender is dropped (i.e. on `close()` or on `PortalSession`
    /// drop).
    _shutdown_tx: Option<oneshot::Sender<()>>,
    /// The barriers of `start()` or the last rearm.
    barriers: Arc<Mutex<Barriers>>,
    /// Late-binding `Disabled`-signal callback (panel M4 round 2
    /// fix — P2). The signal handler reads this slot when the
    /// portal emits Disabled and invokes the closure if set.
    /// Production wires `mod.rs::do_deactivate`'s path here after
    /// `start` returns; tests leave it `None`.
    on_disabled: DisabledCallbackSlot,
    /// Pending-disabled latch (panel M4 round 3 fix — P2). If the
    /// portal emits `Disabled` BEFORE `set_on_disabled` has been
    /// called by `do_activate`, the callback slot is `None` and the
    /// signal would be dropped on the floor — pre-fix, that left
    /// `backend_available=true` against a portal-disabled session,
    /// and the empty-slot activate arm could never re-fire. The
    /// latch is set when a `Disabled` lands with an empty slot;
    /// `set_on_disabled` checks it on install and immediately
    /// invokes the callback if a Disabled was seen during the gap,
    /// closing the window structurally rather than with another
    /// flag.
    pending_disabled: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Debug, Clone, Copy)]
pub struct ActivatedEvent {
    pub activation_id: u32,
    /// `cursor_position.x - barrier.x1` — the relative x delta
    /// that becomes `deltax` on the wire (inputcapturesession.cpp:295-296).
    pub deltax: f64,
    /// `cursor_position.y - barrier.y1` — the relative y delta.
    pub deltay: f64,
    /// The edge the pointer left through, or `None` for a capture that
    /// leads to no device.
    pub edge: Option<Edge>,
}

impl std::fmt::Debug for PortalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalSession")
            .field("session_handle", &self.session_handle.as_str())
            .field("edges", &*self.edges.borrow())
            .finish_non_exhaustive()
    }
}

impl PortalSession {
    /// Drive the sequence end-to-end. Returns a session ready to
    /// release/teardown. The signal-handling task is spawned inside.
    /// The user may take as long as they like to allow it; the question
    /// goes away when this is dropped. `permission` is the file with what
    /// spares them the question the next time.
    pub async fn start(
        conn: Connection,
        edges: BTreeSet<Edge>,
        activated_tx: mpsc::UnboundedSender<ActivatedEvent>,
        permission: Option<&Path>,
    ) -> std::result::Result<Self, NotStarted> {
        // 1. CreateSession. The user is asked here, where the desktop asks.
        let close_guard = session_the_user_allows(&conn, permission).await?;
        let session_handle = close_guard.session_handle.clone();

        // Subscribe to ALL Response signals from the portal BEFORE
        // any further method call. The match rule is path-less because the
        // Request path is unknown until the call returns its reply —
        // and the portal emits the Response signal INLINE inside the
        // method handler, so a path-specific rule registered after
        // `call_method` would miss it. `await_request_response`
        // filters by the path it was given.
        //
        // The match rule is what makes the bus daemon deliver the
        // signal at all: `MessageStream::from(&conn)` activates the
        // default `msg_receiver` clone, which has no rule, and the
        // reference dbus-daemon drops signals at the routing layer
        // when no rule on the connection matches them. The
        // `for_match_rule` constructor issues
        // `org.freedesktop.DBus.AddMatch` and queues the
        // corresponding RemoveMatch on stream drop — no manual
        // bookkeeping.
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(PORTAL_DESTINATION)
            .interface(REQUEST_IFACE)
            .member("Response")
            .build()
            .map_err(|e| internal(format!("MatchRule build: {e}")))?;
        let mut stream = MessageStream::for_match_rule(rule, &conn, Some(SIGNAL_QUEUE))
            .await
            .map_err(|e| internal(format!("MessageStream::for_match_rule: {e}")))?;

        // 2. ConnectToEIS — MUST precede Enable (spec InputCapture.xml:359-360).
        //    Inlined (not via `call_input_capture`) because the
        //    `h` handle is a borrowed `Fd<'m>` tied to the message
        //    body; the generic `R: DeserializeOwned` bound on
        //    `call_input_capture` can't carry that borrow.
        let connect_body = (session_handle.clone(), Options::new().into_body());
        let msg = conn
            .call_method(
                Some(PORTAL_DESTINATION),
                PORTAL_PATH,
                Some(INPUT_CAPTURE_IFACE),
                "ConnectToEIS",
                &connect_body,
            )
            .await
            .map_err(|e| internal(format!("ConnectToEIS call: {e}")))?;
        let ei_fd: std::os::unix::io::OwnedFd = {
            let body = msg.body();
            let fd_z: Fd<'_> = body
                .deserialize::<Fd<'_>>()
                .map_err(|e| internal(format!("ConnectToEIS deserialize fd: {e}")))?;
            // `TryFrom<Fd<'_>> for std::os::fd::OwnedFd` (zvariant
            // 5.10 fd.rs:56) transfers ownership: an `Fd::Owned`
            // variant yields the owned fd directly; an
            // `Fd::Borrowed` clone-to-owned. The portal returns
            // owned fds, so we get the underlying handle and drop
            // the zvariant::Fd wrapper without double-closing.
            std::os::fd::OwnedFd::try_from(fd_z)
                .map_err(|e| internal(format!("ConnectToEIS OwnedFd::try_from: {e}")))?
        };

        // 3. GetZones.
        let zones_token = unique_token();
        let get_zones_opts = Options::new().insert_str("handle_token", &zones_token);
        let get_zones_body = (session_handle.clone(), get_zones_opts.into_body());
        let zones_request: OwnedObjectPath = call_input_capture(&conn, "GetZones", &get_zones_body)
            .await
            .map_err(|e| internal(format!("GetZones call: {e}")))?;
        let (code, results) =
            await_request_response(&mut stream, zones_request.as_str(), Duration::from_secs(5))
                .await
                .map_err(|e| internal(format!("GetZones Response: {e}")))?;
        require_success(code, "GetZones")?;
        let zones = decode_zones(&results)?;
        if zones.zones.is_empty() {
            let empty = "GetZones returned empty zones (spec: 'no pointer barriers can be set')";
            return Err(internal(empty).into());
        }

        // 4. Barrier math (pure planner).
        let planned = plan_barriers(&zones.zones, &edges)?;
        let barriers_token = unique_token();
        let set_opts = Options::new().insert_str("handle_token", &barriers_token);
        let set_body = (
            session_handle.clone(),
            set_opts.into_body(),
            barrier_entries(&planned),
            zones.zone_set,
        );
        let barriers_request: OwnedObjectPath =
            call_input_capture(&conn, "SetPointerBarriers", &set_body)
                .await
                .map_err(|e| internal(format!("SetPointerBarriers call: {e}")))?;
        let (code, results) = await_request_response(
            &mut stream,
            barriers_request.as_str(),
            Duration::from_secs(5),
        )
        .await
        .map_err(|e| internal(format!("SetPointerBarriers Response: {e}")))?;
        require_success(code, "SetPointerBarriers")?;
        let armed = armed_barriers(planned, &results, "SetPointerBarriers")?;

        // 6. Subscribe to the session signals BEFORE Enable (panel
        // 66ae8992): the portal can emit Activated/Disabled/
        // ZonesChanged immediately on enable, and a match rule
        // registered after the call would miss them. Creating the
        // stream here (not inside the spawned task) is what makes the
        // ordering real — the AddMatch is issued before Enable goes
        // on the wire.
        let signal_stream = session_signal_stream(&conn).await?;

        // 7. Enable.
        let enable_body = (session_handle.clone(), Options::new().into_body());
        let _: () = call_input_capture(&conn, "Enable", &enable_body)
            .await
            .map_err(|e| internal(format!("Enable call: {e}")))?;

        info!(
            session_handle = session_handle.as_str(),
            zone_set = zones.zone_set,
            num_zones = zones.zones.len(),
            edges = ?armed.keys(),
            event = "shareinputdevices_session_enabled",
            "InputCapture portal session enabled; barriers armed"
        );

        let current_zone_set = Arc::new(Mutex::new(zones.zone_set));
        let barriers = Arc::new(Mutex::new(Barriers {
            armed,
            crossed: None,
        }));
        let (edges_tx, edges_rx) = watch::channel(edges);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let ei_receiver_slot: Arc<Mutex<Option<Arc<EiReceiver>>>> = Arc::new(Mutex::new(None));
        let pending_activation_id: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        // Late-binding slot for the portal `Disabled`-signal
        // callback (panel M4 round 2 fix — P2). The signal
        // handler reads it on Disabled; the plugin's
        // `do_activate` installs the deactivate closure AFTER
        // `start` returns (see `PortalSession::set_on_disabled`).
        let on_disabled_slot: DisabledCallbackSlot = Arc::new(Mutex::new(None));
        // Pending-disabled latch (panel M4 round 3 fix — P2).
        // Set when a Disabled signal arrives before the callback
        // is installed; consumed by `set_on_disabled` on install.
        let pending_disabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        spawn_signal_handler(
            signal_stream,
            conn.clone(),
            session_handle.clone(),
            edges_rx,
            current_zone_set.clone(),
            barriers.clone(),
            activated_tx.clone(),
            ei_receiver_slot.clone(),
            pending_activation_id.clone(),
            shutdown_rx,
            on_disabled_slot.clone(),
            pending_disabled.clone(),
        );

        close_guard.defuse();
        Ok(Self {
            conn,
            session_handle,
            letting_go: tokio::sync::Mutex::default(),
            closed: false,
            current_zone_set,
            ei_fd: Some(ei_fd),
            ei_receiver_slot,
            pending_activation_id,
            edges: edges_tx,
            activated_tx,
            _shutdown_tx: Some(shutdown_tx),
            barriers,
            on_disabled: on_disabled_slot,
            pending_disabled,
        })
    }

    /// Wire path for the phone's release packet — invoked from the
    /// M1 release callback with the peer-supplied delta. Mirrors
    /// inputcapturesession.cpp:275-279: cursor_position =
    /// barrier.p1() + release_delta — the peer delta is RELATIVE to
    /// the barrier origin; sending it raw would release the cursor
    /// at (deltax, deltay) absolute, wrong on any barrier away from
    /// (0,0) (panel be6019eb).
    ///
    /// It names the capture: another one that began meanwhile goes on.
    pub async fn release(&self, crossing: &Crossing, deltax: i32, deltay: i32) -> Result<()> {
        let (cx, cy) = crossing.comes_back_at(deltax, deltay);
        let opts = Options::new()
            .insert_u32("activation_id", crossing.activation_id)
            .insert_doubles("cursor_position", cx, cy);
        let body = (self.session_handle.clone(), opts.into_body());
        let _: () = call_input_capture(&self.conn, "Release", &body)
            .await
            .map_err(|e| internal(format!("Release call: {e}")))?;
        self.ended(crossing.activation_id);
        debug!(
            deltax,
            deltay,
            event = "shareinputdevices_portal_release_sent",
            "Portal Release sent"
        );
        Ok(())
    }

    /// Disable + Close. Idempotent. The cpp's destructor calls Close
    /// unconditionally (inputcapturesession.cpp:118-124); we mirror.
    pub async fn close(mut self) -> Result<()> {
        self.closed = true;
        let _ = self._shutdown_tx.take();
        // Disable first (best-effort; the portal may have already
        // disabled itself).
        let _: () = call_input_capture(
            &self.conn,
            "Disable",
            &(self.session_handle.clone(), Options::new().into_body()),
        )
        .await
        .unwrap_or(());
        // Close the session object (inputcapturesession.cpp:118-120).
        let session_proxy = zbus::proxy::Proxy::new(
            &self.conn,
            PORTAL_DESTINATION,
            self.session_handle.as_str(),
            SESSION_IFACE,
        )
        .await
        .map_err(|e| internal(format!("Session proxy: {e}")))?;
        let reply = session_proxy
            .call_method("Close", &())
            .await
            .map_err(|e| internal(format!("Session.Close: {e}")))?;
        let _: () = reply
            .body()
            .deserialize()
            .map_err(|e| internal(format!("Session.Close reply: {e}")))?;
        debug!(
            event = "shareinputdevices_session_closed",
            "InputCapture portal session closed"
        );
        Ok(())
    }

    /// Watch these edges from now on. The same ones again change nothing;
    /// a change ends a capture that is going on.
    pub fn set_edges(&self, edges: BTreeSet<Edge>) {
        self.edges.send_if_modified(|current| {
            let changed = *current != edges;
            *current = edges;
            changed
        });
    }

    /// The edge the pointer left through, once it did.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn crossed(&self) -> Option<Edge> {
        self.barriers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .crossed
            .as_ref()
            .map(|crossing| crossing.edge)
    }

    /// This capture is for these devices. Gives back who has it: nobody, if
    /// it is over before they were told.
    pub fn hand_to(&self, activation_id: u32, devices: Vec<String>) -> Vec<String> {
        let mut barriers = self.barriers.lock().unwrap_or_else(|e| e.into_inner());
        let crossing = barriers.crossed.as_mut();
        let Some(crossing) = crossing.filter(|c| c.activation_id == activation_id) else {
            return Vec::new();
        };
        crossing.devices = Some(devices.clone());
        devices
    }

    /// Of the devices that had this capture, only these can still have it.
    /// Gives back which do. After its end they all do: what was typed before
    /// that may still be coming.
    pub fn still_with(&self, activation_id: u32, devices: Vec<String>) -> Vec<String> {
        let mut barriers = self.barriers.lock().unwrap_or_else(|e| e.into_inner());
        let crossing = barriers.crossed.as_mut();
        let crossing = crossing.filter(|c| c.activation_id == activation_id);
        let Some(had_it) = crossing.and_then(|crossing| crossing.devices.as_mut()) else {
            return devices;
        };
        had_it.retain(|id| devices.contains(id));
        had_it.clone()
    }

    /// The capture stays only with the devices that `is_there` finds behind
    /// the edge it went through.
    pub fn keep(&self, is_there: impl Fn(&str, Edge) -> bool) {
        let mut barriers = self.barriers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(crossing) = &mut barriers.crossed {
            let edge = crossing.edge;
            if let Some(devices) = &mut crossing.devices {
                devices.retain(|id| is_there(id, edge));
            }
        }
    }

    /// End the capture if no device has it: nobody could give the pointer
    /// back.
    pub async fn let_go_if_nobody_has_it(&self) {
        let Ok(_one_at_a_time) = self.letting_go.try_lock() else {
            return;
        };
        // Another may have begun while one was let go.
        while let Some(number) = self.nobodys() {
            if !let_go(&self.conn, &self.session_handle, Some(number)).await {
                return;
            }
            self.ended(number);
        }
    }

    /// The capture that is for no device.
    fn nobodys(&self) -> Option<u32> {
        let barriers = self.barriers.lock().unwrap_or_else(|e| e.into_inner());
        let crossing = barriers.crossed.as_ref();
        let nobodys = crossing.filter(|c| c.devices.as_ref().is_some_and(Vec::is_empty));
        nobodys.map(|crossing| crossing.activation_id)
    }

    /// The portal does not say Deactivated after a Release.
    fn ended(&self, activation_id: u32) {
        let mut barriers = self.barriers.lock().unwrap_or_else(|e| e.into_inner());
        let _ = barriers
            .crossed
            .take_if(|current| current.activation_id == activation_id);
    }

    /// The capture that is going on, if the pointer is with this device.
    pub fn held_by(&self, device_id: &str) -> Option<Crossing> {
        let barriers = self.barriers.lock().unwrap_or_else(|e| e.into_inner());
        let crossing = barriers.crossed.as_ref()?;
        let held = crossing.devices.iter().flatten().any(|id| id == device_id);
        held.then(|| crossing.clone())
    }

    /// Read-only access to the session handle path, for diagnostics
    /// and for tests asserting the session object is exposed.
    pub fn session_handle(&self) -> &OwnedObjectPath {
        &self.session_handle
    }

    /// Move the ConnectToEIS fd out of the session. After this call
    /// the session no longer owns the fd; the caller has. M4 wiring
    /// in `activate_portal_session` calls this exactly once and hands
    /// the fd to `EiReceiver::new`. Dropping the fd would close the
    /// EIS stream — the receiver takes ownership so the socket stays
    /// open for the lifetime of the EI handshake + event pump. A
    /// second call panics: the session cannot resurrect an fd it no
    /// longer holds, and an unrecorded call site would silently leave
    /// the receiver side broken.
    pub fn take_ei_fd(&mut self) -> std::os::unix::io::OwnedFd {
        self.ei_fd
            .take()
            .expect("PortalSession::take_ei_fd called twice — second call has no fd to hand")
    }

    /// Late-binding slot for the M4 EI receiver. M4 wiring in
    /// `activate_portal_session` calls this once after building
    /// the receiver, populating the slot the signal handler's
    /// `Activated` arm reads. A second call replaces — the test
    /// seam can swap a fake receiver without disturbing the
    /// handler's lifetime, and a production race where two
    /// `activate_portal_session` calls overlap is a programming
    /// error (the plugin guards against re-entry elsewhere; here
    /// we just keep the slot's most-recent value).
    ///
    /// Async (not sync) because the M4 wiring's Enable-before-
    /// populate window can leave the signal handler with a
    /// deferred `activation_id` to replay — see
    /// `pending_activation_id`. The replay fires
    /// `receiver.handle_activated(id).await` immediately after the
    /// Arc lands in the slot, so the gate drains before any
    /// subsequent Activated cycle and the brief's drain-before-
    /// first-relayed-body contract holds. The replay runs
    /// synchronously inside this `.await`; `handle_activated` is
    /// a no-op when `wire_tx` is `None` (pump hasn't started —
    /// the M4 wiring's case for a brand-new receiver that has
    /// not yet been `start()`ed), but it still sets
    /// `gate.activation_id` so the next pump iteration sees the
    /// gate open and any EI events that arrive between this
    /// call and the next Activated do not get re-queued.
    ///
    /// **Lock-order invariant (panel M4 round 2 fix — P1).** The
    /// slot write AND the pending take must happen in one
    /// critical section; otherwise an `Activated` landing
    /// BETWEEN the two writes is observable in two bad ways:
    /// (a) the handler sees the new slot, calls `handle_activated`
    /// live, populate then replays the OLDER deferred id —
    /// `note_activated` overwrites `activation_id` backwards and
    /// `should_queue()` re-arms, draining at the wrong start
    /// position; (b) the handler snapshots `slot=None`, populate
    /// lands and takes a still-empty `pending`, the handler
    /// writes `pending` AFTER populate — the deferred id is never
    /// replayed and the first-cycle `activation_id` stays 0.
    ///
    /// Fix shape: acquire BOTH mutexes in the order the handler
    /// uses (slot first, then pending), write the slot, take the
    /// pending, drop both before the `.await`. The handler holds
    /// the slot lock across its pending write (see
    /// `spawn_signal_handler` Activated arm), so the two paths
    /// are mutually serialised — populate either fully replays the
    /// deferred id or sees `pending=None` because the handler
    /// will commit its write only after populate releases.
    pub async fn populate_ei_receiver(&self, receiver: Arc<EiReceiver>) {
        // Single critical section: take the slot lock, write the
        // Arc, take the pending lock, take the deferred id. The
        // block scopes both guards so they are dropped before the
        // `.await` — `std::sync::MutexGuard` is `!Send` and the
        // spawned async block at mod.rs:706 (the gate's eager
        // re-arm) requires Send. The handler holds the slot lock
        // across its pending write (see `spawn_signal_handler`
        // Activated arm) using the same handler-order acquisition
        // (slot → pending), so this section is mutually
        // serialised with the handler — populate either fully
        // replays the deferred id or sees `pending=None` because
        // the handler hasn't decided to defer yet.
        let deferred = {
            let mut slot_guard = self
                .ei_receiver_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot_guard = Some(receiver.clone());
            self.pending_activation_id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        }; // both guards dropped at end of scope
        if let Some(activation_id) = deferred {
            debug!(
                activation_id,
                event = "shareinputdevices_populate_replaying_deferred_activated",
                "Replaying deferred Activated id onto freshly populated EI receiver"
            );
            receiver.handle_activated(activation_id).await;
        }
    }

    /// Read-only access to the receiver slot — used by tests that
    /// want to observe whether the populate path has run. The
    /// production code never reads the slot (only the signal
    /// handler task spawned in `start` does).
    #[cfg(test)]
    pub fn ei_receiver_slot(&self) -> Arc<Mutex<Option<Arc<EiReceiver>>>> {
        self.ei_receiver_slot.clone()
    }

    /// Late-binding slot for the `Disabled`-signal callback. The
    /// signal handler is spawned at `start` time, BEFORE the
    /// plugin's deactivate machinery is wired (that wiring
    /// happens in `mod.rs::do_activate` after `start` returns).
    /// Production installs the deactivate callback here; the
    /// signal handler reads the slot when it sees `Disabled`.
    /// `None` until installed — tests can leave it unset since
    /// they don't exercise the cross-module deactivate path.
    /// See panel M4 round 2 fix — P2 part 2.
    ///
    /// **Pending-disabled latch (panel M4 round 3 fix — P2;
    /// refined by Task #1042 fix lane E).** If `Disabled`
    /// arrived between `start`'s `Enable` and this install, the
    /// latch was set by the signal handler; on install we
    /// consume it and immediately invoke the callback.
    ///
    /// **What the latch actually closes (post-fix).** The
    /// pre-fix shape deferred the entire teardown to a
    /// `tokio::spawn` inside the callback. The latch fired
    /// synchronously, but the spawned task had not run before
    /// `do_activate` stored the session in the slot and flipped
    /// `backend_available=true` — a live-flagged dead session.
    /// The fix (mod.rs::do_activate) reorders to: store the
    /// session FIRST, install the callback SECOND. The callback
    /// now does the slot-take + flag-flip synchronously, so by
    /// the time `set_on_disabled` returns the slot is empty if
    /// the latch fired. `do_activate`'s post-`set_on_disabled`
    /// re-check sees the empty slot and aborts the rest of
    /// activation. The window is closed by the synchronous
    /// slot-take inside the callback, not by the latch alone.
    /// After consumption the latch stays clear so a SECOND
    /// `Disabled` after install doesn't double-fire the
    /// callback.
    pub fn set_on_disabled(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        let mut slot = self.on_disabled.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(cb.clone());
        drop(slot);
        if self
            .pending_disabled
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            warn!(
                event = "shareinputdevices_pending_disabled_consumed",
                "Pending-disabled latch consumed at install; firing callback"
            );
            cb();
        }
    }
}

impl Drop for PortalSession {
    /// Backstop for the explicit `close()` (panel 1a18cf7b — the type
    /// doc promised this and nothing delivered it): a dropped session
    /// must not leak its portal object in xdp until the bus
    /// connection dies. Best-effort, skipped after `close()`.
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let conn = self.conn.clone();
            let handle = self.session_handle.clone();
            rt.spawn(async move {
                close_session_best_effort(&conn, &handle).await;
            });
        }
    }
}

/// Why there is no session.
#[derive(Debug, thiserror::Error)]
pub enum NotStarted {
    #[error("the user does not want it")]
    Refused,
    #[error(transparent)]
    Failed(#[from] Error),
}

type Answered = std::result::Result<HashMap<String, OwnedVariant>, NotStarted>;

/// Ask the user, who may take as long as they like.
async fn allowed<B>(conn: &Connection, method: &'static str, body: B) -> Answered
where
    B: serde::ser::Serialize + zbus::wire::DynamicType + Send + Sync + 'static,
{
    let answer = portal::ask(conn, INPUT_CAPTURE_IFACE, method, body).await;
    match answer.map_err(|e| internal(format!("{method}: {e}")))? {
        (0, results) => Ok(results),
        (1, _) => Err(NotStarted::Refused),
        (code, _) => Err(internal(format!("{method} Response: {code}")).into()),
    }
}

/// A session for keys and movements that the user has allowed.
async fn session_the_user_allows(
    conn: &Connection,
    permission: Option<&Path>,
) -> std::result::Result<SessionCloseGuard, NotStarted> {
    let version = read_property_u32(
        conn,
        PORTAL_DESTINATION,
        PORTAL_PATH,
        INPUT_CAPTURE_IFACE,
        "version",
    );
    if version.await? >= 2 {
        match session_that_is_remembered(conn, permission).await? {
            Some(session) => return Ok(session),
            None => debug!(
                event = "shareinputdevices_old_desktop",
                "The desktop behind the portal has no sessions that are remembered"
            ),
        }
    }
    let token = unique_token();
    let options = Options::new()
        .insert_str("handle_token", &token)
        .insert_str("session_handle_token", &token)
        .insert_u32("capabilities", KEYBOARD_AND_POINTER);
    let made = allowed(conn, "CreateSession", ("", options.into_body())).await?;
    session_in(conn, made)
}

/// Where the portal can do this, the desktop asks once and remembers. `None`
/// when the desktop behind it cannot.
async fn session_that_is_remembered(
    conn: &Connection,
    permission: Option<&Path>,
) -> std::result::Result<Option<SessionCloseGuard>, NotStarted> {
    let options = Options::new().insert_str("session_handle_token", &unique_token());
    let made = call_input_capture(conn, "CreateSession2", &(options.into_body(),)).await;
    let made = match made {
        Ok(made) => made,
        Err(e) => {
            debug!(error = %e, event = "shareinputdevices_no_session2", "CreateSession2 failed");
            return Ok(None);
        }
    };
    let session = session_in(conn, made)?;
    let mut options = Options::new()
        .insert_str("handle_token", &unique_token())
        .insert_u32("capabilities", KEYBOARD_AND_POINTER)
        // Until the user takes it back.
        .insert_u32("persist_mode", 2);
    if let Some(permission) = permission {
        if let Ok(token) = tokio::fs::read_to_string(permission).await {
            options = options.insert_str("restore_token", &token);
        }
    }
    let start = (session.session_handle.clone(), "", options.into_body());
    let mut started = match allowed(conn, "Start", start).await {
        // The portal has ended the session with it.
        Err(NotStarted::Refused) => {
            session.defuse();
            return Err(NotStarted::Refused);
        }
        started => started?,
    };
    // Each is good for one time.
    let token = started.remove("restore_token").map(String::try_from);
    if let (Some(permission), Some(Ok(token))) = (permission, token) {
        if let Err(e) = crate::utils::replace_file::replace_file(permission, &token) {
            warn!(error = %e, event = "shareinputdevices_permission_not_kept", "The desktop will ask again after a restart");
        }
    }
    Ok(Some(session))
}

/// The session in an answer. From here on it is closed unless it is used.
fn session_in(
    conn: &Connection,
    mut made: HashMap<String, OwnedVariant>,
) -> std::result::Result<SessionCloseGuard, NotStarted> {
    let handle = made
        .remove("session_handle")
        .ok_or_else(|| internal("the portal names no session"))?;
    let session_handle = OwnedObjectPath::try_from(handle)
        .map_err(|e| internal(format!("session_handle is not o: {e}")))?;
    Ok(SessionCloseGuard {
        conn: conn.clone(),
        session_handle,
        armed: true,
    })
}

/// Best-effort `Session.Close` guard for `PortalSession::start`'s
/// error paths (panel 1a18cf7b): every early return between
/// CreateSession succeeding and the session being armed would
/// otherwise leak the portal session. `defuse()` on the success path.
struct SessionCloseGuard {
    conn: Connection,
    session_handle: OwnedObjectPath,
    armed: bool,
}

impl SessionCloseGuard {
    fn defuse(mut self) {
        self.armed = false;
    }
}

impl Drop for SessionCloseGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let conn = self.conn.clone();
            let handle = self.session_handle.clone();
            rt.spawn(async move {
                close_session_best_effort(&conn, &handle).await;
            });
        }
    }
}

/// Fire-and-forget `Session.Close` (inputcapturesession.cpp:118-120).
/// Errors are logged, never propagated — this runs from Drop, where
/// there is no caller left to disappoint.
async fn close_session_best_effort(conn: &Connection, session_handle: &OwnedObjectPath) {
    let result = async {
        let session_proxy = zbus::proxy::Proxy::new(
            conn,
            PORTAL_DESTINATION,
            session_handle.as_str(),
            SESSION_IFACE,
        )
        .await
        .map_err(|e| internal(format!("Session proxy: {e}")))?;
        session_proxy
            .call_method("Close", &())
            .await
            .map_err(|e| internal(format!("Session.Close: {e}")))?;
        Ok::<(), crate::utils::errors::Error>(())
    }
    .await;
    if let Err(e) = result {
        warn!(
            error = %e,
            event = "shareinputdevices_session_close_best_effort_failed",
            "Best-effort Session.Close failed (session may already be gone)"
        );
    }
}

/// Build the InputCapture signal stream. The rule matches on
/// PORTAL_PATH — the portal emits Activated/Deactivated/Disabled/
/// ZonesChanged on the DESKTOP object with the session handle as the
/// first body element (inputcapturesession.cpp:94-100 connects them
/// on the InputCapture interface at portalPath(); panel 5c245d1a —
/// matching on the session path would deliver nothing).
/// `for_match_rule` issues `org.freedesktop.DBus.AddMatch` and queues
/// `RemoveMatch` on stream drop — no manual bookkeeping.
async fn session_signal_stream(conn: &Connection) -> Result<MessageStream> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL_DESTINATION)
        .interface(INPUT_CAPTURE_IFACE)
        .path(PORTAL_PATH)
        .build()
        .map_err(|e| internal(format!("signal MatchRule build: {e}")))?;
    MessageStream::for_match_rule(rule, conn, Some(SIGNAL_QUEUE))
        .await
        .map_err(|e| internal(format!("signal stream subscribe: {e}")))
}

/// Spawn the signal-handling task. It runs until the
/// shutdown_rx fires OR the connection drops. Each signal is
/// dispatched in order: Activated → tx (consumer) + drain EI gate
/// if the receiver slot is populated; Deactivated → logged; Disabled
/// → deactivate (on_disabled or the pending latch); ZonesChanged →
/// Disable + re-GetZones + re-SetPointerBarriers + Enable (filtered
/// by zone_set id monotonicity — inputcapturesession.cpp:326).
/// The `stream` is created by the CALLER (before Enable) so the
/// AddMatch ordering against Enable is real.
///
/// **Activated ordering.** The handler does (1) decode +
/// `activated_tx.send` (sync, non-blocking) THEN (2) `.await`
/// `receiver.handle_activated(activation_id)`. Step 1 queues the
/// `shareinputdevices.request` packet event in the consumer's
/// mpsc; step 2 drains the EI gate and queues the
/// `kdeconnect.mousepad.request` packet events. The consumer
/// uses `tokio::select!` with `biased;` so the shareinputdevices
/// request is processed BEFORE the first mousepad packet on
/// every select iteration — the wire order on the receiver side
/// matches the cpp's `started(deltax, deltay)` → `for (event :
/// queuedEiEvents) handleEiEvent(event)` order (inputcapturesession
/// .cpp:296-300). The drain cannot land AFTER the first relayed
/// shareinputdevices.request because the consumer cannot make
/// progress until it observes the channel — and the channel
/// received both events before it was scheduled to run.
///
/// **Empty-slot window.** When `ei_receiver_slot` is `None` at
/// the moment `Activated` lands (the Enable-before-populate
/// window — `PortalSession::start` returns an `EiReceiver`-less
/// session and `populate_ei_receiver` lands later in
/// `activate_portal_session`), step 2's `handle_activated` has
/// no `Arc` to call. The handler stores the activation_id in
/// `pending_activation_id` instead, where
/// `populate_ei_receiver` finds it on the next call and replays
/// the drain. Storing only the most-recent id is correct: the
/// cpp consumer is the consumer of `shareinputdevices.request`,
/// not the activator — only one `Activated` cycle is live at a
/// time, and a newer one obsoletes the older one (its queued
/// input would be at the wrong start position).
#[allow(clippy::too_many_arguments)]
fn spawn_signal_handler(
    mut stream: MessageStream,
    conn: Connection,
    session_handle: OwnedObjectPath,
    mut edges: watch::Receiver<BTreeSet<Edge>>,
    current_zone_set: Arc<Mutex<u32>>,
    barriers: Arc<Mutex<Barriers>>,
    activated_tx: mpsc::UnboundedSender<ActivatedEvent>,
    ei_receiver_slot: Arc<Mutex<Option<Arc<EiReceiver>>>>,
    pending_activation_id: Arc<Mutex<Option<u32>>>,
    mut shutdown_rx: oneshot::Receiver<()>,
    // Late-binding slot for the `Disabled`-signal callback
    // (panel M4 round 2 fix — P2). `start` clones this Arc into
    // the spawned task and into `PortalSession::on_disabled`;
    // `mod.rs::do_activate` installs the deactivate closure on
    // the slot AFTER `start` returns. Reads on Disabled.
    on_disabled_slot: DisabledCallbackSlot,
    // Pending-disabled latch (panel M4 round 3 fix — P2). Set
    // when Disabled fires while the slot is empty; consumed by
    // `set_on_disabled` on install.
    pending_disabled: Arc<std::sync::atomic::AtomicBool>,
) {
    tokio::spawn(async move {
        let iface: InterfaceName<'static> = INPUT_CAPTURE_IFACE.try_into().expect("iface parse");
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    debug!(event = "shareinputdevices_signal_handler_exit", "shutdown signalled");
                    return;
                }
                Ok(()) = edges.changed() => {
                    let wanted = edges.borrow_and_update().clone();
                    let mut watched = rearm_barriers(
                        &conn,
                        &session_handle,
                        &wanted,
                        &current_zone_set,
                        &barriers,
                    ).await;
                    if watched.is_err() {
                        // The edges or the screens may have changed meanwhile.
                        let wanted = edges.borrow_and_update().clone();
                        watched = rearm_barriers(
                            &conn,
                            &session_handle,
                            &wanted,
                            &current_zone_set,
                            &barriers,
                        ).await;
                    }
                    if let Err(e) = watched {
                        // It watches no edge now. Given up, it is started
                        // again the next time the gate looks.
                        warn!(error = %e,
                              event = "shareinputdevices_edges_rearm_failed",
                              "Could not watch the changed screen edges; ending the session");
                        end_session(&on_disabled_slot, &pending_disabled);
                    }
                }
                next = stream.next() => {
                    let Some(msg_result) = next else { return };
                    let msg = match msg_result {
                        Ok(m) => m,
                        Err(e) => {
                            warn!(error = %e, event = "shareinputdevices_signal_stream_error",
                                  "MessageStream error in signal handler");
                            return;
                        }
                    };
                    let header = msg.header();
                    if header.path().map(|p| p.as_str() != PORTAL_PATH).unwrap_or(true) {
                        continue;
                    }
                    if header.interface().map(|i| i != &iface).unwrap_or(true) {
                        continue;
                    }
                    // Session discrimination: all InputCapture signals
                    // share the desktop path, so the session handle is
                    // the first body element `(o, a{sv})` — act only on
                    // OUR session.
                    let (sig_session, _): (OwnedObjectPath, HashMap<String, OwnedVariant>) =
                        match msg.body().deserialize() {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                    if sig_session != session_handle {
                        continue;
                    }
                    let member = match header.member() {
                        Some(m) => m.to_string(),
                        None => continue,
                    };
                    match member.as_str() {
                        "Activated" => {
                            // Step 1: decode + send ActivatedEvent to
                            // the consumer. Returns the activation_id
                            // so we can drive the EI gate drain in
                            // step 2 with the same value the consumer
                            // just saw.
                            let activated = handle_activated(
                                &msg.body(),
                                &activated_tx,
                                &barriers,
                                &session_handle,
                            );
                            if let Some((activation_id, None)) = activated {
                                // The pointer would be held for nobody.
                                let_go(&conn, &session_handle, activation_id).await;
                            }
                            if let Some((Some(activation_id), _)) = activated {
                                // Step 2: drain the EI gate. The slot
                                // is None while the M4 wiring is
                                // mid-construct (between PortalSession
                                // ::start and populate_ei_receiver).
                                // The receiver's drain can't run in
                                // that window — store the
                                // activation_id on the session so
                                // `populate_ei_receiver` can replay
                                // it immediately after the Arc lands
                                // (panel M4 panel round 1 fix —
                                // pre-fix, the id was dropped here
                                // and queued EI input was orphaned).
                                //
                                // **Atomic slot-check + pending-write
                                // (panel M4 round 2 fix — P1).** The
                                // handler must hold the slot lock
                                // across the pending write so a
                                // concurrent `populate_ei_receiver`
                                // cannot interleave the slot-set and
                                // the pending-take. The pre-fix shape
                                // (snapshot slot, drop lock, lock
                                // pending) had a window where the
                                // handler had decided "defer" but
                                // hadn't written yet — populate took
                                // an empty pending and the deferred
                                // id was lost. Holding the slot lock
                                // through the pending write
                                // serialises against
                                // `populate_ei_receiver` (which
                                // acquires slot first, then pending
                                // — handler's order — and writes the
                                // slot before taking pending), so
                                // the handler either fully defers or
                                // fully direct-calls; the populate
                                // path either fully replays or
                                // observes an empty pending.
                                let snapshot = {
                                    let slot_guard = ei_receiver_slot
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    if let Some(r) = slot_guard.as_ref().cloned() {
                                        Some(r)
                                    } else {
                                        // Empty slot — defer to
                                        // populate. The slot lock
                                        // is held across the
                                        // pending write so a
                                        // concurrent
                                        // `populate_ei_receiver`
                                        // cannot read a stale
                                        // "no pending" snapshot
                                        // (see the P1 doc on
                                        // `populate_ei_receiver`).
                                        *pending_activation_id
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner()) =
                                            Some(activation_id);
                                        None
                                    }
                                }; // slot_guard dropped here
                                match snapshot {
                                    Some(r) => r.handle_activated(activation_id).await,
                                    None => {
                                        debug!(
                                            activation_id,
                                            event = "shareinputdevices_activated_no_receiver",
                                            "Activated received before EI receiver attached; \
                                             gate drain deferred until receiver populates"
                                        );
                                    }
                                }
                            }
                        }
                        "Deactivated" => {
                            debug!(event = "shareinputdevices_portal_deactivated",
                                   "Portal Deactivated received");
                            barriers
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .crossed = None;
                        }
                        "Disabled" => {
                            // **Departure from cpp observe-don't-
                            // close shape (panel M4 round 2 fix —
                            // P2 part 2).** The cpp at
                            // inputcapturesession.cpp only logs
                            // Disabled — its session is
                            // per-plugin-instance and dies with
                            // it. Ours is shared; a Disabled that
                            // leaves the slot populated would
                            // block re-activation. Funnel through
                            // the same deactivate machinery the
                            // EI-disconnect watcher uses so the
                            // two paths converge.
                            //
                            // **Pending-disabled latch (panel M4
                            // round 3 fix — P2).** If the
                            // callback slot is empty — Disabled
                            // landed before `do_activate`
                            // installed the callback — set the
                            // latch and let `set_on_disabled`
                            // consume it on install. Pre-fix,
                            // this path silently dropped the
                            // Disabled; a portal-disabled session
                            // then blocked re-activation (the
                            // activate arm couldn't fire against
                            // an already-populated slot would
                            // have refired, but the slot was
                            // empty so deactivate never ran).
                            warn!(event = "shareinputdevices_portal_disabled",
                                  "Portal Disabled received; deactivating");
                            end_session(&on_disabled_slot, &pending_disabled);
                        }
                        "ZonesChanged" => {
                            let body = msg.body();
                            let (_, opts): (OwnedObjectPath, HashMap<String, OwnedVariant>) =
                                match body.deserialize() {
                                    Ok(v) => v,
                                    Err(e) => {
                                        warn!(error = %e,
                                              event = "shareinputdevices_zones_changed_decode",
                                              "ZonesChanged body decode failed");
                                        continue;
                                    }
                                };
                            let new_zone_set = opts
                                .get("zone_set")
                                .and_then(|v| u32::try_from(v.clone()).ok());
                            let current = *current_zone_set.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(new_zs) = new_zone_set {
                                if new_zs < current {
                                    debug!(
                                        new_zone_set = new_zs,
                                        current_zone_set = current,
                                        event = "shareinputdevices_zones_changed_stale",
                                        "Discarding stale ZonesChanged"
                                    );
                                    continue;
                                }
                            }
                            let wanted = edges.borrow_and_update().clone();
                            if let Err(e) = rearm_barriers(
                                &conn,
                                &session_handle,
                                &wanted,
                                &current_zone_set,
                                &barriers,
                            ).await {
                                // A failed rearm leaves the session
                                // suspended until the next
                                // ZonesChanged — a known gap, see
                                // docs/audits/2026-12-08-shareinputdevices-gnome-findings.md
                                // § "Item 1 taken out".
                                warn!(error = %e,
                                      event = "shareinputdevices_zones_changed_rearm_failed",
                                      "Re-GetZones + re-SetPointerBarriers + Enable failed");
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    });
}

/// Run what `set_on_disabled` installed, or have it run on install.
fn end_session(
    on_disabled: &DisabledCallbackSlot,
    pending_disabled: &std::sync::atomic::AtomicBool,
) {
    let installed = on_disabled
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match installed {
        Some(end) => end(),
        None => {
            pending_disabled.store(true, std::sync::atomic::Ordering::SeqCst);
            warn!(
                event = "shareinputdevices_portal_disabled_latched",
                "Portal Disabled arrived before callback install; \
                 pending-disabled latch set, will fire on set_on_disabled"
            );
        }
    }
}

/// End a capture that leads to no device, and say whether that worked. The
/// portal may have given it no number.
async fn let_go(
    conn: &Connection,
    session_handle: &OwnedObjectPath,
    activation_id: Option<u32>,
) -> bool {
    warn!(
        activation_id = ?activation_id,
        event = "shareinputdevices_capture_for_nobody",
        "The pointer was captured for no device that is there; released"
    );
    let mut options = Options::new();
    if let Some(activation_id) = activation_id {
        options = options.insert_u32("activation_id", activation_id);
    }
    let body = (session_handle.clone(), options.into_body());
    let released = call_input_capture::<_, ()>(conn, "Release", &body).await;
    if let Err(e) = &released {
        warn!(error = %e, event = "shareinputdevices_release_failed", "Portal Release failed");
    }
    released.is_ok()
}

/// One u32 out of an `Activated` signal's options map.
///
/// The portal's contract is a u32; `None` for a missing or mistyped one.
fn activated_u32(
    opts: &HashMap<String, OwnedVariant>,
    key: &str,
    event: &'static str,
    handle: &OwnedObjectPath,
) -> Option<u32> {
    let value = opts.get(key).and_then(|v| u32::try_from(v.clone()).ok());
    if value.is_none() {
        warn!(
            session = %handle,
            event = event,
            "InputCapture Activated carried no usable {key}"
        );
    }
    value
}

fn handle_activated(
    body: &zbus::message::Body,
    activated_tx: &mpsc::UnboundedSender<ActivatedEvent>,
    barriers: &Arc<Mutex<Barriers>>,
    handle: &OwnedObjectPath,
) -> Option<(Option<u32>, Option<Edge>)> {
    let (_, opts): (OwnedObjectPath, HashMap<String, OwnedVariant>) = match body.deserialize() {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, event = "shareinputdevices_activated_decode",
                  "Activated body decode failed");
            return None;
        }
    };
    let number = activated_u32(
        &opts,
        "activation_id",
        "portal_activation_id_invalid",
        handle,
    );
    // One that cannot be read leads nowhere.
    let barrier_id = opts
        .contains_key("barrier_id")
        .then(|| activated_u32(&opts, "barrier_id", "portal_barrier_id_invalid", handle))
        .flatten();
    let cursor_position = opts.get("cursor_position").cloned();
    let cursor = cursor_position.and_then(|v| <(f64, f64)>::try_from(v).ok());
    if cursor.is_none() {
        warn!(
            event = "shareinputdevices_activated_no_cursor",
            "Activated signal missing cursor_position (dd)"
        );
    }
    let mut barriers = barriers.lock().unwrap_or_else(|e| e.into_inner());
    barriers.crossed = None;
    // Without a number its input cannot be told from that of another.
    let crossed = number.zip(cursor).and_then(|(number, cursor)| {
        let crossing = barriers.cross(number, barrier_id, cursor)?;
        let (bx, by) = crossing.origin;
        Some((
            crossing.edge,
            cursor.0 - f64::from(bx),
            cursor.1 - f64::from(by),
        ))
    });
    // One that leads nowhere is told too: what comes in it is for nobody.
    let edge = crossed.map(|(edge, ..)| edge);
    let (deltax, deltay) = crossed.map_or((0.0, 0.0), |(_, x, y)| (x, y));
    if let Err(e) = activated_tx.send(ActivatedEvent {
        activation_id: number.unwrap_or_default(),
        deltax,
        deltay,
        edge,
    }) {
        warn!(error = %e, event = "shareinputdevices_activated_send_failed",
              "Activated receiver dropped");
    }
    Some((number, edge))
}

/// Re-fetch zones and re-arm barriers after ZonesChanged. Builds its
/// OWN Request-Response stream (panel 81ce9641 / 6bf0f9b7): the
/// signal handler's stream matches the InputCapture interface, but
/// Response signals arrive on the Request object path under
/// org.freedesktop.portal.Request — awaiting them on the signal
/// stream could only ever time out (and drained real session signals
/// while doing so). Same path-less rule shape as PortalSession::start.
///
/// A failed rearm leaves the session suspended until the next
/// ZonesChanged — a known gap, see
/// docs/audits/2026-12-08-shareinputdevices-gnome-findings.md
/// § "Item 1 taken out".
async fn rearm_barriers(
    conn: &Connection,
    session_handle: &OwnedObjectPath,
    edges: &BTreeSet<Edge>,
    current_zone_set: &Arc<Mutex<u32>>,
    barriers: &Arc<Mutex<Barriers>>,
) -> Result<()> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL_DESTINATION)
        .interface(REQUEST_IFACE)
        .member("Response")
        .build()
        .map_err(|e| internal(format!("rearm MatchRule build: {e}")))?;
    let mut response_stream = MessageStream::for_match_rule(rule, conn, Some(SIGNAL_QUEUE))
        .await
        .map_err(|e| internal(format!("rearm response stream: {e}")))?;
    // Disable the session before re-arming it. Two monitor changes can
    // land before the first rearm finishes: mutter disables the
    // session on every monitor change and THEN emits ZonesChanged
    // (`on_monitors_changed`, meta-input-capture-session.c:1163-1175),
    // while portal-gnome only emits the signal
    // (`on_session_zones_changed`, inputcapture.c:192-204) — so the
    // second rearm can find the session ENABLED, and mutter refuses
    // AddBarrier unless the session is INIT (`handle_add_barrier`,
    // meta-input-capture-session.c:882-886), reporting the refused id
    // in `failed_barriers` (inputcapture.c:1043-1090). The rearm then
    // fails before its Enable and capture stays dead until the next
    // monitor change. Disabling first puts the session back in the
    // state mutter expects.
    //
    // The call cannot reach our `Disabled` arm, on any backend: the
    // xdg-desktop-portal frontend marks the session disabled when our
    // Disable arrives, before it passes the call on, and drops every
    // Disabled the backend sends while the session is marked so
    // (xdg-desktop-portal 1.20.3 input-capture.c, `handle_disable`
    // 776-790 and `on_disabled_cb` 1022-1050). KWin does answer a
    // disable with `disabled()`, which portal-kde forwards; the
    // frontend drops it. The frontend also answers Disable as success
    // whatever the backend does, so the error branch below sees only
    // transport failures and sessions the frontend rejects.
    let disable_body = (session_handle.clone(), Options::new().into_body());
    if let Err(e) = call_input_capture::<_, ()>(conn, "Disable", &disable_body).await {
        debug!(
            error = %e,
            event = "shareinputdevices_rearm_disable",
            "Disable before rearm failed; continuing with the rearm"
        );
    }
    let zones_token = unique_token();
    let get_opts = Options::new().insert_str("handle_token", &zones_token);
    let get_body = (session_handle.clone(), get_opts.into_body());
    let zones_req: OwnedObjectPath = call_input_capture(conn, "GetZones", &get_body).await?;
    let (code, results) = await_request_response(
        &mut response_stream,
        zones_req.as_str(),
        Duration::from_secs(5),
    )
    .await?;
    require_success(code, "GetZones(rearm)")?;
    let zones = decode_zones(&results)?;
    let planned = plan_barriers(&zones.zones, edges)?;
    let barriers_token = unique_token();
    let set_opts = Options::new().insert_str("handle_token", &barriers_token);
    let set_body = (
        session_handle.clone(),
        set_opts.into_body(),
        barrier_entries(&planned),
        zones.zone_set,
    );
    let barriers_req: OwnedObjectPath =
        call_input_capture(conn, "SetPointerBarriers", &set_body).await?;
    let (code, results) = await_request_response(
        &mut response_stream,
        barriers_req.as_str(),
        Duration::from_secs(5),
    )
    .await?;
    require_success(code, "SetPointerBarriers(rearm)")?;
    let armed = armed_barriers(planned, &results, "SetPointerBarriers(rearm)")?;
    *current_zone_set.lock().unwrap_or_else(|e| e.into_inner()) = zones.zone_set;
    *barriers.lock().unwrap_or_else(|e| e.into_inner()) = Barriers {
        armed,
        crossed: None,
    };
    // The spec says setting pointer barriers immediately suspends the
    // session and the application must call Enable() after this
    // method; upstream calls enable() in barriersSet for every
    // SetPointerBarriers (inputcapturesession.cpp:251). Without this
    // the session stays suspended after any monitor change and
    // capture never fires again for the session's life.
    let enable_body = (session_handle.clone(), Options::new().into_body());
    let _: () = call_input_capture(conn, "Enable", &enable_body)
        .await
        .map_err(|e| internal(format!("Enable(rearm) call: {e}")))?;
    info!(
        zone_set = zones.zone_set,
        event = "shareinputdevices_zones_changed_rearmed",
        "Barriers re-armed"
    );
    Ok(())
}

/// Direct call_method() wrapper for the InputCapture interface. The
/// return type is `R` (caller-supplied). Errors include both
/// transport-level failures (no portal on the bus) and method-error
/// replies (portal reported failure).
async fn call_input_capture<B, R>(
    conn: &Connection,
    method: &'static str,
    body: &B,
) -> zbus::Result<R>
where
    B: serde::ser::Serialize + zbus::wire::DynamicType,
    R: serde::de::DeserializeOwned + zbus::wire::DynamicType + zbus::wire::Type,
{
    let msg = conn
        .call_method(
            Some(PORTAL_DESTINATION),
            PORTAL_PATH,
            Some(INPUT_CAPTURE_IFACE),
            method,
            body,
        )
        .await?;
    msg.body().deserialize::<R>()
}

#[cfg(test)]
mod activated_id_tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::log_capture::{capture_logs, has_event};

    fn handle() -> OwnedObjectPath {
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop").expect("session handle")
    }

    #[test]
    fn test_missing_activation_id_is_reported() {
        let opts = HashMap::new();
        let lines = capture_logs(|| {
            let id = activated_u32(
                &opts,
                "activation_id",
                "portal_activation_id_invalid",
                &handle(),
            );
            assert_eq!(id, None);
        });
        assert!(
            has_event(&lines, "portal_activation_id_invalid"),
            "a missing activation id must be reported: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line
                .contains("InputCapture Activated carried no usable activation_id")),
            "the report must carry the message: {lines:?}"
        );
    }

    /// A mistyped one is the same shape of problem.
    #[test]
    fn test_mistyped_activation_id_is_reported() {
        let opts = HashMap::from([(
            "activation_id".to_string(),
            OwnedVariant::from(zbus::wire::Str::from("not a number")),
        )]);
        let lines = capture_logs(|| {
            let id = activated_u32(
                &opts,
                "activation_id",
                "portal_activation_id_invalid",
                &handle(),
            );
            assert_eq!(id, None);
        });
        assert!(
            has_event(&lines, "portal_activation_id_invalid"),
            "a mistyped activation id must be reported: {lines:?}"
        );
    }

    /// The barrier id gets its own event name.
    #[test]
    fn test_missing_barrier_id_is_reported() {
        let opts = HashMap::new();
        let lines = capture_logs(|| {
            let id = activated_u32(&opts, "barrier_id", "portal_barrier_id_invalid", &handle());
            assert_eq!(id, None);
        });
        assert!(
            has_event(&lines, "portal_barrier_id_invalid"),
            "a missing barrier id must be reported: {lines:?}"
        );
    }

    /// A value the portal sent the way it promises is not reported.
    #[test]
    fn test_a_usable_activation_id_is_not_reported() {
        let opts = HashMap::from([("activation_id".to_string(), OwnedVariant::from(7u32))]);
        let lines = capture_logs(|| {
            // A marker, so the "no event" assertion below cannot pass
            // vacuously on an empty capture.
            tracing::info!(event = "portal_test_marker", "the capture is live");
            let id = activated_u32(
                &opts,
                "activation_id",
                "portal_activation_id_invalid",
                &handle(),
            );
            assert_eq!(id, Some(7));
        });
        assert!(
            has_event(&lines, "portal_test_marker"),
            "the capture must have been live: {lines:?}"
        );
        assert!(
            !has_event(&lines, "portal_activation_id_invalid"),
            "a usable activation id must not be reported: {lines:?}"
        );
    }
}

#[cfg(test)]
mod comes_back_tests {
    use super::*;

    #[test]
    fn the_pointer_comes_back_inside_the_screen() {
        // A screen of 1920x1080 at (100, 200).
        for (edge, origin, delta, at) in [
            (Edge::Left, (100, 200), (0, 413), (101, 613)),
            (Edge::Left, (100, 200), (-7, 413), (101, 613)),
            (Edge::Left, (100, 200), (50, -30), (150, 170)),
            (Edge::Right, (2020, 200), (0, 413), (2019, 613)),
            (Edge::Right, (2020, 200), (-10, 40), (2010, 240)),
            (Edge::Top, (100, 200), (300, 0), (400, 201)),
            (Edge::Top, (100, 200), (300, 9), (400, 209)),
            (Edge::Bottom, (100, 1280), (300, 0), (400, 1279)),
            (Edge::Bottom, (100, 1280), (300, -9), (400, 1271)),
            // Whatever the other device sends.
            (
                Edge::Left,
                (100, 200),
                (i32::MAX, i32::MAX),
                (i32::MAX, i32::MAX),
            ),
            (
                Edge::Right,
                (-100, -200),
                (i32::MIN, i32::MIN),
                (i32::MIN, i32::MIN),
            ),
        ] {
            let crossing = Crossing {
                activation_id: 1,
                edge,
                origin,
                devices: None,
            };
            let back = crossing.comes_back_at(delta.0, delta.1);
            let at = (f64::from(at.0), f64::from(at.1));
            assert_eq!(back, at, "{edge:?} {delta:?}");
        }
    }
}
