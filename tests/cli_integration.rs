//! Integration tests for CLI client mode against a mock daemon.
//!
//! The mock is a tiny std::net::TcpListener HTTP/1.1 server — enough to
//! assert the client's request shape (method, path, X-API-Key header, body)
//! and feed it canned envelopes.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use rust_connect::cli::client::{ApiClient, ClientConfig};
use rust_connect::cli::{execute, CliError, ClipboardAction, Command};

struct MockServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

/// Read one full HTTP request: headers up to CRLFCRLF, then the
/// Content-Length body (requests without a body end at the headers).
fn read_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let (headers_end, content_length) = loop {
        let n = stream.read(&mut chunk).expect("read request");
        assert!(n > 0, "connection closed mid-request");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = headers
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            break (pos + 4, len);
        }
    };
    while buf.len() < headers_end + content_length {
        let n = stream.read(&mut chunk).expect("read body");
        assert!(n > 0, "connection closed mid-body");
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(buf).expect("request utf8")
}

impl MockServer {
    /// `respond` maps (request_line, body) -> (status, body). The server
    /// handles one request per connection until dropped.
    fn start(respond: impl Fn(&str, &str) -> (u16, String) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let addr = listener.local_addr().expect("addr");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");

        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let thread_requests = requests.clone();
        let thread_stop = stop.clone();
        let handle = std::thread::spawn(move || loop {
            if thread_stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let request = read_request(&mut stream);
                    let request_line = request.lines().next().unwrap_or_default().to_string();
                    let body = request
                        .split_once("\r\n\r\n")
                        .map(|(_, b)| b)
                        .unwrap_or_default()
                        .to_string();
                    thread_requests.lock().expect("requests lock").push(request);

                    let (status, response_body) = respond(&request_line, &body);
                    let reason = if (200..300).contains(&status) {
                        "OK"
                    } else {
                        "ERROR"
                    };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                        response_body.len()
                    );
                    stream
                        .write_all(response.as_bytes())
                        .expect("write response");
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        });

        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn client(&self) -> ApiClient {
        ApiClient::new(ClientConfig {
            base_url: self.url(),
            api_key: "test-key".to_string(),
        })
    }

    fn recorded(&self) -> Vec<String> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        // Wake the accept loop so it notices the stop flag.
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn envelope(data: serde_json::Value) -> String {
    serde_json::json!({
        "status": "ok",
        "data": data,
        "metadata": { "timestamp": "2026-08-03T00:00:00Z", "request_id": "r1" },
    })
    .to_string()
}

#[test]
fn test_devices_table_request_shape_and_output() {
    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{
                        "id": "0123456789abcdef0123456789abcdef",
                        "name": "Pixel 8",
                        "device_type": "phone",
                        "state": "connected",
                        "last_seen": "2026-08-03T00:00:00Z",
                        "paired_at": "2026-07-30T12:34:56Z"
                    }],
                    "total": 1
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Devices(Default::default()),
        false,
        &mut out,
    )
    .expect("devices succeeds");
    let output = String::from_utf8(out).expect("utf8");

    let requests = server.recorded();
    assert!(
        requests[0].starts_with("GET /api/v1/devices?page="),
        "list request: {}",
        requests[0]
    );
    // paired_at rides in the list summary — no per-device detail fetch.
    assert_eq!(requests.len(), 1, "no N+1 detail requests: {:?}", requests);
    assert!(
        requests
            .iter()
            .all(|r| r.to_ascii_lowercase().contains("x-api-key: test-key")),
        "every request carries the API key header"
    );

    assert!(output.contains("ID"), "table header: {output}");
    assert!(output.contains("01234567"), "short id: {output}");
    assert!(output.contains("Pixel 8"), "name: {output}");
    assert!(output.contains("Phone"), "type: {output}");
    assert!(output.contains("Connected"), "state: {output}");
    let paired_at = rust_connect::cli::output::format_timestamp("2026-07-30T12:34:56Z");
    assert!(output.contains(&paired_at), "paired_at: {output}");
}

/// The daemon answers in UTC. The time zone is read once, so the program is
/// run in one of its own, whatever the machine's is.
#[test]
fn test_devices_table_has_the_time_here() {
    let server = MockServer::start(|_, _| {
        let device = serde_json::json!({
            "id": "0123456789abcdef", "name": "Pixel 8", "device_type": "phone",
            "state": "connected", "paired_at": "2026-07-30T01:34:56Z"
        });
        let list = serde_json::json!({ "devices": [device], "total": 1 });
        (200, envelope(list))
    });
    let ran = std::process::Command::new(env!("CARGO_BIN_EXE_rust-connect"))
        .env("TZ", "EST5")
        .args(["--api-url", &server.url(), "--api-key", "k", "devices"])
        .output()
        .expect("run");
    let output = String::from_utf8(ran.stdout).expect("utf8");
    assert!(output.contains("2026-07-29 20:34"), "{output}");
}

/// `rust-connect devices | head -1` is no mistake.
#[test]
fn a_reader_that_has_enough_is_no_error() {
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let ran = std::process::Command::new(env!("CARGO_BIN_EXE_rust-connect"))
        .args(["completion", "bash"])
        .stdout(writer)
        .output()
        .expect("run");
    assert_eq!(String::from_utf8_lossy(&ran.stderr), "");
    assert!(ran.status.success());
}

#[test]
fn test_devices_json_merged_output() {
    let server = MockServer::start(|_, _| {
        (
            200,
            envelope(serde_json::json!({ "devices": [], "total": 0 })),
        )
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Devices(Default::default()),
        true,
        &mut out,
    )
    .expect("devices succeeds");
    let output = String::from_utf8(out).expect("utf8");
    let parsed: serde_json::Value = serde_json::from_str(&output).expect("valid JSON output");
    // --json prints the merged (all-pages) data object, not one page's
    // envelope.
    assert_eq!(parsed["total"], 0);
    assert_eq!(parsed["devices"], serde_json::json!([]));
}

/// rest-7: a daemon reply without a "devices" list is a malformed reply,
/// not an empty device list. Reading it as "no devices" made a broken
/// daemon indistinguishable from a daemon with nothing paired.
#[test]
fn test_devices_reply_without_a_devices_list_is_an_error() {
    let server = MockServer::start(|_, _| (200, envelope(serde_json::json!({}))));

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Devices(Default::default()),
        false,
        &mut out,
    )
    .expect_err("a daemon reply without a devices list must be an error");
    assert!(
        err.to_string().contains("no \"devices\" list"),
        "unexpected error: {err}"
    );
}

/// rest-7: the same for the "total" the reply must carry.
#[test]
fn test_devices_reply_without_a_total_is_an_error() {
    let server = MockServer::start(|_, _| (200, envelope(serde_json::json!({ "devices": [] }))));

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Devices(Default::default()),
        false,
        &mut out,
    )
    .expect_err("a daemon reply without a total must be an error");
    assert!(
        err.to_string().contains("no \"total\""),
        "unexpected error: {err}"
    );
}

#[test]
fn test_pair_shows_sas_and_polls_until_paired() {
    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": "dev-a", "name": "Pixel 8" }],
                    "total": 1
                })),
            )
        } else if request_line == "POST /api/v1/devices/dev-a/pair HTTP/1.1" {
            (
                200,
                envelope(serde_json::json!({
                    "device_id": "dev-a",
                    "status": "pairing_initiated"
                })),
            )
        } else if request_line == "GET /api/v1/devices/dev-a HTTP/1.1" {
            (
                200,
                envelope(serde_json::json!({
                    "id": "dev-a",
                    "state": "paired",
                    "paired_at": "2026-08-03T00:00:00Z",
                    "verification_key": "00F8F3CE",
                    "pair_state": "not_paired"
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Pair {
            cancel: false,
            device_id: "dev-a".to_string(),
            yes: false,
        },
        false,
        &mut out,
    )
    .expect("pair succeeds");
    let output = String::from_utf8(out).expect("utf8");

    assert!(output.contains("00F8F3CE"), "SAS printed: {output}");
    assert!(
        output.contains("notification shade"),
        "Android hint: {output}"
    );
    assert!(
        output.contains("Paired with dev-a."),
        "completion: {output}"
    );

    let requests = server.recorded();
    assert_eq!(
        requests[1].lines().next().expect("request line"),
        "GET /api/v1/devices/dev-a HTTP/1.1",
        "detail is fetched first to detect an incoming request"
    );
    assert_eq!(
        requests[2].lines().next().expect("request line"),
        "POST /api/v1/devices/dev-a/pair HTTP/1.1"
    );
    assert!(
        requests[3..]
            .iter()
            .all(|r| r.starts_with("GET /api/v1/devices/dev-a ")),
        "subsequent requests poll the device: {requests:?}"
    );
}

#[test]
fn test_pair_incoming_request_prints_sas_and_accepts_with_yes() {
    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": "dev-in", "name": "test phone" }],
                    "total": 1
                })),
            )
        } else if request_line == "GET /api/v1/devices/dev-in HTTP/1.1" {
            (
                200,
                envelope(serde_json::json!({
                    "id": "dev-in",
                    "state": "connected",
                    "pair_state": "requested_by_peer",
                    "verification_key": "00F8F3CE"
                })),
            )
        } else if request_line == "POST /api/v1/devices/dev-in/pair HTTP/1.1" {
            (
                200,
                envelope(serde_json::json!({
                    "device_id": "dev-in",
                    "status": "paired"
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Pair {
            cancel: false,
            device_id: "dev-in".to_string(),
            yes: true,
        },
        false,
        &mut out,
    )
    .expect("accept succeeds");
    let output = String::from_utf8(out).expect("utf8");

    assert!(output.contains("00F8F3CE"), "SAS printed: {output}");
    assert!(
        output.contains("Paired with dev-in."),
        "completion: {output}"
    );

    let requests = server.recorded();
    assert!(
        requests
            .iter()
            .any(|r| r.starts_with("POST /api/v1/devices/dev-in/pair ")),
        "accept POSTed: {requests:?}"
    );
}

#[test]
fn test_pair_incoming_request_without_yes_refuses_when_not_a_tty() {
    // Test stdin is not a terminal, so the no-flag path must refuse rather
    // than accept blind.
    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": "dev-in", "name": "test phone" }],
                    "total": 1
                })),
            )
        } else if request_line == "GET /api/v1/devices/dev-in HTTP/1.1" {
            (
                200,
                envelope(serde_json::json!({
                    "id": "dev-in",
                    "state": "connected",
                    "pair_state": "requested_by_peer",
                    "verification_key": "00F8F3CE"
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Pair {
            cancel: false,
            device_id: "dev-in".to_string(),
            yes: false,
        },
        false,
        &mut out,
    )
    .expect_err("must refuse to accept blind");
    let msg = format!("{err}");
    assert!(msg.contains("--yes"), "error names the flag: {msg}");

    let requests = server.recorded();
    assert!(
        !requests.iter().any(|r| r.contains("/pair ")),
        "no accept must be sent: {requests:?}"
    );
}

#[test]
fn test_pair_incoming_refuses_when_request_vanishes_before_accept() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static DETAIL_CALLS: AtomicUsize = AtomicUsize::new(0);
    DETAIL_CALLS.store(0, Ordering::SeqCst);

    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": "dev-gone", "name": "test phone" }],
                    "total": 1
                })),
            )
        } else if request_line == "GET /api/v1/devices/dev-gone HTTP/1.1" {
            // First read: a request is pending. Second read (the re-check
            // before accepting): it expired.
            let n = DETAIL_CALLS.fetch_add(1, Ordering::SeqCst);
            let pair_state = if n == 0 {
                "requested_by_peer"
            } else {
                "not_paired"
            };
            (
                200,
                envelope(serde_json::json!({
                    "id": "dev-gone",
                    "state": "connected",
                    "pair_state": pair_state,
                    "verification_key": "00F8F3CE"
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Pair {
            cancel: false,
            device_id: "dev-gone".to_string(),
            yes: true,
        },
        false,
        &mut out,
    )
    .expect_err("must not accept a request that is no longer pending");
    let msg = format!("{err}");
    assert!(
        msg.contains("no longer pending"),
        "error explains the expiry: {msg}"
    );

    let requests = server.recorded();
    assert!(
        !requests.iter().any(|r| r.contains("/pair ")),
        "no accept may be sent once the request is gone: {requests:?}"
    );
}

#[test]
fn test_pair_incoming_refuses_when_verification_key_changed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static DETAIL_CALLS: AtomicUsize = AtomicUsize::new(0);
    DETAIL_CALLS.store(0, Ordering::SeqCst);

    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": "dev-swap", "name": "test phone" }],
                    "total": 1
                })),
            )
        } else if request_line == "GET /api/v1/devices/dev-swap HTTP/1.1" {
            // The phone re-sent during the confirmation: still pending, but
            // it is a DIFFERENT request with a different SAS.
            let n = DETAIL_CALLS.fetch_add(1, Ordering::SeqCst);
            let key = if n == 0 { "00F8F3CE" } else { "DEADBEEF" };
            (
                200,
                envelope(serde_json::json!({
                    "id": "dev-swap",
                    "state": "connected",
                    "pair_state": "requested_by_peer",
                    "verification_key": key
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Pair {
            cancel: false,
            device_id: "dev-swap".to_string(),
            yes: true,
        },
        false,
        &mut out,
    )
    .expect_err("must not accept a request whose key changed");
    let msg = format!("{err}");
    assert!(
        msg.contains("verification key"),
        "error names the key mismatch: {msg}"
    );

    let requests = server.recorded();
    assert!(
        !requests.iter().any(|r| r.contains("/pair ")),
        "no accept may be sent when the key changed: {requests:?}"
    );
}

#[test]
fn test_pair_incoming_reports_failure_when_daemon_did_not_pair() {
    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": "dev-race", "name": "test phone" }],
                    "total": 1
                })),
            )
        } else if request_line == "GET /api/v1/devices/dev-race HTTP/1.1" {
            (
                200,
                envelope(serde_json::json!({
                    "id": "dev-race",
                    "state": "connected",
                    "pair_state": "requested_by_peer",
                    "verification_key": "00F8F3CE"
                })),
            )
        } else if request_line == "POST /api/v1/devices/dev-race/pair HTTP/1.1" {
            // The request expired server-side between the re-check and the
            // POST: the daemon started an OUTGOING pairing instead.
            (
                200,
                envelope(serde_json::json!({
                    "device_id": "dev-race",
                    "status": "pairing_initiated"
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Pair {
            cancel: false,
            device_id: "dev-race".to_string(),
            yes: true,
        },
        false,
        &mut out,
    )
    .expect_err("a non-paired status must not be reported as success");
    let msg = format!("{err}");
    assert!(
        msg.contains("pairing_initiated") || msg.contains("did not complete"),
        "error surfaces the real status: {msg}"
    );
    let output = String::from_utf8(out).expect("utf8");
    assert!(
        !output.contains("Paired with dev-race."),
        "must not claim success: {output}"
    );
}

#[test]
fn test_pair_incoming_json_without_yes_refuses_instead_of_prompting() {
    let server = MockServer::start(|request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": "dev-json", "name": "test phone" }],
                    "total": 1
                })),
            )
        } else if request_line == "GET /api/v1/devices/dev-json HTTP/1.1" {
            (
                200,
                envelope(serde_json::json!({
                    "id": "dev-json",
                    "state": "connected",
                    "pair_state": "requested_by_peer",
                    "verification_key": "00F8F3CE"
                })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Pair {
            cancel: false,
            device_id: "dev-json".to_string(),
            yes: false,
        },
        true, // --json
        &mut out,
    )
    .expect_err("json mode must refuse rather than prompt");
    let msg = format!("{err}");
    assert!(msg.contains("--yes"), "error names the flag: {msg}");
    // The json-specific refusal must be taken before the tty/non-tty guard:
    // the test harness has no tty, so the generic non-interactive refusal
    // would also satisfy a `--yes`-only check. Requiring the json phrasing
    // pins the fix (json mode refuses with its own message rather than
    // reaching the prompt).
    assert!(
        msg.contains("--json"),
        "error explains json mode cannot prompt: {msg}"
    );

    let output = String::from_utf8(out).expect("utf8");
    assert!(
        !output.contains("Accept pairing?"),
        "no prompt may be written to the json stream: {output}"
    );
    let requests = server.recorded();
    assert!(
        !requests.iter().any(|r| r.contains("/pair ")),
        "no accept sent: {requests:?}"
    );
}

#[test]
fn test_ring_asks_the_phone_to_ring() {
    let full_id = "0123456789abcdef0123456789abcdef";
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": full_id, "name": "Pixel 8" }],
                    "total": 1
                })),
            )
        } else {
            (200, envelope(serde_json::json!({ "sent": true })))
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Ring {
            device_id: "01234567".to_string(),
        },
        false,
        &mut out,
    )
    .expect("ring succeeds");

    let requests = server.recorded();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1].starts_with(
            "POST /api/v1/devices/0123456789abcdef0123456789abcdef/findmyphone HTTP/1.1"
        ),
        "{requests:?}"
    );
    assert_eq!(
        String::from_utf8(out).expect("utf8"),
        "Asked 0123456789abcdef0123456789abcdef to ring.\n"
    );
}

#[test]
fn test_share_resolves_prefix_and_streams_file_body() {
    let full_id = "0123456789abcdef0123456789abcdef";
    let temp = tempfile::TempDir::new().expect("tempdir");
    let file_path = temp.path().join("hello world.txt");
    std::fs::write(&file_path, b"file contents").expect("write file");

    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (
                200,
                envelope(serde_json::json!({
                    "devices": [{ "id": full_id, "name": "Pixel 8" }],
                    "total": 1
                })),
            )
        } else if request_line
            .starts_with("POST /api/v1/devices/0123456789abcdef0123456789abcdef/share/send")
        {
            (
                200,
                envelope(serde_json::json!({ "size": 13, "sent": true })),
            )
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            )
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Share {
            device_id: "01234567".to_string(),
            files: vec![file_path],
            open: true,
            text: None,
        },
        false,
        &mut out,
    )
    .expect("share succeeds");
    let output = String::from_utf8(out).expect("utf8");

    let requests = server.recorded();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let request = &requests[1];
    assert!(
        request.starts_with(
            "POST /api/v1/devices/0123456789abcdef0123456789abcdef/share/send?filename=hello%20world.txt&open=true&batch="
        ),
        "prefix resolved to the full id, filename encoded: {request}"
    );
    let line = request.lines().next().expect("a line");
    assert!(
        line.contains("&files=1&total_size=13&last_modified=1"),
        "{line}"
    );
    let body = request.split_once("\r\n\r\n").expect("headers").1;
    assert_eq!(body, "file contents", "streamed file body: {request}");
    assert!(
        output.contains("Sent hello world.txt (13 bytes) to 0123456789abcdef0123456789abcdef."),
        "{output}"
    );
}

/// Files that go together are one transfer, and a failure ends it with the
/// reason the daemon has.
#[test]
fn test_share_sends_several_files_until_one_fails() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let files: Vec<_> = ["a", "b", "c"].map(|name| temp.path().join(name)).into();
    for file in &files {
        std::fs::write(file, b"x").expect("write file");
    }
    let batch = Arc::new(Mutex::new(String::new()));
    let seen = batch.clone();
    let server = MockServer::start(move |line, _| {
        if line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if line.contains("filename=a&") {
            let id = line.split("batch=").nth(1).expect("a batch");
            *seen.lock().expect("lock") = id[..36].to_string();
            (200, envelope(serde_json::json!({ "size": 1 })))
        } else if line.starts_with("GET /api/v1/transfers") {
            let transfers = serde_json::json!({ "transfers": [{
                "id": 7, "device_id": FULL_ID, "direction": "sending", "state": "running",
                "batch": *seen.lock().expect("lock"), "filename": "b", "files": 3,
                "files_done": 1, "files_failed": 1, "bytes_done": 1, "error": "gone"
            }]});
            (200, envelope(transfers))
        } else {
            let error = r#"{"status":"error","error":{"code":"X","message":"no"}}"#;
            (500, error.to_string())
        }
    });
    let mut out = Vec::new();
    let share = Command::Share {
        device_id: FULL_ID.to_string(),
        files,
        open: false,
        text: None,
    };
    let error = execute(&server.client(), &share, false, &mut out).expect_err("b fails");
    let error = error.to_string();
    assert!(
        error.contains("b was not sent (after 1 of 3 files)"),
        "{error}"
    );
    let out = String::from_utf8(out).expect("utf8");
    assert!(out.starts_with("Sent a (1 bytes)"), "{out}");
    let requests = server.recorded();
    let batch = batch.lock().expect("lock").clone();
    assert!(requests[2].contains(&format!("batch={batch}&files=3&total_size=3")));
    assert!(requests
        .last()
        .expect("requests")
        .starts_with("DELETE /api/v1/transfers/7 "));
    assert!(
        !requests.iter().any(|r| r.contains("filename=c")),
        "{requests:?}"
    );
}

#[test]
fn test_share_rejects_unreadable_file_before_any_request() {
    let server = MockServer::start(|_, _| (200, envelope(serde_json::json!({}))));

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Share {
            device_id: "any".to_string(),
            files: vec!["/nonexistent/definitely-missing.bin".into()],
            open: false,
            text: None,
        },
        false,
        &mut out,
    )
    .expect_err("missing file must fail");
    assert_eq!(err.exit_code(), 1);
    assert!(err.to_string().contains("cannot read"), "{err}");
}

#[test]
fn test_clipboard_set_sends_json_body() {
    let server = MockServer::start(|_, _| {
        (
            200,
            envelope(serde_json::json!({ "sent": true, "devices": 2, "failed": 0 })),
        )
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Clipboard {
            action: Some(ClipboardAction::Set {
                text: "hello clipboard".to_string(),
            }),
        },
        false,
        &mut out,
    )
    .expect("clipboard set succeeds");
    let output = String::from_utf8(out).expect("utf8");

    let requests = server.recorded();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(
        request.starts_with("POST /api/v1/clipboard HTTP/1.1"),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("content-type: application/json"),
        "{request}"
    );
    assert!(
        request.contains(r#"{"content":"hello clipboard"}"#),
        "JSON body: {request}"
    );
    assert!(
        output.contains("Clipboard sent to 2 device(s)."),
        "{output}"
    );
}

const FULL_ID: &str = "0123456789abcdef0123456789abcdef";

/// One device in the list, so a prefix resolves to the full id.
fn one_device_envelope() -> String {
    envelope(serde_json::json!({
        "devices": [{ "id": FULL_ID, "name": "Pixel 8" }],
        "total": 1
    }))
}

/// One row of `GET /devices/{id}/plugins`. `default_enabled` is what the
/// plugin would be with no setting, which a device's own setting can
/// differ from.
fn plugin_row(name: &str, enabled: bool, default_enabled: bool, source: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "enabled": enabled,
        "default_enabled": default_enabled,
        "source": source
    })
}

/// The mock's answer to anything a plugins test did not expect.
fn not_found() -> (u16, String) {
    (
        404,
        r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
    )
}

#[test]
fn test_plugins_prints_one_row_per_plugin() {
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("GET /api/v1/devices/{FULL_ID}/plugins HTTP/1.1") {
            (
                200,
                envelope(serde_json::json!({
                    "device_id": FULL_ID,
                    "plugins": [
                        plugin_row("battery", true, true, "default"),
                        plugin_row("ping", false, true, "device"),
                        plugin_row("screensaver-inhibit", false, false, "default")
                    ]
                })),
            )
        } else {
            not_found()
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Plugins {
            device_id: "01234567".to_string(),
        },
        false,
        &mut out,
    )
    .expect("plugins succeeds");
    let output = String::from_utf8(out).expect("utf8");

    // `NAME  ON/OFF  SOURCE`, one line per plugin, in the daemon's order
    // (sorted by name).
    assert_eq!(
        output,
        "battery  ON  default\n\
         ping  OFF  device\n\
         screensaver-inhibit  OFF  default\n"
    );

    let requests = server.recorded();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1].starts_with(&format!("GET /api/v1/devices/{FULL_ID}/plugins HTTP/1.1")),
        "the prefix resolves to the full id: {}",
        requests[1]
    );
    assert!(
        requests
            .iter()
            .all(|r| r.to_ascii_lowercase().contains("x-api-key: test-key")),
        "every request carries the API key header"
    );
}

#[test]
fn test_plugins_json_prints_the_envelope() {
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("GET /api/v1/devices/{FULL_ID}/plugins HTTP/1.1") {
            (
                200,
                envelope(serde_json::json!({
                    "device_id": FULL_ID,
                    "plugins": [plugin_row("battery", true, true, "default")]
                })),
            )
        } else {
            not_found()
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Plugins {
            device_id: FULL_ID.to_string(),
        },
        true,
        &mut out,
    )
    .expect("plugins succeeds");
    let output = String::from_utf8(out).expect("utf8");

    let parsed: serde_json::Value = serde_json::from_str(&output).expect("valid JSON output");
    assert_eq!(parsed["status"], "ok");
    assert_eq!(parsed["data"]["plugins"][0]["name"], "battery");
}

/// rest-7, for plugins: a reply without the plugin list is a malformed
/// reply, not a device with no plugins.
#[test]
fn test_plugins_reply_without_a_plugin_list_is_an_error() {
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("GET /api/v1/devices/{FULL_ID}/plugins HTTP/1.1") {
            (200, envelope(serde_json::json!({ "device_id": FULL_ID })))
        } else {
            not_found()
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Plugins {
            device_id: FULL_ID.to_string(),
        },
        false,
        &mut out,
    )
    .expect_err("a reply without the plugin list must be an error");
    assert!(matches!(err, CliError::Api(_)), "{err:?}");
    assert!(
        err.to_string()
            .contains("daemon reply has no \"plugins\" list"),
        "the error names what the reply lacks: {err}"
    );
    let output = String::from_utf8(out).expect("utf8");
    assert!(
        output.is_empty(),
        "no row may be printed from a malformed reply: {output}"
    );
}

/// A plugin row without its name, on/off state or source has nothing in
/// it that could be printed as a row: the reply is an error.
#[test]
fn test_plugins_reply_with_an_incomplete_row_is_an_error() {
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else {
            // A row before `source` existed, and one with no state at all.
            (
                200,
                envelope(serde_json::json!({
                    "device_id": FULL_ID,
                    "plugins": [
                        {"name": "battery", "enabled": true},
                        {"name": "ping", "source": "default"}
                    ]
                })),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Plugins {
            device_id: FULL_ID.to_string(),
        },
        false,
        &mut out,
    )
    .expect_err("a reply with an incomplete row must be an error");
    assert!(matches!(err, CliError::Api(_)), "{err:?}");
    assert!(
        err.to_string()
            .contains("daemon reply has a plugin row without a name, state or source"),
        "the error names what the row lacks: {err}"
    );
    let output = String::from_utf8(out).expect("utf8");
    assert!(
        output.is_empty(),
        "no row may be printed before the incomplete one: {output}"
    );
}

/// `settings` reads without options, and sends only the ones given.
#[test]
fn test_settings_reads_and_changes() {
    use clap::Parser;
    let server = MockServer::start(move |request_line, body| {
        let path = format!("/api/v1/devices/{FULL_ID}/settings HTTP/1.1");
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("GET {path}") {
            let settings = serde_json::json!({
                "receive_folder": null, "clipboard_send": true, "clipboard_send_passwords": true
            });
            (200, envelope(settings))
        } else if request_line == format!("PUT {path}") {
            let sent: serde_json::Value = serde_json::from_str(body).expect("JSON");
            assert_eq!(
                sent,
                serde_json::json!({ "receive_folder": "/data/s21", "clipboard_send_passwords": false })
            );
            let settings = serde_json::json!({
                "receive_folder": "/data/s21", "clipboard_send": true, "clipboard_send_passwords": false
            });
            (200, envelope(settings))
        } else {
            not_found()
        }
    });
    let run = |options: &[&str]| {
        let args = ["rust-connect", "settings", "01234567"];
        let cli =
            rust_connect::cli::Cli::try_parse_from(args.iter().chain(options)).expect("parse");
        let mut out = Vec::new();
        execute(
            &server.client(),
            &cli.command.expect("command"),
            false,
            &mut out,
        )
        .expect("runs");
        String::from_utf8(out).expect("utf8")
    };
    assert_eq!(
        run(&[]),
        "clipboard-send  on\nclipboard-send-passwords  on\nreceive-folder  Downloads\n"
    );
    assert_eq!(
        run(&[
            "--receive-folder",
            "/data/s21",
            "--clipboard-send-passwords",
            "off"
        ]),
        "clipboard-send  on\nclipboard-send-passwords  off\nreceive-folder  /data/s21\n"
    );
}

#[test]
fn test_plugin_puts_the_state_and_prints_the_updated_row() {
    for (state, enabled) in [("on", true), ("off", false)] {
        let server = MockServer::start(move |request_line, body| {
            if request_line.starts_with("GET /api/v1/devices?") {
                (200, one_device_envelope())
            } else if request_line
                == format!("PUT /api/v1/devices/{FULL_ID}/plugins/battery HTTP/1.1")
            {
                assert_eq!(
                    body,
                    format!("{{\"enabled\":{enabled}}}"),
                    "the body carries the state"
                );
                (
                    200,
                    envelope(plugin_row("battery", enabled, true, "device")),
                )
            } else {
                not_found()
            }
        });

        let mut out = Vec::new();
        execute(
            &server.client(),
            &Command::Plugin {
                device_id: "01234567".to_string(),
                name: "battery".to_string(),
                enabled,
            },
            false,
            &mut out,
        )
        .expect("plugin succeeds");
        let output = String::from_utf8(out).expect("utf8");

        let state_word = if enabled { "ON" } else { "OFF" };
        assert_eq!(
            output,
            format!("battery  {state_word}  device\n"),
            "{state}"
        );

        let requests = server.recorded();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(
            requests[1].starts_with(&format!(
                "PUT /api/v1/devices/{FULL_ID}/plugins/battery HTTP/1.1"
            )),
            "{}",
            requests[1]
        );
        assert!(
            requests[1]
                .to_ascii_lowercase()
                .contains("content-type: application/json"),
            "{}",
            requests[1]
        );
    }
}

#[test]
fn test_plugin_json_prints_the_envelope() {
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line
            == format!("PUT /api/v1/devices/{FULL_ID}/plugins/sendnotifications HTTP/1.1")
        {
            (
                200,
                envelope(plugin_row("sendnotifications", true, false, "device")),
            )
        } else {
            not_found()
        }
    });

    let mut out = Vec::new();
    execute(
        &server.client(),
        &Command::Plugin {
            device_id: FULL_ID.to_string(),
            name: "sendnotifications".to_string(),
            enabled: true,
        },
        true,
        &mut out,
    )
    .expect("plugin succeeds");
    let output = String::from_utf8(out).expect("utf8");

    let parsed: serde_json::Value = serde_json::from_str(&output).expect("valid JSON output");
    assert_eq!(parsed["data"]["enabled"], true);
    assert_eq!(parsed["data"]["source"], "device");
}

/// The daemon's own refusal (a name no plugin answers to: 404
/// `PLUGIN_NOT_FOUND`, as `tests/plugin_switches_api.rs` pins) reaches the
/// user as the daemon's code and message, exit 1.
#[test]
fn test_plugin_surfaces_the_daemons_error() {
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else {
            (
                404,
                r#"{"status":"error","error":{"code":"PLUGIN_NOT_FOUND","message":"Plugin not found: nope"},"metadata":{}}"#
                    .into(),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Plugin {
            device_id: FULL_ID.to_string(),
            name: "nope".to_string(),
            enabled: false,
        },
        false,
        &mut out,
    )
    .expect_err("404 envelope must fail");
    assert_eq!(err.exit_code(), 1);
    assert!(
        err.to_string()
            .contains("PLUGIN_NOT_FOUND: Plugin not found: nope"),
        "{err}"
    );
    let output = String::from_utf8(out).expect("utf8");
    assert!(output.is_empty(), "no row may be printed: {output}");
}

/// A reply whose row has no on/off state must not be printed as a row.
#[test]
fn test_plugin_reply_without_an_on_off_state_is_an_error() {
    let server = MockServer::start(move |request_line, _| {
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else {
            (
                200,
                envelope(serde_json::json!({ "name": "battery", "source": "device" })),
            )
        }
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Plugin {
            device_id: FULL_ID.to_string(),
            name: "battery".to_string(),
            enabled: false,
        },
        false,
        &mut out,
    )
    .expect_err("a row without a state must be an error");
    assert!(matches!(err, CliError::Api(_)), "{err:?}");
    let output = String::from_utf8(out).expect("utf8");
    assert!(output.is_empty(), "{output}");
}

#[test]
fn test_api_error_maps_to_exit_1() {
    let server = MockServer::start(|_, _| {
        (
            404,
            r#"{"status":"error","error":{"code":"DEVICE_NOT_FOUND","message":"Device 'ghost' not found"},"metadata":{}}"#
                .to_string(),
        )
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Devices(Default::default()),
        false,
        &mut out,
    )
    .expect_err("404 envelope must fail");
    assert_eq!(err.exit_code(), 1);
    assert!(
        err.to_string()
            .contains("DEVICE_NOT_FOUND: Device 'ghost' not found"),
        "{err}"
    );
}

#[test]
fn test_unauthorized_maps_to_exit_1_with_message() {
    let server = MockServer::start(|_, _| {
        (
            401,
            r#"{"status":"error","error":{"code":"UNAUTHORIZED","message":"Invalid API key"},"metadata":{}}"#
                .to_string(),
        )
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Devices(Default::default()),
        false,
        &mut out,
    )
    .expect_err("401 envelope must fail");
    assert_eq!(err.exit_code(), 1);
    assert!(
        err.to_string().contains("UNAUTHORIZED: Invalid API key"),
        "{err}"
    );
}

#[test]
fn test_unreachable_maps_to_exit_2_with_hint() {
    // Bind then drop: the port is closed, connections are refused.
    let addr = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr");
    let client = ApiClient::new(ClientConfig {
        base_url: format!("http://{addr}"),
        api_key: "test-key".to_string(),
    });

    let mut out = Vec::new();
    let err =
        execute(&client, &Command::Status, false, &mut out).expect_err("closed port must fail");
    assert!(matches!(err, CliError::Unreachable(_)), "{err:?}");
    assert_eq!(err.exit_code(), 2);
    assert!(
        err.to_string()
            .contains("systemctl --user status rust-connect"),
        "{err}"
    );
}

/// rest-10: a reply without the device count must not be reported as
/// "sent to 0 devices" — that reads like a successful send that reached
/// nobody, when in fact the daemon never said how many devices it
/// reached.
#[test]
fn test_clipboard_set_without_a_device_count_is_an_error() {
    let server = MockServer::start(|_, _| {
        (
            200,
            envelope(serde_json::json!({ "sent": true, "failed": 0 })),
        )
    });

    let mut out = Vec::new();
    let err = execute(
        &server.client(),
        &Command::Clipboard {
            action: Some(ClipboardAction::Set {
                text: "hello clipboard".to_string(),
            }),
        },
        false,
        &mut out,
    )
    .expect_err("a daemon reply without a device count must be an error");
    assert!(
        err.to_string().contains("no \"devices\" count"),
        "unexpected error: {err}"
    );
}

/// The clipboard of one device, both ways.
#[test]
fn test_clipboard_goes_to_one_device_and_comes_from_it() {
    use clap::Parser;
    let server = MockServer::start(|request_line, body| {
        let path = format!("/api/v1/devices/{FULL_ID}/clipboard");
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("POST {path} HTTP/1.1") {
            (200, envelope(serde_json::json!({ "sent": true })))
        } else if request_line == format!("POST {path}/take HTTP/1.1") {
            assert_eq!(body, "{}");
            let taken = serde_json::json!({ "content": "from there", "on_clipboard": false });
            (200, envelope(taken))
        } else {
            not_found()
        }
    });
    let run_as = |json: bool, options: &[&str]| {
        let args = ["rust-connect", "clipboard"];
        let cli =
            rust_connect::cli::Cli::try_parse_from(args.iter().chain(options)).expect("parse");
        let mut out = Vec::new();
        let command = cli.command.expect("command");
        let done = execute(&server.client(), &command, json, &mut out);
        (done, String::from_utf8(out).expect("utf8"))
    };
    let run = |options: &[&str]| run_as(false, options);
    let sent = format!("Clipboard sent to {FULL_ID}.\n");
    for (options, body) in [
        (&["send", "01234567"][..], r#"{"content":null}"#),
        (&["send", "01234567", "hi"], r#"{"content":"hi"}"#),
    ] {
        let (done, out) = run(options);
        done.expect("sent");
        assert_eq!(out, sent);
        let last = server.recorded().pop().expect("request");
        assert!(last.ends_with(body), "{last}");
    }
    // Printed all the same; what did not happen is an error.
    let (done, out) = run(&["take", "01234567"]);
    assert_eq!(out, "from there\n");
    let error = done.expect_err("nowhere to put it").to_string();
    assert!(error.contains("no clipboard"), "{error}");
    let (done, out) = run_as(true, &["take", "01234567"]);
    done.expect_err("a script is told too");
    let out: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert!(
        out.to_string().contains(r#""content":"from there""#),
        "{out}"
    );
}

/// `mount` says where the files are, `browse` opens them too, `unmount` says
/// when something still uses them.
#[test]
fn test_the_files_of_a_device_are_mounted_shown_and_let_go() {
    use clap::Parser;
    let server = MockServer::start(|request_line, body| {
        let path = format!("/api/v1/devices/{FULL_ID}/sftp");
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("POST {path}/browse HTTP/1.1") {
            let files = serde_json::json!({
                "path": "/run/devices/S21",
                "folders": [{ "name": "DCIM", "path": "/run/devices/S21/DCIM" }],
                // A file manager starts only for the folder that is there.
                "opened": body.contains("DCIM"),
            });
            (200, envelope(files))
        } else if request_line == format!("DELETE {path}/mount HTTP/1.1") {
            (
                200,
                envelope(serde_json::json!({ "mount_state": "mounted" })),
            )
        } else {
            not_found()
        }
    });
    let run = |options: &[&str]| {
        let cli = rust_connect::cli::Cli::try_parse_from(["rust-connect"].iter().chain(options))
            .expect("parse");
        let mut out = Vec::new();
        let command = cli.command.expect("command");
        let done = execute(&server.client(), &command, false, &mut out);
        (done, String::from_utf8(out).expect("utf8"))
    };
    let where_they_are = "/run/devices/S21\n  DCIM\n";
    for (options, sent, said) in [
        (
            &["mount", "01234567"][..],
            r#"{"folder":null,"open":false}"#,
            "",
        ),
        (
            &["browse", "01234567", "DCIM"],
            r#"{"folder":"DCIM","open":true}"#,
            "",
        ),
        (
            &["browse", "01234567"],
            r#"{"folder":null,"open":true}"#,
            "No file manager could be started.\n",
        ),
    ] {
        let (done, out) = run(options);
        done.expect("runs");
        assert_eq!(out, format!("{where_they_are}{said}"));
        let last = server.recorded().pop().expect("request");
        assert!(last.ends_with(sent), "{last}");
    }
    let (done, _) = run(&["unmount", "01234567"]);
    let error = done.expect_err("still mounted").to_string();
    assert!(error.contains("still in use"), "{error}");
    let command = rust_connect::cli::Command::Unmount {
        device_id: "01234567".to_string(),
    };
    let mut out = Vec::new();
    execute(&server.client(), &command, true, &mut out).expect_err("with --json too");
    assert!(String::from_utf8(out).expect("utf8").contains("mounted"));
}

/// `notify-apps` lists the applications, and changes the one it is given.
#[test]
fn test_notify_apps_lists_and_changes() {
    use clap::Parser;
    let puts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = puts.clone();
    let server = MockServer::start(move |request_line, body| {
        let path = format!("/api/v1/devices/{FULL_ID}/settings");
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("GET {path}/notify-apps HTTP/1.1") {
            let apps = serde_json::json!({ "apps": [
                { "name": "Fire\u{1b}fox", "send": true, "except": null },
                { "name": "Signal", "send": false, "except": "^Code" },
            ] });
            (200, envelope(apps))
        } else if request_line == format!("PUT {path} HTTP/1.1") {
            let sent: serde_json::Value = serde_json::from_str(body).expect("JSON");
            seen.lock().expect("lock").push(sent);
            (200, envelope(serde_json::json!({})))
        } else {
            not_found()
        }
    });
    let run = |options: &[&str]| {
        let args = ["rust-connect", "notify-apps", "01234567"];
        let cli =
            rust_connect::cli::Cli::try_parse_from(args.iter().chain(options)).expect("parse");
        let mut out = Vec::new();
        execute(
            &server.client(),
            &cli.command.expect("command"),
            false,
            &mut out,
        )
        .expect("runs");
        String::from_utf8(out).expect("utf8")
    };
    let list = "on   Fire\u{fffd}fox\noff  Signal  except \"^Code\"\n";
    assert_eq!(run(&[]), list);
    assert!(puts.lock().expect("lock").is_empty());
    assert_eq!(run(&["Signal", "--send", "off", "--except", ""]), list);
    assert_eq!(
        *puts.lock().expect("lock"),
        [serde_json::json!({ "notify_apps": { "Signal": { "send": false, "except": "" } } })]
    );
    for wrong in [&["Signal"][..], &["--send", "off"]] {
        let args = ["rust-connect", "notify-apps", "01234567"];
        assert!(rust_connect::cli::Cli::try_parse_from(args.iter().chain(wrong)).is_err());
    }
}

/// `commands` lists, adds (a common one by its name alone), changes and
/// removes; a key that is not the device's own is refused before anything is
/// sent.
#[test]
fn test_commands_are_listed_and_changed() {
    use clap::Parser;
    let puts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = puts.clone();
    let server = MockServer::start(move |request_line, body| {
        let path = format!("/api/v1/devices/{FULL_ID}/settings");
        if request_line.starts_with("GET /api/v1/devices?") {
            (200, one_device_envelope())
        } else if request_line == format!("GET {path}/commands HTTP/1.1") {
            // The daemon's answer differs once something was changed.
            let changes = seen.lock().expect("lock").len();
            let name = if changes > 0 { "Changed" } else { "Backup" };
            let data = serde_json::json!({
                "commands": [
                    { "key": "k1", "name": name, "command": "backup --all", "shared": false },
                    { "key": "lock", "name": "Lock", "command": "lockit", "shared": true },
                ],
                "ready_made": [{ "name": "Power Off", "command": "systemctl poweroff" }],
            });
            (200, envelope(data))
        } else if request_line == format!("PUT {path} HTTP/1.1") {
            let sent: serde_json::Value = serde_json::from_str(body).expect("JSON");
            seen.lock().expect("lock").push(sent["commands"].clone());
            (200, envelope(serde_json::json!({})))
        } else {
            not_found()
        }
    });
    let run = |options: &[&str]| {
        let args = ["rust-connect", "commands", "01234567"];
        let cli =
            rust_connect::cli::Cli::try_parse_from(args.iter().chain(options)).expect("parse");
        let mut out = Vec::new();
        let command = cli.command.expect("command");
        execute(&server.client(), &command, false, &mut out)
            .map(|()| String::from_utf8(out).expect("utf8"))
    };
    let list = "k1  Backup: backup --all\nlock  Lock: lockit  (from the config file)\n";
    assert_eq!(run(&[]).expect("runs"), list);
    for wrong in [
        &["add", "Reboot"][..],
        &["add", "Lock", "true", "--key", "lock"],
        &["remove", "lock"],
        &["remove", "nope"],
    ] {
        assert!(matches!(run(wrong), Err(CliError::Usage(_))), "{wrong:?}");
    }
    assert!(puts.lock().expect("lock").is_empty());

    for right in [
        &["add", "power off"][..],
        &["add", "Hi", "echo hi"],
        &["add", "Hi", "echo hi", "--key", "k1"],
        &["remove", "k1"],
    ] {
        let changed = list.replace("Backup", "Changed");
        assert_eq!(run(right).expect("runs"), changed);
    }
    let puts = puts.lock().expect("lock");
    let only = |i: usize| {
        puts[i]
            .as_object()
            .expect("object")
            .iter()
            .next()
            .expect("one")
    };
    let hi = serde_json::json!({ "name": "Hi", "command": "echo hi" });
    let off = serde_json::json!({ "name": "Power Off", "command": "systemctl poweroff" });
    assert_eq!(only(0).1, &off);
    assert_eq!(only(1).1, &hi);
    assert_ne!(only(0).0, only(1).0, "a new key each time");
    assert_eq!(only(2), (&"k1".to_string(), &hi));
    assert_eq!(only(3), (&"k1".to_string(), &serde_json::Value::Null));
}

/// The daemon answering one request about the one device it knows.
fn run_on_one_device(
    command: &Command,
    answer: impl Fn(&str) -> Option<serde_json::Value> + Send + Sync + 'static,
) -> (Result<(), rust_connect::cli::CliError>, String) {
    let server = MockServer::start(move |request_line, _| {
        let devices = serde_json::json!({
            "devices": [{ "id": "dev-a", "name": "Pixel 8" }], "total": 1
        });
        let data = match request_line {
            line if line.starts_with("GET /api/v1/devices?") => Some(devices),
            line => answer(line.trim_end_matches(" HTTP/1.1")),
        };
        match data {
            Some(data) => (200, envelope(data)),
            None => (
                404,
                r#"{"status":"error","error":{"code":"NOT_FOUND","message":"nope"}}"#.into(),
            ),
        }
    });
    let mut out = Vec::new();
    let result = execute(&server.client(), command, false, &mut out);
    (result, String::from_utf8(out).expect("utf8"))
}

/// The wait ends with the reason, not with its own time limit.
#[test]
fn test_pair_says_why_it_failed() {
    let command = Command::Pair {
        device_id: "dev-a".to_string(),
        yes: false,
        cancel: false,
    };
    let (result, _) = run_on_one_device(&command, |line| match line {
        "POST /api/v1/devices/dev-a/pair" => {
            Some(serde_json::json!({ "device_id": "dev-a", "status": "pairing_initiated" }))
        }
        "GET /api/v1/devices/dev-a" => Some(serde_json::json!({
            "id": "dev-a", "pair_state": "not_paired", "pairing_failure": "cancelled_there"
        })),
        _ => None,
    });
    let error = result.expect_err("refused").to_string();
    assert!(error.contains("the device refused"), "{error}");
}

#[test]
fn test_pair_cancel_ends_the_request() {
    let command = Command::Pair {
        device_id: "dev-a".to_string(),
        yes: false,
        cancel: true,
    };
    let (result, out) = run_on_one_device(&command, |line| {
        let done = serde_json::json!({ "device_id": "dev-a", "status": "cancelled" });
        (line == "DELETE /api/v1/devices/dev-a/pair").then_some(done)
    });
    result.expect("cancelled");
    assert_eq!(out, "No longer pairing with dev-a.\n");
}

#[test]
fn test_encryption_shows_the_key_and_both_fingerprints() {
    let command = Command::Encryption {
        device_id: "dev-a".to_string(),
    };
    let (result, out) = run_on_one_device(&command, |line| {
        let info = serde_json::json!({
            "verification_key": "00F8F3CE",
            "own_fingerprint": "0a0b0c",
            "device_fingerprint": "ff0102",
            "protocol_version": 8
        });
        (line == "GET /api/v1/devices/dev-a/encryption").then_some(info)
    });
    result.expect("shown");
    for expected in ["00F8F3CE", "0a:0b:0c", "ff:01:02", "Protocol version:   8"] {
        assert!(out.contains(expected), "{out}");
    }
}

fn newer() -> serde_json::Value {
    serde_json::json!({ "version": "9.1.0", "url": "https://example.org/v9.1.0" })
}

#[test]
fn test_status_tells_of_a_desktop_that_is_missed() {
    let status = |computer: serde_json::Value, json: bool| {
        let server = MockServer::start(move |line, _| {
            let answer = match line {
                line if line.starts_with("GET /api/v1/computer ") => envelope(computer.clone()),
                line if line.starts_with("GET /api/v1/health ") => r#"{"uptime_seconds":5}"#.into(),
                _ => envelope(serde_json::json!({ "total": 0, "devices": [] })),
            };
            (200, answer)
        });
        let mut out = Vec::new();
        execute(&server.client(), &Command::Status, json, &mut out).expect("status");
        String::from_utf8(out).expect("utf8")
    };
    let missed = serde_json::json!({ "update": null, "desktop_missed": true });
    let out = status(missed.clone(), false);
    assert!(out.contains("Not connected to your desktop"), "{out}");
    assert!(
        out.contains("systemctl --user restart rust-connect"),
        "{out}"
    );
    let json: serde_json::Value = serde_json::from_str(&status(missed, true)).expect("JSON");
    assert_eq!(json["desktop_missed"], true);
    // A daemon from before does not say.
    for fine in [
        serde_json::json!({ "desktop_missed": false }),
        serde_json::json!({}),
    ] {
        let out = status(fine, false);
        assert!(!out.contains("desktop"), "{out}");
    }
}

#[test]
fn test_status_tells_of_a_newer_version() {
    let status = |update: serde_json::Value, json: bool| {
        let server = MockServer::start(move |line, _| {
            if line.starts_with("GET /api/v1/computer ") {
                return match update.is_string() {
                    true => (500, "{}".to_string()),
                    false => (200, envelope(serde_json::json!({ "update": update }))),
                };
            }
            if line.starts_with("GET /api/v1/health ") {
                return (200, r#"{"uptime_seconds":5}"#.to_string());
            }
            let devices = serde_json::json!({ "total": 0, "devices": [] });
            (200, envelope(devices))
        });
        let mut out = Vec::new();
        execute(&server.client(), &Command::Status, json, &mut out).expect("status");
        String::from_utf8(out).expect("utf8")
    };
    let line = "Rust Connect 9.1.0 is available: https://example.org/v9.1.0\n";
    assert!(status(newer(), false).ends_with(line));
    let json: serde_json::Value = serde_json::from_str(&status(newer(), true)).expect("JSON");
    assert_eq!(json["update"], newer());
    // None, or an answer that did not come: the rest is there.
    for nothing in [serde_json::Value::Null, "fails".into()] {
        let out = status(nothing, false);
        assert!(out.contains("Devices: 0 known"), "{out}");
        assert!(!out.contains("available"), "{out}");
    }
}

#[test]
fn test_check_for_updates_says_what_github_answered() {
    let check = |status: u16, update: serde_json::Value| {
        let server = MockServer::start(move |line, _| {
            assert_eq!(
                line.trim_end_matches(" HTTP/1.1"),
                "POST /api/v1/computer/check-for-updates"
            );
            let checked = serde_json::json!({ "version": "9.0.0", "update": update, "checked_at": "2026-12-19T20:00:00Z" });
            (status, envelope(checked))
        });
        let mut out = Vec::new();
        let result = execute(&server.client(), &Command::CheckForUpdates, false, &mut out);
        (result, String::from_utf8(out).expect("utf8"))
    };
    let (result, out) = check(200, newer());
    result.expect("answered");
    assert_eq!(
        out,
        "Rust Connect 9.1.0 is available: https://example.org/v9.1.0\n"
    );
    let (result, out) = check(200, serde_json::Value::Null);
    result.expect("answered");
    assert_eq!(out, "Up to date: 9.0.0 is the latest version\n");
    let (result, out) = check(503, serde_json::Value::Null);
    assert!(result.is_err() && out.is_empty(), "{out}");
}

/// `rust-connect id` against a daemon behind https, whose certificate the
/// system trusts or not.
fn id_over_https(is_trusted: bool) -> std::process::Output {
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).expect("made");
    let key = rustls::pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der());
    let chain = vec![made.cert.der().clone()];
    #[allow(deprecated)]
    let ring = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(ring)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(chain, key.expect("key"))
        .expect("config");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let tls = rustls::ServerConnection::new(Arc::new(config)).expect("server");
        let mut stream = rustls::StreamOwned::new(tls, stream);
        let mut request = Vec::new();
        let mut part = [0; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            // It hangs up on one it does not trust.
            let Ok(read @ 1..) = stream.read(&mut part) else {
                return;
            };
            request.extend_from_slice(&part[..read]);
        }
        let body = r#"{"data":{"id":"ours"}}"#;
        let length = body.len();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
        );
        stream.conn.send_close_notify();
        let _ = stream.flush();
    });
    let temp = tempfile::TempDir::new().expect("tempdir");
    let trusted = temp.path().join("trusted.pem");
    let pem = if is_trusted {
        made.cert.pem()
    } else {
        String::new()
    };
    std::fs::write(&trusted, pem).expect("write");
    std::process::Command::new(env!("CARGO_BIN_EXE_rust-connect"))
        .args(["--api-url", &format!("https://127.0.0.1:{port}")])
        .args(["--api-key", "k", "id"])
        .env("SSL_CERT_FILE", &trusted)
        .env("SSL_CERT_DIR", temp.path())
        .env("HOME", temp.path())
        .env("LC_ALL", "C")
        .output()
        .expect("ran")
}

#[test]
fn test_https_is_spoken_with_whom_the_system_trusts_only() {
    let trusted = id_over_https(true);
    assert_eq!(
        String::from_utf8_lossy(&trusted.stdout),
        "ours\n",
        "{trusted:?}"
    );
    let refused = id_over_https(false);
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
}

/// A daemon that is set to an address this computer does not have is not
/// running, and another program may have its port.
#[test]
fn test_the_key_goes_to_nobody_when_the_address_is_not_ours() {
    let other = TcpListener::bind("127.0.0.1:0").expect("bind");
    other.set_nonblocking(true).expect("nonblocking");
    let port = other.local_addr().expect("address").port();
    let temp = tempfile::TempDir::new().expect("tempdir");
    let config = temp.path().join("config.toml");
    let ask = |bind: &str| {
        let text = format!("api_bind = \"{bind}\"\napi_port = {port}\napi_keys = [\"k\"]\n");
        std::fs::write(&config, text).expect("write");
        std::process::Command::new(env!("CARGO_BIN_EXE_rust-connect"))
            .arg("--config")
            .arg(&config)
            .arg("id")
            .env("HOME", temp.path())
            .env("LC_ALL", "C")
            .env_remove("RUST_CONNECT_API_URL")
            .env_remove("RUST_CONNECT_API_KEY")
            .spawn()
            .expect("started")
    };
    // 192.0.2.0/24 is for documentation (RFC 5737).
    let mut refused = ask("192.0.2.1");
    // One that asks waits for an answer it does not get.
    let asked = || match other.accept() {
        Ok(_) => true,
        Err(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock);
            false
        }
    };
    let code = loop {
        assert!(!asked(), "it was sent to whoever has the port");
        if let Some(status) = refused.try_wait().expect("wait") {
            break status.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(!asked(), "it was sent to whoever has the port");
    assert_eq!(code, Some(1));
    // This is how it looks when it does ask.
    let mut asks = ask("127.0.0.1");
    while !asked() {
        assert!(asks.try_wait().expect("wait").is_none(), "it gave up");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = asks.kill();
    let _ = asks.wait();
}

/// The key is for the daemon, not for whom it or somebody in its place names.
#[test]
fn test_a_redirect_is_not_followed() {
    let other = TcpListener::bind("127.0.0.1:0").expect("bind");
    other.set_nonblocking(true).expect("nonblocking");
    let elsewhere = other.local_addr().expect("address");
    for scheme in ["http", "https"] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base_url = format!("http://{}", listener.local_addr().expect("address"));
        let daemon = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            let _ = stream.read(&mut request).expect("request");
            let to = format!("{scheme}://{elsewhere}/");
            write!(stream, "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").expect("answer");
        });
        let client = ApiClient::new(ClientConfig {
            base_url,
            api_key: "k".to_string(),
        });
        let result = execute(&client, &Command::Id, false, &mut Vec::new());
        assert!(matches!(result, Err(CliError::Api(_))), "{result:?}");
        daemon.join().expect("asked");
        let asked = other.accept().map(|_| ());
        assert_eq!(
            asked.expect_err(scheme).kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn test_computer_turns_the_update_check_off() {
    let (result, sent, _) = run_computer(&["--update-check", "off"]);
    result.expect("changed");
    assert_eq!(sent, [r#"PUT /api/v1/computer {"update_check":false}"#]);
}

fn computer(addresses: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "id": "ours", "name": "desk", "device_type": "laptop",
        "visible": false, "lan": true, "bluetooth": true,
        "bluetooth_problem": "Bluetooth is not running on this computer.", "port": 1717, "addresses": addresses, "tray": true,
        "shortcuts": { "state": "on", "keys": [{ "does": "Ring S21", "keys": "Meta+R" }] },
        "browser": false, "update_check": true, "update": newer(), "alerts": { "ping": { "popup": false, "sound": true, "sound_file": "/a.ogg" } }
    })
}

/// `rust-connect computer` with these arguments, what it sent and printed.
fn run_computer(args: &[&str]) -> (Result<(), rust_connect::cli::CliError>, Vec<String>, String) {
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = sent.clone();
    let server = MockServer::start(move |line, body| {
        let line = line.trim_end_matches(" HTTP/1.1");
        seen.lock().expect("lock").push(format!("{line} {body}"));
        (200, envelope(computer(&["192.0.2.7"])))
    });
    let args = [&["rust-connect", "computer"], args].concat();
    let cli = <rust_connect::cli::Cli as clap::Parser>::try_parse_from(args).expect("parses");
    let mut out = Vec::new();
    let command = cli.command.expect("a command");
    let result = execute(&server.client(), &command, false, &mut out);
    let sent = sent.lock().expect("lock").clone();
    (result, sent, String::from_utf8(out).expect("utf8"))
}

#[test]
fn test_report_is_started_and_saved() {
    let server = MockServer::start(|line, _| {
        if line.starts_with("GET /api/v1/report/log ") {
            return (200, "what happened".to_string());
        }
        (200, envelope(serde_json::json!({ "recording": true })))
    });
    let temp = tempfile::TempDir::new().expect("tempdir");
    let file = temp.path().join("log.txt");
    let path = file.to_str().expect("utf8");
    let run = |args: &[&str]| {
        let args = [&["rust-connect", "report"], args].concat();
        let cli = <rust_connect::cli::Cli as clap::Parser>::try_parse_from(args).expect("parses");
        let command = cli.command.expect("a command");
        execute(&server.client(), &command, false, &mut Vec::new())
    };
    run(&["start"]).expect("started");
    run(&["save", path]).expect("saved");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read"),
        "what happened"
    );
    let requests = server.recorded();
    assert!(requests[0].ends_with(r#"{"recording":true}"#));
    assert!(requests[1].ends_with(r#"{"recording":false}"#));
    // An earlier one stays, and the log goes on.
    run(&["save", path]).expect_err("there is one");
    assert_eq!(server.recorded().len(), 3);
    assert!(file.exists());

    let broken = MockServer::start(|line, _| match line.starts_with("GET") {
        true => (500, "{}".to_string()),
        false => (200, envelope(serde_json::json!({ "recording": false }))),
    });
    let other = temp.path().join("other.txt");
    let words = [
        "rust-connect",
        "report",
        "save",
        other.to_str().expect("utf8"),
    ];
    let cli = <rust_connect::cli::Cli as clap::Parser>::try_parse_from(words).expect("parses");
    let command = cli.command.expect("a command");
    execute(&broken.client(), &command, false, &mut Vec::new()).expect_err("no log");
    assert!(!other.exists(), "not in the way of the next one");
}

#[test]
fn test_computer_shows_what_is_set() {
    let (result, sent, out) = run_computer(&[]);
    result.expect("shown");
    assert_eq!(sent, ["GET /api/v1/computer "]);
    for expected in [
        "desk",
        "laptop",
        "ours",
        "visible    off",
        "network    on",
        "Bluetooth is not running",
        "tray       on",
        "updates    on",
        "Rust Connect 9.1.0 is available: https://example.org/v9.1.0",
        "shortcuts  on",
        "Meta+R: Ring S21",
        "alert      ping=sound:/a.ogg",
        "1717",
        "192.0.2.7",
    ] {
        assert!(out.contains(expected), "{out}");
    }
}

#[test]
fn test_computer_changes_only_what_is_named() {
    let (result, sent, _) = run_computer(&["--name", "", "--visible", "on"]);
    result.expect("changed");
    assert_eq!(sent, [r#"PUT /api/v1/computer {"name":"","visible":true}"#]);

    let (result, sent, _) = run_computer(&["--shortcuts", "on"]);
    result.expect("changed");
    assert_eq!(sent, [r#"PUT /api/v1/computer {"shortcuts":true}"#]);

    let (result, sent, _) = run_computer(&["--lan", "off", "--bluetooth", "on"]);
    result.expect("changed");
    let ways = r#"PUT /api/v1/computer {"bluetooth":true,"lan":false}"#;
    // Whether Bluetooth works is known a moment later.
    assert_eq!(sent, [ways, "GET /api/v1/computer "]);

    let (result, sent, _) = run_computer(&["--tray", "off"]);
    result.expect("changed");
    assert_eq!(sent, [r#"PUT /api/v1/computer {"tray":false}"#]);

    let alerts = [
        "--alert",
        "ping=nothing",
        "--alert",
        "missed_call=both:~/a:b",
    ];
    let (result, sent, _) = run_computer(&alerts);
    result.expect("changed");
    let nothing = r#""ping":{"popup":false,"sound":false,"sound_file":""}"#;
    let both = r#""missed_call":{"popup":true,"sound":true,"sound_file":"~/a:b"}"#;
    let put = format!(r#"PUT /api/v1/computer {{"alerts":{{{both},{nothing}}}}}"#);
    assert_eq!(sent, [put]);
    for bad in ["ping", "pong=popup", "ping=loud"] {
        let args = ["rust-connect", "computer", "--alert", bad];
        let parsed = <rust_connect::cli::Cli as clap::Parser>::try_parse_from(args);
        assert!(parsed.is_err(), "{bad}");
    }

    let (result, sent, _) = run_computer(&["--add-address", "box"]);
    result.expect("changed");
    assert_eq!(sent, [r#"PUT /api/v1/computer {"add_addresses":["box"]}"#]);

    let (result, sent, _) = run_computer(&["--remove-address", "192.0.2.7"]);
    result.expect("changed");
    let put = r#"PUT /api/v1/computer {"remove_addresses":["192.0.2.7"]}"#;
    assert_eq!(sent, ["GET /api/v1/computer ", put]);

    let (result, sent, _) = run_computer(&["--remove-address", "box"]);
    result.expect_err("not there");
    assert_eq!(sent.len(), 1);
}

#[test]
fn test_search_says_when_only_paired_devices_are_told() {
    let (result, out) = run_on_one_device(&Command::Search, |line| {
        (line == "POST /api/v1/search").then(|| computer(&[]))
    });
    result.expect("searched");
    assert!(out.contains("hidden"), "{out}");
    assert!(out.contains("Announced"), "{out}");

    let (result, out) = run_on_one_device(&Command::Search, |line| {
        let mut computer = computer(&[]);
        computer["lan"] = false.into();
        (line == "POST /api/v1/search").then_some(computer)
    });
    result.expect("asked");
    assert!(out.contains("turned off"), "{out}");
    assert!(!out.contains("Announced"), "{out}");
}

/// `rust-connect messages dev-a` with these arguments, what it asked and
/// printed.
fn run_messages(args: &[&str]) -> (Result<(), rust_connect::cli::CliError>, Vec<String>, String) {
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    let server = MockServer::start(move |line, body| {
        let line = line.trim_end_matches(" HTTP/1.1");
        if line.starts_with("GET /api/v1/devices?") {
            let devices = serde_json::json!({ "devices": [{ "id": "dev-a" }], "total": 1 });
            return (200, envelope(devices));
        }
        seen.lock().expect("lock").push(format!("{line} {body}"));
        let ann = serde_json::json!([{ "address": "+1555" }]);
        let thread = |id: usize| {
            serde_json::json!({
                "thread_id": id, "date": 1, "read_count": 0, "addresses": ann, "name": null,
                "snippet": "two\nlines", "unread": id == 1, "subscription_id": null,
            })
        };
        let message = |text: &str, kind| {
            serde_json::json!({
                "addresses": ann, "body": text, "date": 1, "type": kind,
                "attachments": [{ "part_id": "12", "mime_type": "image/png" }],
            })
        };
        let data = match line.trim_start_matches("GET /api/v1/devices/dev-a/sms/") {
            "threads?page=1&limit=200" => {
                serde_json::json!({ "threads": (1..=200).map(thread).collect::<Vec<_>>() })
            }
            "threads?page=2&limit=200" => serde_json::json!({ "threads": [thread(201)] }),
            "threads/5" => serde_json::json!({
                "messages": [message("old", 1), message("a\u{1b}[2J\nb", 1), message("c", 2)]
            }),
            "POST /api/v1/devices/dev-a/sms/threads/6/request?wait=true" => {
                let away = r#"{"error":{"code":"INVALID_REQUEST","message":"away"}}"#;
                return (400, away.to_string());
            }
            "threads/6" => serde_json::json!({
                "messages": [{ "addresses": ann, "body": "kept", "date": 1, "type": 2 }]
            }),
            "attachments/12" => return (200, "the picture".to_string()),
            "attachments/13" => {
                let gone = r#"{"error":{"code":"NOT_FOUND","message":"gone"}}"#;
                return (404, gone.to_string());
            }
            _ => serde_json::json!({ "sent": true }),
        };
        (200, envelope(data))
    });
    let args = [&["rust-connect", "messages", "dev-a"], args].concat();
    let cli = <rust_connect::cli::Cli as clap::Parser>::try_parse_from(args).expect("parses");
    let mut out = Vec::new();
    let result = execute(
        &server.client(),
        &cli.command.expect("one"),
        false,
        &mut out,
    );
    let asked = asked.lock().expect("lock").clone();
    (result, asked, String::from_utf8(out).expect("utf8"))
}

#[test]
fn test_messages_lists_every_conversation() {
    let (result, _, out) = run_messages(&[]);
    result.expect("listed");
    assert_eq!(out.lines().count(), 201);
    let first = out.lines().next().expect("one");
    assert!(first.ends_with("new +1555: two\u{fffd}lines"), "{first}");
    let last = out.lines().last().expect("one");
    assert!(
        last.starts_with("   201  ") && !last.contains("new"),
        "{last}"
    );
}

#[test]
fn test_messages_shows_a_conversation() {
    let (result, asked, out) = run_messages(&["show", "5", "--last", "2"]);
    result.expect("shown");
    // Until it was asked for, only its newest message is here.
    let all = [
        "POST /api/v1/devices/dev-a/sms/threads/5/request?wait=true ",
        "GET /api/v1/devices/dev-a/sms/threads/5 ",
    ];
    assert_eq!(asked, all);
    let lines: Vec<_> = out.lines().collect();
    assert_eq!(lines.len(), 5, "{out}");
    assert!(lines[0].ends_with("+1555: a\u{fffd}[2J"), "{out}");
    assert_eq!(lines[1..3], ["    b", "    file 12 (image/png)"]);
    assert!(lines[3].ends_with("me: c"), "{out}");
}

/// A phone that is away has nobody to ask: what is here is shown.
#[test]
fn test_messages_shows_a_conversation_of_a_phone_that_is_away() {
    let (result, _, out) = run_messages(&["show", "6"]);
    result.expect("shown");
    assert!(out.ends_with("me: kept\n"), "{out}");
}

#[test]
fn test_messages_sends_to_people_or_a_conversation() {
    let body = |asked: &[String]| -> serde_json::Value {
        let sent = asked.last().expect("one");
        let body = sent.strip_prefix("POST /api/v1/devices/dev-a/sms/send ");
        serde_json::from_str(body.expect(sent)).expect("json")
    };
    let (result, asked, _) = run_messages(&["send", "--to", "1", "--to", "2", "hi", "--sim", "3"]);
    result.expect("sent");
    let expected = serde_json::json!({
        "messageBody": "hi", "addresses": ["1", "2"], "subId": 3, "attachments": []
    });
    assert_eq!(body(&asked), expected);

    let dir = tempfile::tempdir().expect("tempdir");
    let picture = dir.path().join("a.png");
    std::fs::write(&picture, "AB").expect("written");
    let picture = picture.to_str().expect("utf8");
    let (result, asked, _) = run_messages(&["send", "--conversation", "5", "--file", picture]);
    result.expect("sent");
    let expected = serde_json::json!({
        "messageBody": "", "threadId": 5,
        "attachments": [{
            "fileName": "a.png", "mimeType": "image/png", "base64EncodedFile": "QUI="
        }]
    });
    assert_eq!(body(&asked), expected);

    // Would never end.
    let zero = ["send", "--conversation", "5", "--file", "/dev/zero"];
    let (result, asked, _) = run_messages(&zero);
    let why = result.expect_err("no file").to_string();
    assert!(why.contains("not a file") && asked.is_empty(), "{why}");
    let (result, asked, _) = run_messages(&["send", "--conversation", "5", "--file", "/no/such"]);
    result.expect_err("not there");
    assert!(asked.is_empty());
    let film = dir.path().join("film");
    let file = std::fs::File::create(&film).expect("created");
    file.set_len(20 * 1024 * 1024).expect("sized");
    let film = film.to_str().expect("utf8");
    let both = ["send", "--to", "1", "--file", picture, "--file", film];
    let (result, asked, _) = run_messages(&both);
    let why = result.expect_err("too large").to_string();
    assert!(why.contains("20 MB") && asked.is_empty(), "{why}");
    for wrong in [
        &["send", "hi"][..],
        &["send", "--to", "1"],
        &["send", "--to", "1", "--conversation", "5", "hi"],
    ] {
        let args = [&["rust-connect", "messages", "dev-a"], wrong].concat();
        let cli = <rust_connect::cli::Cli as clap::Parser>::try_parse_from(args);
        assert!(cli.is_err(), "{wrong:?}");
    }
}

#[test]
fn test_messages_saves_a_file_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.png");
    let to = path.to_str().expect("utf8");
    let (result, _, _) = run_messages(&["save", "12", to]);
    result.expect("saved");
    assert_eq!(
        std::fs::read_to_string(&path).expect("there"),
        "the picture"
    );
    std::fs::write(&path, "mine").expect("written");
    run_messages(&["save", "12", to]).0.expect_err("is there");
    assert_eq!(std::fs::read_to_string(&path).expect("there"), "mine");

    let missing = dir.path().join("b.png");
    let (result, _, _) = run_messages(&["save", "13", missing.to_str().expect("utf8")]);
    let why = result.expect_err("gone").to_string();
    assert!(why.contains("gone"), "{why}");
    assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 1);
}

/// What a command asks the daemon, which knows two devices, and prints.
fn run_cli(
    args: &[&str],
    answer: serde_json::Value,
) -> (Result<(), CliError>, Vec<String>, String) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let server = MockServer::start(move |line, body| {
        let line = line.trim_end_matches(" HTTP/1.1");
        if line.starts_with("GET /api/v1/devices?") {
            let paired = "2026-07-30T12:34:56Z";
            let devices = serde_json::json!({ "total": 3, "devices": [
                { "id": "dev-a", "name": "Pixel 8", "state": "connected", "paired_at": paired },
                { "id": "dev-b", "name": "Desk", "state": "disconnected", "paired_at": paired },
                { "id": "dev-c", "name": "New", "state": "connected", "paired_at": null },
            ] });
            return (200, envelope(devices));
        }
        let asked = format!("{line} {body}");
        seen.lock()
            .expect("lock")
            .push(asked.trim_end().to_string());
        (200, envelope(answer.clone()))
    });
    let args = [&["rust-connect"], args].concat();
    let cli = <rust_connect::cli::Cli as clap::Parser>::try_parse_from(args).expect("parses");
    let mut out = Vec::new();
    let command = cli.command.expect("one");
    let result = execute(&server.client(), &command, cli.json, &mut out);
    let asked = asked.lock().expect("lock").clone();
    (result, asked, String::from_utf8(out).expect("utf8"))
}

/// The last request of a command that works.
fn asks(args: &[&str], answer: serde_json::Value) -> String {
    let (result, asked, _) = run_cli(args, answer);
    result.expect("works");
    asked.last().expect("a request").clone()
}

/// What a command that works prints.
fn prints(args: &[&str], answer: serde_json::Value) -> String {
    let (result, _, out) = run_cli(args, answer);
    result.expect("works");
    out
}

#[test]
fn test_devices_for_scripts() {
    let devices = |args: &[&str]| prints(&[&["devices"], args].concat(), serde_json::json!({}));
    assert_eq!(devices(&["--ids"]), "dev-a\ndev-b\ndev-c\n");
    assert_eq!(devices(&["--available", "--names"]), "Pixel 8\n");
    assert_eq!(
        devices(&["--available", "--ids", "--names"]),
        "dev-a Pixel 8\n"
    );
    let json: serde_json::Value =
        serde_json::from_str(&devices(&["--available", "--json"])).expect("json");
    assert_eq!(json["total"], 1);
    assert_eq!(prints(&["id"], serde_json::json!({ "id": "me" })), "me\n");
}

#[test]
fn test_what_a_device_is_asked() {
    let nothing = || serde_json::json!({});
    for (args, request) in [
        (
            vec!["ping", "pixel 8", "Lunch"],
            r#"POST /api/v1/ping {"device_id":"dev-a","message":"Lunch"}"#,
        ),
        (
            vec!["ping", "dev-a"],
            r#"POST /api/v1/ping {"device_id":"dev-a"}"#,
        ),
        (
            vec!["lock", "desk"],
            r#"POST /api/v1/devices/dev-b/lock {"action":"lock"}"#,
        ),
        (
            vec!["unlock", "desk"],
            r#"POST /api/v1/devices/dev-b/lock {"action":"unlock"}"#,
        ),
        (
            vec!["monitor", "desk"],
            "POST /api/v1/devices/dev-b/virtualmonitor",
        ),
        (
            vec!["monitor", "desk", "--stop"],
            "DELETE /api/v1/devices/dev-b/virtualmonitor",
        ),
        (
            vec!["calls", "dev-a", "--mute"],
            "POST /api/v1/devices/dev-a/telephony/mute",
        ),
        (
            vec!["notify", "dev-a", "Done", "It works", "--app", "make"],
            r#"POST /api/v1/devices/dev-a/notification {"appName":"make","text":"It works","title":"Done"}"#,
        ),
        (
            vec!["share", "dev-a", "--text", "a b"],
            r#"POST /api/v1/devices/dev-a/share/text {"text":"a b"}"#,
        ),
        (
            vec!["share", "dev-a", "https://example.org/?a=b"],
            r#"POST /api/v1/devices/dev-a/share/url {"url":"https://example.org/?a=b"}"#,
        ),
        (
            vec!["run", "desk", "--edit"],
            "POST /api/v1/devices/dev-b/remotecommands/edit",
        ),
    ] {
        assert_eq!(asks(&args, nothing()), request);
    }
    let (result, asked, _) = run_cli(&["share", "dev-a", "--open", "tel:1"], nothing());
    assert!(matches!(result, Err(CliError::Usage(_))) && asked.is_empty());
}

#[test]
fn test_battery_signal_calls_and_contacts_are_shown() {
    let battery = |charge: i64, charging: bool, left: Option<u64>| {
        let mut battery = serde_json::json!({ "current_charge": charge, "is_charging": charging });
        if let Some(left) = left {
            battery["seconds_left"] = left.into();
        }
        prints(&["battery", "dev-a"], battery)
    };
    assert_eq!(
        battery(80, true, Some(3660)),
        "80%, charging, 1h 1m until full\n"
    );
    assert_eq!(battery(80, false, Some(60)), "80%, 1m 0s until empty\n");
    assert_eq!(battery(-1, false, None), "It has not said.\n");

    let sims = serde_json::json!({ "sims": [
        { "id": 1, "name": "One", "signal_strength": 3, "network_type": "LTE" },
        { "id": 2, "signal_strength": 0, "network_type": "5G" },
    ] });
    assert_eq!(
        prints(&["signal", "dev-a"], sims),
        "3 of 4  LTE  One\n0 of 4  5G  \n"
    );

    let calls = serde_json::json!({ "calls": [
        { "event": "missedCall", "phoneNumber": "+1555", "contactName": "", "receivedAt": 1 },
        { "event": "talking", "phoneNumber": "+1555", "contactName": "A\u{1b}n", "receivedAt": 1 },
    ] });
    let calls = prints(&["calls", "dev-a"], calls);
    let calls: Vec<&str> = calls.lines().collect();
    assert!(calls[0].ends_with("  missed  +1555"), "{calls:?}");
    assert!(calls[1].ends_with("  talking  A\u{fffd}n"), "{calls:?}");

    let contacts = || {
        serde_json::json!({ "contacts": [
            { "name": "Zed", "phoneNumbers": ["+1555", "+1556"], "emails": [] },
            { "name": "ann", "phoneNumbers": [], "emails": ["Ann@example.org"] },
        ] })
    };
    let contacts = |args: &[&str]| prints(&[&["contacts", "dev-a"], args].concat(), contacts());
    assert_eq!(contacts(&[]), "ann  Ann@example.org\nZed  +1555, +1556\n");
    assert_eq!(contacts(&["556"]), "Zed  +1555, +1556\n");
    assert_eq!(contacts(&["ZED"]), "Zed  +1555, +1556\n");
    assert_eq!(contacts(&["nobody"]), "None.\n");
}

#[test]
fn test_notifications_are_shown_and_answered() {
    let notes = || {
        serde_json::json!({ "notifications": [
            {
                "id": "0|chat|1", "appName": "Chat", "title": "Ann", "text": "a\nb", "isCancel": false,
                "replyId": "r", "actions": ["Mark as read"], "isClearable": true,
            },
            { "id": "0|gone|1", "appName": "Gone", "isCancel": true },
            {
                "id": "0|timer|1", "appName": "Clock", "title": "Timer", "text": "", "isCancel": false,
                "groupName": "Group", "isClearable": false,
                "conversation": [{ "sender": "Bob", "content": "hi" }],
            },
        ] })
    };
    let run = |args: &[&str]| run_cli(&[&["notifications", "dev-a"], args].concat(), notes());
    let (result, asked, out) = run(&[]);
    result.expect("listed");
    assert_eq!(
        asked,
        ["GET /api/v1/notifications?device_id=dev-a&limit=200"]
    );
    assert_eq!(
        out,
        "Chat: Ann\n    a\n    b\n    id 0|chat|1\n    reply, press \"Mark as read\", dismiss\n\
         Clock: Group\n    Bob: hi\n    id 0|timer|1\n"
    );
    let path = "POST /api/v1/devices/dev-a/notification/0%7Cchat%7C1";
    for (args, request) in [
        (
            ["reply", "chat", "see you"].as_slice(),
            format!(r#"{path}/reply {{"message":"see you"}}"#),
        ),
        (
            &["press", "chat", "Mark as read"],
            format!(r#"{path}/action {{"action":"Mark as read"}}"#),
        ),
        (&["dismiss", "chat"], format!("{path}/dismiss {{}}")),
    ] {
        let (result, asked, _) = run(args);
        result.expect("sent");
        assert_eq!(asked[1], request);
    }
    for id in ["gone", "0|"] {
        let (result, asked, _) = run(&["dismiss", id]);
        assert!(matches!(result, Err(CliError::Usage(_))) && asked.len() == 1);
    }
}

#[test]
fn test_another_computers_commands_are_listed_and_run() {
    let commands = || {
        serde_json::json!({ "can_add_command": true, "commands": {
            "k1": { "name": "Sleep", "command": "zzz" },
            "k/2": { "name": "lights", "command": "off" },
            "k3": { "name": "Twin", "command": "1" },
            "k4": { "name": "twin", "command": "2" },
        } })
    };
    let listed = prints(&["run", "desk"], commands());
    assert!(
        listed.starts_with("k/2  lights: off\nk1  Sleep: zzz\n"),
        "{listed}"
    );
    let path = "POST /api/v1/devices/dev-b/remotecommands";
    for (wanted, key) in [("Lights", "k%2F2"), ("k1", "k1")] {
        assert_eq!(
            asks(&["run", "desk", wanted], commands()),
            format!("{path}/{key}/trigger")
        );
    }
    for wanted in ["twin", "nothing"] {
        let (result, asked, _) = run_cli(&["run", "desk", wanted], commands());
        assert!(matches!(result, Err(CliError::Usage(_))) && asked.len() == 1);
    }
}

#[test]
fn test_typing_sends_lines_and_keys() {
    let nothing = run_cli(&["type", "dev-a", ""], serde_json::json!({}));
    assert!(matches!(nothing.0, Err(CliError::Usage(_))) && nothing.1.is_empty());
    let pressed = |args: &[&str]| {
        let args = [&["type", "dev-a"], args].concat();
        let (result, asked, _) = run_cli(&args, serde_json::json!({}));
        result.expect("typed");
        let body = |request: &String| {
            let body = request
                .split_once("/remotekeyboard/keypress ")
                .expect("a key")
                .1;
            serde_json::from_str::<serde_json::Value>(body).expect("json")
        };
        asked.iter().map(body).collect::<Vec<_>>()
    };
    let keys = pressed(&["one\n\ntwo", "--key", "tab", "--key", "f12"]);
    let keys: Vec<_> = keys
        .iter()
        .map(|k| (k["key"].as_str().unwrap_or("?"), k["special_key"].as_i64()))
        .collect();
    let special = |number| ("", Some(number));
    assert_eq!(
        keys,
        [
            ("one", Some(0)),
            special(12),
            special(12),
            ("two", Some(0)),
            special(2),
            special(32)
        ]
    );
    let copy = &pressed(&["c", "--ctrl"])[0];
    let held = ["ctrl", "alt", "shift", "super_key"].map(|key| copy[key] == true);
    assert_eq!(held, [true, false, false, false]);
}

#[test]
fn test_players_are_shown_and_controlled() {
    let players = || {
        serde_json::json!({ "players": [
            { "player": "Radio", "isPlaying": false, "volume": -1.0 },
            {
                "player": "Music", "isPlaying": true, "artist": "Ann", "title": "Song",
                "length": 65000, "pos": 5000, "volume": 50.0,
            },
        ] })
    };
    assert_eq!(
        prints(&["media", "dev-a"], players()),
        "Radio  paused  \nMusic  plays  Ann - Song\n    0:05 of 1:05, volume 50\n"
    );
    let path = "POST /api/v1/devices/dev-a/mpris";
    for (args, request) in [
        (
            ["play-pause"].as_slice(),
            r#"Music/action {"action":"PlayPause"}"#,
        ),
        (&["--seek", "-1.5"], r#"Music/action {"seek_ms":-1500}"#),
        (
            &["next", "--player", "radio", "--volume", "30"],
            r#"Radio/action {"action":"Next","volume":30}"#,
        ),
        (
            &["--position", "2", "--repeat", "list", "--shuffle", "off"],
            r#"Music/action {"loop_status":"Playlist","position_ms":2000,"shuffle":false}"#,
        ),
    ] {
        let asked = asks(&[&["media", "dev-a"], args].concat(), players());
        assert_eq!(asked, format!("{path}/{request}"));
    }
    // Nothing plays: the one heard last goes on, else one that has a song.
    let paused = |last: serde_json::Value| {
        serde_json::json!({ "last_played": last, "players": [
            { "player": "Google", "isPlaying": false, "title": "" },
            { "player": "Music", "isPlaying": false, "title": "Song" },
            { "player": "Radio", "isPlaying": false, "title": "News" },
        ] })
    };
    for (last, goes_on) in [
        (serde_json::json!("Radio"), "Radio"),
        (serde_json::Value::Null, "Music"),
        (serde_json::json!("Gone"), "Music"),
    ] {
        let asked = asks(&["media", "dev-a", "play"], paused(last));
        assert_eq!(
            asked,
            format!(r#"{path}/{goes_on}/action {{"action":"Play"}}"#)
        );
    }
    let idle = serde_json::json!({ "players": [{ "player": "Google", "isPlaying": false }] });
    let asked = asks(&["media", "dev-a", "play"], idle);
    assert_eq!(
        asked,
        format!(r#"{path}/Google/action {{"action":"Play"}}"#)
    );
    let none = run_cli(
        &["media", "dev-a", "stop"],
        serde_json::json!({ "players": [] }),
    );
    assert!(matches!(none.0, Err(CliError::Usage(_))));
}

#[test]
fn test_outputs_are_shown_and_changed() {
    let outputs = || {
        serde_json::json!({ "outputs": [
            { "name": "hdmi", "description": "Screen", "volume": 50, "maxVolume": 100, "muted": true },
            { "name": "alsa", "description": "Speakers", "volume": 65536, "maxVolume": 65536, "enabled": true },
        ] })
    };
    assert_eq!(
        prints(&["volume", "desk"], outputs()),
        "hdmi  50%  muted  Screen\nalsa  100%  in use  Speakers\n"
    );
    let path = "POST /api/v1/devices/dev-b/volume";
    for (args, request) in [
        (["50"].as_slice(), r#"{"name":"alsa","volume":32768}"#),
        (
            &["30", "--output", "hdmi", "--mute", "off", "--use"],
            r#"{"enabled":true,"muted":false,"name":"hdmi","volume":30}"#,
        ),
    ] {
        let asked = asks(&[&["volume", "desk"], args].concat(), outputs());
        assert_eq!(asked, format!("{path} {request}"));
    }
    let most = i64::MAX;
    let huge = serde_json::json!({ "outputs": [{ "name": "x", "volume": 1, "maxVolume": most }] });
    let asked = asks(&["volume", "desk", "100"], huge);
    assert_eq!(asked, format!(r#"{path} {{"name":"x","volume":{most}}}"#));
}

/// What `rust-connect open` had the user see, and what they answered.
#[derive(Default)]
struct FakeScreen {
    asked: Vec<(String, Vec<String>)>,
    told: Vec<(String, String)>,
    opened: Vec<String>,
    started: usize,
    chooses: Option<usize>,
}

impl rust_connect::cli::open::Screen for FakeScreen {
    fn ask(&mut self, what: &str, devices: &[String]) -> Result<Option<usize>, CliError> {
        self.asked.push((what.to_string(), devices.to_vec()));
        Ok(self.chooses)
    }
    fn tell(&mut self, summary: &str, body: &str) {
        self.told.push((summary.to_string(), body.to_string()));
    }
    fn open(&mut self, address: &str) -> Result<(), CliError> {
        self.opened.push(address.to_string());
        Ok(())
    }
    fn start_daemon(&mut self) -> bool {
        self.started += 1;
        false
    }
}

/// `open` with these devices: the result, the requests that change
/// something, and what was seen.
fn open_with(
    devices: serde_json::Value,
    items: &[&str],
    device: Option<&str>,
    chooses: Option<usize>,
) -> (Result<(), CliError>, Vec<String>, FakeScreen) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let server = MockServer::start(move |line, body| {
        let line = line.trim_end_matches(" HTTP/1.1");
        if line.starts_with("GET /api/v1/devices?") {
            let total = devices.as_array().map_or(0, Vec::len);
            let list = serde_json::json!({ "total": total, "devices": devices.clone() });
            return (200, envelope(list));
        }
        if line.starts_with("POST") {
            let mut seen = seen.lock().expect("lock");
            seen.push(format!("{line} {body}").trim_end().to_string());
        }
        let answer = serde_json::json!({ "url": "http://page/#x", "path": "/mnt/phone" });
        (200, envelope(answer))
    });
    let url = server.url();
    let connect = || {
        Ok(ApiClient::new(ClientConfig {
            base_url: url.clone(),
            api_key: "key".to_string(),
        }))
    };
    let items: Vec<PathBuf> = items.iter().map(PathBuf::from).collect();
    let mut screen = FakeScreen {
        chooses,
        ..FakeScreen::default()
    };
    let done =
        rust_connect::cli::open::open(&connect, &items, device, &mut screen, &mut Vec::new());
    let asked = asked.lock().expect("lock").clone();
    (done, asked, screen)
}

fn framed(message: &serde_json::Value) -> Vec<u8> {
    let message = message.to_string();
    let length = u32::try_from(message.len()).expect("short");
    [&length.to_ne_bytes(), message.as_bytes()].concat()
}

/// What a browser's extension is told for `asks`, with a daemon that
/// `answers`, and what was seen.
fn browser_host(
    asks: &[serde_json::Value],
    answers: impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
) -> (Vec<serde_json::Value>, FakeScreen) {
    let server = MockServer::start(move |line, body| answers(line, body));
    let url = server.url();
    let connect = move || {
        Ok(ApiClient::new(ClientConfig {
            base_url: url.clone(),
            api_key: "key".to_string(),
        }))
    };
    let (from, mut browser) = std::io::pipe().expect("pipe");
    let (told, mut to) = std::io::pipe().expect("pipe");
    let host = std::thread::spawn(move || {
        let mut screen = FakeScreen::default();
        rust_connect::cli::browser::host(connect, from, &mut to, &mut screen).expect("runs");
        screen
    });
    for ask in asks {
        browser.write_all(&framed(ask)).expect("asked");
    }
    let mut told = std::io::BufReader::new(told);
    let mut heard = Vec::new();
    let mut browser = Some(browser);
    loop {
        let mut length = [0; 4];
        if told.read_exact(&mut length).is_err() {
            break;
        }
        let mut message = vec![0; u32::from_ne_bytes(length) as usize];
        told.read_exact(&mut message).expect("whole");
        let message: serde_json::Value = serde_json::from_slice(&message).expect("json");
        // The extension asks again when it hears that there is a daemon.
        // Closed once it has said which devices there are, or that there
        // are none to ask.
        if let Some(to) = browser.as_mut().filter(|_| message["data"] == true) {
            to.write_all(&framed(&serde_json::json!({ "type": "devices" })))
                .expect("asked");
        } else {
            browser.take();
        }
        heard.push(message);
    }
    (heard, host.join().expect("ends"))
}

#[test]
fn test_a_browser_is_told_of_the_devices_there_are() {
    let mut away = available("away", "Away", "phone");
    away["state"] = "disconnected".into();
    let devices = serde_json::json!([
        available("pixel", "Pixel 8", "phone"),
        available("desk", "Desk", "desktop"),
        away,
        available("deaf", "Deaf", "tv"),
        available("gone", "Gone since", "phone"),
    ]);
    let (heard, _) = browser_host(
        &[serde_json::json!({ "type": "devices" })],
        move |line, _| {
            // Only a device's own answer has what it takes.
            let takes: &[&str] = match line.split([' ', '/']).nth(5) {
                Some("pixel") => &["kdeconnect.share.request", "kdeconnect.sms.request"],
                Some("desk") => &["kdeconnect.share.request"],
                Some("deaf") => &[],
                Some("gone") => return (404, String::new()),
                _ => {
                    let list = serde_json::json!({ "total": 4, "devices": devices.clone() });
                    return (200, envelope(list));
                }
            };
            let all = devices.as_array().expect("list").iter();
            let mut device = all
                .clone()
                .find(|d| line.contains(d["id"].as_str().expect("id")));
            let mut device = device.take().expect("one of them").clone();
            device["incoming_capabilities"] = serde_json::json!(takes);
            (200, envelope(device))
        },
    );
    assert_eq!(
        heard[0],
        serde_json::json!({ "type": "connected", "data": true })
    );
    let expected = serde_json::json!({ "type": "devices", "data": [
        { "id": "pixel", "name": "Pixel 8", "type": "phone", "share": true, "telephony": true },
        { "id": "desk", "name": "Desk", "type": "desktop", "share": true, "telephony": false },
    ]});
    assert_eq!(heard[1], expected);
    // One "connected" only, or the two would ask and answer for ever.
    assert!(heard[2..].iter().all(|more| *more == expected), "{heard:?}");

    let (heard, _) = browser_host(&[], |_, _| (500, String::new()));
    assert_eq!(
        heard[0],
        serde_json::json!({ "type": "connected", "data": false })
    );
}

#[test]
fn test_a_browser_sends_links_and_starts_messages() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let share = |device: &str, url: &str, action: &str| {
        serde_json::json!({ "type": "share",
            "data": { "device": device, "url": url, "action": action } })
    };
    let asks = [
        share("pixel", "https://a.example/?b=1&c", "share"),
        share("pixel", "https://a.example/?b=1&c", "telephony"),
        share("pixel", "/etc/passwd", "share"),
        share("pixel", "/etc/a:b", "share"),
        serde_json::json!({ "type": "share" }),
    ];
    let (_, screen) = browser_host(&asks, move |line, body| {
        let line = line.trim_end_matches(" HTTP/1.1");
        if line.starts_with("GET /api/v1/devices?") {
            let devices = [available("pixel", "Pixel 8", "phone")];
            return (
                200,
                envelope(serde_json::json!({ "total": 1, "devices": devices })),
            );
        }
        if line.starts_with("POST") {
            let mut seen = seen.lock().expect("lock");
            seen.push(format!("{line} {body}"));
        }
        (
            200,
            envelope(serde_json::json!({ "url": "http://page/#x" })),
        )
    });
    let asked = asked.lock().expect("lock").clone();
    assert_eq!(
        asked,
        [
            r#"POST /api/v1/devices/pixel/share/url {"url":"https://a.example/?b=1&c"}"#,
            r#"POST /api/v1/page {"place":"write=pixel//https%3A%2F%2Fa.example%2F%3Fb%3D1%26c"}"#,
        ]
    );
    let told = [(
        "Sent to Pixel 8".to_string(),
        "https://a.example/?b=1&c".to_string(),
    )];
    assert_eq!(screen.told, told);
    assert_eq!(screen.opened, ["http://page/#x"]);
}

fn available(id: &str, name: &str, kind: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "name": name, "device_type": kind, "state": "connected",
        "paired_at": "2026-07-30T12:34:56Z" })
}

fn phone_and_desk() -> serde_json::Value {
    let mut away = available("away", "Tablet", "tablet");
    away["state"] = "disconnected".into();
    let mut new = available("new", "New", "phone");
    new["paired_at"] = serde_json::Value::Null;
    let phone = available("pixel", "Pixel 8", "phone");
    serde_json::json!([phone, available("desk", "Desk", "desktop"), away, new])
}

#[test]
fn test_open_starts_the_page_signed_in() {
    for nothing in [&[][..], &["kdeconnect:/"]] {
        let (done, asked, screen) = open_with(serde_json::json!([]), nothing, None, None);
        done.expect("opens");
        assert_eq!(asked, [r#"POST /api/v1/page {"place":""}"#]);
        assert_eq!(screen.opened, ["http://page/#x"]);
        assert!(screen.told.is_empty() && screen.started == 0);
    }
}

#[test]
fn test_open_sends_to_the_only_device_or_the_one_chosen() {
    let link = "https://example.org/a";
    let sent = |id: &str| {
        vec![format!(
            r#"POST /api/v1/devices/{id}/share/url {{"url":"{link}"}}"#
        )]
    };
    let only = serde_json::json!([available("pixel", "Pixel 8", "phone")]);
    let (done, asked, screen) = open_with(only, &[link], None, None);
    done.expect("sent");
    assert_eq!(asked, sent("pixel"));
    assert!(screen.asked.is_empty());
    assert_eq!(
        screen.told,
        [("Sent to Pixel 8".to_string(), link.to_string())]
    );

    let (done, asked, screen) = open_with(phone_and_desk(), &[link], None, Some(1));
    done.expect("sent");
    assert_eq!(asked, sent("desk"));
    let names = vec!["Pixel 8".to_string(), "Desk".to_string()];
    assert_eq!(screen.asked, [(format!("Send {link} to"), names)]);

    let (done, asked, screen) = open_with(phone_and_desk(), &[link], None, None);
    done.expect("closed is an answer");
    assert!(asked.is_empty() && screen.told.is_empty());

    let (done, asked, screen) = open_with(phone_and_desk(), &[link], Some("Desk"), None);
    done.expect("sent");
    assert_eq!(asked, sent("desk"));
    assert!(screen.asked.is_empty());
    // Only a phone calls.
    let (done, asked, _) = open_with(phone_and_desk(), &["tel:+1555"], None, None);
    done.expect("sent");
    assert_eq!(
        asked,
        [r#"POST /api/v1/devices/pixel/share/url {"url":"tel:+1555"}"#]
    );
}

#[test]
fn test_open_says_why_it_sent_nothing() {
    let none = serde_json::json!([]);
    for (devices, item, device, why) in [
        (none, "tel:1", None, "no device is connected"),
        (
            phone_and_desk(),
            "tel:1",
            Some("Tablet"),
            "Tablet is not connected",
        ),
        (
            phone_and_desk(),
            "/no/such",
            Some("Desk"),
            "cannot read /no/such",
        ),
    ] {
        let (done, asked, screen) = open_with(devices, &[item], device, None);
        done.expect_err(why);
        assert!(asked.is_empty(), "{asked:?}");
        let [(_, told)] = &screen.told[..] else {
            panic!("told {:?}", screen.told);
        };
        assert!(told.starts_with(why), "{told}");
    }
}

#[test]
fn test_open_begins_a_message_and_shows_a_devices_files() {
    let sms = "sms:+1555?body=on%20my%20way";
    let (done, asked, _) = open_with(phone_and_desk(), &[sms], None, None);
    done.expect("opens");
    assert_eq!(
        asked,
        [r#"POST /api/v1/page {"place":"write=pixel/%2B1555/on%20my%20way"}"#]
    );
    let folder = "kdeconnect://pixel/DCIM/My%20pictures";
    let (done, asked, screen) = open_with(phone_and_desk(), &[folder], None, None);
    done.expect("opens");
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("/devices/pixel/"), "{asked:?}");
    assert_eq!(screen.opened, ["/mnt/phone/DCIM/My pictures"]);
}

#[test]
fn test_open_starts_the_daemon_where_there_is_none() {
    let mut screen = FakeScreen::default();
    let connect = || Err(CliError::Unreachable("refused".to_string()));
    let done = rust_connect::cli::open::open(&connect, &[], None, &mut screen, &mut Vec::new());
    done.expect_err("it could not be started");
    assert_eq!(screen.started, 1);
    assert_eq!(screen.told[0].1, "Rust Connect is not running.");
}
