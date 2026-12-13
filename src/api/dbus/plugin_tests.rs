//! What a device can do, asked the way KDE's programs do

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use std::collections::{HashMap, HashSet};

use serde_json::json;
use zbus::wire::{Structure, Variant};

use super::tests::{phone, Client};
use super::*;
use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
use crate::plugins::plugin::Plugin;
use crate::protocol::ConnectionManager;

struct Phone {
    state: Arc<AppState>,
    client: Client,
    link: Arc<ConnectionManager>,
    _dirs: [tempfile::TempDir; 2],
}

fn at(object: &str) -> String {
    let at = format!("{}/{object}", device::path(PEER_ID));
    at.trim_end_matches('/').to_string()
}

/// A phone that can do everything, after `before`.
async fn phone_with(before: impl AsyncFnOnce(&Arc<AppState>)) -> Phone {
    let (state, data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let (link, _, dir) = connect_paired_peer(&state).await;
    let mut phone = phone(PEER_ID, "Phone");
    let all = device::all_capabilities();
    phone.incoming_capabilities = all.clone();
    phone.outgoing_capabilities = all;
    state.registry.add(phone).await.unwrap();
    before(&state).await;
    let client = Client::of(&state).await;
    Phone {
        state,
        client,
        link,
        _dirs: [data, dir],
    }
}

impl Phone {
    async fn says(&self, plugin: &dyn Plugin, packet: &str, body: serde_json::Value) {
        let packet = Packet::new(format!("kdeconnect.{packet}"), body);
        plugin.handle_packet(PEER_ID, packet).await.unwrap();
    }

    /// The next packet the phone gets, and what is in it.
    async fn gets(&self, packet: &str) -> serde_json::Value {
        let us = OUR_ID.to_string();
        let got = self.link.recv_packet(&us);
        let got = tokio::time::timeout(Duration::from_secs(10), got).await;
        let got = got.expect("a packet").unwrap();
        assert_eq!(got.packet_type, format!("kdeconnect.{packet}"));
        got.body
    }

    async fn asks(
        &self,
        object: &str,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + zbus::wire::DynamicType),
    ) {
        self.client
            .ask::<()>(&at(object), interface, method, body)
            .await;
    }

    async fn sets(&self, object: &str, interface: &str, name: &str, value: Variant<'_>) {
        let properties = "org.freedesktop.DBus.Properties";
        self.asks(object, properties, "Set", &(interface, name, value))
            .await;
    }

    /// All signals until `last`, as `object name(what it says)`.
    async fn hears_until(&mut self, last: &str) -> Vec<String> {
        let mut all = Vec::new();
        loop {
            let (path, name, says) = self.client.hears().await;
            let object = path.strip_prefix(&device::path(PEER_ID)).unwrap_or(&path);
            all.push(format!("{object} {name}({says})"));
            if name == last {
                return all;
            }
        }
    }
}

#[tokio::test]
async fn every_plugin_has_its_object() {
    let p = phone_with(async |_| {}).await;
    let of = Of {
        state: p.state.clone(),
        id: PEER_ID.to_string(),
        shared: Tree::new(mpsc::unbounded_channel().0).shared,
    };
    let mut interfaces = HashSet::new();
    for (path, object) in objects(&p.state, &of.shared).await {
        let name = object.interface();
        interfaces.insert(name);
        let given = p.client.all(&path, name).await;
        let is = object.types();
        assert_eq!(given.len(), is.len(), "{name}");
        for (property, value) in &given {
            assert_eq!(value.value_signature(), is[property.as_str()], "{property}");
        }
    }
    // All but a notification, of which there is none.
    assert_eq!(interfaces.len(), 20);
}

#[tokio::test]
async fn what_it_is_asked_for_goes_to_the_phone() {
    let p = phone_with(async |_| {}).await;
    p.asks("ping", Ping::NAME, "sendPing", &("hello",)).await;
    assert_eq!(p.gets("ping").await["message"], "hello");
    p.asks("ping", Ping::NAME, "sendPing", &()).await;
    p.gets("ping").await;
    p.asks("findmyphone", FindMyPhone::NAME, "ring", &()).await;
    p.gets("findmyphone.request").await;
    p.asks("share", Share::NAME, "shareText", &("a text",))
        .await;
    assert_eq!(p.gets("share.request").await["text"], "a text");
    let link = vec!["https://example.org/"];
    p.asks("share", Share::NAME, "shareUrls", &(link,)).await;
    let got = p.gets("share.request").await;
    assert_eq!(got["url"], "https://example.org/");
    p.sets("lockdevice", Lock::NAME, "isLocked", true.into())
        .await;
    assert_eq!(p.gets("lock.request").await["setLocked"], true);

    let control = RemoteControl::NAME;
    p.asks("remotecontrol", control, "moveCursor", &((3, -4),))
        .await;
    let got = p.gets("mousepad.request").await;
    assert_eq!((&got["dx"], &got["dy"]), (&json!(3), &json!(-4)));
    let command = HashMap::from([("singleclick", Variant::from(true))]);
    p.asks("remotecontrol", control, "sendCommand", &(command,))
        .await;
    assert_eq!(p.gets("mousepad.request").await["singleclick"], true);
    let key = ("a", 0, true, false);
    p.asks("remotekeyboard", RemoteKeyboard::NAME, "sendKeyPress", &key)
        .await;
    let got = p.gets("mousepad.request").await;
    assert_eq!((&got["key"], &got["shift"]), (&json!("a"), &json!(true)));

    let file = p._dirs[0].path().join("a photo.jpg");
    std::fs::write(&file, "x").unwrap();
    let url = crate::utils::file_url::of(&file);
    p.asks("share", Share::NAME, "shareUrl", &(url,)).await;
    assert_eq!(p.gets("share.request").await["filename"], "a photo.jpg");
    let gone = p._dirs[0].path().join("none").display().to_string();
    let gone = format!("file://{gone}");
    let (share, gone) = (at("share"), (gone,));
    let refused = p
        .client
        .try_ask::<()>(&share, Share::NAME, "shareUrl", &gone);
    assert!(refused.await.is_err());
}

#[tokio::test]
async fn what_the_phone_says_is_told() {
    let mut p = phone_with(async |_| {}).await;
    let state = p.state.clone();
    let plugins = &state.plugins;
    let body = json!({ "currentCharge": 42, "isCharging": true, "thresholdEvent": 0 });
    p.says(&*plugins.battery, "battery", body).await;
    let heard = p.hears_until("refreshed").await;
    assert_eq!(heard, ["/battery refreshed(true, 42)"]);

    let body = json!({ "event": "ringing", "phoneNumber": "555", "contactName": "Ann", "isCancel": false });
    p.says(&*plugins.telephony, "telephony", body).await;
    let heard = p.hears_until("callReceived").await;
    assert!(
        heard[0].starts_with("/telephony callReceived(\"callReceived\", \"555\", \"Ann\""),
        "{heard:?}"
    );
}

#[tokio::test]
async fn a_player_is_followed_and_told_what_to_do() {
    let mut p = phone_with(async |_| {}).await;
    let state = p.state.clone();
    let mpris = &*state.plugins.mpris;
    let list = json!({ "playerList": ["Music", "Radio"] });
    p.says(mpris, "mpris", list).await;
    for player in ["Music", "Radio"] {
        let says = json!({ "player": player, "title": format!("{player}'s"), "isPlaying": true, "volume": 30, "canSeek": true });
        p.says(mpris, "mpris", says).await;
    }
    p.hears_until("propertiesChanged").await;
    let all = p.client.all(&at("mprisremote"), Players::NAME).await;
    assert_eq!(String::try_from(all["title"].clone()).unwrap(), "Music's");
    p.sets("mprisremote", Players::NAME, "player", "Radio".into())
        .await;
    while p.link.recv_packet(&OUR_ID.to_string()).await.unwrap().body["player"] != "Radio" {}
    let all = p.client.all(&at("mprisremote"), Players::NAME).await;
    assert_eq!(String::try_from(all["title"].clone()).unwrap(), "Radio's");
    assert_eq!(i32::try_from(all["volume"].clone()).unwrap(), 30);
    p.asks("mprisremote", Players::NAME, "sendAction", &("Next",))
        .await;
    let got = p.gets("mpris.request").await;
    assert_eq!(
        (&got["player"], &got["action"]),
        (&json!("Radio"), &json!("Next"))
    );
    p.sets("mprisremote", Players::NAME, "volume", 70.into())
        .await;
    assert_eq!(p.gets("mpris.request").await["setVolume"], 70);
}

#[tokio::test]
async fn a_notification_comes_and_goes() {
    let mut p = phone_with(async |_| {}).await;
    let state = p.state.clone();
    let notification = &*state.plugins.notification;
    let body = json!({
        "id": "0|chat|1", "appName": "Chat", "title": "Ann", "text": "Hi", "ticker": "Ann: Hi",
        "isClearable": true, "requestReplyId": "r1",
    });
    p.says(notification, "notification", body).await;
    let heard = p.hears_until("notificationPosted").await;
    assert_eq!(heard, ["/notifications notificationPosted(\"1\")"]);
    let (all, interface) = (Notifications::NAME, Notification::NAME);
    let active: Vec<String> = p
        .client
        .ask(&at("notifications"), all, "activeNotifications", &())
        .await;
    assert_eq!(active, ["1"]);
    let one = p.client.all(&at("notifications/1"), interface).await;
    let text = |name: &str| String::try_from(one[name].clone()).unwrap();
    let is = [
        "internalId",
        "appName",
        "title",
        "text",
        "ticker",
        "replyId",
    ]
    .map(text);
    assert_eq!(is, ["0|chat|1", "Chat", "Ann", "Hi", "Ann: Hi", "r1"]);

    p.asks("notifications", all, "sendReply", &("r1", "Hello"))
        .await;
    let got = p.gets("notification.reply").await;
    assert_eq!(got["message"], "Hello");
    p.asks("notifications/1", interface, "dismiss", &()).await;
    assert_eq!(p.gets("notification.request").await["cancel"], "0|chat|1");
    let heard = p.hears_until("notificationRemoved").await;
    assert_eq!(heard, ["/notifications notificationRemoved(\"1\")"]);
}

fn sms(id: i64, thread: i64, date: i64, body: &str) -> serde_json::Value {
    json!({
        "_id": id, "thread_id": thread, "date": date, "body": body, "type": 1, "read": 1,
        "event": 1, "addresses": [{ "address": "555" }], "sub_id": 1,
    })
}

async fn texted(state: &Arc<AppState>, messages: &[serde_json::Value]) {
    let body = json!({ "version": 2, "messages": messages });
    let packet = Packet::new("kdeconnect.sms.messages".to_string(), body);
    let sms = &state.plugins.sms;
    sms.handle_packet(PEER_ID, packet).await.unwrap();
}

#[tokio::test]
async fn conversations_are_read_and_answered() {
    let first = [
        sms(1, 7, 10, "one"),
        sms(2, 7, 20, "two"),
        sms(3, 8, 5, "else"),
    ];
    let mut p = phone_with(async |state| texted(state, &first).await).await;
    let interface = Conversations::NAME;
    let active: Vec<zbus::wire::OwnedVariant> = p
        .client
        .ask(
            &device::path(PEER_ID),
            interface,
            "activeConversations",
            &(),
        )
        .await;
    assert_eq!(active.len(), 2);
    let Variant::Structure(newest) = &*active[0] else {
        panic!("a message");
    };
    assert_eq!(newest.signature().to_string(), "(isa(s)xiixixa(xsss))");
    assert_eq!(newest.fields()[1], Variant::from("two"));

    // Two are here, and the phone has another.
    p.asks("", interface, "requestConversation", &(7i64, 0, 3))
        .await;
    let asked = p.gets("sms.request_conversation").await;
    assert_eq!(
        (&asked["threadID"], &asked["rangeStartTimestamp"]),
        (&json!(7), &json!(10))
    );
    texted(&p.state, &[sms(9, 7, 1, "zero")]).await;
    let mut heard = Vec::new();
    while heard.len() < 4 {
        let (_, name, says) = p.client.hears().await;
        heard.push((name, says));
    }
    for (heard, text) in heard.iter().zip(["two", "one", "zero"]) {
        assert_eq!(heard.0, "conversationUpdated");
        assert!(heard.1.contains(&format!("\"{text}\"")), "{heard:?}");
    }
    assert_eq!(heard[3].0, "conversationLoaded");

    // Nothing of what is past the end, but there may be more to fetch.
    p.asks("", interface, "requestConversation", &(7i64, 9, 9))
        .await;
    let asked = p.gets("sms.request_conversation").await;
    assert_eq!(asked["threadID"], 7);

    let none: Vec<Variant<'_>> = Vec::new();
    p.asks("", interface, "replyToConversation", &(7i64, "Yes", &none))
        .await;
    let got = p.gets("sms.request").await;
    assert_eq!(got["messageBody"], "Yes");
    assert_eq!(got["addresses"][0]["address"], "555");

    // As KDE's programs send a number, and as a script would.
    let (theirs, plain) = (Structure::from(("556",)), Variant::from("557"));
    let to = vec![Variant::from(theirs), plain];
    let file = p._dirs[0].path().join("a.png");
    std::fs::write(&file, "x").unwrap();
    let files = vec![Variant::from(crate::utils::file_url::of(&file))];
    p.asks("sms", Sms::NAME, "sendSms", &(to, "Hi", files, 2i64))
        .await;
    let got = p.gets("sms.request").await;
    let to: Vec<_> = got["addresses"].as_array().unwrap().iter().collect();
    assert_eq!(
        to,
        [&json!({ "address": "556" }), &json!({ "address": "557" })]
    );
    assert_eq!(
        (&got["subID"], &got["attachments"][0]["fileName"]),
        (&json!(2), &json!("a.png"))
    );
}

/// What comes of another conversation meanwhile is not what is waited for.
#[tokio::test]
async fn a_reply_waits_for_its_own_conversation() {
    let p = phone_with(async |_| {}).await;
    let none: Vec<Variant<'_>> = Vec::new();
    let reply = (7i64, "Yes", &none);
    p.asks("", Conversations::NAME, "replyToConversation", &reply)
        .await;
    assert_eq!(p.gets("sms.request_conversation").await["threadID"], 7);
    texted(&p.state, &[sms(3, 8, 5, "else")]).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    texted(&p.state, &[sms(1, 7, 10, "one")]).await;
    assert_eq!(p.gets("sms.request").await["messageBody"], "Yes");
}

/// The first was moved away, and another came with its name.
#[test]
fn a_file_of_the_same_name_is_told_again() {
    let came = |files: &[&str]| vec![("received", texts(files.iter().copied()))];
    let told = |before: &[&str], now: &[&str]| {
        let said = Share::changed(&came(before), &came(now));
        said.into_iter().map(|(_, says)| says).collect::<Vec<_>>()
    };
    let a = || vec![Value::from("file:///a")];
    assert_eq!(told(&["file:///a"], &["file:///a", "file:///a"]), [a()]);
    assert_eq!(told(&["file:///b"], &["file:///b", "file:///a"]), [a()]);
    assert_eq!(told(&["file:///b", "file:///a"], &["file:///a"]).len(), 0);
}

#[tokio::test]
async fn whether_the_clipboard_is_shared_is_said() {
    let mut p = phone_with(async |_| {}).await;
    let change = serde_json::from_str(r#"{"clipboard_send":false}"#).unwrap();
    let device = PEER_ID.to_string();
    crate::services::device_settings::change_device_settings(&p.state, &device, change)
        .await
        .unwrap();
    let heard = p.hears_until("autoShareDisabledChanged").await;
    assert!(heard[0].ends_with("(true)"), "{heard:?}");
}

/// Some phones send the number as text.
#[tokio::test]
async fn a_picture_is_told_with_its_number() {
    let mut picture = sms(1, 7, 10, "one");
    picture["attachments"] = json!([{
        "part_id": "42", "mime_type": "image/png",
        "encoded_thumbnail": "", "unique_identifier": "a.png",
    }]);
    let p = phone_with(async |state| texted(state, &[picture]).await).await;
    let (path, interface) = (device::path(PEER_ID), Conversations::NAME);
    let active = p.client.ask(&path, interface, "activeConversations", &());
    let active: Vec<zbus::wire::OwnedVariant> = active.await;
    assert!(
        active[0].to_string().contains("42, \"image/png\""),
        "{}",
        *active[0]
    );
}

#[tokio::test]
async fn a_new_message_is_told_once() {
    let first = [sms(1, 7, 10, "one")];
    let mut p = phone_with(async |state| texted(state, &first).await).await;
    texted(&p.state, &[sms(2, 7, 20, "two"), sms(3, 8, 30, "other")]).await;
    let mut heard = Vec::new();
    while heard.len() < 4 {
        let (_, name, says) = p.client.hears().await;
        heard.push(format!("{name} {}", says.contains("\"two\"")));
    }
    assert_eq!(
        heard,
        [
            "conversationUpdated true",
            "conversationLoaded false",
            "conversationCreated false",
            "conversationLoaded false"
        ]
    );
    p.state.plugins.sms.forget_thread(PEER_ID, 8);
    texted(&p.state, &[sms(4, 7, 40, "three")]).await;
    let heard = p.hears_until("conversationUpdated").await;
    assert!(heard[0].contains("conversationRemoved"), "{heard:?}");
}
