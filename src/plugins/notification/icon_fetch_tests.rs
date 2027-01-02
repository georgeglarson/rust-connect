#![allow(clippy::unwrap_used)]

use std::io::Cursor;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::Receiver;

use super::*;
use crate::plugins::desktop_popup::fake::until;
use crate::protocol::types::PayloadSize;
use crate::protocol::ConnectionManager;
use crate::utils::test_support::{live_link_pair, pin_link};

const PHONE: &str = "0123456789abcdef0123456789abcdef";

struct Setup {
    plugin: NotificationPlugin,
    phone: Arc<ConnectionManager>,
    told: Receiver<PluginEvent>,
    dir: tempfile::TempDir,
}

async fn setup() -> Setup {
    let (here, phone, dir) = live_link_pair("icons-us-aaaaaaaaaaaaaaaaaaaaaaaaa", PHONE).await;
    pin_link(&here, PHONE).await;
    let events = Arc::new(PluginEventBroadcaster::new(256, "test"));
    let told = events.subscribe();
    let mut plugin = NotificationPlugin::new_without_desktop(events)
        .with_test_icon_store(dir.path().to_path_buf(), MAX_ICONS_PER_DEVICE);
    plugin.connection_manager = Some(here);
    Setup {
        plugin,
        phone,
        told,
        dir,
    }
}

fn hash(n: usize) -> String {
    format!("{n:032x}")
}

fn notification(id: &str, hash: &str, size: u64, transfer: serde_json::Value) -> Packet {
    let body = json!({ "id": id, "appName": "App", "title": id, "text": "t", "payloadHash": hash });
    let mut packet = Packet::new("kdeconnect.notification".to_string(), body);
    packet.payload_size = Some(PayloadSize::Known(size));
    packet.payload_transfer_info = Some(transfer);
    packet
}

impl Setup {
    /// A port the phone waits at, and nothing more.
    async fn offers(&self, id: &str, hash: &str) -> TcpListener {
        let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = json!({ "port": port.local_addr().unwrap().port() });
        let packet = notification(id, hash, 16, at);
        // A reply that waits for the icon would never come.
        let handled = self.plugin.handle_packet(PHONE, packet);
        tokio::time::timeout(Duration::from_secs(10), handled)
            .await
            .expect("the icon was waited for")
            .unwrap();
        port
    }

    async fn sends(&self, id: &str, hash: &str, icon: &[u8]) {
        let transfer = self.phone.transfer(PHONE).await;
        let size = icon.len() as u64;
        let (info, _sent) = transfer
            .send_from(Cursor::new(icon.to_vec()), size)
            .await
            .unwrap();
        let packet = notification(id, hash, size, serde_json::to_value(info).unwrap());
        self.plugin.handle_packet(PHONE, packet).await.unwrap();
    }

    fn icon_url(&self, id: &str) -> Option<String> {
        let history = self.plugin.get_history(Some(PHONE), usize::MAX);
        history.into_iter().find(|one| one.id == id)?.icon_url
    }

    /// The next notification the web page is told of: its id and icon.
    async fn told(&mut self) -> (String, Option<String>) {
        let next = tokio::time::timeout(Duration::from_secs(10), self.told.recv());
        match next.await.expect("nobody was told").unwrap() {
            PluginEvent::Notification { id, icon_url, .. } => (id, icon_url),
            other => panic!("{other:?}"),
        }
    }

    fn files(&self) -> Vec<String> {
        let folder = self.dir.path().join(ICON_DIR_NAME).join(PHONE);
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
        files
            .map(|file| file.file_name().into_string().unwrap())
            .collect()
    }
}

async fn fetched(port: &TcpListener) -> TcpStream {
    let accepted = tokio::time::timeout(Duration::from_secs(10), port.accept());
    accepted.await.expect("the port was left open").unwrap().0
}

/// Until it is fetched or turned down the phone's port is taken.
async fn turned_down(port: &TcpListener) {
    let mut stream = fetched(port).await;
    let mut byte = [0];
    let read = stream.read(&mut byte);
    let read = tokio::time::timeout(Duration::from_secs(10), read);
    assert_eq!(read.await.expect("it was not turned down").unwrap(), 0);
}

#[tokio::test]
async fn one_icon_does_not_wait_for_another() {
    let setup = setup().await;
    let first = setup.offers("a", &hash(1)).await;
    let second = setup.offers("b", &hash(2)).await;
    let _second = fetched(&second).await;
    let _first = fetched(&first).await;
    assert_eq!(setup.plugin.get_history(Some(PHONE), 9).len(), 2);
}

#[tokio::test]
async fn a_notification_is_told_of_with_its_icon() {
    let mut setup = setup().await;
    setup.sends("a", &hash(1), b"picture").await;
    let (id, url) = setup.told().await;
    assert_eq!((&*id, url.is_some()), ("a", true));
    assert_eq!(setup.icon_url("a"), url);
    let path = setup.plugin.icon_path(PHONE, &hash(1)).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"picture");
    assert_eq!(setup.files(), [hash(1)]);
}

#[tokio::test]
async fn an_icon_that_is_here_is_turned_down() {
    let mut setup = setup().await;
    setup.plugin.store_test_icon(PHONE, &hash(1), b"picture");
    let port = setup.offers("a", &hash(1)).await;
    turned_down(&port).await;
    assert!(setup.told().await.1.is_some());
}

#[tokio::test]
async fn an_icon_on_its_way_is_fetched_once() {
    let mut setup = setup().await;
    let first = setup.offers("a", &hash(1)).await;
    let first = fetched(&first).await;
    turned_down(&setup.offers("b", &hash(1)).await).await;
    drop(first);
    // Without it they are still told of.
    let mut told = [setup.told().await, setup.told().await];
    told.sort();
    assert_eq!(told, [("a".to_string(), None), ("b".to_string(), None)]);
}

#[tokio::test]
async fn an_icon_that_is_too_large_is_turned_down() {
    let mut setup = setup().await;
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = json!({ "port": port.local_addr().unwrap().port() });
    let packet = notification("a", &hash(1), MAX_NOTIFICATION_ICON_BYTES + 1, at);
    setup.plugin.handle_packet(PHONE, packet).await.unwrap();
    turned_down(&port).await;
    assert_eq!(setup.told().await, ("a".to_string(), None));
}

/// Its end would come before it.
#[tokio::test]
async fn one_that_is_gone_before_its_icon_came_is_not_told_of() {
    let mut setup = setup().await;
    let port = setup.offers("a", &hash(1)).await;
    let icon = fetched(&port).await;
    let gone = json!({ "id": "a", "isCancel": true });
    let gone = Packet::new("kdeconnect.notification".to_string(), gone);
    setup.plugin.handle_packet(PHONE, gone).await.unwrap();
    while setup.told.try_recv().is_ok() {}
    drop(icon);
    setup.sends("b", &hash(2), b"picture").await;
    assert_eq!(setup.told().await.0, "b");
}

#[tokio::test]
async fn nothing_is_left_of_an_icon_when_the_phone_goes() {
    let mut setup = setup().await;
    let (mut icon, content) = tokio::io::duplex(64);
    let transfer = setup.phone.transfer(PHONE).await;
    let (info, sent) = transfer.send_from(content, 7).await.unwrap();
    let packet = notification("a", &hash(1), 7, serde_json::to_value(info).unwrap());
    setup.plugin.handle_packet(PHONE, packet).await.unwrap();
    icon.write_all(b"pic").await.unwrap();
    until(|| !setup.files().is_empty()).await;
    setup.plugin.on_disconnected(PHONE).await;
    // The rest comes too late.
    icon.write_all(b"ture").await.unwrap();
    let _ = sent.await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(setup.files().is_empty(), "{:?}", setup.files());
    assert!(setup.told.try_recv().is_err());

    // And it can be fetched again.
    setup.sends("a", &hash(1), b"picture").await;
    until(|| setup.icon_url("a").is_some()).await;
    assert!(setup.plugin.icon_path(PHONE, &hash(1)).is_some());
}

/// The phone does not send it again.
#[tokio::test]
async fn an_icon_on_its_way_comes_though_the_phone_connects_again() {
    let mut setup = setup().await;
    let (mut icon, content) = tokio::io::duplex(64);
    let transfer = setup.phone.transfer(PHONE).await;
    let (info, _sent) = transfer.send_from(content, 7).await.unwrap();
    let packet = notification("a", &hash(1), 7, serde_json::to_value(info).unwrap());
    setup.plugin.handle_packet(PHONE, packet).await.unwrap();
    icon.write_all(b"pic").await.unwrap();
    until(|| !setup.files().is_empty()).await;
    setup.plugin.on_connected(PHONE);
    icon.write_all(b"ture").await.unwrap();
    assert!(setup.told().await.1.is_some());
}

#[tokio::test]
async fn an_older_one_is_not_told_of_after_the_one_in_its_place() {
    let mut setup = setup().await;
    setup.plugin.store_test_icon(PHONE, &hash(2), b"picture");
    let first = fetched(&setup.offers("a", &hash(1)).await).await;
    let _second = setup.offers("a", &hash(2)).await;
    assert!(setup.told().await.1.is_some());
    drop(first);
    setup.sends("b", &hash(3), b"picture").await;
    assert_eq!(setup.told().await.0, "b");
}

#[tokio::test]
async fn one_that_many_others_came_after_is_still_told_of() {
    let mut setup = setup().await;
    let first = fetched(&setup.offers("a", &hash(1)).await).await;
    for n in 0..MAX_NOTIFICATION_HISTORY {
        let body = json!({ "id": format!("n{n}"), "appName": "App", "title": "t", "text": "t" });
        let other = Packet::new("kdeconnect.notification".to_string(), body);
        setup.plugin.handle_packet(PHONE, other).await.unwrap();
        setup.told().await;
    }
    drop(first);
    assert_eq!(setup.told().await.0, "a");
}

#[tokio::test]
async fn what_an_interrupted_run_left_is_removed() {
    let setup = setup().await;
    let folder = setup.dir.path().join(ICON_DIR_NAME).join(PHONE);
    std::fs::create_dir_all(&folder).unwrap();
    for name in [
        hash(1),
        format!("{}.part", hash(2)),
        format!("{} (1).part", hash(2)),
    ] {
        std::fs::write(folder.join(name), b"pic").unwrap();
    }
    setup.plugin.icons.load_existing();
    assert_eq!(setup.files(), [hash(1)]);
}

/// Those that found no port for their icon are only in the second list.
#[tokio::test]
async fn the_list_is_asked_for_twice() {
    let mut setup = setup().await;
    setup.plugin.asks_again_after = Duration::from_millis(50);
    let _first = setup.plugin.on_connected(PHONE);
    let phone = PHONE.to_string();
    let quiet = Duration::from_millis(300);
    let early = tokio::time::timeout(quiet, setup.phone.recv_packet(&phone)).await;
    assert!(early.is_err(), "it was asked before its list began");

    setup.sends("a", &hash(1), b"picture").await;
    let again = tokio::time::timeout(Duration::from_secs(5), setup.phone.recv_packet(&phone));
    let again = again.await.expect("it was not asked again").unwrap();
    assert_eq!(again.packet_type, "kdeconnect.notification.request");
    assert_eq!(again.body, json!({ "request": true }));

    // As Android sends it then: silent, and without the icons.
    for (id, hash) in [("a", hash(1)), ("b", hash(2))] {
        let mut packet = notification(id, &hash, 0, json!({}));
        packet.body["silent"] = true.into();
        (packet.payload_size, packet.payload_transfer_info) = (None, None);
        setup.plugin.handle_packet(PHONE, packet).await.unwrap();
    }
    let listed = setup.plugin.get_history(Some(PHONE), 9);
    assert_eq!(listed.len(), 2);
    assert!(setup.icon_url("a").is_some() && setup.icon_url("b").is_none());
    let third = tokio::time::timeout(quiet, setup.phone.recv_packet(&phone)).await;
    assert!(third.is_err(), "it was asked a third time");
}

#[tokio::test]
async fn a_phone_that_left_is_not_asked_again() {
    let mut setup = setup().await;
    setup.plugin.asks_again_after = Duration::from_millis(50);
    let _first = setup.plugin.on_connected(PHONE);
    setup.sends("a", &hash(1), b"picture").await;
    setup.plugin.on_disconnected(PHONE).await;
    let phone = PHONE.to_string();
    let asked = setup.phone.recv_packet(&phone);
    let asked = tokio::time::timeout(Duration::from_millis(300), asked).await;
    assert!(asked.is_err());
}
