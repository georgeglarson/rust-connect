#![allow(clippy::unwrap_used)]

use std::ffi::OsString;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use super::mounter::{CommandOutput, CommandRunner};
use super::*;
use crate::plugins::desktop_popup::registry_with;
use crate::protocol::ConnectionManager;

const US: &str = "browse-us-aaaaaaaaaaaaaaaaaaaaaaaa";
const PHONE: &str = "browse-phone-aaaaaaaaaaaaaaaaaaaaa";

/// Stands for sshfs and fusermount: says what `fails` holds, or works.
#[derive(Default)]
struct Programs {
    fails: Mutex<Option<&'static str>>,
    takes: Mutex<Duration>,
    ran: Mutex<Vec<Vec<OsString>>>,
}

impl CommandRunner for Programs {
    fn which(&self, name: &str) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/usr/bin/{name}")))
    }
    fn run_with_stdin(
        &self,
        _program: &Path,
        args: &[OsString],
        _stdin: Option<&str>,
    ) -> Result<CommandOutput> {
        self.ran.lock().unwrap().push(args.to_vec());
        let takes = *self.takes.lock().unwrap();
        std::thread::sleep(takes);
        let fails = *self.fails.lock().unwrap();
        Ok(CommandOutput {
            status: i32::from(fails.is_some()),
            stdout: String::new(),
            stderr: fails.unwrap_or_default().to_string(),
        })
    }
}

struct Browsed {
    plugin: SftpPlugin,
    programs: Arc<Programs>,
    popups: Arc<DesktopPopups>,
    /// What the phone gets is read here.
    phone: Arc<ConnectionManager>,
    dir: tempfile::TempDir,
    _links: tempfile::TempDir,
}

async fn phone() -> Browsed {
    let (near, phone, links) = crate::utils::test_support::live_link_pair(US, PHONE).await;
    let dir = tempfile::tempdir().unwrap();
    let programs = Arc::new(Programs::default());
    let popups = Arc::new(DesktopPopups::default());
    let devices = registry_with(PHONE, "Galaxy").await;
    popups.enable(devices.clone());
    let events = Arc::new(PluginEventBroadcaster::new(8, "test"));
    let mut plugin = SftpPlugin::with_mounter(events, dir.path().into(), programs.clone())
        .with_connection_manager(near)
        .with_devices(devices)
        .with_popups(popups.clone());
    plugin.answer_timeout = Duration::from_secs(20);
    Browsed {
        plugin,
        programs,
        popups,
        phone,
        dir,
        _links: links,
    }
}

impl Browsed {
    async fn is_asked(&self) {
        let request = self.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        assert_eq!(request.packet_type, "kdeconnect.sftp.request");
    }

    /// The next packet the phone gets is not another request.
    async fn is_not_asked(&self) {
        let links = self.plugin.connection_manager.as_ref().unwrap();
        let ping = Packet::ping();
        links.send_packet(&PHONE.to_string(), &ping).await.unwrap();
        let next = self.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        assert_eq!(next.packet_type, "kdeconnect.ping");
    }

    async fn says(&self, body: serde_json::Value) {
        let packet = Packet::new("kdeconnect.sftp".to_string(), body);
        self.plugin.handle_packet(PHONE, packet).await.unwrap();
    }

    async fn logs_in(&self) {
        self.says(serde_json::json!({
            "port": 1740, "user": "kdeconnect", "password": "secret",
            "path": "/storage/emulated/0",
            "multiPaths": ["/storage/emulated/0", "/storage/1-2"],
            "pathNames": ["Internal storage", "SD card"],
        }))
        .await;
    }
}

/// Its file server is at an address, and there is none.
#[tokio::test]
async fn the_files_of_a_device_on_bluetooth_are_not_waited_for() {
    use crate::protocol::connection::over_bluetooth::Side;
    use std::future::ready;
    let mut b = phone().await;
    let (near, _near_dir) = crate::utils::test_support::lone_end(US);
    let (far, _far_dir) = crate::utils::test_support::lone_end(PHONE);
    let (one, two) = tokio::io::duplex(1024);
    let (called, calling) = tokio::join!(
        near.greet_over_bluetooth(one, Side::Called, |_| ready(true)),
        far.greet_over_bluetooth(two, Side::Calling, |_| ready(true)),
    );
    called.unwrap();
    calling.unwrap();
    b.plugin = b.plugin.with_connection_manager(near);
    let refused = b.plugin.browse(PHONE).await.unwrap_err();
    assert!(refused.contains("Bluetooth"), "{refused}");
    // Also when it was asked on its own, as it connected.
    b.plugin.set_mount_next(PHONE, true);
    let refused = b.plugin.browse(PHONE).await.unwrap_err();
    assert!(refused.contains("Bluetooth"), "{refused}");
}

#[tokio::test]
async fn one_step_from_asking_to_the_files() {
    let b = phone().await;
    let (answer, ()) = tokio::join!(b.plugin.browse(PHONE), async {
        b.is_asked().await;
        b.logs_in().await;
    });
    assert_eq!(answer.unwrap().state, MountState::Mounted);
    let source = b.programs.ran.lock().unwrap()[0][0].clone();
    assert_eq!(
        source, "kdeconnect@127.0.0.1:/",
        "all storages are below it"
    );
    let (path, folders) = b.plugin.folders(PHONE).unwrap();
    assert_eq!(path, b.dir.path().join("devices/Galaxy"));
    let names: Vec<_> = folders.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["Internal storage", "SD card"]);
    let mount_point = b.plugin.mount_point(PHONE);
    let leads_to = std::fs::read_link(path.join("SD card")).unwrap();
    assert_eq!(leads_to, mount_point.join("storage/1-2"));

    // A second time there is nothing to ask.
    let again = b.plugin.browse(PHONE).await.unwrap();
    assert_eq!(again.state, MountState::Mounted);
    assert_eq!(b.programs.ran.lock().unwrap().len(), 1);
    b.is_not_asked().await;

    b.plugin.unmount_device(PHONE).await.unwrap();
    assert!(b.plugin.folders(PHONE).is_none());
    assert!(!path.exists());
    assert!(b.popups.shown.lock().unwrap().is_empty());
}

#[tokio::test]
async fn two_who_ask_at_once_get_the_same_mount() {
    let b = phone().await;
    let (one, two, ()) = tokio::join!(b.plugin.browse(PHONE), b.plugin.browse(PHONE), async {
        b.is_asked().await;
        // Only after both have asked.
        while b.plugin.lock_mount_next()[PHONE].by.len() < 2 {
            tokio::task::yield_now().await;
        }
        b.logs_in().await;
    });
    assert_eq!(one.unwrap(), two.unwrap());
    assert_eq!(b.programs.ran.lock().unwrap().len(), 1);
    b.is_not_asked().await;
}

#[tokio::test]
async fn a_refusal_and_a_failure_are_said_to_both() {
    for refused in [true, false] {
        let b = phone().await;
        let why = "No storage locations configured";
        let (answer, ()) = tokio::join!(b.plugin.browse(PHONE), async {
            b.is_asked().await;
            if refused {
                b.says(serde_json::json!({ "errorMessage": why })).await;
            } else {
                *b.programs.fails.lock().unwrap() = Some(why);
                b.logs_in().await;
            }
        });
        assert!(answer.unwrap_err().contains(why));
        assert!(b.plugin.folders(PHONE).is_none());
        assert!(!b.plugin.is_mounted_next(PHONE));
        while b.popups.shown.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (summary, body) = b.popups.shown.lock().unwrap()[0].clone();
        assert_eq!(summary, "Cannot show the files of Galaxy");
        assert!(body.contains(why), "{body}");
    }
}

#[tokio::test]
async fn an_answer_that_cannot_be_used_is_one() {
    for answer in [
        serde_json::json!({ "user": "kdeconnect", "path": "/" }),
        serde_json::json!({ "port": 1740, "user": "-oProxyCommand=x", "path": "/" }),
    ] {
        let b = phone().await;
        let (why, _) = tokio::join!(b.plugin.browse(PHONE), async {
            b.is_asked().await;
            let packet = Packet::new("kdeconnect.sftp".to_string(), answer);
            b.plugin.handle_packet(PHONE, packet).await
        });
        assert_eq!(why.unwrap_err(), "The device's answer cannot be used.");
        assert!(!b.plugin.is_mounted_next(PHONE));
    }
}

#[tokio::test]
async fn one_that_does_not_answer_or_leaves_is_not_waited_for() {
    let mut b = phone().await;
    b.plugin.answer_timeout = Duration::from_millis(50);
    let why = b.plugin.browse(PHONE).await.unwrap_err();
    assert_eq!(why, "The device did not answer.");
    assert!(!b.plugin.is_mounted_next(PHONE));
    b.is_asked().await;

    b.plugin.answer_timeout = Duration::from_secs(20);
    let links = b.plugin.connection_manager.clone().unwrap();
    let (answer, ()) = tokio::join!(b.plugin.browse(PHONE), async {
        b.is_asked().await;
        let id = PHONE.to_string();
        let generation = links.get_generation(&id).await.unwrap();
        links.disconnect(&id, generation).await.unwrap();
        b.plugin.on_disconnected(PHONE).await;
    });
    assert_eq!(answer.unwrap_err(), "It was called off.");
    // Nobody to ask.
    assert!(b.plugin.browse(PHONE).await.is_err());
    assert!(!b.plugin.is_mounted_next(PHONE));
}

/// One that answered late did answer.
#[tokio::test]
async fn a_mount_that_has_begun_is_waited_for() {
    let mut b = phone().await;
    b.plugin.answer_timeout = Duration::from_millis(400);
    *b.programs.takes.lock().unwrap() = Duration::from_millis(600);
    let (answer, ()) = tokio::join!(b.plugin.browse(PHONE), async {
        b.is_asked().await;
        b.logs_in().await;
    });
    assert_eq!(answer.unwrap().state, MountState::Mounted);
}

#[tokio::test]
async fn the_files_are_mounted_on_connect_if_wanted() {
    let mut b = phone().await;
    assert!(b.plugin.on_connected(PHONE).is_empty(), "not by default");
    let settings = crate::plugins::DeviceSettingsStore::default();
    settings
        .change(PHONE, |s| s.mount_files = true)
        .await
        .unwrap();
    b.plugin = b.plugin.with_device_settings(Arc::new(settings));
    let sent = b.plugin.on_connected(PHONE);
    assert_eq!(sent[0].packet_type, "kdeconnect.sftp.request");
    // Whoever asks meanwhile waits for the same login.
    let (answer, ()) = tokio::join!(b.plugin.browse(PHONE), async {
        while b.plugin.lock_mount_next()[PHONE].by.is_empty() {
            tokio::task::yield_now().await;
        }
        b.logs_in().await;
    });
    assert_eq!(answer.unwrap().state, MountState::Mounted);
    assert!(b.plugin.on_connected(PHONE).is_empty(), "it is mounted");
    b.is_not_asked().await;
    b.plugin.set_mount_state(PHONE, MountState::Mounting);
    assert!(b.plugin.on_connected(PHONE).is_empty(), "it is about to be");
}

/// The device names its folders; it could name a file, or a link out.
#[tokio::test]
async fn only_a_folder_of_the_device_is_opened() {
    let temp = tempfile::tempdir().unwrap();
    let at = |name: &str| temp.path().join(name);
    std::fs::create_dir_all(at("mount/DCIM")).unwrap();
    std::fs::create_dir_all(at("home")).unwrap();
    std::fs::create_dir_all(at("devices/Galaxy")).unwrap();
    std::fs::write(at("mount/run.desktop"), "x").unwrap();
    let link = |to: &str, from: &str| std::os::unix::fs::symlink(at(to), at(from)).unwrap();
    link("home", "mount/out");
    for (to, opens) in [
        ("mount/DCIM", true),
        ("mount/run.desktop", false),
        ("mount/out", false),
        ("mount/none", false),
    ] {
        link(to, "devices/one");
        assert_eq!(
            leads_into(&at("devices/one"), &at("mount")).await,
            opens,
            "{to}"
        );
        std::fs::remove_file(at("devices/one")).unwrap();
    }
    assert!(leads_into(&at("devices/Galaxy"), &at("mount")).await);
}
