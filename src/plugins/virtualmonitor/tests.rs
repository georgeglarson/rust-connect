#![allow(clippy::unwrap_used)]
use super::server::Ready;
use super::*;
use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
use crate::plugins::desktop_popup::registry_with;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::mpsc;

type Serve = (String, u16, String);

/// A desktop with one monitor program that does what the test says.
struct Fake {
    has_server: bool,
    opens: Vec<&'static str>,
    taken: Vec<u16>,
    ends: Mutex<VecDeque<Ended>>,
    tells: mpsc::UnboundedSender<String>,
    served: mpsc::UnboundedSender<Serve>,
    screens: Vec<Screen>,
}

struct Seen {
    opened: mpsc::UnboundedReceiver<String>,
    served: mpsc::UnboundedReceiver<Serve>,
}

fn fake() -> (Fake, Seen) {
    let (tells, opened) = mpsc::unbounded_channel();
    let (serves, served) = mpsc::unbounded_channel();
    let mut one = Screen::plain(0, 0, 1280, 720);
    one.pixels = (1920, 1080);
    let fake = Fake {
        has_server: true,
        opens: vec!["rdp"],
        taken: vec![5901],
        ends: Mutex::default(),
        tells,
        served: serves,
        screens: vec![one, Screen::plain(1280, 0, 10, 10)],
    };
    (fake, Seen { opened, served })
}

#[async_trait::async_trait]
impl Desktop for Fake {
    fn has_server(&self) -> bool {
        self.has_server
    }

    async fn opens(&self, scheme: &str) -> bool {
        self.opens.contains(&scheme)
    }

    async fn open(&self, url: &str) -> bool {
        self.tells.send(url.to_string()).is_ok()
    }

    fn screens(&self) -> std::io::Result<Vec<Screen>> {
        Ok(self.screens.clone())
    }

    fn is_taken(&self, port: u16) -> bool {
        self.taken.contains(&port)
    }

    async fn serve(
        &self,
        screen: &str,
        port: u16,
        password: &str,
        ready: Ready<'_>,
        stop: &CancellationToken,
    ) -> Ended {
        let _ = self.served.send((screen.into(), port, password.into()));
        let next = self.ends.lock().unwrap().pop_front();
        if let Some(ended) = next {
            return ended;
        }
        if !ready.await {
            return Ended::Failed {
                crashed: false,
                why: "untold".to_string(),
            };
        }
        stop.cancelled().await;
        Ended::Stopped
    }
}

fn about(body: Value) -> Packet {
    Packet::new(ABOUT.to_string(), body)
}

/// As a computer with KRDC tells it.
fn can_show() -> Packet {
    about(json!({
        "resolutions": [{ "resolution": "2560x1440", "scale": 1.25 }],
        "supports_rdp": true,
        "supports_virt_mon": false,
    }))
}

fn request(body: Value) -> Packet {
    Packet::new(REQUEST.to_string(), body)
}

/// The next packet the device gets.
async fn next(wire: &ConnectionManager, packet_type: &str) -> Value {
    let us = OUR_ID.to_string();
    let got = tokio::time::timeout(Duration::from_secs(10), wire.recv_packet(&us)).await;
    let got = got.expect("a packet").unwrap();
    assert_eq!(got.packet_type, packet_type);
    got.body
}

async fn until(is: impl Fn() -> bool) {
    while !is() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_device_becomes_a_monitor_and_stops_being_one() {
    let (state, _dirs) = test_state();
    let (wire, ..) = connect_paired_peer(&state).await;
    let (desktop, mut seen) = fake();
    let plugin = VirtualMonitorPlugin::new()
        .with_connection_manager(state.connection_manager.clone())
        .with_events(state.plugin_events.clone());
    let mut events = state.plugin_events.subscribe();
    plugin.use_desktop(Arc::new(desktop));

    // Nothing is known of it yet.
    let why = plugin.start(PEER_ID).unwrap_err();
    assert!(why.contains("KRDC") && !why.contains("KRDP"), "{why}");
    assert_eq!(plugin.status(PEER_ID).last_error, Some(why));

    plugin.handle_packet(PEER_ID, can_show()).await.unwrap();
    plugin.start(PEER_ID).unwrap();
    let status = plugin.status(PEER_ID);
    assert!(status.active && status.available && status.last_error.is_none());
    let (screen, port, password) = seen.served.recv().await.unwrap();
    assert_eq!((screen.as_str(), port), ("2560x1440@1.25", 5902));
    let asked = next(&wire, REQUEST).await;
    assert_eq!(asked["protocol"], "rdp");
    assert_eq!(asked["username"], "user");
    assert_eq!(asked["port"], "5902");
    assert_eq!(asked["password"], password.as_str());
    assert_eq!(password.len(), 20);

    plugin.stop(PEER_ID);
    assert!(!plugin.status(PEER_ID).active);
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let PluginEvent::VirtualMonitorUpdate { active, .. } = event {
            told.push(active);
        }
    }
    assert_eq!(told, [false, true, false]);

    // It went away.
    plugin.start(PEER_ID).unwrap();
    plugin.on_disconnected(PEER_ID).await;
    assert_eq!(
        plugin.status(PEER_ID),
        MonitorStatus {
            available: true,
            ..MonitorStatus::default()
        }
    );
}

#[tokio::test]
async fn it_tries_again_after_a_crash_and_says_why_it_gave_up() {
    let (mut desktop, mut seen) = fake();
    let failed = |crashed, why: &str| Ended::Failed {
        crashed,
        why: why.to_string(),
    };
    desktop.ends = Mutex::new([failed(true, "a"), failed(false, "no screen")].into());
    let plugin = VirtualMonitorPlugin::new();
    plugin.popups.enable(registry_with("d", "Desk").await);
    plugin.use_desktop(Arc::new(desktop));
    plugin.handle_packet("d", can_show()).await.unwrap();
    plugin.start("d").unwrap();
    until(|| !plugin.popups.shown.lock().unwrap().is_empty()).await;
    let passwords = [seen.served.recv().await, seen.served.recv().await].map(|s| s.unwrap().2);
    assert_ne!(passwords[0], passwords[1]);
    assert!(seen.served.try_recv().is_err());
    let status = plugin.status("d");
    assert_eq!(
        (status.active, status.last_error.as_deref()),
        (false, Some("no screen"))
    );
    let shown = plugin.popups.shown.lock().unwrap().clone();
    assert_eq!(
        shown,
        [("Desk is not a monitor".to_string(), "no screen".to_string())]
    );
}

#[tokio::test]
async fn it_gives_up_on_one_that_always_crashes() {
    let (mut desktop, mut seen) = fake();
    let crash = Ended::Failed {
        crashed: true,
        why: "crash".to_string(),
    };
    desktop.ends = Mutex::new(vec![crash; 9].into());
    let plugin = VirtualMonitorPlugin::new();
    plugin.use_desktop(Arc::new(desktop));
    plugin.handle_packet("d", can_show()).await.unwrap();
    plugin.start("d").unwrap();
    until(|| !plugin.status("d").active).await;
    let mut times = 0;
    while seen.served.try_recv().is_ok() {
        times += 1;
    }
    assert_eq!(times, TRIES);
}

#[tokio::test]
async fn a_device_that_could_not_show_it_ends_it() {
    let (desktop, _seen) = fake();
    let plugin = VirtualMonitorPlugin::new();
    plugin.use_desktop(Arc::new(desktop));
    plugin.handle_packet("d", can_show()).await.unwrap();
    for (failed, why) in [
        (json!(0), "The device could not show it."),
        (json!("No program."), "No program."),
    ] {
        plugin.start("d").unwrap();
        let failed = about(json!({ "failed": failed }));
        plugin.handle_packet("d", failed).await.unwrap();
        let status = plugin.status("d");
        assert_eq!(
            (status.active, status.last_error.as_deref()),
            (false, Some(why))
        );
    }
    // And what it can do is still known.
    plugin.start("d").unwrap();
}

#[tokio::test]
async fn it_says_what_it_can_do_when_it_connects() {
    let (state, _dirs) = test_state();
    let (wire, ..) = connect_paired_peer(&state).await;
    let (desktop, _seen) = fake();
    let plugin =
        VirtualMonitorPlugin::new().with_connection_manager(state.connection_manager.clone());
    assert!(plugin.on_connected(PEER_ID).is_empty());
    plugin.use_desktop(Arc::new(desktop));
    plugin.on_connected(PEER_ID);
    let said = next(&wire, ABOUT).await;
    let expected = json!({
        "resolutions": [{ "resolution": "1920x1080", "scale": 1.5 }],
        "supports_rdp": true,
        "supports_virt_mon": true,
    });
    assert_eq!(said, expected);
}

#[tokio::test]
async fn a_monitor_of_a_device_is_opened_at_its_address() {
    let (state, _dirs) = test_state();
    let _wire = connect_paired_peer(&state).await;
    let (desktop, mut seen) = fake();
    let plugin =
        VirtualMonitorPlugin::new().with_connection_manager(state.connection_manager.clone());
    plugin.popups.enable(registry_with(PEER_ID, "Desk").await);
    plugin.use_desktop(Arc::new(desktop));
    for port in [json!("5907"), json!(5907)] {
        let body =
            json!({ "protocol": "rdp", "username": "a b", "password": "p@/:", "port": port });
        let reply = plugin.handle_packet(PEER_ID, request(body)).await.unwrap();
        assert!(reply.is_none());
        let opened = seen.opened.recv().await.unwrap();
        assert_eq!(opened, "rdp://a%20b:p%40%2F%3A@127.0.0.1:5907");
    }
    // The rest has defaults.
    let body = json!({ "password": "p" });
    plugin.handle_packet(PEER_ID, request(body)).await.unwrap();
    assert_eq!(
        seen.opened.recv().await.unwrap(),
        "rdp://user:p@127.0.0.1:5901"
    );

    for refused in [
        json!({}),
        json!({ "password": "p", "protocol": "file" }),
        json!({ "password": "p", "port": 0 }),
        json!({ "password": "p", "port": "x" }),
        json!({ "password": 7 }),
    ] {
        let answer = plugin
            .handle_packet(PEER_ID, request(refused.clone()))
            .await;
        assert!(answer.is_err(), "{refused}");
    }
    let body = json!({ "password": "p", "protocol": "vnc" });
    let reply = plugin.handle_packet(PEER_ID, request(body)).await.unwrap();
    let reply = reply.unwrap().remove(0).body;
    assert_eq!(reply["failed"], "It has no program for remote desktops.");
    assert_eq!(reply["supports_rdp"], true);
    assert!(seen.opened.try_recv().is_err());
    let shown = plugin.popups.shown.lock().unwrap().clone();
    assert_eq!(shown[0].0, "Desk wants to use this screen");
}

#[test]
fn only_a_sensible_screen_is_passed_on() {
    for (said, is) in [
        (
            json!([{ "resolution": "1920x1080", "scale": 1 }]),
            Some("1920x1080@1"),
        ),
        (json!([{ "resolution": "1920x1080" }]), Some("1920x1080@1")),
        (json!([{ "resolution": "--help", "scale": 1 }]), None),
        (json!([{ "resolution": "0x1080", "scale": 1 }]), None),
        (json!([{ "resolution": "+1x99999", "scale": 1 }]), None),
        (json!([{ "resolution": "+1x9", "scale": 1 }]), None),
        (json!([{ "resolution": "1920x1080", "scale": 99 }]), None),
        (json!([]), None),
    ] {
        assert_eq!(screen(&said).as_deref(), is, "{said}");
    }
}

#[tokio::test]
async fn no_monitor_is_left_behind() {
    let (desktop, mut seen) = fake();
    let plugin = VirtualMonitorPlugin::new();
    plugin.use_desktop(Arc::new(desktop));
    plugin.handle_packet("d", can_show()).await.unwrap();
    let session = || plugin.peers()["d"].session.clone().unwrap().0;

    // Asked twice at once.
    plugin.begin("d").unwrap();
    let first = session();
    plugin.begin("d").unwrap();
    assert!(first.is_cancelled() && !session().is_cancelled());

    // The plugin is turned off for the device, and on again.
    let second = session();
    plugin.forget("d").await;
    assert!(second.is_cancelled() && !plugin.status("d").active);
    plugin.start("d").unwrap();
    assert!(seen.served.recv().await.is_some());
}

/// An upstream wire fixture: type and body.
fn upstream(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/upstream-wire")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The keys of a JSON object.
fn keys(body: &Value) -> std::collections::BTreeSet<String> {
    body.as_object().unwrap().keys().cloned().collect()
}

/// The about another computer sends says it can show a monitor; the one
/// this sends for a desktop with one 1920x1080 screen has the same keys.
#[tokio::test]
async fn the_about_it_hears_and_the_about_it_sends_have_the_same_keys() {
    let wire = upstream("virtualmonitor/about.json");
    let (state, _dirs) = test_state();
    let _peer = connect_paired_peer(&state).await;
    let (desktop, mut seen) = fake();
    let plugin = VirtualMonitorPlugin::new()
        .with_connection_manager(state.connection_manager.clone())
        .with_events(state.plugin_events.clone());
    plugin.use_desktop(Arc::new(desktop));

    plugin
        .handle_packet(PEER_ID, about(wire["body"].clone()))
        .await
        .unwrap();
    plugin.start(PEER_ID).unwrap();
    let status = plugin.status(PEER_ID);
    assert!(
        status.active && status.available && status.last_error.is_none(),
        "{status:?}"
    );
    plugin.stop(PEER_ID);
    assert!(seen.served.recv().await.is_some());

    let (mut one, _seen) = fake();
    one.screens = vec![Screen::plain(0, 0, 1920, 1080)];
    let sent = VirtualMonitorPlugin::about(Arc::new(one)).await;
    assert_eq!(sent.packet_type, wire["type"]);
    assert_eq!(keys(&sent.body), keys(&wire["body"]));
    assert_eq!(
        keys(&sent.body["resolutions"][0]),
        keys(&wire["body"]["resolutions"][0])
    );
}

/// The request another computer sends opens the viewer of this desktop at
/// that port, user and password; the one this sends has the same keys.
#[tokio::test]
async fn the_request_it_hears_and_the_request_it_sends_have_the_same_keys() {
    let wire = upstream("virtualmonitor/request.json");
    let (state, _dirs) = test_state();
    let (peer, ..) = connect_paired_peer(&state).await;
    let (desktop, mut seen) = fake();
    let plugin = VirtualMonitorPlugin::new()
        .with_connection_manager(state.connection_manager.clone())
        .with_events(state.plugin_events.clone());
    plugin.use_desktop(Arc::new(desktop));

    plugin
        .handle_packet(PEER_ID, request(wire["body"].clone()))
        .await
        .unwrap();
    assert_eq!(
        seen.opened.recv().await.unwrap(),
        "rdp://user:secret@127.0.0.1:47010"
    );

    assert!(plugin.request(PEER_ID, 47010, "secret").await);
    let sent = next(&peer, REQUEST).await;
    assert_eq!(sent, wire["body"], "the port is text");
}

/// The number 0 of a failure is heard while nothing runs: nothing panics.
#[tokio::test]
async fn a_failed_it_hears_stops_nothing_that_runs() {
    let wire = upstream("virtualmonitor/failed.json");
    let (desktop, _seen) = fake();
    let plugin = VirtualMonitorPlugin::new();
    plugin.use_desktop(Arc::new(desktop));
    plugin
        .handle_packet(PEER_ID, about(wire["body"].clone()))
        .await
        .unwrap();
    assert!(!plugin.status(PEER_ID).active);
}
