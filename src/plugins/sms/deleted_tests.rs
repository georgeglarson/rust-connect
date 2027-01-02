#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::deleted::QUIET;
use super::*;
use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};

const PHONE: &str = "messages-phone-aaaaaaaaaaaaaaaaaaa";

async fn receives(plugin: &SmsPlugin, messages: &[(i64, i64)]) {
    let messages: Vec<_> = messages
        .iter()
        .map(
            |(thread, date)| json!({ "_id": date, "thread_id": thread, "date": date, "body": "m" }),
        )
        .collect();
    let body = json!({ "version": 2, "messages": messages });
    let packet = Packet::new("kdeconnect.sms.messages".to_string(), body);
    plugin.handle_packet(PHONE, packet).await.unwrap();
}

/// With the conversations 1 to 4, the first the newest.
async fn with_four() -> SmsPlugin {
    let plugin = SmsPlugin::new();
    receives(&plugin, &[(1, 40), (2, 30), (3, 20), (4, 10)]).await;
    plugin
}

fn threads(plugin: &SmsPlugin) -> Vec<i64> {
    let mut threads: Vec<_> = plugin
        .get_threads(PHONE)
        .iter()
        .map(|t| t.thread_id)
        .collect();
    threads.sort_unstable();
    threads
}

async fn after(time: Duration) {
    tokio::time::sleep(time).await;
    // Whoever woke at the same time has its turn.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

const SHORT: Duration = Duration::from_secs(1);

#[tokio::test(start_paused = true)]
async fn a_conversation_the_phone_does_not_list_goes() {
    let events = Arc::new(PluginEventBroadcaster::new(16, "test"));
    let mut told = events.subscribe();
    let plugin = SmsPlugin::with_events(events);
    receives(&plugin, &[(1, 40), (2, 30), (3, 20), (4, 10)]).await;
    plugin.on_connected(PHONE);
    receives(&plugin, &[(1, 40)]).await;
    receives(&plugin, &[(3, 20)]).await;
    after(QUIET - SHORT).await;
    assert_eq!(threads(&plugin), [1, 2, 3, 4]);
    while told.try_recv().is_ok() {}

    after(SHORT * 2).await;
    // The list may have stopped before the last.
    assert_eq!(threads(&plugin), [1, 3, 4]);
    let told = told.try_recv().unwrap();
    assert!(matches!(told, PluginEvent::SmsThreadsUpdate { device_id } if device_id == PHONE));
}

#[tokio::test(start_paused = true)]
async fn a_slow_list_is_waited_for() {
    let plugin = with_four().await;
    plugin.on_connected(PHONE);
    // The newest message of the second was deleted, so it comes later.
    for one in [(1, 40), (3, 20), (2, 15), (4, 10)] {
        receives(&plugin, &[one]).await;
        after(QUIET - SHORT).await;
    }
    after(QUIET).await;
    assert_eq!(threads(&plugin), [1, 2, 3, 4]);
    // Dropped and back it would have only the one that came now.
    assert_eq!(plugin.get_thread(PHONE, 2).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_list_that_was_cut_off_says_nothing() {
    let plugin = with_four().await;
    plugin.on_connected(PHONE);
    receives(&plugin, &[(1, 40)]).await;
    receives(&plugin, &[(4, 10)]).await;
    plugin.on_disconnected(PHONE).await;
    after(QUIET * 2).await;
    assert_eq!(threads(&plugin), [1, 2, 3, 4]);

    // Nor does one that another takes the place of.
    plugin.on_connected(PHONE);
    receives(&plugin, &[(1, 40)]).await;
    receives(&plugin, &[(4, 10)]).await;
    plugin.on_connected(PHONE);
    after(QUIET * 2).await;
    assert_eq!(threads(&plugin), [1, 2, 3, 4]);
}

/// A conversation that is opened meanwhile goes back further than the list.
#[tokio::test(start_paused = true)]
async fn the_history_of_a_conversation_is_not_the_list() {
    let plugin = with_four().await;
    plugin.on_connected(PHONE);
    receives(&plugin, &[(1, 40)]).await;
    receives(&plugin, &[(1, 5), (1, 40)]).await;
    plugin
        .lock_asked()
        .insert((PHONE.to_string(), 4), Instant::now());
    receives(&plugin, &[(4, 10)]).await;
    after(QUIET * 2).await;
    assert_eq!(threads(&plugin), [1, 2, 3, 4]);
}

#[tokio::test(start_paused = true)]
async fn what_is_dropped_is_not_back_in_the_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = SmsPlugin::new().with_folder(dir.path().to_path_buf());
    receives(&plugin, &[(1, 40), (2, 30), (3, 20)]).await;
    plugin.on_connected(PHONE);
    receives(&plugin, &[(1, 40)]).await;
    receives(&plugin, &[(3, 20)]).await;
    after(QUIET * 2).await;
    let next_run = || threads(&SmsPlugin::new().with_folder(dir.path().to_path_buf()));
    crate::plugins::desktop_popup::fake::until(|| next_run() == [1, 3]).await;
}
