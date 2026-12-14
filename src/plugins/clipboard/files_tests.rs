//! Files and pictures between the clipboards of two computers
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use super::files::{self, PACKET_TYPE};
use super::tests::{plain, MockClipboard};
use super::*;
use crate::plugins::desktop_popup::fake::until;
use crate::plugins::{DeviceSettings, DeviceSettingsStore};
use crate::protocol::ConnectionManager;
use crate::utils::test_support::{live_link_pair, pin_link};

/// What each end calls the other.
const PEER: &str = "clip-peer-aaaaaaaaaaaaaaaaaaaaaaaa";

struct Computer {
    plugin: Arc<ClipboardPlugin>,
    clipboard: Arc<MockClipboard>,
    settings: Arc<DeviceSettingsStore>,
    link: Arc<ConnectionManager>,
    files: PathBuf,
}

impl Computer {
    fn new(link: Arc<ConnectionManager>, files: PathBuf) -> Self {
        let settings = Arc::new(DeviceSettingsStore::default());
        let events = Arc::new(PluginEventBroadcaster::new(16, "test"));
        let plugin = ClipboardPlugin::new(events)
            .with_device_settings(settings.clone())
            .with_files(files.clone())
            .with_connection_manager(link.clone());
        let clipboard = MockClipboard::new();
        plugin.set_backend(clipboard.clone());
        Self {
            plugin: Arc::new(plugin),
            clipboard,
            settings,
            link,
            files,
        }
    }

    fn copy(&self, content: Content) {
        let secret = false;
        self.clipboard.inject(Copied { content, secret });
    }

    async fn set(&self, change: impl FnOnce(&mut DeviceSettings)) {
        self.settings.change(PEER, change).await.unwrap();
    }

    /// What the last file put on the clipboard is called and holds.
    async fn pasted(&self) -> (String, Vec<u8>) {
        let written = async {
            loop {
                if let Some(url) = self.clipboard.writes().last() {
                    break crate::utils::file_url::path(url.as_bytes()).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let path = tokio::time::timeout(Duration::from_secs(10), written);
        let path = path.await.expect("nothing was put on the clipboard");
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        (name, std::fs::read(path).unwrap())
    }
}

/// This computer and another, linked, with a folder for what is copied.
async fn computers() -> (Computer, Computer, tempfile::TempDir) {
    let (here, there, dir) = live_link_pair("clip-us-aaaaaaaaaaaaaaaaaaaaaaaaaa", PEER).await;
    pin_link(&here, PEER).await;
    let takes = ["kdeconnect.clipboard", PACKET_TYPE].map(String::from);
    for link in [&here, &there] {
        let peer = PEER.to_string();
        link.record_peer_capabilities(&peer, &takes, &takes).await;
    }
    let here = Computer::new(here, dir.path().join("here"));
    let there = Computer::new(there, dir.path().join("there"));
    let (plugin, link) = (there.plugin.clone(), there.link.clone());
    tokio::spawn(async move {
        while let Ok(packet) = link.recv_packet(&PEER.to_string()).await {
            plugin.handle_packet(PEER, packet).await.unwrap();
        }
    });
    (here, there, dir)
}

#[tokio::test]
async fn a_copied_file_can_be_pasted_on_the_other_computer() {
    let (here, there, dir) = computers().await;
    let file = dir.path().join("two words.txt");
    std::fs::write(&file, "its content").unwrap();

    here.copy(Content::File(file));

    let (name, content) = there.pasted().await;
    assert_eq!((&*name, &*content), ("two words.txt", &b"its content"[..]));
    assert_eq!(
        there.plugin.current().unwrap().filename().as_deref(),
        Some("two words.txt")
    );
    assert_eq!(there.plugin.get_content(), None);
    // It may be anything, so it is nobody else's to read.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&there.files).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o700);
    // A text packet for a file would only confuse the next one to connect.
    assert!(there.plugin.on_connected("other").is_empty());
}

#[tokio::test]
async fn a_copied_picture_can_be_pasted_on_the_other_computer() {
    let (here, there, _dir) = computers().await;
    let bytes: Vec<u8> = (0..=255).cycle().take(300_000).collect();
    here.copy(Content::Picture(Picture {
        extension: "png",
        bytes: bytes.clone().into(),
    }));
    assert_eq!(there.pasted().await, ("picture.png".to_string(), bytes));
}

#[tokio::test]
async fn files_over_the_limit_or_not_wanted_stay_away() {
    let (here, there, dir) = computers().await;
    let file = dir.path().join("large");
    let large = std::fs::File::create(&file).unwrap();
    large.set_len(2 * files::MB + 1).unwrap();
    here.copy(Content::File(file.clone()));
    there.pasted().await;
    let written = there.clipboard.writes().len();

    // The other computer lets it go, and the one that sends is told.
    there.set(|s| s.clipboard_max_mb = 2).await;
    here.plugin.send_to(PEER, None).await.unwrap_err();
    there
        .set(|s| (s.clipboard_max_mb, s.clipboard_receive) = (3, false))
        .await;
    here.plugin.send_to(PEER, None).await.unwrap_err();

    // Here it does not even start.
    there.set(|s| s.clipboard_receive = true).await;
    here.set(|s| s.clipboard_max_mb = 2).await;
    let refused = here.plugin.send_to(PEER, None).await.unwrap_err();
    assert!(refused.to_string().contains("2 MB"), "{refused}");
    assert_eq!(there.clipboard.writes().len(), written);
}

/// A phone takes only text. What is copied next still reaches it.
#[tokio::test]
async fn a_device_without_a_clipboard_for_files_gets_none() {
    let (here, there, dir) = live_link_pair("clip-us-aaaaaaaaaaaaaaaaaaaaaaaaaa", PEER).await;
    let takes = ["kdeconnect.clipboard".to_string()];
    here.record_peer_capabilities(&PEER.to_string(), &takes, &takes)
        .await;
    let here = Computer::new(here, dir.path().join("here"));
    let file = dir.path().join("a");
    std::fs::write(&file, "a").unwrap();
    here.copy(Content::File(file));
    here.clipboard.inject(plain("words"));
    let packet = there.recv_packet(&PEER.to_string()).await.unwrap();
    assert_eq!(packet.body["content"], "words");

    let file = dir.path().join("a");
    here.copy(Content::File(file));
    until(|| here.plugin.current().is_some()).await;
    let refused = here.plugin.send_to(PEER, None).await.unwrap_err();
    assert!(matches!(refused, Error::CapabilityNotSupported { .. }));
}

#[tokio::test]
async fn only_files_with_something_in_them_are_sent() {
    let (here, _there, dir) = computers().await;
    let empty = dir.path().join("empty");
    std::fs::write(&empty, "").unwrap();
    for (path, why) in [
        (dir.path().to_path_buf(), "not a file"),
        (empty, "is empty"),
        ("/nowhere/a".into(), "No such file"),
    ] {
        let content = Content::File(path.clone());
        let cancel = CancellationToken::new();
        let sent = files::send(&here.link, PEER, &content, files::MB, cancel);
        let sent = tokio::time::timeout(Duration::from_secs(10), sent).await;
        let error = sent.expect("waited for nothing").unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
    }
}

#[tokio::test]
async fn files_stay_here_for_a_device_that_gets_no_copies() {
    let (here, there, dir) = live_link_pair("clip-us-aaaaaaaaaaaaaaaaaaaaaaaaaa", PEER).await;
    let takes = ["kdeconnect.clipboard", PACKET_TYPE].map(String::from);
    here.record_peer_capabilities(&PEER.to_string(), &takes, &takes)
        .await;
    let here = Computer::new(here, dir.path().join("here"));
    here.set(|s| s.clipboard_send = false).await;
    let file = dir.path().join("a");
    std::fs::write(&file, "a").unwrap();
    here.copy(Content::File(file));
    until(|| here.plugin.current().is_some()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    here.set(|s| s.clipboard_send = true).await;
    here.clipboard.inject(plain("words"));
    let packet = there.recv_packet(&PEER.to_string()).await.unwrap();
    assert_eq!(packet.body["content"], "words");
}

fn offer(filename: &str, port: u16) -> Packet {
    let body = serde_json::json!({ "filename": filename });
    let mut packet = Packet::new(PACKET_TYPE.to_string(), body);
    packet.payload_size = Some(crate::protocol::types::PayloadSize::Known(1));
    packet.payload_transfer_info = Some(serde_json::json!({ "port": port }));
    packet
}

/// Of two files on their way, the one that was announced last is kept, and
/// the other is not waited for.
#[tokio::test]
async fn a_file_takes_its_turn_when_it_is_announced() {
    let (here, _there, _dir) = computers().await;
    // Takes the connection, and never sends.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    here.plugin
        .handle_packet(PEER, offer("a", port))
        .await
        .unwrap();
    let (mut connection, _) = silent.accept().await.unwrap();
    let files = || std::fs::read_dir(&here.files).unwrap().count();
    assert_eq!(files(), 1);

    here.plugin.receive_shared_text(PEER, "newer").await;
    let mut hello = Vec::new();
    let ended = tokio::io::AsyncReadExt::read_to_end(&mut connection, &mut hello);
    let ended = tokio::time::timeout(Duration::from_secs(5), ended).await;
    let _ = ended.expect("still waiting for it");
    until(|| files() == 0).await;

    let first = here.plugin.core.expect_file(PEER);
    let second = here.plugin.core.expect_file(PEER);
    assert!(first.is_cancelled() && !second.is_cancelled());
}

/// Nor is it once the device is gone, or its plugin or its setting off.
#[tokio::test]
async fn a_file_on_its_way_ends_with_what_let_it_in() {
    let (here, there, _dir) = computers().await;
    let arriving = here.plugin.core.expect_file(PEER);
    here.plugin.on_disconnected("another").await;
    assert!(!arriving.is_cancelled());
    here.plugin.on_disconnected(PEER).await;
    assert!(arriving.is_cancelled());

    // The setting changes while the file arrives.
    let (mut source, content) = tokio::io::duplex(1);
    let name = serde_json::json!({ "filename": "a" });
    let packet = Packet::new(PACKET_TYPE.to_string(), name);
    let link = there.link.clone();
    let sending = tokio::spawn(async move {
        let watch = crate::protocol::payload_transfer::Watch::default();
        let sent = link.send_packet_with_payload(PLUGIN_NAME, PEER, packet, 2, content, watch);
        sent.await
    });
    let offered = here.link.recv_packet(&PEER.to_string()).await.unwrap();
    here.plugin.handle_packet(PEER, offered).await.unwrap();
    let write = tokio::io::AsyncWriteExt::write_all;
    write(&mut source, b"1").await.unwrap();
    let files = || std::fs::read_dir(&here.files).map_or(0, Iterator::count);
    until(|| files() == 1).await;
    here.set(|s| s.clipboard_receive = false).await;
    write(&mut source, b"2").await.unwrap();
    sending.await.unwrap().unwrap();
    until(|| files() == 0).await;
    assert!(here.plugin.current().is_none());
}

/// A device can offer what is refused again and again, and telling it so
/// takes a connection.
#[tokio::test]
async fn a_device_is_told_of_one_refusal_at_a_time() {
    let (here, _there, _dir) = computers().await;
    let refusing = here.plugin.refusing(PEER);
    assert!(refusing.is_some());
    assert!(here.plugin.refusing(PEER).is_none());
    assert!(here.plugin.refusing("another").is_some());
    drop(refusing);
    assert!(here.plugin.refusing(PEER).is_some());
}

/// What a device has replaced before it was written is not written any more.
#[tokio::test]
async fn only_the_last_of_two_is_written() {
    let (here, _there, _dir) = computers().await;
    let core = &here.plugin.core;
    let [first, second] = ["first", "second"].map(|t| core.apply_remote(PEER, t.into(), false));
    assert!(here.plugin.write_to_session("second", second).await);
    assert!(!here.plugin.write_to_session("first", first).await);
    assert_eq!(here.clipboard.writes(), ["second"]);

    // Nor is what was copied here meanwhile.
    let late = core.apply_remote(PEER, "late".into(), false);
    assert!(core.apply_local_change(&plain("mine")));
    assert!(!here.plugin.write_to_session("late", late).await);
    assert_eq!(here.clipboard.writes(), ["second"]);
}

/// A file that is still on its way does not replace what was copied since,
/// here or there.
#[tokio::test]
async fn the_newest_copy_stays() {
    let (here, there, dir) = live_link_pair("clip-us-aaaaaaaaaaaaaaaaaaaaaaaaaa", PEER).await;
    pin_link(&here, PEER).await;
    let takes = ["kdeconnect.clipboard", PACKET_TYPE].map(String::from);
    here.record_peer_capabilities(&PEER.to_string(), &takes, &takes)
        .await;
    let here = Computer::new(here, dir.path().join("here"));
    let file = dir.path().join("a");
    std::fs::write(&file, "a").unwrap();
    here.copy(Content::File(file));
    let announced = there.recv_packet(&PEER.to_string()).await.unwrap();
    here.clipboard.inject(plain("newer"));
    there.recv_packet(&PEER.to_string()).await.unwrap();
    let port = announced.payload_transfer_info.unwrap()["port"].clone();
    let port = port.as_u64().unwrap() as u16;
    // Connecting to it would end the offer too.
    let gone = async {
        while std::net::TcpListener::bind(("0.0.0.0", port)).is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let gone = tokio::time::timeout(Duration::from_secs(10), gone).await;
    gone.expect("the file is still offered");

    let core = &here.plugin.core;
    let arriving = core.expect_file("phone");
    core.apply_remote("phone", "newest".to_string(), false);
    let late = core.apply_remote_file("phone", "/b".into(), &arriving);
    assert_eq!(late, None);
    assert_eq!(here.plugin.get_content().as_deref(), Some("newest"));
    let arriving = core.expect_file("phone");
    let arrived = core.apply_remote_file("phone", "/b".into(), &arriving);
    assert!(arrived.is_some());
}

#[tokio::test]
async fn only_the_last_received_files_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    // 6 and 7 are on their way.
    for name in ["5", "1", "7", "4", "2", "6", "3"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        std::fs::write(dir.path().join(name).join("a"), "a").unwrap();
    }
    files::forget_before(&dir.path().join("5/a")).await;
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["3", "4", "5", "6", "7"]);
}

/// With receiving off the clipboard here stays as it is, until the user
/// asks for the device's.
#[tokio::test]
async fn a_text_that_was_kept_off_can_be_taken() {
    let (here, _there, _dir) = computers().await;
    here.set(|s| s.clipboard_receive = false).await;
    assert!(here.plugin.take_from(PEER).await.is_err());
    for (kind, body) in [
        ("kdeconnect.clipboard", serde_json::json!({"content": "a"})),
        (
            "kdeconnect.clipboard.connect",
            serde_json::json!({"content": "b", "timestamp": 5}),
        ),
    ] {
        let packet = Packet::new(kind.to_string(), body.clone());
        here.plugin.handle_packet(PEER, packet).await.unwrap();
        assert_eq!(here.plugin.get_content(), None, "{kind}");
        let text = body["content"].as_str().unwrap().to_string();
        let taken = here.plugin.take_from(PEER).await.unwrap();
        assert_eq!(taken, (text.clone(), true));
        assert_eq!(here.clipboard.writes().pop(), Some(text));
        here.plugin.core.write_state().content = None;
    }
    // As the registry does when it is unpaired.
    here.plugin.forget(PEER).await;
    assert!(here.plugin.take_from(PEER).await.is_err());
}

/// Sending to one device is the user's own doing: its settings for what is
/// sent by itself do not count.
#[tokio::test]
async fn one_device_is_sent_the_clipboard_or_a_text() {
    let (here, there, _dir) = live_link_pair("clip-us-aaaaaaaaaaaaaaaaaaaaaaaaaa", PEER).await;
    let here = Computer::new(here, "/nowhere".into());
    here.set(|s| s.clipboard_send = false).await;
    let nothing = here.plugin.send_to(PEER, None).await.unwrap_err();
    assert!(matches!(nothing, Error::NotFound(_)), "{nothing}");

    here.clipboard.inject(Copied {
        secret: true,
        ..plain("hunter2")
    });
    for (text, wanted) in [(None, "hunter2"), (Some("other"), "other")] {
        here.plugin.send_to(PEER, text).await.unwrap();
        let packet = there.recv_packet(&PEER.to_string()).await.unwrap();
        assert_eq!(packet.packet_type, "kdeconnect.clipboard");
        assert_eq!(packet.body, serde_json::json!({ "content": wanted }));
    }
    // A password manager takes its password away again after a while.
    until(|| here.plugin.current().is_some()).await;
    here.clipboard.clear();
    let nothing = here.plugin.send_to(PEER, None).await.unwrap_err();
    assert!(matches!(nothing, Error::NotFound(_)), "{nothing}");
}

/// A file on its way is not called off for one that cannot come.
#[tokio::test]
async fn an_offer_that_does_not_say_where_the_file_is_is_refused() {
    let (here, _there, _dir) = computers().await;
    let mut packet = Packet::new(
        PACKET_TYPE.to_string(),
        serde_json::json!({ "filename": "a.txt" }),
    );
    packet.payload_transfer_info = Some(serde_json::json!({}));
    assert!(here.plugin.handle_packet(PEER, packet).await.is_err());
}
