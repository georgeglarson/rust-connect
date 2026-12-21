//! A player that comes while the players already there are being read is
//! found too.
//!
//! The private `dbus-daemon` is set as the session bus of the whole process,
//! so this file has one test only. It passes without `dbus-daemon` on PATH.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rust_connect::plugins::mpris::zbus_backend::ZbusMprisBackend;
use rust_connect::plugins::mpris::{MprisBackend, MprisBackendEvent};
use tokio::sync::OnceCell;

const PATH: &str = "/org/mpris/MediaPlayer2";

/// The first player. Asked for its name, it starts the second one, so that
/// one comes while the first is being read.
struct Early {
    late: OnceCell<zbus::Connection>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Early {
    #[zbus(property)]
    async fn identity(&self) -> String {
        self.late.get_or_init(late).await;
        "Early".into()
    }
}

struct Late;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Late {
    #[zbus(property)]
    async fn identity(&self) -> &str {
        "Late"
    }
}

/// Neither tells more than that it is there.
struct Player;

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    async fn playback_status(&self) -> &str {
        "Playing"
    }
}

async fn late() -> zbus::Connection {
    zbus::connection::Builder::session()
        .serve_at(PATH, Late)
        .serve_at(PATH, Player)
        .name("org.mpris.MediaPlayer2.late")
        .build()
        .await
        .expect("the late player")
}

struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_player_that_comes_during_the_first_look_is_found() {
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

    let early = Early {
        late: OnceCell::new(),
    };
    let _early = zbus::connection::Builder::session()
        .serve_at(PATH, early)
        .serve_at(PATH, Player)
        .name("org.mpris.MediaPlayer2.early")
        .build()
        .await
        .expect("the early player");

    let backend = ZbusMprisBackend::connect().await.expect("the backend");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    backend.start_watching(tx).expect("watching");
    let mut found = Vec::new();
    let both = async {
        while found.len() < 2 {
            if let MprisBackendEvent::PlayerAdded(state) = rx.recv().await.expect("there") {
                found.push(state.name);
            }
        }
    };
    // Bounds only the failure: a player not found is never told of.
    let _ = tokio::time::timeout(Duration::from_secs(10), both).await;
    found.sort();
    assert_eq!(found, ["Early", "Late"]);
}
