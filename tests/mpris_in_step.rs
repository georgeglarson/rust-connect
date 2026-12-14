//! What the backend says of a player after a change is how the player is now,
//! not how it was one change earlier.
//!
//! The private `dbus-daemon` is set as the session bus of the whole process,
//! so this file has one test only. It passes without `dbus-daemon` on PATH.

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use rust_connect::plugins::mpris::zbus_backend::ZbusMprisBackend;
use rust_connect::plugins::mpris::{MprisBackend, MprisBackendEvent};
use zbus::wire::OwnedVariant;

const NAME: &str = "org.mpris.MediaPlayer2.instep";
const PATH: &str = "/org/mpris/MediaPlayer2";

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    async fn identity(&self) -> &str {
        "In Step"
    }
}

struct Player {
    status: Mutex<String>,
    position: Mutex<i64>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    async fn playback_status(&self) -> String {
        self.status.lock().expect("status").clone()
    }
    #[zbus(property)]
    async fn metadata(&self) -> HashMap<String, OwnedVariant> {
        HashMap::new()
    }
    /// A player does not tell when this changes: it does all the time.
    #[zbus(property(emits_changed_signal = "false"))]
    async fn position(&self) -> i64 {
        *self.position.lock().expect("position")
    }
    #[zbus(property)]
    async fn volume(&self) -> f64 {
        0.5
    }
    #[zbus(property)]
    async fn can_seek(&self) -> bool {
        true
    }
}

struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_is_told_as_it_is_now() {
    let dir = tempfile::tempdir().expect("a folder");
    let socket = dir.path().join("bus");
    let Ok(bus) = Command::new("dbus-daemon")
        .args(["--session", "--nofork"])
        .arg(format!("--address=unix:path={}", socket.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        eprintln!("no dbus-daemon: skipping");
        return;
    };
    let _bus = Bus(bus);
    for _ in 0..200 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    std::env::set_var(
        "DBUS_SESSION_BUS_ADDRESS",
        format!("unix:path={}", socket.display()),
    );

    let server = zbus::Connection::session().await.expect("the bus");
    let objects = server.object_server();
    objects.at(PATH, Root).await.expect("the root");
    let player = Player {
        status: Mutex::new("Playing".into()),
        position: Mutex::new(0),
    };
    objects.at(PATH, player).await.expect("the player");
    server.request_name(NAME).await.expect("the name");

    let backend = ZbusMprisBackend::connect().await.expect("the backend");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    backend.start_watching(tx).expect("watching");
    // The player is found, and its listener is up once a change comes through.
    let iface = objects
        .interface::<_, Player>(PATH)
        .await
        .expect("the interface");
    let mut up = false;
    for _ in 0..200 {
        let player = iface.get().await;
        player
            .can_seek_changed(iface.signal_emitter())
            .await
            .expect("told");
        drop(player);
        tokio::time::sleep(Duration::from_millis(25)).await;
        while let Ok(event) = rx.try_recv() {
            up |= matches!(event, MprisBackendEvent::PropertiesChanged { .. });
        }
        if up {
            break;
        }
    }
    assert!(up, "the backend never told of a change");
    tokio::time::sleep(Duration::from_millis(200)).await;
    while rx.try_recv().is_ok() {}

    for (i, status) in [
        "Paused", "Playing", "Stopped", "Playing", "Paused", "Stopped", "Playing",
    ]
    .into_iter()
    .enumerate()
    {
        let seconds = i as i64 + 1;
        let player = iface.get().await;
        *player.position.lock().expect("position") = seconds * 1_000_000;
        *player.status.lock().expect("status") = status.into();
        player
            .playback_status_changed(iface.signal_emitter())
            .await
            .expect("told");
        drop(player);
        let told = async {
            loop {
                let event = rx.recv().await.expect("the backend is there");
                let MprisBackendEvent::PropertiesChanged { state, changed } = event else {
                    panic!("not a change: {event:?}");
                };
                // One of those from before may still come.
                if changed.playback_status.is_some() {
                    return (state, changed);
                }
            }
        };
        let told = tokio::time::timeout(Duration::from_secs(10), told).await;
        let (state, changed) = told.expect("the change is told");
        let playing = status == "Playing";
        assert_eq!(
            changed.playback_status,
            Some(playing),
            "change {i}: {status}"
        );
        assert_eq!(state.is_playing, playing, "change {i}: {status}");
        assert_eq!(state.position_ms, seconds * 1000, "change {i}: {status}");
    }
}
