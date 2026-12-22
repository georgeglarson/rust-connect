//! Other programs coming and going on the session bus while the service
//! reads the players there do not stop it finding them.
//!
//! The private `dbus-daemon` is set as the session bus of the whole process,
//! so this file has one test only. It passes without `dbus-daemon` on PATH.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rust_connect::plugins::mpris::zbus_backend::ZbusMprisBackend;
use rust_connect::plugins::mpris::{MprisBackend, MprisBackendEvent};

/// More than zbus queues for one signal rule (64).
const FLOOD: usize = 200;
const PATH: &str = "/org/mpris/MediaPlayer2";

/// The player. Asked for its name, it first takes many other names on the
/// bus, so the service hears of each while it waits for the answer.
struct Busy;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Busy {
    #[zbus(property)]
    async fn identity(&self) -> String {
        let other = zbus::connection::Builder::session()
            .build()
            .await
            .expect("another program");
        for n in 0..FLOOD {
            other
                .request_name(format!("org.example.other.n{n}"))
                .await
                .expect("a name");
        }
        "Busy".into()
    }
}

/// Tells no more than that it is there.
struct Player;

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    async fn playback_status(&self) -> &str {
        "Playing"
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
async fn other_programs_on_the_bus_do_not_stop_the_first_look() {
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

    let _busy = zbus::connection::Builder::session()
        .serve_at(PATH, Busy)
        .serve_at(PATH, Player)
        .name("org.mpris.MediaPlayer2.busy")
        .build()
        .await
        .expect("the player");

    let backend = ZbusMprisBackend::connect().await.expect("the backend");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    backend.start_watching(tx).expect("watching");
    let found = async {
        loop {
            if let MprisBackendEvent::PlayerAdded(state) = rx.recv().await.expect("there") {
                return state.name;
            }
        }
    };
    // Bounds only the failure: a stuck look never tells of the player.
    let found = tokio::time::timeout(Duration::from_secs(10), found).await;
    assert_eq!(found.ok().as_deref(), Some("Busy"));
}
