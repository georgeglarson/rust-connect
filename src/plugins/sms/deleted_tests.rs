#![allow(clippy::unwrap_used)]

use serde_json::{json, Value};

use super::*;
use crate::plugins::desktop_popup::fake::until;
use crate::protocol::ConnectionManager;
use crate::utils::test_support::live_link_pair;

const PHONE: &str = "messages-phone-aaaaaaaaaaaaaaaaaaa";
const SOON: Duration = Duration::from_millis(50);

struct Setup {
    plugin: SmsPlugin,
    phone: Arc<ConnectionManager>,
    dir: tempfile::TempDir,
}

/// A phone that had the conversations 1 to 4.
async fn setup() -> Setup {
    let (here, phone, dir) = live_link_pair("messages-us-aaaaaaaaaaaaaaaaaaaaaa", PHONE).await;
    let mut plugin = SmsPlugin::new()
        .with_folder(dir.path().join("messages"))
        .with_connection_manager(here);
    plugin.list_takes = SOON;
    let setup = Setup { plugin, phone, dir };
    setup.sends(&[1, 2, 3, 4]).await;
    setup
}

impl Setup {
    async fn sends(&self, threads: &[i64]) {
        let message = |thread: &i64| json!({ "_id": thread, "thread_id": thread, "date": 10 * thread, "body": "m" });
        let messages: Vec<Value> = threads.iter().map(message).collect();
        let body = json!({ "version": 2, "messages": messages });
        let packet = Packet::new("kdeconnect.sms.messages".to_string(), body);
        self.plugin.handle_packet(PHONE, packet).await.unwrap();
    }

    /// Which conversation the phone is asked for next.
    async fn asked(&self) -> i64 {
        let phone = PHONE.to_string();
        let next = self.phone.recv_packet(&phone);
        let next = tokio::time::timeout(Duration::from_secs(10), next);
        let packet = next.await.expect("it was not asked").unwrap();
        assert_eq!(packet.packet_type, "kdeconnect.sms.request_conversation");
        packet.body["threadID"].as_i64().unwrap()
    }

    async fn is_not_asked(&self) {
        let phone = PHONE.to_string();
        let next = self.phone.recv_packet(&phone);
        let next = tokio::time::timeout(SOON * 6, next).await;
        assert!(next.is_err(), "{next:?}");
    }

    fn threads(&self) -> Vec<i64> {
        threads(&self.plugin)
    }
}

fn threads(plugin: &SmsPlugin) -> Vec<i64> {
    let threads = plugin.get_threads(PHONE);
    let mut threads: Vec<_> = threads.iter().map(|t| t.thread_id).collect();
    threads.sort_unstable();
    threads
}

#[tokio::test]
async fn a_conversation_the_phone_has_no_messages_of_goes() {
    let setup = setup().await;
    setup.plugin.on_connected(PHONE);
    setup.sends(&[4]).await;
    setup.sends(&[2]).await;
    // One it could not read for its list, and one that was deleted.
    for _ in 0..3 {
        match setup.asked().await {
            3 => setup.sends(&[3]).await,
            1 => setup.sends(&[]).await,
            other => panic!("it was asked for {other}"),
        }
    }
    setup.is_not_asked().await;
    assert_eq!(setup.threads(), [2, 3, 4]);
    let folder = setup.dir.path().join("messages");
    until(|| threads(&SmsPlugin::new().with_folder(folder.clone())) == [2, 3, 4]).await;
}

/// It sends an empty list unasked, too.
#[tokio::test]
async fn one_empty_answer_is_not_enough() {
    let setup = setup().await;
    setup.plugin.on_connected(PHONE);
    setup.sends(&[1, 2, 3]).await;
    assert_eq!(setup.asked().await, 4);
    setup.sends(&[]).await;
    assert_eq!(setup.asked().await, 4);
    assert_eq!(setup.threads(), [1, 2, 3, 4]);
    setup.sends(&[4]).await;
    setup.is_not_asked().await;
    setup.sends(&[]).await;
    assert_eq!(setup.threads(), [1, 2, 3, 4]);
    assert!(setup.plugin.listing.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_new_list_ends_the_asking_of_the_last() {
    let setup = setup().await;
    setup.plugin.on_connected(PHONE);
    let _ = setup.asked().await;
    setup.plugin.on_connected(PHONE);
    // The first was not answered, and yet it is asked again.
    let _ = setup.asked().await;
    setup.sends(&[1, 2, 3, 4]).await;
    setup.sends(&[]).await;
    setup.is_not_asked().await;
    assert_eq!(setup.threads(), [1, 2, 3, 4]);
}

#[tokio::test]
async fn an_empty_answer_nobody_waits_for_says_nothing() {
    let setup = setup().await;
    setup.sends(&[]).await;
    setup.plugin.on_connected(PHONE);
    setup.sends(&[]).await;
    assert_eq!(setup.threads(), [1, 2, 3, 4]);
}

/// It does not say which conversation it is for.
#[tokio::test]
async fn an_empty_answer_while_the_user_opens_another_says_nothing() {
    let setup = setup().await;
    setup.plugin.on_connected(PHONE);
    setup.sends(&[1, 2, 3]).await;
    assert_eq!(setup.asked().await, 4);
    setup.sends(&[]).await;
    assert_eq!(setup.asked().await, 4);
    let _ = setup.plugin.request_thread(PHONE, 1, None);
    setup.sends(&[]).await;
    assert_eq!(setup.threads(), [1, 2, 3, 4]);
}

#[tokio::test]
async fn a_phone_that_left_is_asked_nothing() {
    let setup = setup().await;
    setup.plugin.on_connected(PHONE);
    setup.plugin.on_disconnected(PHONE).await;
    setup.is_not_asked().await;
    setup.sends(&[]).await;
    assert_eq!(setup.threads(), [1, 2, 3, 4]);
}
