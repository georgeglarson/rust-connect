#![allow(clippy::unwrap_used)]

use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::plugins::desktop_popup::fake::until;
use crate::protocol::ConnectionManager;
use crate::utils::errors::Error;

const US: &str = "messages-us-aaaaaaaaaaaaaaaaaaaaaa";
const PHONE: &str = "messages-phone-aaaaaaaaaaaaaaaaaaa";

fn message(id: i64, date: i64) -> Value {
    json!({
        "_id": id, "thread_id": 7, "date": date, "type": 1, "read": 1, "sub_id": 2,
        "body": format!("m{id}"), "addresses": [{ "address": "+1555" }],
    })
}

async fn receives(plugin: &SmsPlugin, messages: Value) {
    let body = json!({ "version": 2, "messages": messages });
    let packet = Packet::new("kdeconnect.sms.messages".to_string(), body);
    plugin.handle_packet(PHONE, packet).await.unwrap();
}

fn ids(plugin: &SmsPlugin) -> Vec<i64> {
    let messages = plugin.get_thread(PHONE, 7);
    messages.iter().filter_map(|m| m.uid).collect()
}

/// The files are written in the background.
async fn next_run(folder: &std::path::Path, wanted: &[i64]) -> SmsPlugin {
    let run = || SmsPlugin::new().with_folder(folder.to_path_buf());
    let mut plugin = run();
    until(|| {
        plugin = run();
        ids(&plugin) == wanted
    })
    .await;
    plugin
}

#[tokio::test]
async fn conversations_are_there_in_the_next_run_until_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = next_run(dir.path(), &[]).await;
    receives(&plugin, json!([message(1, 10), message(2, 20)])).await;
    receives(&plugin, json!([message(3, 30)])).await;

    let plugin = next_run(dir.path(), &[1, 2, 3]).await;
    let thread = &plugin.get_threads(PHONE)[0];
    assert_eq!(thread.snippet.as_deref(), Some("m3"));
    assert_eq!(thread.subscription_id, Some(2));
    assert!(plugin.forget_thread(PHONE, 7));
    assert!(!plugin.forget_thread(PHONE, 7));
    let plugin = next_run(dir.path(), &[]).await;

    receives(&plugin, json!([message(1, 10)])).await;
    next_run(dir.path(), &[1]).await;
    plugin.forget(PHONE).await;
    next_run(dir.path(), &[]).await;
}

/// Nothing new means nothing to write.
#[tokio::test]
async fn only_what_is_new_is_a_change() {
    let mut threads = SmsThreadStore::new();
    let batch = |second: &str| -> Vec<SmsMessage> {
        let mut two = message(2, 20);
        two["body"] = second.into();
        serde_json::from_value(json!([message(1, 10), two])).unwrap()
    };
    let key = (PHONE.to_string(), 7);
    assert!(store_messages(&mut threads, PHONE, batch("a")).contains(&key));
    assert!(store_messages(&mut threads, PHONE, batch("a")).is_empty());
    assert!(store_messages(&mut threads, PHONE, batch("b")).contains(&key));
    assert_eq!(threads[&key].len(), 2);
    assert_eq!(threads[&key][1].body.as_deref(), Some("b"));
}

#[tokio::test]
async fn what_the_answer_leaves_out_was_deleted_on_the_phone() {
    let plugin = SmsPlugin::new();
    let all: Vec<Value> = (1..=5).map(|i| message(i, i * 10)).collect();
    receives(&plugin, json!(all)).await;

    // Not asked for: new messages, which say nothing about the others.
    receives(&plugin, json!([message(1, 10), message(5, 50)])).await;
    assert_eq!(ids(&plugin), [1, 2, 3, 4, 5]);

    let packet = plugin.request_thread(PHONE, 7, Some(40));
    assert_eq!(packet.body["rangeStartTimestamp"], 40);
    // From the list of conversations, which may come in between.
    receives(&plugin, json!([message(5, 50)])).await;
    let mut other = message(9, 10);
    other["thread_id"] = json!(8);
    receives(&plugin, json!([message(5, 50), other])).await;
    assert_eq!(ids(&plugin), [1, 2, 3, 4, 5]);
    // 3 is gone; before 2 and after 4 the answer does not say.
    receives(&plugin, json!([message(2, 20), message(4, 40)])).await;
    assert_eq!(ids(&plugin), [1, 2, 4, 5]);
    // That was the answer.
    receives(&plugin, json!([message(1, 10), message(5, 50)])).await;
    assert_eq!(ids(&plugin), [1, 2, 4, 5]);

    // The answer may end between two of the same moment.
    receives(&plugin, json!([message(6, 20), message(7, 40)])).await;
    let _ = plugin.request_thread(PHONE, 7, Some(40));
    receives(&plugin, json!([message(2, 20), message(4, 40)])).await;
    assert_eq!(ids(&plugin), [1, 2, 6, 4, 7, 5]);
}

/// Such as that of a conversation of one message, which looks like a new
/// message.
#[tokio::test(start_paused = true)]
async fn what_comes_long_after_a_request_is_not_its_answer() {
    let plugin = SmsPlugin::new();
    let all: Vec<Value> = (1..=3).map(|i| message(i, i * 10)).collect();
    receives(&plugin, json!(all)).await;
    let _ = plugin.request_thread(PHONE, 7, None);
    tokio::time::sleep(ANSWERS_WITHIN + Duration::from_secs(1)).await;
    receives(&plugin, json!([message(1, 10), message(3, 30)])).await;
    assert_eq!(ids(&plugin), [1, 2, 3]);
}

#[tokio::test]
async fn unread_is_what_came_in_and_was_not_looked_at() {
    for (kind, read, unread) in [(1, 0, true), (1, 1, false), (2, 0, false)] {
        let plugin = SmsPlugin::new();
        let mut last = message(2, 20);
        last["type"] = kind.into();
        last["read"] = read.into();
        receives(&plugin, json!([message(1, 10), last])).await;
        assert_eq!(plugin.get_threads(PHONE)[0].unread, unread);
    }
}

#[tokio::test]
async fn a_reply_goes_to_everybody_over_the_same_sim() {
    let plugin = SmsPlugin::new();
    let mut group = message(1, 10);
    group["addresses"] = json!([{ "address": "+1" }, { "address": "+2" }]);
    let mut nobody = message(2, 20);
    nobody["addresses"] = json!([]);
    nobody["sub_id"] = json!(-1);
    // Before the others joined.
    let mut first = message(3, 5);
    first["addresses"] = json!([{ "address": "+1" }]);
    receives(&plugin, json!([first, group, nobody])).await;
    assert_eq!(plugin.get_threads(PHONE)[0].addresses.len(), 2);
    let (addresses, sim) = plugin.reply_to(PHONE, 7).unwrap();
    assert_eq!(addresses, ["+1", "+2"]);
    assert_eq!(sim, Some(2));
    let unknown = plugin.reply_to(PHONE, 8).unwrap_err();
    assert!(matches!(unknown, Error::NotFound { .. }), "{unknown:?}");
}

struct Pair {
    plugin: Arc<SmsPlugin>,
    phone: Arc<ConnectionManager>,
    dir: tempfile::TempDir,
}

/// A phone with a message that has two files of the same name.
async fn pair() -> Pair {
    let (near, phone, dir) = crate::utils::test_support::live_link_pair(US, PHONE).await;
    let plugin = SmsPlugin::new()
        .with_folder(dir.path().join("messages"))
        .with_connection_manager(near);
    let part = |id: Value| json!({ "part_id": id, "mime_type": "image/jpeg", "unique_identifier": "a b.jpg" });
    let mut picture = message(1, 10);
    picture["attachments"] = json!([part(json!(11)), part(json!("12"))]);
    receives(&plugin, json!([picture])).await;
    Pair {
        plugin: Arc::new(plugin),
        phone,
        dir,
    }
}

impl Pair {
    /// Wait for a request, and answer it as the phone `sends`.
    async fn answers(&self, part_id: i64, content: &'static str) {
        let asked = self.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        assert_eq!(asked.packet_type, "kdeconnect.sms.request_attachment");
        let wanted = json!({ "part_id": part_id, "unique_identifier": "a b.jpg" });
        assert_eq!(asked.body, wanted);
        self.sends("a b.jpg", content).await;
    }

    async fn sends(&self, name: &str, content: &'static str) {
        self.sends_sized(name, content, true).await;
    }

    async fn sends_sized(&self, name: &str, content: &'static str, says_size: bool) {
        let body = json!({ "filename": name });
        let mut packet = Packet::new(attachments::FILE_PACKET.to_string(), body);
        let Some(near) = self.plugin.attachments.connections() else {
            return;
        };
        if !content.is_empty() || !says_size {
            let phone = self.phone.clone();
            let sent = packet.clone();
            tokio::spawn(async move {
                let size = content.len() as u64;
                let id = PHONE.to_string();
                phone
                    .send_packet_with_payload(
                        "sms",
                        &id,
                        sent,
                        size,
                        content.as_bytes(),
                        Default::default(),
                    )
                    .await
            });
            packet = near.recv_packet(&PHONE.to_string()).await.unwrap();
        }
        if !says_size {
            packet.payload_size = Some(crate::protocol::types::PayloadSize::Stream);
        }
        self.plugin.handle_packet(PHONE, packet).await.unwrap();
    }
}

#[tokio::test]
async fn a_file_is_fetched_once_and_gone_when_the_device_is() {
    let p = pair().await;
    let (both, _) = tokio::join!(
        async {
            tokio::join!(
                p.plugin.attachment(PHONE, 11),
                p.plugin.attachment(PHONE, 12)
            )
        },
        async {
            p.answers(11, "eleven").await;
            p.answers(12, "twelve").await;
        }
    );
    let (one, two) = (both.0.unwrap(), both.1.unwrap());
    assert_eq!(std::fs::read(&one.path).unwrap(), b"eleven");
    assert_eq!(std::fs::read(&two.path).unwrap(), b"twelve");
    assert_eq!(
        (one.name.as_str(), one.mime_type.as_str()),
        ("a b.jpg", "image/jpeg")
    );

    // Nobody to ask any more, and no need to.
    p.plugin.on_disconnected(PHONE).await;
    let links = p.plugin.attachments.connections().unwrap();
    let generation = links.get_generation(&PHONE.to_string()).await.unwrap();
    links
        .disconnect(&PHONE.to_string(), generation)
        .await
        .unwrap();
    assert_eq!(p.plugin.attachment(PHONE, 11).await.unwrap().path, one.path);

    let of_another = p.plugin.attachment(US, 11).await.unwrap_err();
    assert!(matches!(of_another, Error::NotFound { .. }));
    let unknown = p.plugin.attachment(PHONE, 13).await.unwrap_err();
    assert!(matches!(unknown, Error::NotFound { .. }), "{unknown:?}");

    // Only that conversation's go with it.
    let mut other = message(3, 30);
    other["thread_id"] = json!(8);
    receives(&p.plugin, json!([other])).await;
    p.plugin.forget_thread(PHONE, 8);
    assert!(one.path.exists() && two.path.exists());
    p.plugin.forget_thread(PHONE, 7);
    assert!(!one.path.exists() && !two.path.exists());

    std::fs::write(&one.path, "left").unwrap();
    p.plugin.forget(PHONE).await;
    until(|| !one.path.exists()).await;
}

#[tokio::test]
async fn a_file_goes_with_its_message() {
    let p = pair().await;
    let files = p.dir.path().join("messages").join(PHONE).join("files");
    let left = || std::fs::read_dir(&files).unwrap().count();
    // Forgotten while the file was on its way.
    let (gone, _) = tokio::join!(p.plugin.attachment(PHONE, 11), async {
        p.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        p.plugin.forget_thread(PHONE, 7);
        p.sends("a b.jpg", "eleven").await;
    });
    assert!(matches!(gone.unwrap_err(), Error::NotFound { .. }));
    assert_eq!(left(), 0);

    // Deleted on the phone.
    let mut picture = message(2, 20);
    picture["attachments"] =
        json!([{ "part_id": 21, "mime_type": "image/jpeg", "unique_identifier": "c" }]);
    receives(&p.plugin, json!([message(1, 10), picture, message(3, 30)])).await;
    let (file, _) = tokio::join!(p.plugin.attachment(PHONE, 21), async {
        p.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        p.sends("c", "picture").await;
    });
    file.unwrap();
    assert_eq!(left(), 1);
    let _ = p.plugin.request_thread(PHONE, 7, None);
    receives(&p.plugin, json!([message(1, 10), message(3, 30)])).await;
    assert_eq!(left(), 0);
}

/// Whether the phone says how large it is or not.
#[tokio::test]
async fn a_file_too_large_to_keep_is_not_kept() {
    let p = pair().await;
    let large: &str = Box::leak("x".repeat(100_000).into_boxed_str());
    for says_size in [true, false] {
        let (refused, _) = tokio::join!(p.plugin.attachment(PHONE, 11), async {
            p.phone.recv_packet(&PHONE.to_string()).await.unwrap();
            p.sends_sized("a b.jpg", large, says_size).await;
        });
        let why = refused.unwrap_err().to_string();
        assert!(why.contains("too large"), "{says_size}: {why}");
    }
    let files = p.dir.path().join("messages").join(PHONE).join("files");
    assert_eq!(std::fs::read_dir(files).unwrap().count(), 0);
}

#[tokio::test]
async fn a_file_that_does_not_come_is_said_so() {
    let p = pair().await;
    // Not asked for.
    p.sends("a b.jpg", "").await;
    let (empty, _) = tokio::join!(p.plugin.attachment(PHONE, 11), async {
        p.answers(11, "").await;
    });
    assert!(empty.unwrap_err().to_string().contains("no longer has"));
    let (nothing, _) = tokio::join!(p.plugin.attachment(PHONE, 11), async {
        p.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        p.sends_sized("a b.jpg", "", false).await;
    });
    assert!(nothing.unwrap_err().to_string().contains("no longer has"));
    let (wanted, _) = tokio::join!(p.plugin.attachment(PHONE, 11), async {
        p.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        p.sends("another.jpg", "").await;
        p.sends("a b.jpg", "eleven").await;
    });
    assert_eq!(std::fs::read(wanted.unwrap().path).unwrap(), b"eleven");
    let (left, _) = tokio::join!(p.plugin.attachment(PHONE, 12), async {
        p.phone.recv_packet(&PHONE.to_string()).await.unwrap();
        p.plugin.on_disconnected(PHONE).await;
    });
    assert!(left.unwrap_err().to_string().contains("left before"));
    let files = p.dir.path().join("messages").join(PHONE).join("files");
    assert_eq!(std::fs::read_dir(files).unwrap().count(), 1);
}
