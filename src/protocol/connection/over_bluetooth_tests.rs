#![allow(clippy::unwrap_used)]
use std::future::ready;
use std::sync::Arc;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, DuplexStream};

use super::*;
use crate::protocol::payload_transfer::PayloadTransferInfo;
use crate::utils::test_support::{live_link_pair, lone_end};

const ONE: &str = "11111111111111111111111111111111";
const TWO: &str = "22222222222222222222222222222222";

struct End {
    cm: Arc<ConnectionManager>,
    folder: tempfile::TempDir,
}

fn end(id: &str) -> End {
    let (cm, folder) = lone_end(id);
    End { cm, folder }
}

fn wire() -> (DuplexStream, DuplexStream) {
    tokio::io::duplex(1024)
}

async fn meet(one: &End, two: &End) -> (Result<u64>, Result<u64>) {
    let (a, b) = wire();
    let of = |greeted: Result<(DeviceId, Identity, u64)>| greeted.map(|(_, _, number)| number);
    let called = one
        .cm
        .greet_over_bluetooth(a, Side::Called, |_| ready(true));
    let calling = two
        .cm
        .greet_over_bluetooth(b, Side::Calling, |_| ready(true));
    let (called, calling) = tokio::join!(called, calling);
    (of(called), of(calling))
}

#[tokio::test]
async fn two_devices_meet_and_talk_and_move_a_file() {
    let (one, two) = (end(ONE), end(TWO));
    let (called, calling) = meet(&one, &two).await;
    called.unwrap();
    calling.unwrap();
    let (first, second) = (ONE.to_string(), TWO.to_string());

    let ping = Packet::new("kdeconnect.ping".to_string(), json!({ "message": "hi" }));
    one.cm.send_packet(&second, &ping).await.unwrap();
    let got = two.cm.recv_packet(&first).await.unwrap();
    assert_eq!(got.body["message"], "hi");

    // What each knows of the other is what the pairing needs.
    let certificate = one.cm.get_peer_certificate(&second).await.unwrap();
    assert_eq!(extract_cn_from_der(&certificate).unwrap(), TWO);

    let content: Vec<u8> = (0..300_000u32).map(|n| n as u8).collect();
    let size = content.len() as u64;
    let giving = one.cm.transfer(TWO).await;
    let (info, sent) = giving
        .send_from(std::io::Cursor::new(content.clone()), size)
        .await
        .unwrap();
    let info = serde_json::to_value(info).unwrap();
    assert_eq!(info.as_object().unwrap().len(), 1, "only its channel");
    let info = PayloadTransferInfo::announced(info).unwrap();
    let path = two.folder.path().join("got");
    let taking = two.cm.transfer(ONE).await;
    // The channel and the packet that names it go the same way: it is there
    // once the packet is.
    one.cm.send_packet(&second, &ping).await.unwrap();
    two.cm.recv_packet(&first).await.unwrap();
    taking.receive_file(&info, size, &path).await.unwrap();
    sent.await.unwrap().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), content);
}

#[tokio::test]
async fn two_that_call_each_other_at_once_meet() {
    let (one, two) = (end(ONE), end(TWO));
    let (a, b) = wire();
    let calling = |end: &End, wire| {
        let cm = end.cm.clone();
        async move {
            cm.greet_over_bluetooth(wire, Side::Calling, |_| ready(true))
                .await
        }
    };
    let both = async { tokio::join!(calling(&one, a), calling(&two, b)) };
    let met = tokio::time::timeout(Duration::from_secs(10), both).await;
    let (first, second) = met.expect("each waits for the other");
    assert_eq!(first.unwrap().0, TWO);
    assert_eq!(second.unwrap().0, ONE);
}

#[tokio::test]
async fn the_link_there_is_stays() {
    let (near, _far, _folder) = live_link_pair(ONE, TWO).await;
    near.set_device_identity(ONE, "A computer");
    let one = End {
        cm: near,
        folder: tempfile::tempdir().unwrap(),
    };
    let second = TWO.to_string();
    let before = one.cm.get_generation(&second).await;
    assert!(before.is_some());
    let (called, _) = meet(&one, &end(TWO)).await;
    assert!(called.unwrap_err().to_string().contains("already"));
    assert_eq!(one.cm.get_generation(&second).await, before);
}

/// What the called side makes of an introduction.
async fn introduced(one: &End, packet: &Packet, admitted: bool) -> Result<u64> {
    let (a, b) = wire();
    let saying = async {
        let (_channels, packets) = Channels::over(b);
        let (read, mut write) = halves(packets);
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        let said: Packet = serde_json::from_str(&line).unwrap();
        assert!(certificate_in(&said).is_ok());
        assert!(said.body.get("tcpPort").is_none());
        let bytes = PacketSerializer::serialize(packet).unwrap();
        write.write_all(&bytes).await.unwrap();
        std::future::pending::<()>().await;
    };
    let greeted = one
        .cm
        .greet_over_bluetooth(a, Side::Called, |_| ready(admitted));
    tokio::select! {
        greeted = greeted => greeted.map(|(_, _, number)| number),
        () = saying => unreachable!(),
    }
}

#[tokio::test]
async fn only_who_shows_the_right_certificate_is_let_in() {
    let two = end(TWO);
    let honest: Packet = serde_json::from_slice(&two.cm.introduction().unwrap()).unwrap();
    let with = |certificate: serde_json::Value| {
        let mut packet = honest.clone();
        packet.body["certificate"] = certificate;
        packet
    };

    // Also without the lines around it.
    let text = honest.body["certificate"].as_str().unwrap();
    let bare = text.replace(BEGIN, "").replace(END, "");
    for fine in [honest.clone(), with(bare.trim().into())] {
        introduced(&end(ONE), &fine, true).await.unwrap();
    }

    let of_another: Packet = serde_json::from_slice(&end(ONE).cm.introduction().unwrap()).unwrap();
    for wrong in [
        with(of_another.body["certificate"].clone()),
        with("nonsense".into()),
        with(serde_json::Value::Null),
        // Itself.
        of_another,
    ] {
        introduced(&end(ONE), &wrong, true).await.unwrap_err();
    }
    introduced(&end(ONE), &honest, false).await.unwrap_err();

    // Paired with another that had this name.
    let one = end(ONE);
    let (paired, _) = end(TWO).cm.cert_manager.load_own_certificate().unwrap();
    let paired = pem_to_der(&paired).unwrap();
    let certs = &one.cm.cert_manager;
    certs.store_peer_certificate(TWO, &paired).unwrap();
    introduced(&one, &honest, true).await.unwrap_err();
    assert!(one.cm.get_generation(&TWO.to_string()).await.is_none());
}

/// Nothing would read from it, and nothing end it.
#[tokio::test]
async fn one_that_is_given_up_leaves_no_link() {
    let (one, two) = (end(ONE), end(TWO));
    let ping = || vec!["kdeconnect.ping".to_string()];
    two.cm.set_capabilities(ping(), ping());
    let held = one.cm.peer_capabilities.read().await;
    let meeting = tokio::time::timeout(std::time::Duration::from_secs(1), meet(&one, &two));
    meeting.await.unwrap_err();
    drop(held);
    assert!(!one.cm.is_connected(&TWO.to_string()).await);
}
