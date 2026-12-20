//! Integration tests for the ShareInputDevices producer's portal
//! half (Task #1042 M2). Exercises the v1 sequence against a fake
//! portal on a private D-Bus and pins the exact call order, barrier
//! coordinates, and probe-failure path.
//!
//! Test surface mirrors `tests/mpris_bus_recovery.rs` (same private
//! dbus-daemon pattern). The private dbus-daemon is process-singleton
//! via `set_var("DBUS_SESSION_BUS_ADDRESS", ...)`; with
//! `#[tokio::test(flavor = "multi_thread")]` each test runs on its
//! own runtime and would race the env var. We serialize them via a
//! process-wide `tokio::sync::Mutex` (`BUS`) acquired at the start
//! of every test and held until the end. The guard is `Send` (it's
//! a tokio mutex), so it survives the multi-thread runtime.
//!
//! Tests:
//! - `probe_passes_when_supported_caps_have_keyboard_pointer_v1`
//! - `probe_fails_when_caps_missing_keyboard`
//! - `probe_fails_when_version_below_one`
//! - `v1_session_records_call_sequence_in_spec_order`
//!
//! The v1 test uses a `FakePortal` that emits the Response signal
//! inline from each interface method (mirroring real xdp behaviour:
//! `request.emit_response()` runs synchronously after the method
//! returns its Request path). The test's `Connection` is shared via
//! `Arc<Mutex<Option<...>>>`; the fake picks it up at emission time.

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rust_connect::plugins::shareinputdevices::portal::{ActivatedEvent, NotStarted, PortalSession};
use rust_connect::plugins::shareinputdevices::Edge;
use zbus::wire::OwnedVariant;

/// The strict barrier-`position` decoder the four portal fakes share.
#[path = "common/portal_position.rs"]
mod portal_position;

use portal_position::{barriers_failed_by_position_shape, decode_spec_position};

/// Process-wide serializing lock for the private dbus-daemon.
/// `DBUS_SESSION_BUS_ADDRESS` is process-level, so concurrent tests
/// would race the env var and each other's daemons. Acquired at the
/// top of every test, held until end-of-test. Tokio mutex because
/// the guard must be `Send` across the multi-thread runtime.
static BUS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH_STR: &str = "/org/freedesktop/portal/desktop";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const INPUT_CAPTURE_IFACE: &str = "org.freedesktop.portal.InputCapture";

struct DaemonGuard(Option<Child>);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_daemon(socket_path: &std::path::Path) -> Child {
    Command::new("dbus-daemon")
        .arg("--session")
        .arg(format!("--address=unix:path={}", socket_path.display()))
        .arg("--print-address")
        .arg("--nofork")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dbus-daemon failed")
}

async fn wait_for_socket(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("dbus-daemon socket never appeared at {}", path.display());
}

/// Recorded call. The fake populates these and tests assert on the
/// exact sequence — the full five-call v1 lifecycle when the fake
/// returns a real zone, the three-call prefix on the empty-zones
/// abort path. `SessionClose` lands when the test drives an explicit
/// `close()` against the served session object.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
enum Call {
    CreateSession {
        capabilities: Option<u32>,
    },
    CreateSession2,
    Start {
        capabilities: Option<u32>,
        persist_mode: Option<u32>,
        restore_token: Option<String>,
    },
    ConnectToEIS {
        session_handle: String,
    },
    GetZones {
        session_handle: String,
    },
    SetPointerBarriers {
        /// How many barriers the call set; the id and position are the
        /// first one's.
        count: usize,
        barrier_id: Option<u32>,
        /// The barrier `position` decoded STRICTLY as the spec's
        /// `(i32, i32, i32, i32)` struct — `None` when the value
        /// arrived as anything else (notably the `ai` array upstream
        /// kdeconnect-kde sends, inputcapturesession.cpp:230).
        position: Option<(i32, i32, i32, i32)>,
        zone_set: u32,
        /// The barrier ids the fake answered with in `failed_barriers`
        /// — the barriers the portal refused. Empty when every barrier
        /// was accepted. Empty for the malformed answer too: the fake
        /// answers that one with a string, so there is no list to
        /// record.
        refused: Vec<u32>,
    },
    Enable {
        session_handle: String,
    },
    /// `Disable(session_handle)` — mutter's client-side disable. The
    /// fake records the call whether or not mutter would have accepted
    /// it.
    Disable {
        session_handle: String,
    },
    /// `cursor_position` decoded STRICTLY as `(dd)` — `None` when the
    /// value arrived as anything else (notably the `(vv)` a
    /// StructureBuilder produces). A real portal decodes this field
    /// as a `(dd)` and rejects other shapes, so the strict decode is
    /// the oracle, not a convenience.
    Release {
        session_handle: String,
        cursor_position: Option<(f64, f64)>,
        activation_id: Option<u32>,
    },
    SessionClose,
}

#[derive(Default)]
struct FakePortalState {
    pub version: u32,
    pub supported_caps: u32,
    pub calls: Vec<Call>,
    pub request_id: Arc<AtomicU32>,
    /// The session_handle the fake hands out for CreateSession —
    /// shared across the test so SetPointerBarriers/Enable see the
    /// same value the production code carries forward.
    pub session_handle: String,
    /// Connection the fake uses to emit Response signals inline.
    /// `None` until `setup()` runs.
    pub conn: Option<zbus::Connection>,
    /// The zones GetZones returns, as `(width, height, x, y)` tuples
    /// (the portal's `a(uuii)` wire order). Empty = the abort path
    /// ("no pointer barriers can be set"); one real zone drives the
    /// sequence through SetPointerBarriers + Enable.
    pub zones: Vec<(u32, u32, i32, i32)>,
    /// The zone_set GetZones returns — the portal's CURRENT zone
    /// set. It moves on when the monitor configuration changes.
    pub zone_set: u32,
    /// When true, every SetPointerBarriers after the FIRST answers
    /// response 0 with `failed_barriers` as a STRING instead of the
    /// spec's `au` — a portal answering with the wrong type. The
    /// producer must read that as a refusal, not as "every barrier
    /// accepted".
    pub malformed_failed_barriers: bool,
    /// The barrier ids this portal will not set.
    pub refuses: Vec<u32>,
    /// How many of the next SetPointerBarriers set none.
    pub refuses_next: u32,
    /// Mutter's session state. The session sits in INIT until
    /// `Enable` puts it in ENABLED; both `Disable` and a monitor
    /// change take it back to INIT (mutter's `on_monitors_changed`
    /// disables the session, meta-input-capture-session.c:1163-1175).
    /// Mutter refuses AddBarrier on an ENABLED session
    /// (meta-input-capture-session.c:882-886), so the fake refuses
    /// too. Default false (INIT).
    pub enabled: bool,
    /// If set, the fake hands THIS fd back from ConnectToEIS
    /// instead of /dev/null. The M4 wiring test installs one end of
    /// a UnixStream::pair() here so the production code's
    /// `take_ei_fd()` receives a real EIS peer, not a dead handle.
    /// `take()`'d on the call → at most one ConnectToEIS per test.
    pub connect_to_eis_socketpair: Option<std::os::fd::OwnedFd>,
    /// The user answers once this is told. `None` is at once.
    pub user: Option<Arc<tokio::sync::Notify>>,
    /// What the user answers.
    pub answer: u32,
    /// The desktop behind a newer portal is an older one.
    pub without_session2: bool,
}

/// The fake portal. Interface methods record the call, return a
/// placeholder Request path, then SYNCHRONOUSLY emit the Response
/// signal on that path — mirroring how xdp-portal behaves in real
/// life (the response is sent inline, not via a separate request
/// object worker).
struct FakePortal {
    state: Arc<Mutex<FakePortalState>>,
}

impl FakePortal {
    async fn user_answers(
        &self,
        conn: zbus::Connection,
        request: String,
        results: HashMap<String, OwnedVariant>,
    ) {
        let (user, code) = {
            let guard = self.state.lock().unwrap();
            (guard.user.clone(), guard.answer)
        };
        let Some(user) = user else {
            return emit_response_signal(&conn, &request, code, results).await;
        };
        tokio::spawn(async move {
            user.notified().await;
            emit_response_signal(&conn, &request, code, results).await;
        });
    }
}

#[zbus::interface(name = "org.freedesktop.portal.InputCapture")]
impl FakePortal {
    // `#[zbus(property)]` on a function would auto-pascal_case the
    // name (the macro's default for read-only properties). The real
    // portal exposes these properties under
    // `version` (lowercase) and `SupportedCapabilities`
    // (PascalCase) — `version` doesn't match what pascal_case would
    // produce. We pin both names explicitly with `#[zbus(name = "...")]`
    // so the fake's introspection matches the real portal and the
    // probe's hardcoded property strings resolve.
    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        self.state.lock().unwrap().version
    }

    #[zbus(property, name = "SupportedCapabilities")]
    async fn supported_capabilities(&self) -> u32 {
        self.state.lock().unwrap().supported_caps
    }

    async fn create_session(
        &self,
        _parent_window: String,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<zbus::wire::OwnedObjectPath> {
        let capabilities = options
            .get("capabilities")
            .and_then(|v| u32::try_from(v.clone()).ok());
        // Take everything we need out of the lock, then drop the
        // guard before the await. std::sync::MutexGuard is !Send,
        // so holding it across .await breaks the multi-thread test
        // runtime.
        let (session_handle, request_path, conn_for_signal) = {
            let mut guard = self.state.lock().unwrap();
            let session_handle = guard.session_handle.clone();
            guard.calls.push(Call::CreateSession { capabilities });
            let id = guard.request_id.fetch_add(1, Ordering::SeqCst);
            let request_path = format!("/org/freedesktop/portal/desktop/request/{id}");
            let conn_for_signal = guard.conn.as_ref().expect("conn").clone();
            (session_handle, request_path, conn_for_signal)
        };

        // Emit Response inline. results = { session_handle: o }
        let mut results: HashMap<String, OwnedVariant> = HashMap::new();
        results.insert(
            "session_handle".to_string(),
            OwnedVariant::try_from(zbus::wire::Variant::ObjectPath(
                zbus::wire::ObjectPath::from_string_unchecked(session_handle),
            ))
            .expect("session_handle OwnedVariant"),
        );
        self.user_answers(conn_for_signal, request_path.clone(), results)
            .await;

        Ok(zbus::wire::OwnedObjectPath::from(
            zbus::wire::ObjectPath::from_string_unchecked(request_path),
        ))
    }

    async fn create_session2(
        &self,
        _options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<HashMap<String, OwnedVariant>> {
        let mut guard = self.state.lock().unwrap();
        guard.calls.push(Call::CreateSession2);
        if guard.without_session2 {
            return Err(zbus::fdo::Error::NotSupported("too old".into()));
        }
        let handle = zbus::wire::ObjectPath::from_string_unchecked(guard.session_handle.clone());
        let handle = OwnedVariant::try_from(zbus::wire::Variant::ObjectPath(handle));
        Ok(HashMap::from([(
            "session_handle".to_string(),
            handle.expect("session_handle OwnedVariant"),
        )]))
    }

    async fn start(
        &self,
        _session_handle: zbus::wire::OwnedObjectPath,
        _parent_window: String,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::wire::OwnedObjectPath {
        let number = |key: &str| u32::try_from(options.get(key)?.clone()).ok();
        let token = options.get("restore_token").cloned();
        let (path, conn) = {
            let mut guard = self.state.lock().unwrap();
            guard.calls.push(Call::Start {
                capabilities: number("capabilities"),
                persist_mode: number("persist_mode"),
                restore_token: token.and_then(|token| String::try_from(token).ok()),
            });
            let id = guard.request_id.fetch_add(1, Ordering::SeqCst);
            let path = format!("/org/freedesktop/portal/desktop/request/{id}");
            (path, guard.conn.clone().expect("conn"))
        };
        let next = OwnedVariant::try_from(zbus::wire::Variant::from("next"));
        let results = HashMap::from([("restore_token".to_string(), next.expect("a token"))]);
        self.user_answers(conn, path.clone(), results).await;
        zbus::wire::ObjectPath::from_string_unchecked(path).into()
    }

    #[zbus(name = "ConnectToEIS")]
    async fn connect_to_eis(
        &self,
        session_handle: zbus::wire::OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<zbus::wire::Fd<'static>> {
        let sh_str = session_handle.to_string();
        let socketpair_handoff = {
            let mut guard = self.state.lock().unwrap();
            guard.calls.push(Call::ConnectToEIS {
                session_handle: sh_str,
            });
            guard.connect_to_eis_socketpair.take()
        };
        // If the test installed a socketpair fd (M4 wiring test),
        // hand the client end to the production code; the peer end
        // stays in the test's state for the fake EIS harness to
        // play. Otherwise fall back to /dev/null — the test never
        // reads the fd and we just need the right wire shape.
        if let Some(owned) = socketpair_handoff {
            Ok(zbus::wire::Fd::from(owned))
        } else {
            let f = std::fs::File::open("/dev/null").expect("/dev/null");
            let owned = std::os::fd::OwnedFd::from(f);
            Ok(zbus::wire::Fd::from(owned))
        }
    }

    #[zbus(name = "GetZones")]
    async fn get_zones(
        &self,
        session_handle: zbus::wire::OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<zbus::wire::OwnedObjectPath> {
        let sh_str = session_handle.to_string();
        let (request_path, conn_for_signal) = {
            let mut guard = self.state.lock().unwrap();
            guard.calls.push(Call::GetZones {
                session_handle: sh_str,
            });
            let id = guard.request_id.fetch_add(1, Ordering::SeqCst);
            let request_path = format!("/org/freedesktop/portal/desktop/request/{id}");
            let conn_for_signal = guard.conn.as_ref().expect("conn").clone();
            (request_path, conn_for_signal)
        };

        // Reply with the zones configured on the fake's state and the
        // zone_set it carries — the portal's CURRENT zone set, which
        // moves on when the monitor configuration changes. Empty
        // zones = the production abort path ("no pointer barriers can
        // be set", spec InputCapture.xml:138-139); a real zone drives
        // the sequence through SetPointerBarriers and Enable.
        let (zones, zone_set) = {
            let guard = self.state.lock().unwrap();
            (guard.zones.clone(), guard.zone_set)
        };
        let mut results: HashMap<String, OwnedVariant> = HashMap::new();
        results.insert(
            "zones".to_string(),
            OwnedVariant::try_from(zbus::wire::Variant::Array(zbus::wire::Array::from(zones)))
                .expect("zones OwnedVariant"),
        );
        results.insert(
            "zone_set".to_string(),
            OwnedVariant::try_from(zbus::wire::Variant::U32(zone_set))
                .expect("zone_set OwnedVariant"),
        );
        emit_response_signal(&conn_for_signal, &request_path, 0, results).await;

        Ok(zbus::wire::OwnedObjectPath::from(
            zbus::wire::ObjectPath::from_string_unchecked(request_path),
        ))
    }

    /// `Release(session_handle: o, options: a{sv})` — no Request
    /// path, no Response (spec InputCapture.xml:337-345).
    ///
    /// `cursor_position` is decoded with the SAME strict `(dd)`
    /// conversion the production inbound path uses on Activated
    /// (portal.rs:1436) and that a real portal applies. A value
    /// carrying variant-wrapped fields — `(vv)`, which
    /// `StructureBuilder::add_field(Value::F64(..))` produces —
    /// fails this conversion and records `None`, exactly as the
    /// real portal would reject it. This is the same class of trap
    /// as the barrier `position` field, sent as `ai` where the spec
    /// says `(iiii)`.
    #[zbus(name = "Release")]
    async fn release(
        &self,
        session_handle: zbus::wire::OwnedObjectPath,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<()> {
        let cursor_position = options
            .get("cursor_position")
            .and_then(|v| <(f64, f64)>::try_from(v.clone()).ok());
        self.state.lock().unwrap().calls.push(Call::Release {
            session_handle: session_handle.as_str().to_string(),
            cursor_position,
            activation_id: options
                .get("activation_id")
                .and_then(|v| u32::try_from(v.clone()).ok()),
        });
        Ok(())
    }

    /// `SetPointerBarriers(session_handle, options, barriers, zone_set)`
    ///
    /// The fake decodes each barrier's `position` STRICTLY as the
    /// `(i32, i32, i32, i32)` struct the portal spec declares, and
    /// reports the id of every barrier whose `position` is not that
    /// struct in the Response's `failed_barriers` — exactly what
    /// mutter does with `g_variant_get(position, "(iiii)", ...)`
    /// (meta-input-capture-session.c:890). An `ai` array (upstream
    /// kdeconnect-kde's shape, inputcapturesession.cpp:230) is
    /// therefore refused here, as it is refused on a real GNOME
    /// compositor.
    ///
    /// The fake ALSO refuses every barrier when the session is
    /// ENABLED: mutter's `handle_add_barrier` refuses unless the
    /// session is INIT ("Session already enabled",
    /// meta-input-capture-session.c:882-886) and portal-gnome reports
    /// each refused id in `failed_barriers` (inputcapture.c:1043-1090).
    /// The response code stays 0 — the refusal is reported in
    /// `failed_barriers`, exactly as the real portal reports it.
    #[zbus(name = "SetPointerBarriers")]
    async fn set_pointer_barriers(
        &self,
        session_handle: zbus::wire::OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        barriers: Vec<HashMap<String, OwnedVariant>>,
        zone_set: u32,
    ) -> zbus::fdo::Result<zbus::wire::OwnedObjectPath> {
        // Record the call incl. the first barrier's id + position so
        // the test can pin the wire encoding (the `aa{sv}` barrier
        // entry is hand-built in portal.rs).
        let (barrier_id, position) = barriers
            .first()
            .map(|entry| {
                let id = entry
                    .get("barrier_id")
                    .and_then(|v| u32::try_from(v.clone()).ok());
                let pos = entry.get("position").and_then(decode_spec_position);
                (id, pos)
            })
            .unwrap_or((None, None));
        let shape_failures = barriers_failed_by_position_shape(&barriers);
        let (request_path, conn_for_signal, failed_barriers, malformed) = {
            let mut guard = self.state.lock().unwrap();
            let _ = session_handle;
            // The SetPointerBarriers ordinal, counting from 1: the
            // first one is the session's own barrier set, every
            // later one is a ZonesChanged-driven rearm.
            let ordinal = 1 + guard
                .calls
                .iter()
                .filter(|c| matches!(c, Call::SetPointerBarriers { .. }))
                .count();
            let is_rearm = ordinal > 1;
            let malformed = is_rearm && guard.malformed_failed_barriers;
            // Read `enabled` under the same lock that records the
            // call: the session state and the answer the fake gives
            // must agree.
            let enabled = guard.enabled || guard.refuses_next > 0;
            guard.refuses_next = guard.refuses_next.saturating_sub(1);
            // The refused ids, in barrier order, without duplicates:
            // every barrier is refused on an ENABLED session, and the
            // barriers whose position has the wrong shape are refused
            // on any session.
            let mut failed_barriers: Vec<u32> = Vec::new();
            for entry in &barriers {
                let Some(id) = entry
                    .get("barrier_id")
                    .and_then(|v| u32::try_from(v.clone()).ok())
                else {
                    continue;
                };
                if !(enabled || shape_failures.contains(&id) || guard.refuses.contains(&id)) {
                    continue;
                }
                if !failed_barriers.contains(&id) {
                    failed_barriers.push(id);
                }
            }
            guard.calls.push(Call::SetPointerBarriers {
                count: barriers.len(),
                barrier_id,
                position,
                zone_set,
                refused: if malformed {
                    Vec::new()
                } else {
                    failed_barriers.clone()
                },
            });
            let id = guard.request_id.fetch_add(1, Ordering::SeqCst);
            let request_path = format!("/org/freedesktop/portal/desktop/request/{id}");
            let conn_for_signal = guard.conn.as_ref().expect("conn").clone();
            (request_path, conn_for_signal, failed_barriers, malformed)
        };
        let mut results: HashMap<String, OwnedVariant> = HashMap::new();
        let failed_value = if malformed {
            // A portal answering with the wrong TYPE: the spec's
            // `failed_barriers` is an `au`, not a string.
            OwnedVariant::try_from(zbus::wire::Variant::Str("not an au".to_string().into()))
                .expect("failed_barriers OwnedVariant")
        } else {
            OwnedVariant::try_from(zbus::wire::Variant::Array(zbus::wire::Array::from(
                failed_barriers,
            )))
            .expect("failed_barriers OwnedVariant")
        };
        results.insert("failed_barriers".to_string(), failed_value);
        emit_response_signal(&conn_for_signal, &request_path, 0, results).await;
        Ok(zbus::wire::OwnedObjectPath::from(
            zbus::wire::ObjectPath::from_string_unchecked(request_path),
        ))
    }

    async fn enable(
        &self,
        session_handle: zbus::wire::OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<()> {
        let session_handle = session_handle.to_string();
        let mut guard = self.state.lock().unwrap();
        guard.calls.push(Call::Enable { session_handle });
        // Mutter's session leaves INIT and becomes ENABLED.
        guard.enabled = true;
        Ok(())
    }

    /// `Disable(session_handle, options)` — mutter's client-side
    /// disable. Mutter answers "Session not enabled" when the session
    /// is not enabled (`handle_disable`,
    /// meta-input-capture-session.c:1029-1034) and otherwise takes the
    /// session back to INIT. The call is recorded either way.
    #[zbus(name = "Disable")]
    async fn disable(
        &self,
        session_handle: zbus::wire::OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<()> {
        let mut guard = self.state.lock().unwrap();
        guard.calls.push(Call::Disable {
            session_handle: session_handle.as_str().to_string(),
        });
        if !guard.enabled {
            return Err(zbus::fdo::Error::Failed("Session not enabled".into()));
        }
        guard.enabled = false;
        Ok(())
    }
}

/// Minimal session object at the session_handle path. Production's
/// `PortalSession::close()` calls `org.freedesktop.portal.Session.
/// Close` there (portal.rs close()); without this object the call
/// fails with UnknownObject. Only the full-sequence test serves it —
/// the abort test deliberately leaves it out so the guard's
/// best-effort Close has nothing to land on.
struct FakeSession {
    state: Arc<Mutex<FakePortalState>>,
}

#[zbus::interface(name = "org.freedesktop.portal.Session")]
impl FakeSession {
    async fn close(&self) -> zbus::fdo::Result<()> {
        self.state.lock().unwrap().calls.push(Call::SessionClose);
        Ok(())
    }
}

/// Emit a Response signal on the given request path. The signal's
/// body is `(u response, a{sv} results)` per the portal spec.
async fn emit_response_signal(
    conn: &zbus::Connection,
    request_path: &str,
    code: u32,
    results: HashMap<String, OwnedVariant>,
) {
    let body: (u32, HashMap<String, OwnedVariant>) = (code, results);
    conn.emit_signal(None::<&str>, request_path, REQUEST_IFACE, "Response", &body)
        .await
        .expect("emit Response signal");
}

/// Spawn the fake portal. Returns the daemon guard. The state Arc
/// stays alive for the lifetime of the daemon — held via a
/// test-only leak (see end of fn).
async fn setup(state: Arc<Mutex<FakePortalState>>) -> Option<DaemonGuard> {
    if Command::new("dbus-daemon")
        .arg("--version")
        .output()
        .is_err()
    {
        // Loud-skip (panel M4 panel round 1 hygiene pass): the
        // previous silent-skip returned `None` and the caller
        // early-returned, marking the test as PASS — but no
        // coverage was actually exercised. A bare `eprintln` is
        // invisible in the test summary; a `panic!` makes the
        // absence a hard failure with the dependency name
        // surfaced. CI environments must provide dbus-daemon.
        panic!(
            "shareinputdevices integration tests require `dbus-daemon` on PATH \
             (panel M4 round 1 hygiene: silent-skip reported coverage that \
             was not exercised; install dbus-daemon to run these tests)"
        );
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket_path = tmp.path().join("bus");
    std::env::set_var(
        "DBUS_SESSION_BUS_ADDRESS",
        format!("unix:path={}", socket_path.display()),
    );
    let daemon = spawn_daemon(&socket_path);
    wait_for_socket(&socket_path).await;

    let conn = zbus::Connection::session()
        .await
        .expect("fake portal: session connect failed");
    conn.object_server()
        .at(
            PORTAL_PATH_STR,
            FakePortal {
                state: state.clone(),
            },
        )
        .await
        .expect("fake portal: at() failed");
    conn.request_name(PORTAL_NAME)
        .await
        .expect("fake portal: request_name failed");
    state.lock().unwrap().conn = Some(conn.clone());

    // Test-only leak to keep the connection + tempdir alive for
    // the daemon's lifetime. End of test = DaemonGuard kills the
    // daemon = all connections die.
    Box::leak(Box::new(conn));
    Box::leak(Box::new(tmp));

    Some(DaemonGuard(Some(daemon)))
}

// ============ TEST HELPERS ============

/// The kind of each recorded call, in order — the sequence the
/// portal lifecycle is asserted on.
fn call_kinds(calls: &[Call]) -> Vec<&'static str> {
    calls
        .iter()
        .map(|c| match c {
            Call::CreateSession { .. } => "CreateSession",
            Call::CreateSession2 => "CreateSession2",
            Call::Start { .. } => "Start",
            Call::ConnectToEIS { .. } => "ConnectToEIS",
            Call::GetZones { .. } => "GetZones",
            Call::SetPointerBarriers { .. } => "SetPointerBarriers",
            Call::Enable { .. } => "Enable",
            Call::Disable { .. } => "Disable",
            Call::Release { .. } => "Release",
            Call::SessionClose => "SessionClose",
        })
        .collect()
}

/// Poll the fake's call ledger until `predicate` holds. The
/// ZonesChanged-driven rearm runs inside the producer's signal
/// handler task, so the test has to wait for it to land.
async fn wait_for_calls(
    state: &Arc<Mutex<FakePortalState>>,
    predicate: impl Fn(&[Call]) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let calls = state.lock().unwrap().calls.clone();
        if predicate(&calls) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Start a portal session against the fake. The session is returned
/// so the caller keeps it alive — dropping it closes the portal
/// session.
async fn start_session(
    state: &Arc<Mutex<FakePortalState>>,
) -> (
    rust_connect::plugins::shareinputdevices::portal::PortalSession,
    zbus::Connection,
) {
    let fake_conn = state
        .lock()
        .unwrap()
        .conn
        .clone()
        .expect("setup() stores the fake's connection");
    let conn = zbus::Connection::session().await.unwrap();
    let (activated_tx, _activated_rx) = tokio::sync::mpsc::unbounded_channel::<
        rust_connect::plugins::shareinputdevices::portal::ActivatedEvent,
    >();
    let session = tokio::time::timeout(
        Duration::from_secs(5),
        rust_connect::plugins::shareinputdevices::portal::PortalSession::start(
            conn,
            [Edge::Left].into(),
            activated_tx,
            None,
        ),
    )
    .await
    .expect("PortalSession::start must complete well under the timeout")
    .expect("PortalSession::start must succeed with one real zone");
    (session, fake_conn)
}

/// Emit the portal's `ZonesChanged` signal on the InputCapture
/// interface at the desktop path, with the session handle as the
/// first body element — the shape the producer's signal handler
/// discriminates on. The signal must come from the fake's own
/// connection: the handler's match rule pins the sender to
/// org.freedesktop.portal.Desktop.
///
/// `zone_set` is `None` for portal-gnome's shape: its
/// `on_session_zones_changed` emits ZonesChanged with an EMPTY
/// options dict, so there is no `zone_set` key at all
/// (inputcapture.c:192-204).
async fn emit_zones_changed(
    fake_conn: &zbus::Connection,
    session_handle: &str,
    zone_set: Option<u32>,
) {
    let session_path = zbus::wire::ObjectPath::from_string_unchecked(session_handle.to_string());
    let mut options: HashMap<String, OwnedVariant> = HashMap::new();
    if let Some(zone_set) = zone_set {
        options.insert(
            "zone_set".to_string(),
            OwnedVariant::try_from(zbus::wire::Variant::U32(zone_set)).expect("zone_set"),
        );
    }
    let zones_changed_body = (session_path, options);
    fake_conn
        .emit_signal(
            None::<&str>,
            PORTAL_PATH_STR,
            INPUT_CAPTURE_IFACE,
            "ZonesChanged",
            &zones_changed_body,
        )
        .await
        .expect("emit ZonesChanged");
}

/// Model a monitor change: mutter's `on_monitors_changed` DISABLES the
/// session (back to INIT, barriers cleared) and THEN emits
/// ZonesChanged (meta-input-capture-session.c:1163-1175). Every test
/// that emits ZonesChanged to model a monitor change goes through
/// here, so the fake's session state and the signal stay in step.
async fn monitors_changed(
    state: &Arc<Mutex<FakePortalState>>,
    fake_conn: &zbus::Connection,
    session_handle: &str,
    zone_set: Option<u32>,
) {
    state.lock().unwrap().enabled = false;
    emit_zones_changed(fake_conn, session_handle, zone_set).await;
}

// ============ TESTS ============

#[tokio::test(flavor = "multi_thread")]
async fn probe_passes_when_supported_caps_have_keyboard_pointer_v1() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3, // keyboard (1) | pointer (2)
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };
    let conn = zbus::Connection::session().await.unwrap();
    let result =
        rust_connect::plugins::shareinputdevices::portal::probe_portal_available(&conn).await;
    assert!(
        result,
        "probe must pass when InputCapture v1 reports caps=3 (keyboard+pointer)"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_fails_when_caps_missing_keyboard() {
    let _bus_lock = BUS.lock().await;
    // caps = 2 → pointer only, no keyboard.
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 2,
        ..Default::default()
    }));
    let Some(_daemon) = setup(state).await else {
        return;
    };
    let conn = zbus::Connection::session().await.unwrap();
    let result =
        rust_connect::plugins::shareinputdevices::portal::probe_portal_available(&conn).await;
    assert!(
        !result,
        "probe must FAIL when SupportedCapabilities is missing keyboard (1) bit"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_fails_when_version_below_one() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 0,
        supported_caps: 3,
        ..Default::default()
    }));
    let Some(_daemon) = setup(state).await else {
        return;
    };
    let conn = zbus::Connection::session().await.unwrap();
    let result =
        rust_connect::plugins::shareinputdevices::portal::probe_portal_available(&conn).await;
    assert!(!result, "probe must FAIL when version is < 1");
}

/// Drives the FULL v1 sequence against a fake that returns one real
/// zone (1920x1080 at origin) and emits Response signals inline.
/// This is the test the raw-zbus dependency choice is justified with
/// (portal.rs module doc): it pins the exact five-call order
/// CreateSession → ConnectToEIS → GetZones → SetPointerBarriers →
/// Enable (ConnectToEIS strictly before Enable, spec), the
/// capabilities=3 body, the session_handle carried through every
/// call, and the hand-built `aa{sv}` barrier entry's wire contents —
/// position as the spec's `(iiii)` struct, with the Left-edge barrier
/// on a single zone being the vertical line x=0 from y=0 to the
/// INCLUSIVE bottom y=1079 (the QRect quirk barrier.rs replicates).
#[tokio::test(flavor = "multi_thread")]
async fn v1_session_records_call_sequence_in_spec_order() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/test1".to_string(),
        // (width, height, x, y) — the portal's a(uuii) wire order.
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };

    // Serve the session object the explicit close() at the end of
    // this test calls Session.Close on.
    let fake_conn = state
        .lock()
        .unwrap()
        .conn
        .clone()
        .expect("setup() stores the fake's connection");
    let session_path =
        zbus::wire::ObjectPath::from_string_unchecked(state.lock().unwrap().session_handle.clone());
    assert!(
        fake_conn
            .object_server()
            .at(
                session_path,
                FakeSession {
                    state: state.clone()
                }
            )
            .await
            .expect("session object registration must not error")
            .is_none(),
        "fake session object must register at the session_handle path"
    );

    let conn = zbus::Connection::session().await.unwrap();
    let (activated_tx, _activated_rx) = tokio::sync::mpsc::unbounded_channel::<
        rust_connect::plugins::shareinputdevices::portal::ActivatedEvent,
    >();

    let session = tokio::time::timeout(
        Duration::from_secs(5),
        rust_connect::plugins::shareinputdevices::portal::PortalSession::start(
            conn,
            [Edge::Left].into(),
            activated_tx,
            None,
        ),
    )
    .await
    .expect("PortalSession::start must complete well under the timeout")
    .expect("PortalSession::start must succeed with one real zone");

    let calls = state.lock().unwrap().calls.clone();
    let kinds = call_kinds(&calls);
    assert_eq!(
        kinds,
        vec![
            "CreateSession",
            "ConnectToEIS",
            "GetZones",
            "SetPointerBarriers",
            "Enable"
        ],
        "full v1 sequence must be CreateSession -> ConnectToEIS -> GetZones -> \
         SetPointerBarriers -> Enable, with ConnectToEIS strictly before Enable (spec)"
    );

    // Pin CreateSession body: capabilities = 3 (keyboard | pointer).
    if let Call::CreateSession { capabilities } = &calls[0] {
        assert_eq!(
            *capabilities,
            Some(3),
            "CreateSession must carry capabilities:3 (keyboard|pointer)"
        );
    }

    // Pin ConnectToEIS + GetZones: both must carry the same
    // session_handle the fake returned in CreateSession's response.
    let expected_handle = "/org/freedesktop/portal/desktop/session/test1".to_string();
    if let Call::ConnectToEIS { session_handle } = &calls[1] {
        assert_eq!(
            session_handle, &expected_handle,
            "ConnectToEIS must carry the session_handle returned by CreateSession"
        );
    }
    if let Call::GetZones { session_handle } = &calls[2] {
        assert_eq!(
            session_handle, &expected_handle,
            "GetZones must carry the session_handle"
        );
    }

    // Pin the hand-built barrier entry: Left edge of the only zone —
    // vertical line at x=0, y from 0 to the inclusive bottom 1079 —
    // and the zone_set passthrough (the 0 GetZones returned).
    if let Call::SetPointerBarriers {
        barrier_id,
        position,
        zone_set,
        ..
    } = &calls[3]
    {
        assert_eq!(*barrier_id, Some(2), "a barrier's id is its edge");
        assert_eq!(
            *position,
            Some((0, 0, 0, 1079)),
            "Left-edge barrier on one 1920x1080 zone must be (0,0)-(0,1079) \
             (inclusive bottom — the QRect quirk), decoded strictly as the \
             spec's (iiii) struct"
        );
        assert_eq!(
            *zone_set, 0,
            "SetPointerBarriers must carry the zone_set GetZones returned"
        );
    }

    // Enable carries the session handle; the session is live now —
    // close it explicitly so Drop's best-effort Close stays the
    // backstop, not the path under test.
    if let Call::Enable { session_handle } = &calls[4] {
        assert_eq!(session_handle, &expected_handle);
    }
    session.close().await.expect("explicit close must succeed");
    let calls = state.lock().unwrap().calls.clone();
    let kinds = call_kinds(&calls);
    assert_eq!(
        kinds,
        vec![
            "CreateSession",
            "ConnectToEIS",
            "GetZones",
            "SetPointerBarriers",
            "Enable",
            "Disable",
            "SessionClose"
        ],
        "explicit close must land Disable then Session.Close on the session object; \
         got {calls:?}"
    );
}

/// The empty-zones abort path: GetZones returning no zones means
/// "no pointer barriers can be set" (spec InputCapture.xml:138-139),
/// so production must error out after exactly three calls — and the
/// SessionCloseGuard must keep the aborted session from leaking
/// (best-effort Close; the fake serves no session object, so only
/// the call sequence is asserted, not the Close itself).
#[tokio::test(flavor = "multi_thread")]
async fn v1_session_aborts_on_empty_zones() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/test1".to_string(),
        zones: Vec::new(),
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };

    let conn = zbus::Connection::session().await.unwrap();
    let (activated_tx, _activated_rx) = tokio::sync::mpsc::unbounded_channel::<
        rust_connect::plugins::shareinputdevices::portal::ActivatedEvent,
    >();

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        rust_connect::plugins::shareinputdevices::portal::PortalSession::start(
            conn,
            [Edge::Left].into(),
            activated_tx,
            None,
        ),
    )
    .await
    .expect("empty-zones abort must complete well under the timeout");
    assert!(
        result.is_err(),
        "PortalSession::start must FAIL when GetZones returns no zones"
    );

    let calls = state.lock().unwrap().calls.clone();
    let kinds = call_kinds(&calls);
    assert_eq!(
        kinds,
        vec!["CreateSession", "ConnectToEIS", "GetZones"],
        "empty zones must abort after GetZones — SetPointerBarriers/Enable unreachable"
    );
}

/// The Release wire shape: `cursor_position` must go out as a D-Bus
/// `(dd)`, and must carry `barrier.p1() + release_delta` (absolute),
/// not the peer's relative delta.
///
/// Both halves have real failure modes. The shape half:
/// `StructureBuilder::add_field(Value::F64(..))` wraps each field in
/// a variant, putting `(vv)` on the wire where the spec says `(dd)`
/// (InputCapture.xml:337-345, cpp :278 `QPointF`) — the same class
/// of trap as the barrier `position` field, sent as `ai` where the
/// spec says `(iiii)`.
/// A real portal decodes `cursor_position` as `(dd)` and rejects the
/// variant-wrapped form, so every Release would fail against a live
/// compositor while every existing test stayed green: nothing
/// decoded a Release body until this test.
///
/// The arithmetic half: the zone here sits at (100, 200), so the
/// Left-edge barrier origin is (100, 200) and a (50, 100) delta must
/// surface as (150.0, 300.0). Sending the delta raw would release
/// the cursor at (50, 100) — wrong on any barrier away from the
/// origin (cpp :275-279).
#[tokio::test(flavor = "multi_thread")]
async fn release_sends_cursor_position_as_dd_offset_from_barrier_origin() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/release1".to_string(),
        // Deliberately NOT at the origin: (width, height, x, y).
        zones: vec![(1920, 1080, 100, 200)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };

    let fake_conn = state
        .lock()
        .unwrap()
        .conn
        .clone()
        .expect("setup() stores the fake's connection");
    let session_path =
        zbus::wire::ObjectPath::from_string_unchecked(state.lock().unwrap().session_handle.clone());
    assert!(
        fake_conn
            .object_server()
            .at(
                session_path,
                FakeSession {
                    state: state.clone()
                }
            )
            .await
            .expect("session object registration must not error")
            .is_none(),
        "fake session object must register at the session_handle path"
    );

    let conn = zbus::Connection::session().await.unwrap();
    let (activated_tx, mut activated_rx) = tokio::sync::mpsc::unbounded_channel::<
        rust_connect::plugins::shareinputdevices::portal::ActivatedEvent,
    >();

    let session = tokio::time::timeout(
        Duration::from_secs(5),
        rust_connect::plugins::shareinputdevices::portal::PortalSession::start(
            conn,
            [Edge::Left].into(),
            activated_tx,
            None,
        ),
    )
    .await
    .expect("PortalSession::start must complete well under the timeout")
    .expect("PortalSession::start must succeed with one real zone");

    let handle = state.lock().unwrap().session_handle.clone();
    emit_activated(&fake_conn, &handle, (0.0, 0.0), Some(2)).await;
    activated_rx.recv().await.expect("crossed");
    session.hand_to(1, vec!["phone".to_string()]);
    let crossing = session.held_by("phone").expect("it has the pointer");
    session
        .release(&crossing, 50, 100)
        .await
        .expect("release must succeed against the fake portal");

    let calls = state.lock().unwrap().calls.clone();
    let release = calls
        .iter()
        .find_map(|c| match c {
            Call::Release {
                session_handle,
                cursor_position,
                ..
            } => Some((session_handle.clone(), *cursor_position)),
            _ => None,
        })
        .expect("release() must land a Release call on the portal interface");

    assert_eq!(
        release.0, "/org/freedesktop/portal/desktop/session/release1",
        "Release must carry the session_handle CreateSession returned"
    );
    assert_eq!(
        release.1,
        Some((150.0, 300.0)),
        "cursor_position must decode as a (dd) carrying barrier.p1() + delta \
         = (100+50, 200+100); None means the value did not arrive as (dd) at \
         all — the (vv) StructureBuilder trap a real portal rejects"
    );

    session.close().await.expect("explicit close must succeed");
}

/// The portal spec declares the barrier `position` as the struct
/// `(iiii)`. Mutter decodes it with `g_variant_get(position, "(iiii)",
/// ...)` (meta-input-capture-session.c:890) and refuses an `ai`
/// array — the shape upstream kdeconnect-kde sends
/// (inputcapturesession.cpp:230), which works on KDE only because
/// Qt's demarshaller does not check aggregate type
/// (qdbusdemarshaller.cpp:340-353).
///
/// The fake must refuse the wrong shapes the same way, so the harness
/// is an oracle for portal acceptance instead of an always-agreeing
/// stub: a producer that regressed to `ai` would otherwise keep
/// passing every test in this file.
///
/// The rule itself is the shared decoder
/// (`tests/common/portal_position.rs`); this test pins it directly,
/// without a bus.
#[test]
fn decode_spec_position_accepts_only_the_iiii_struct() {
    let four = OwnedVariant::try_from(zbus::wire::Variant::Structure(zbus::wire::Structure::from(
        (1i32, 2i32, 3i32, 4i32),
    )))
    .expect("four-field struct");
    assert_eq!(
        decode_spec_position(&four),
        Some((1, 2, 3, 4)),
        "the spec's (iiii) struct must decode"
    );

    let ai = OwnedVariant::try_from(zbus::wire::Variant::Array(zbus::wire::Array::from(vec![
        1i32, 2i32, 3i32, 4i32,
    ])))
    .expect("ai array");
    assert_eq!(
        decode_spec_position(&ai),
        None,
        "the `ai` array upstream kdeconnect-kde sends must be refused"
    );

    let three = OwnedVariant::try_from(zbus::wire::Variant::Structure(
        zbus::wire::Structure::from((1i32, 2i32, 3i32)),
    ))
    .expect("three-field struct");
    assert_eq!(
        decode_spec_position(&three),
        None,
        "a three-field struct must be refused on the SIGNATURE — zvariant's \
         tuple decode PANICS on a short struct (structure.rs:331-337)"
    );

    let five = OwnedVariant::try_from(zbus::wire::Variant::Structure(zbus::wire::Structure::from(
        (1i32, 2i32, 3i32, 4i32, 5i32),
    )))
    .expect("five-field struct");
    assert_eq!(
        decode_spec_position(&five),
        None,
        "a five-field struct must be refused on the SIGNATURE — zvariant's \
         tuple decode accepts it (it takes the first four fields)"
    );

    let mut entries: Vec<HashMap<String, OwnedVariant>> = Vec::new();
    for (id, position) in [
        (1u32, four.clone()),
        (2u32, three.clone()),
        (3u32, ai.clone()),
        (4u32, five.clone()),
    ] {
        let mut entry: HashMap<String, OwnedVariant> = HashMap::new();
        entry.insert(
            "barrier_id".to_string(),
            OwnedVariant::try_from(zbus::wire::Variant::U32(id)).expect("barrier_id"),
        );
        entry.insert("position".to_string(), position);
        entries.push(entry);
    }
    assert_eq!(
        barriers_failed_by_position_shape(&entries),
        vec![2, 3, 4],
        "every barrier whose position is not the spec's (iiii) struct must be \
         reported, in barrier order"
    );
}

/// ZonesChanged → the producer re-arms the barrier. The spec says
/// setting pointer barriers immediately suspends the session and the
/// application must call Enable() after the method, so the rearm has
/// to Enable again — upstream does exactly that, in the response
/// handler for EVERY SetPointerBarriers, initial and rearm alike
/// (inputcapturesession.cpp:251).
///
/// Without the second Enable the session stays suspended for the rest
/// of its life: on a real multi-monitor setup the first monitor
/// change (hotplug, resolution/scale change, lid event) silently
/// kills capture.
///
/// The rearm also DISABLES first: mutter's `handle_add_barrier`
/// refuses unless the session is INIT
/// (meta-input-capture-session.c:882-886), so a rearm that lands on
/// an ENABLED session has its barrier refused and never reaches its
/// Enable.
#[tokio::test(flavor = "multi_thread")]
async fn zones_changed_rearm_calls_enable_again() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/zones1".to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };

    let (_session, fake_conn) = start_session(&state).await;

    // The monitor changed: the portal moves its zone_set on and the
    // zone itself moves. The fake's GetZones must answer with the
    // CURRENT zone set — a fake that kept answering zone_set=0 and
    // the old geometry would let a rearm that ignored the portal's
    // zones pass.
    {
        let mut guard = state.lock().unwrap();
        guard.zone_set = 1;
        guard.zones = vec![(1280, 1024, 100, 50)];
    }

    monitors_changed(
        &state,
        &fake_conn,
        "/org/freedesktop/portal/desktop/session/zones1",
        Some(1),
    )
    .await;

    // The rearm must Disable, re-GetZones, re-SetPointerBarriers AND
    // Enable again. The wait is on the whole sequence: the second
    // SetPointerBarriers alone would be satisfied by a rearm that
    // leaves the session suspended.
    const EXPECTED: [&str; 9] = [
        "CreateSession",
        "ConnectToEIS",
        "GetZones",
        "SetPointerBarriers",
        "Enable",
        "Disable",
        "GetZones",
        "SetPointerBarriers",
        "Enable",
    ];
    let rearmed = wait_for_calls(&state, |calls| {
        let kinds = call_kinds(calls);
        kinds.len() >= EXPECTED.len() && kinds[..EXPECTED.len()] == EXPECTED
    })
    .await;
    let calls = state.lock().unwrap().calls.clone();
    let kinds = call_kinds(&calls);
    assert!(
        rearmed,
        "the ZonesChanged-driven rearm must end in an Enable — the spec suspends \
         the session on every SetPointerBarriers; ledger = {kinds:?}"
    );
    assert_eq!(
        kinds, EXPECTED,
        "the ledger must be EXACTLY the nine calls of the session plus its rearm — \
         not a prefix of it"
    );

    // The rearm must carry the portal's CURRENT zone set and the
    // barrier the NEW geometry gives — the Left edge of a 1280x1024
    // zone at (100, 50), inclusive bottom 1073.
    let Call::SetPointerBarriers {
        barrier_id,
        position,
        zone_set,
        ..
    } = &calls[7]
    else {
        panic!("calls[7] must be the rearm's SetPointerBarriers; ledger = {kinds:?}");
    };
    assert_eq!(
        *zone_set, 1,
        "the rearm must carry the zone_set GetZones returned — the portal's \
         CURRENT zone set, which moved on with the monitor"
    );
    assert_eq!(
        *position,
        Some((100, 50, 100, 1073)),
        "the rearm must carry the barrier the NEW geometry gives — the Left \
         edge of a 1280x1024 zone at (100, 50), inclusive bottom 1073"
    );
    assert_eq!(*barrier_id, Some(2), "a barrier's id is its edge");
}

/// The rearm decodes `failed_barriers` as strictly as `start()` does.
/// A portal that answers the rearm's SetPointerBarriers with the
/// wrong TYPE — the spec's `failed_barriers` is an `au`, not a
/// string — must not be read as "every barrier accepted": the rearm
/// fails before it reaches Enable.
///
/// The pre-fix decode (`unwrap_or_default`) turned the malformed
/// value into an EMPTY list, which reads as success, and the rearm
/// carried on to Enable.
#[tokio::test(flavor = "multi_thread")]
async fn zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/rearm_malformed".to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        malformed_failed_barriers: true,
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };

    let (_session, fake_conn) = start_session(&state).await;

    // The first monitor change: the rearm's SetPointerBarriers comes
    // back with a malformed `failed_barriers`, so the rearm stops
    // before its Enable.
    monitors_changed(
        &state,
        &fake_conn,
        "/org/freedesktop/portal/desktop/session/rearm_malformed",
        Some(1),
    )
    .await;

    assert!(
        wait_for_calls(&state, |calls| {
            calls
                .iter()
                .filter(|c| matches!(c, Call::SetPointerBarriers { .. }))
                .count()
                == 2
        })
        .await,
        "the rearm must reach its SetPointerBarriers"
    );
    // The second call's answer was already chosen under the lock — the
    // fake reads `malformed_failed_barriers` while it holds it — so
    // flipping the flag now cannot change the answer the first rearm
    // already received.
    state.lock().unwrap().malformed_failed_barriers = false;

    // The second monitor change. The producer's signal handler handles
    // one signal at a time, so this rearm starts only after the first
    // one has returned — that is what makes the ledger below
    // deterministic.
    monitors_changed(
        &state,
        &fake_conn,
        "/org/freedesktop/portal/desktop/session/rearm_malformed",
        None,
    )
    .await;

    assert!(
        wait_for_calls(&state, |calls| {
            calls
                .iter()
                .filter(|c| matches!(c, Call::Enable { .. }))
                .count()
                == 2
        })
        .await,
        "the second rearm must reach its Enable"
    );

    let calls = state.lock().unwrap().calls.clone();
    let kinds = call_kinds(&calls);
    assert_eq!(
        kinds,
        vec![
            "CreateSession",
            "ConnectToEIS",
            "GetZones",
            "SetPointerBarriers",
            "Enable",
            "Disable",
            "GetZones",
            "SetPointerBarriers",
            "Disable",
            "GetZones",
            "SetPointerBarriers",
            "Enable"
        ],
        "the ledger must show the FIRST rearm stopping before its Enable (no \
         Enable between the second SetPointerBarriers and the second Disable) \
         and the SECOND rearm finishing with one; got {kinds:?}"
    );
}

/// Two monitor changes in quick succession — a dock plug, a lid
/// event. Mutter disables the session on every monitor change and
/// then emits ZonesChanged (meta-input-capture-session.c:1163-1175).
/// When the second change's disable lands before the first rearm
/// arms its barrier, the SECOND ZonesChanged's rearm finds the
/// session the first rearm ENABLED.
///
/// The test builds that state directly instead of racing real signal
/// delivery: it lets the first rearm finish, then emits the second
/// ZonesChanged without disabling the fake's session.
///
/// Mutter refuses AddBarrier on an ENABLED session
/// (`handle_add_barrier`, meta-input-capture-session.c:882-886) and
/// portal-gnome reports the refused id in `failed_barriers`
/// (inputcapture.c:1043-1090), so the second rearm's
/// SetPointerBarriers is refused, the rearm errors before its Enable,
/// and capture stays dead until the next monitor change.
#[tokio::test(flavor = "multi_thread")]
async fn zones_changed_burst_rearms_from_a_disabled_session() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/burst1".to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };

    let (_session, fake_conn) = start_session(&state).await;

    {
        let mut guard = state.lock().unwrap();
        guard.zone_set = 1;
        guard.zones = vec![(1280, 1024, 100, 50)];
    }

    // The first monitor change: mutter disables the session and then
    // emits ZonesChanged.
    monitors_changed(
        &state,
        &fake_conn,
        "/org/freedesktop/portal/desktop/session/burst1",
        None,
    )
    .await;

    assert!(
        wait_for_calls(&state, |calls| {
            calls
                .iter()
                .filter(|c| matches!(c, Call::Enable { .. }))
                .count()
                >= 2
        })
        .await,
        "the first rearm must finish before the second monitor change lands"
    );

    // The second monitor change's disable happened BEFORE the first
    // rearm armed its barrier, so the session the second rearm finds
    // is the one the first rearm enabled. Emit the signal WITHOUT
    // touching `enabled`: that is the whole defect.
    emit_zones_changed(
        &fake_conn,
        "/org/freedesktop/portal/desktop/session/burst1",
        None,
    )
    .await;

    let second_rearm_ran = wait_for_calls(&state, |calls| {
        calls
            .iter()
            .filter(|c| matches!(c, Call::Enable { .. }))
            .count()
            >= 3
    })
    .await;
    let calls = state.lock().unwrap().calls.clone();
    let kinds = call_kinds(&calls);
    assert!(
        second_rearm_ran,
        "the second rearm must reach its Enable — a rearm that starts on an \
         ENABLED session has its barrier refused by mutter and stops short; \
         ledger = {kinds:?}"
    );

    assert_eq!(
        kinds,
        vec![
            "CreateSession",
            "ConnectToEIS",
            "GetZones",
            "SetPointerBarriers",
            "Enable",
            "Disable",
            "GetZones",
            "SetPointerBarriers",
            "Enable",
            "Disable",
            "GetZones",
            "SetPointerBarriers",
            "Enable"
        ],
        "both rearms must run to completion — each one disables the session \
         first, so mutter accepts its barrier; got {kinds:?}"
    );

    let Call::SetPointerBarriers { refused, .. } = &calls[11] else {
        panic!("calls[11] must be the second rearm's SetPointerBarriers; ledger = {kinds:?}");
    };
    assert!(
        refused.is_empty(),
        "the second rearm's barrier must be accepted — mutter refuses every \
         barrier on an ENABLED session; refused = {refused:?}"
    );

    let Call::Disable { session_handle } = &calls[9] else {
        panic!("calls[9] must be the second rearm's Disable; ledger = {kinds:?}");
    };
    assert_eq!(
        session_handle, "/org/freedesktop/portal/desktop/session/burst1",
        "the rearm's Disable must carry the session handle the portal gave us"
    );

    assert!(
        state.lock().unwrap().enabled,
        "the session must be ENABLED again after the burst"
    );
}

/// A session of one 1920x1080 screen that watches these edges, and what
/// it reports.
async fn session_on(
    state: &Arc<Mutex<FakePortalState>>,
    edges: &[Edge],
) -> (
    PortalSession,
    zbus::Connection,
    tokio::sync::mpsc::UnboundedReceiver<ActivatedEvent>,
) {
    let fake_conn = state.lock().unwrap().conn.clone().expect("setup() ran");
    let conn = zbus::Connection::session().await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let session = PortalSession::start(conn, edges.iter().copied().collect(), tx, None)
        .await
        .expect("start");
    (session, fake_conn, rx)
}

async fn emit_activated(
    conn: &zbus::Connection,
    session_handle: &str,
    cursor: (f64, f64),
    barrier_id: Option<u32>,
) {
    emit_numbered(conn, session_handle, Some(1), cursor, barrier_id).await;
}

async fn emit_numbered(
    conn: &zbus::Connection,
    session_handle: &str,
    number: Option<u32>,
    cursor: (f64, f64),
    barrier_id: Option<u32>,
) {
    let mut options: HashMap<String, zbus::wire::Variant<'_>> = HashMap::new();
    if let Some(number) = number {
        options.insert("activation_id".into(), zbus::wire::Variant::U32(number));
    }
    options.insert("cursor_position".into(), cursor.into());
    if let Some(id) = barrier_id {
        options.insert("barrier_id".into(), zbus::wire::Variant::U32(id));
    }
    let session = zbus::wire::ObjectPath::from_string_unchecked(session_handle.to_string());
    conn.emit_signal(
        None::<&str>,
        PORTAL_PATH_STR,
        INPUT_CAPTURE_IFACE,
        "Activated",
        &(session, options),
    )
    .await
    .expect("emit Activated");
}

/// With devices behind two edges, a crossing names its edge, is measured
/// from that edge's barrier, and the pointer comes back relative to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_crossing_is_told_apart_by_its_edge() {
    const SESSION: &str = "/org/freedesktop/portal/desktop/session/edges1";
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: SESSION.to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };
    let (session, fake_conn, mut activated) = session_on(&state, &[Edge::Left, Edge::Right]).await;
    assert!(state
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|call| matches!(call, Call::SetPointerBarriers { count: 2, .. })));
    assert_eq!(session.crossed(), None);

    // The id says which, or where the pointer is if the portal could not.
    for (cursor, id, edge, delta) in [
        ((1920.0, 300.0), Some(4), Edge::Right, (0.0, 300.0)),
        ((0.0, 200.0), Some(2), Edge::Left, (0.0, 200.0)),
        ((1919.0, 100.0), Some(0), Edge::Right, (-1.0, 100.0)),
        ((3.0, 100.0), Some(0), Edge::Left, (3.0, 100.0)),
        ((1920.0, 50.0), Some(4), Edge::Right, (0.0, 50.0)),
        // The id wins over the position.
        ((0.0, 60.0), Some(4), Edge::Right, (-1920.0, 60.0)),
    ] {
        emit_activated(&fake_conn, SESSION, cursor, id).await;
        let event = tokio::time::timeout(Duration::from_secs(5), activated.recv())
            .await
            .expect("the crossing is reported")
            .expect("open");
        assert_eq!(event.edge, Some(edge), "{cursor:?} {id:?}");
        assert_eq!((event.deltax, event.deltay), delta, "{cursor:?} {id:?}");
        assert_eq!(session.crossed(), Some(edge));
    }

    let phones = ["phone".to_string()];
    assert_eq!(session.held_by("phone"), None, "not told yet");
    assert!(session.hand_to(9, phones.to_vec()).is_empty());
    assert_eq!(session.held_by("phone"), None, "of another capture");
    let both = vec!["other".to_string(), phones[0].clone()];
    assert_eq!(session.hand_to(1, both.clone()), both);
    assert_eq!(
        session.still_with(9, both.clone()),
        both,
        "that one is over"
    );
    assert!(session.held_by("other").is_some());
    assert_eq!(session.still_with(1, phones.to_vec()), phones);
    assert_eq!(session.held_by("other"), None, "it was not reached");
    assert_eq!(
        session.still_with(1, both),
        phones,
        "and does not get it back"
    );
    let crossing = session.held_by("phone").expect("it has the pointer");
    session.release(&crossing, -10, 40).await.expect("release");
    assert!(
        wait_for_calls(&state, |calls| calls.iter().any(|call| matches!(
            call,
            Call::Release { cursor_position: Some(at), activation_id: Some(1), .. } if *at == (1910.0, 40.0)
        )))
        .await,
        "relative to the right edge: {:?}",
        state.lock().unwrap().calls
    );
    assert_eq!(session.held_by("phone"), None, "it gave it back");

    emit_activated(&fake_conn, SESSION, (0.0, 60.0), Some(4)).await;
    activated.recv().await.expect("open");
    session.hand_to(1, phones.to_vec());
    assert!(session.held_by("phone").is_some());
    let options: HashMap<String, zbus::wire::Variant<'_>> = HashMap::new();
    let handle = zbus::wire::ObjectPath::from_static_str_unchecked(SESSION);
    let body = (handle, options);
    let path = PORTAL_PATH_STR;
    fake_conn
        .emit_signal(
            None::<&str>,
            path,
            INPUT_CAPTURE_IFACE,
            "Deactivated",
            &body,
        )
        .await
        .expect("emit");
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.held_by("phone").is_some() {
        assert!(Instant::now() < deadline, "the pointer is back");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// What was captured for no device is let go: no barrier began it, the
/// portal cannot say which of two, or the barrier is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_capture_that_leads_nowhere_is_released() {
    const SESSION: &str = "/org/freedesktop/portal/desktop/session/nowhere1";
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: SESSION.to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };
    let (session, fake_conn, mut activated) = session_on(&state, &[Edge::Left, Edge::Right]).await;
    let released = || {
        let calls = &state.lock().unwrap().calls;
        let released = calls.iter().filter_map(|call| match call {
            Call::Release {
                cursor_position: None,
                activation_id,
                ..
            } => Some(*activation_id),
            _ => None,
        });
        released.collect::<Vec<_>>()
    };
    // One through an edge first: the next is not taken for it.
    emit_activated(&fake_conn, SESSION, (0.0, 100.0), Some(2)).await;
    let event = tokio::time::timeout(Duration::from_secs(5), activated.recv()).await;
    assert_eq!(event.expect("told").expect("open").edge, Some(Edge::Left));
    for (round, (number, cursor, id)) in [
        (Some(1), (3.0, 100.0), None),
        (Some(1), (960.0, 100.0), Some(0)),
        (Some(1), (3.0, 100.0), Some(8)),
        // Its input could not be told from that of another.
        (None, (0.0, 100.0), Some(2)),
    ]
    .into_iter()
    .enumerate()
    {
        emit_numbered(&fake_conn, SESSION, number, cursor, id).await;
        let event = tokio::time::timeout(Duration::from_secs(5), activated.recv())
            .await
            .expect("it is reported, so that its input goes nowhere")
            .expect("open");
        assert_eq!(event.edge, None, "{cursor:?} {id:?}");
        assert_eq!(session.crossed(), None);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while released().get(round) != Some(&number) {
            assert!(std::time::Instant::now() < deadline, "{cursor:?} {id:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    let handle = zbus::wire::ObjectPath::from_static_str_unchecked(SESSION);
    let options: HashMap<&str, zbus::wire::Variant<'_>> = HashMap::from([
        ("activation_id", 9u32.into()),
        ("cursor_position", (0.0, 50.0).into()),
        ("barrier_id", "2".into()),
    ]);
    let interface = INPUT_CAPTURE_IFACE;
    let body = (handle, options);
    fake_conn
        .emit_signal(None::<&str>, PORTAL_PATH_STR, interface, "Activated", &body)
        .await
        .expect("emit");
    let event = activated.recv().await.expect("open");
    assert_eq!(event.edge, None, "no number, so no edge");
    drop(session);
    state.lock().unwrap().enabled = false;

    // With one edge there is nothing to tell apart.
    let (_session, fake_conn, mut activated) = session_on(&state, &[Edge::Left]).await;
    emit_activated(&fake_conn, SESSION, (3.0, 100.0), Some(0)).await;
    let event = tokio::time::timeout(Duration::from_secs(5), activated.recv()).await;
    assert_eq!(event.expect("told").expect("open").edge, Some(Edge::Left));
}

/// A session whose new edges cannot be set watches nothing: it ends, so
/// that another can begin.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_cannot_change_its_edges_ends() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/stuck1".to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };
    let (session, _fake_conn, _activated) = session_on(&state, &[Edge::Left]).await;
    let (ended_tx, mut ended) = tokio::sync::mpsc::unbounded_channel();
    session.set_on_disabled(Arc::new(move || {
        let _ = ended_tx.send(());
    }));
    session.set_edges([Edge::Left, Edge::Right].into());
    assert!(
        wait_for_calls(&state, |calls| calls
            .iter()
            .any(|c| matches!(c, Call::SetPointerBarriers { count: 2, .. })))
        .await
    );
    assert!(ended.try_recv().is_err(), "that went well");
    // Once may be the screens changing at that moment.
    state.lock().unwrap().refuses_next = 1;
    session.set_edges([Edge::Top, Edge::Left].into());
    let tried = |calls: &[Call]| {
        let set = |c: &&Call| matches!(c, Call::SetPointerBarriers { .. });
        calls.iter().filter(set).count() == 4 && matches!(calls.last(), Some(Call::Enable { .. }))
    };
    assert!(wait_for_calls(&state, tried).await);
    assert!(ended.try_recv().is_err(), "the second try went well");
    state.lock().unwrap().zones.clear();
    session.set_edges([Edge::Right].into());
    tokio::time::timeout(Duration::from_secs(5), ended.recv())
        .await
        .expect("it ends")
        .expect("open");
}

/// The edges change while the session runs; the same ones again do not
/// interrupt a capture.
#[tokio::test(flavor = "multi_thread")]
async fn changed_edges_are_armed_and_the_same_ones_are_not() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/edges2".to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };
    let (session, _conn, _activated) = session_on(&state, &[Edge::Left]).await;
    session.set_edges([Edge::Left].into());
    session.set_edges([Edge::Bottom].into());
    assert!(
        wait_for_calls(&state, |calls| call_kinds(calls)
            .iter()
            .filter(|kind| **kind == "Enable")
            .count()
            == 2)
        .await
    );
    session.set_edges([Edge::Bottom].into());
    // Time to be noticed by itself, before a change that would hide it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    session.set_edges([Edge::Top].into());
    assert!(
        wait_for_calls(&state, |calls| call_kinds(calls)
            .iter()
            .filter(|kind| **kind == "Enable")
            .count()
            == 3)
        .await
    );
    let armed: Vec<_> = state
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter_map(|call| match call {
            Call::SetPointerBarriers {
                count,
                barrier_id,
                position,
                refused,
                ..
            } => Some((*count, *barrier_id, *position, refused.len())),
            _ => None,
        })
        .collect();
    assert_eq!(
        armed,
        [
            (1, Some(2), Some((0, 0, 0, 1079)), 0),
            (1, Some(8), Some((0, 1080, 1919, 1080)), 0),
            (1, Some(1), Some((0, 0, 1919, 0)), 0),
        ]
    );
}

/// An edge the portal refuses is left out; the others still work.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_edge_is_left_out() {
    const SESSION: &str = "/org/freedesktop/portal/desktop/session/edges3";
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: SESSION.to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        refuses: vec![4],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };
    let (_session, fake_conn, mut activated) = session_on(&state, &[Edge::Left, Edge::Right]).await;
    // Nearest to the refused one, which cannot be what was crossed.
    emit_activated(&fake_conn, SESSION, (1919.0, 10.0), Some(0)).await;
    let event = tokio::time::timeout(Duration::from_secs(5), activated.recv())
        .await
        .expect("the crossing is reported")
        .expect("open");
    assert_eq!(event.edge, Some(Edge::Left));
}

/// With every edge refused there is nothing to cross: no session.
#[tokio::test(flavor = "multi_thread")]
async fn no_session_starts_with_every_edge_refused() {
    let _bus_lock = BUS.lock().await;
    let state = Arc::new(Mutex::new(FakePortalState {
        version: 1,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/edges4".to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        refuses: vec![2, 4],
        ..Default::default()
    }));
    let Some(_daemon) = setup(state.clone()).await else {
        return;
    };
    let conn = zbus::Connection::session().await.unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let edges = [Edge::Left, Edge::Right].into();
    let refused = PortalSession::start(conn, edges, tx, None).await;
    let error = refused.expect_err("refused").to_string();
    assert!(error.contains("failed_barriers=[2, 4]"), "{error}");
}

/// A desktop with this version of the portal, and what starts a session on
/// it.
async fn desktop(version: u32) -> (Arc<Mutex<FakePortalState>>, DaemonGuard) {
    let state = Arc::new(Mutex::new(FakePortalState {
        version,
        supported_caps: 3,
        session_handle: "/org/freedesktop/portal/desktop/session/asked".to_string(),
        zones: vec![(1920, 1080, 0, 0)],
        ..Default::default()
    }));
    let daemon = setup(state.clone()).await.expect("setup");
    (state, daemon)
}

async fn started(permission: Option<&std::path::Path>) -> Result<PortalSession, NotStarted> {
    let conn = zbus::Connection::session().await.unwrap();
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    PortalSession::start(conn, [Edge::Left].into(), tx, permission).await
}

/// The desktop's question waits as long as the user lets it.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_may_take_their_time() {
    let _one = BUS.lock().await;
    for version in [1, 2] {
        let (state, _daemon) = desktop(version).await;
        let user = Arc::new(tokio::sync::Notify::new());
        state.lock().unwrap().user = Some(user.clone());
        let starting = tokio::spawn(started(None));
        tokio::time::sleep(Duration::from_millis(5500)).await;
        assert!(!starting.is_finished(), "version {version}");
        user.notify_one();
        starting.await.unwrap().expect("they agreed");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_is_asked_once_where_the_desktop_remembers() {
    let _one = BUS.lock().await;
    let (state, _daemon) = desktop(2).await;
    let folder = tempfile::tempdir().unwrap();
    let permission = folder.path().join("permission");
    for had in [None, Some("next")] {
        started(Some(&permission)).await.expect("started");
        let calls = {
            let mut state = state.lock().unwrap();
            state.enabled = false;
            std::mem::take(&mut state.calls)
        };
        assert_eq!(call_kinds(&calls)[..2], ["CreateSession2", "Start"]);
        let Call::Start {
            capabilities,
            persist_mode,
            restore_token,
        } = &calls[1]
        else {
            unreachable!()
        };
        assert_eq!((*capabilities, *persist_mode), (Some(3), Some(2)));
        assert_eq!(restore_token.as_deref(), had);
        assert_eq!(std::fs::read_to_string(&permission).unwrap(), "next");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_older_than_its_portal_is_asked_the_old_way() {
    let _one = BUS.lock().await;
    let (state, _daemon) = desktop(2).await;
    state.lock().unwrap().without_session2 = true;
    started(None).await.expect("started");
    let calls = state.lock().unwrap().calls.clone();
    assert_eq!(call_kinds(&calls)[..2], ["CreateSession2", "CreateSession"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_no_is_told_apart_from_a_failure() {
    let _one = BUS.lock().await;
    for version in [1, 2] {
        let (state, _daemon) = desktop(version).await;
        state.lock().unwrap().answer = 1;
        let refused = started(None).await;
        assert!(matches!(refused, Err(NotStarted::Refused)), "{refused:?}");
        state.lock().unwrap().answer = 2;
        let failed = started(None).await;
        assert!(matches!(failed, Err(NotStarted::Failed(_))), "{failed:?}");
    }
}
