//! X11 clipboard backend integration test (Task 1.6 Backend C, vk #1010):
//! proves `X11Clipboard` reaches a real X11 CLIPBOARD selection in both
//! directions — write via the backend, read back via an independent xclip
//! call; and the reverse, an independent xclip write that the backend's
//! watcher picks up.
//!
//! Spawns a private Xvfb and sets DISPLAY for the WHOLE PROCESS via
//! `std::env::set_var` before any X11 connection exists (edition 2021, so
//! `set_var` is safe). That is why this file is its own test process and
//! MUST stay the only `#[tokio::test]` here — mirrors
//! tests/mpris_bus_recovery.rs's rationale for `DBUS_SESSION_BUS_ADDRESS`.
//!
//! Skips cleanly (passes) when Xvfb or xclip is not on PATH.

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rust_connect::plugins::clipboard::{ClipboardBackend, Content, X11Clipboard};

/// Kills the Xvfb child on drop, even if the test panics partway through.
struct XvfbGuard(Option<Child>);

impl Drop for XvfbGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Start Xvfb on a display it picks itself: `-displayfd 1` has it choose
/// a free display (one whose socket and lock it can create) and write the
/// number to stdout once it accepts connections. Reading that line is the
/// readiness wait, so no display number is guessed and no socket path is
/// polled. (A guessed number collided with stale sockets and locks left by
/// earlier runs; this test deletes neither.)
fn start_xvfb() -> (XvfbGuard, String) {
    use std::io::BufRead;
    let mut child = Command::new("Xvfb")
        .args(["-displayfd", "1", "-screen", "0", "1024x768x24"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn Xvfb");
    let stdout = child.stdout.take().expect("Xvfb stdout piped");
    let guard = XvfbGuard(Some(child));
    let mut line = String::new();
    std::io::BufReader::new(stdout)
        .read_line(&mut line)
        .expect("read Xvfb's display number");
    let display_num: u32 = line
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("Xvfb exited without a display (wrote {line:?})"));
    (guard, format!(":{display_num}"))
}

/// Independent read, NOT going through the backend under test — this is
/// the oracle the write direction is checked against.
fn xclip_read(target: &str) -> Option<String> {
    let out = Command::new("xclip")
        .args(["-o", "-selection", "clipboard", "-t", target])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("spawn xclip read");
    if !out.status.success() {
        return None;
    }
    let content = String::from_utf8_lossy(&out.stdout).into_owned();
    if content.is_empty() {
        None
    } else {
        Some(content)
    }
}

/// Independent write, NOT going through the backend under test — this
/// drives the reverse direction (external change, backend's watcher picks
/// it up).
fn xclip_write(target: &str, content: &[u8]) {
    let mut child = Command::new("xclip")
        .args(["-i", "-selection", "clipboard", "-t", target])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xclip write");
    child
        .stdin
        .take()
        .expect("xclip stdin piped")
        .write_all(content)
        .expect("write to xclip");
    let status = child.wait().expect("wait on xclip write");
    assert!(status.success(), "xclip write failed: {status}");
}

#[tokio::test]
async fn x11_backend_roundtrips_with_independent_xclip() {
    if Command::new("Xvfb").arg("-help").output().is_err()
        || Command::new("xclip").arg("-version").output().is_err()
    {
        eprintln!("Xvfb or xclip not on PATH — skipping");
        return;
    }

    let (xvfb, display) = start_xvfb();

    // SAFETY: process-wide env mutation, done once, before any X11
    // connection exists anywhere in this process. This file is
    // deliberately the only #[tokio::test] here (see module doc) so
    // nothing else in the process races this var.
    std::env::set_var("DISPLAY", &display);

    let backend =
        X11Clipboard::detect().expect("X11Clipboard::detect must succeed with DISPLAY + xclip");
    assert_eq!(backend.name(), "x11-xclip");

    // 1. Write via the backend; read back via an independent xclip call.
    backend
        .set("hello from rust-connect")
        .expect("backend set must succeed");
    let observed = tokio::task::spawn_blocking(|| xclip_read("UTF8_STRING"))
        .await
        .expect("join xclip_read");
    assert_eq!(observed.as_deref(), Some("hello from rust-connect"));

    // 2. The reverse: an independent xclip write, the backend's watcher
    // (poll fallback here — no clipnotify on this host) picks it up.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    backend.spawn_watcher(tx).expect("spawn_watcher");

    tokio::task::spawn_blocking(|| xclip_write("UTF8_STRING", b"set externally"))
        .await
        .expect("join xclip_write");

    // The poll watcher's first tick pushes whatever the clipboard already
    // holds ("hello from rust-connect" from step 1, if it beats the
    // xclip_write above) — drain until the expected value arrives instead
    // of asserting on the first message (PR #11 review: the first-recv
    // assert was a timing-dependent flake).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let received = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("watcher must observe the external change within 5s")
            .expect("watcher channel must not close");
        assert!(!received.secret, "xclip marks nothing as secret");
        let received = received.content.text().expect("text").to_string();
        if received == "set externally" {
            break;
        }
        assert_eq!(
            received, "hello from rust-connect",
            "watcher emitted content nothing in this test ever set"
        );
    }

    // 3. A picture that another program copied.
    let png = b"\x89PNG\r\n\x1a\n\0not text".to_vec();
    let copied = png.clone();
    tokio::task::spawn_blocking(move || xclip_write("image/png", &copied))
        .await
        .expect("join xclip_write");
    let received = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("the picture is seen")
        .expect("watcher channel must not close");
    match received.content {
        Content::Picture(picture) => {
            assert_eq!(picture.extension, "png");
            assert_eq!(*picture.bytes, *png);
        }
        other => panic!("not a picture: {other:?}"),
    }

    // 4. A file, as a file manager takes it, and back.
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a report.txt");
    std::fs::write(&file, "x").expect("write");
    backend.set_file(&file).expect("backend set_file");
    let list = tokio::task::spawn_blocking(|| xclip_read("text/uri-list"))
        .await
        .expect("join xclip_read")
        .expect("a file list");
    let path = file.to_str().expect("utf8").replace(' ', "%20");
    assert_eq!(list.trim_end(), format!("file://{path}"));
    let received = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("the file is seen")
        .expect("watcher channel must not close");
    assert!(
        matches!(&received.content, Content::File(seen) if *seen == file),
        "{received:?}"
    );

    drop(xvfb);
}
