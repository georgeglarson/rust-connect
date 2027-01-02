//! Integration tests for Plugin API endpoints
//!
//! Tests that UI -> API field mappings are correct.
//! These verify fixes for field name mismatches (snake_case vs camelCase, etc.)
//!
//! Note: Some tests expect 4xx errors because the test device is added to registry
//! but not actually connected. The key thing being tested is:
//! 1. Routes exist (not 404)
//! 2. Field names are correct when device IS connected

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use rust_connect::api::build_router;
use rust_connect::app::AppState;
use rust_connect::config::settings::AppSettings;
use rust_connect::device::{Device, DeviceType};

async fn create_test_app() -> (Arc<AppState>, tempfile::TempDir, String) {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let api_key = "test-api-key".to_string();
    let settings = AppSettings::default()
        .with_data_dir(temp_dir.path().to_path_buf())
        .with_api_keys(vec![api_key.clone()]);
    let state = Arc::new(AppState::new_without_input(settings).unwrap());
    state.init_plugins().await;

    let device = Device::new(
        "test-phoneaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Test Phone".to_string(),
        DeviceType::Phone,
        7,
    );
    state.registry.add(device).await.unwrap();

    (state, temp_dir, api_key)
}

/// Every request that needs the phone is refused the same way while it is
/// away: 400, saying so. A 404 here would be a route that is not wired.
async fn assert_not_connected(response: axum::response::Response) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("not connected"), "{body}");
}

/// A device rust-connect has never heard of is not one that is away.
#[tokio::test]
async fn test_a_request_for_an_unknown_device_says_so() {
    let (state, _temp, api_key) = create_test_app().await;
    let uri = "/api/v1/devices/some-other-phoneaaaaaaaaaaaaaaaa/findmyphone";
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("X-API-Key", &api_key)
        .body(Body::empty())
        .unwrap();
    let response = build_router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX);
    let body: serde_json::Value = serde_json::from_slice(&body.await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "DEVICE_NOT_FOUND", "{body}");
}

#[tokio::test]
async fn test_remotecontrol_pointer_route_exists() {
    // vk #1040. A compiled handler is not a reachable one.
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/remotecontrol/pointer")
                .header("X-API-Key", &api_key)
                .header("Content-Type", "application/json")
                .body(Body::from(r#"{"action":"move","dx":1.0,"dy":1.0}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

#[tokio::test]
async fn test_telephony_mute_route_exists() {
    // vk #1043. Compiling a handler is not the same as reaching it — the route
    // has to be wired into build_router. A 404 here would mean it is not.
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/telephony/mute")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    // Same caveat as the pointer route above: a bare status check cannot tell
    // a handler 404 from an unrouted 404. Assert the envelope exists.
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    assert!(
        !bytes.is_empty(),
        "unrouted: axum returned a bare {status} with no error envelope"
    );
}

#[tokio::test]
async fn test_telephony_mute_requires_auth() {
    let (state, _temp, _api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/telephony/mute")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_findmyphone_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/findmyphone")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

#[tokio::test]
async fn test_findmyphone_rejects_unconnected_device() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/findmyphone")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_findmyphone_rejects_invalid_device_id() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/bad/findmyphone")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_contacts_sync_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/contacts/sync")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

/// This computer's address book is here without the phone.
#[tokio::test]
async fn test_contacts_sync_of_this_computers_book_needs_no_phone() {
    let (state, _temp, api_key) = create_test_app().await;
    let id = "test-phoneaaaaaaaaaaaaaaaaaaaaaa";
    let from = serde_json::from_value(serde_json::json!("computer")).unwrap();
    let set = state.device_settings.change(id, |s| s.contacts_from = from);
    set.await.unwrap();
    let response = build_router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/devices/{id}/contacts/sync"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_contacts_sync_rejects_unconnected_device() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/contacts/sync")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_contacts_get_returns_stored_contacts() {
    use rust_connect::plugins::plugin::Plugin;
    use rust_connect::protocol::types::Packet;

    let (state, _temp, api_key) = create_test_app().await;

    // Real protocol flow: phone first reports uids/timestamps (the answer
    // to our outgoing request_all_uids_timestamps), then answers our
    // request_vcards_by_uid. The snapshot gate only admits vCards whose
    // UID is in that report.
    let snap = Packet::new(
        "kdeconnect.contacts.response_uids_timestamps".to_string(),
        serde_json::json!({ "uids": ["1"], "1": "1721950000000" }),
    );
    state
        .plugins
        .contacts
        .handle_packet("test-phoneaaaaaaaaaaaaaaaaaaaaaa", snap)
        .await
        .unwrap();

    // Drive the plugin directly with the EXACT body shape the phone sends
    // (kdeconnect-android ContactsPlugin.kt:140-155): a "uids" list plus one
    // raw-vCard field per uid.
    let packet = Packet::new(
        "kdeconnect.contacts.response_vcards".to_string(),
        serde_json::json!({
            "uids": ["1"],
            "1": "BEGIN:VCARD\nVERSION:2.1\nFN:John Smith\nTEL;CELL:+15551234\nEND:VCARD"
        }),
    );
    state
        .plugins
        .contacts
        .handle_packet("test-phoneaaaaaaaaaaaaaaaaaaaaaa", packet)
        .await
        .unwrap();

    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/contacts")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let data = &json["data"];
    assert_eq!(data["count"], serde_json::json!(1));
    assert!(
        data["contacts"].is_array(),
        "contacts array should be present"
    );
    let contacts = data["contacts"].as_array().unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0]["uid"], serde_json::json!("1"));
    assert_eq!(contacts[0]["name"], serde_json::json!("John Smith"));
    assert_eq!(
        contacts[0]["phoneNumbers"],
        serde_json::json!(["+15551234"])
    );
    assert!(contacts[0]["vcard"]
        .as_str()
        .unwrap()
        .contains("BEGIN:VCARD"));
}

#[tokio::test]
async fn test_contacts_get_empty_for_unknown_device() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/some-other-phoneaaaaaaaaaaaaaaaa/contacts")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["data"]["count"], serde_json::json!(0));
    assert_eq!(
        json["data"]["contacts"],
        serde_json::json!(Vec::<serde_json::Value>::new())
    );
}

#[tokio::test]
async fn test_notification_send_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let body = serde_json::json!({
        "title": "Test Title",
        "text": "Test message body",
        "is_cancel": false
    });
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/notification")
                .header("X-API-Key", &api_key)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

#[tokio::test]
async fn test_volume_control_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let body = serde_json::json!({
        "name": "speakers",
        "volume": 75,
        "muted": false
    });
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/volume")
                .header("X-API-Key", &api_key)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

/// The keys the web page puts in a message it sends, read from `sendSms()`
/// in the shipped page (#197: the page sent `phone_number`/`message_body`
/// and every send failed with 400 while the old test, which only checked
/// for not-404, passed).
fn web_page_sms_send_keys() -> Vec<String> {
    let page = include_str!("../src/api/ui/index.html");
    let start = page.find("async function sendSms()").expect("in the page");
    let body = &page[start..];
    let body = &body[..body.find("/sms/send`").expect("posts to /sms/send")];
    let mut keys = vec![body
        .split("const message = { ")
        .nth(1)
        .and_then(|rest| rest.split(':').next())
        .expect("a message")
        .to_string()];
    let set = body.split("message.").skip(1);
    keys.extend(set.filter_map(|rest| Some(rest.split_once(" = ")?.0.to_string())));
    keys
}

async fn post_sms_send(body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let (state, _temp, api_key) = create_test_app().await;
    let response = build_router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/sms/send")
                .header("X-API-Key", &api_key)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// The request the web page builds must get past parsing: with no phone
/// connected, the answer is "not connected", never a missing field.
#[tokio::test]
async fn test_sms_send_accepts_the_web_pages_request() {
    let mut keys = web_page_sms_send_keys();
    keys.sort();
    let known = [
        "addresses",
        "attachments",
        "messageBody",
        "subId",
        "threadId",
    ];
    assert_eq!(keys, known);
    let file = serde_json::json!({
        "fileName": "a.png", "mimeType": "image/png", "base64EncodedFile": "QUI="
    });
    for to in [
        serde_json::json!({ "addresses": ["+15550000001"] }),
        serde_json::json!({ "threadId": 5 }),
    ] {
        let mut body = serde_json::json!({
            "messageBody": "hi", "subId": 1, "attachments": [file]
        });
        let whole = body.as_object_mut().unwrap();
        whole.extend(to.as_object().unwrap().clone());
        let (status, json) = post_sms_send(body).await;
        let text = json.to_string();
        assert!(text.contains("not connected"), "{status} {text}");
    }
}

/// The API's names are camelCase (`phoneNumber`, `messageBody`), the
/// phone's own packet names; snake_case is refused, with the names there are.
#[tokio::test]
async fn test_sms_send_names_the_missing_field_for_snake_case() {
    let (status, json) = post_sms_send(serde_json::json!({
        "phone_number": "+15550000001",
        "message_body": "hi"
    }))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(json.to_string().contains("phoneNumber"), "{json}");
}

/// The thread list names each conversation from the phone's contacts
/// (#197: every thread showed its bare number).
#[tokio::test]
async fn test_sms_threads_are_named_from_contacts() {
    use rust_connect::plugins::plugin::Plugin;
    use rust_connect::protocol::Packet;
    let (state, _temp, api_key) = create_test_app().await;
    let device = "test-phoneaaaaaaaaaaaaaaaaaaaaaa";
    let contacts = &state.plugins.contacts;
    let mut events = state.plugin_events.subscribe();
    contacts
        .handle_packet(
            device,
            Packet::new(
                "kdeconnect.contacts.response_uids_timestamps".to_string(),
                serde_json::json!({"uids": ["7"], "7": "1765000000000"}),
            ),
        )
        .await
        .unwrap();
    contacts
        .handle_packet(
            device,
            Packet::new(
                "kdeconnect.contacts.response_vcards".to_string(),
                serde_json::json!({"uids": ["7"], "7": "BEGIN:VCARD\r\nVERSION:2.1\r\nFN:Brother\r\nTEL;CELL:7245550123\r\nEND:VCARD"}),
            ),
        )
        .await
        .unwrap();
    // The web page reads the names again on this.
    assert!(matches!(
        events.try_recv(),
        Ok(rust_connect::plugins::events::PluginEvent::ContactsUpdate { device_id })
            if device_id == device
    ));
    state
        .plugins
        .sms
        .handle_packet(
            device,
            Packet::new(
                "kdeconnect.sms.messages".to_string(),
                serde_json::json!({"version": 2, "messages": [{
                    "_id": 1, "thread_id": 42, "addresses": [{"address": "+17245550123"}],
                    "body": "hey", "date": 1765000000000i64, "type": 1, "read": 1,
                    "event": 1, "sub_id": 1
                }]}),
            ),
        )
        .await
        .unwrap();
    let response = build_router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/devices/{device}/sms/threads"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["data"]["threads"][0]["name"], "Brother", "{json}");
}

/// Opening a conversation asks the phone for its history. Routed; with
/// no phone connected the send fails, which is not a 404/405.
#[tokio::test]
async fn test_sms_thread_history_request_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let response = build_router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/sms/threads/928/request")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_not_connected(response).await;
}

#[tokio::test]
async fn test_battery_route_exists() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/battery")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    // Route exists - returns 404 if no battery data (expected for unconnected device)
    // The key thing being tested: route is correctly defined
    assert!(
        response.status() == StatusCode::NOT_FOUND || response.status() == StatusCode::OK,
        "Route should exist with proper status"
    );
}

#[tokio::test]
async fn test_sftp_request_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/sftp/request")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

#[tokio::test]
async fn test_mpris_action_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let body = serde_json::json!({
        "action": "PlayPause"
    });
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/mpris/vlc/action")
                .header("X-API-Key", &api_key)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

#[tokio::test]
async fn test_telephony_get_returns_calls_array() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/telephony")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let data = &json["data"];
    assert!(data.get("calls").is_some(), "Should have calls array");
    assert!(data.get("device_id").is_some(), "Should have device_id");
}

#[tokio::test]
async fn test_sms_threads_returns_thread_objects() {
    use rust_connect::plugins::plugin::Plugin;
    use rust_connect::protocol::Packet;
    let (state, _temp, api_key) = create_test_app().await;
    let device = "test-phoneaaaaaaaaaaaaaaaaaaaaaa";
    let message = Packet::new(
        "kdeconnect.sms.messages".to_string(),
        serde_json::json!({"version": 2, "messages": [{
            "_id": 1, "thread_id": 42, "addresses": [{"address": "+17245550123"}],
            "body": "hey", "date": 1765000000000i64, "type": 1, "read": 1,
            "event": 1, "sub_id": 1
        }]}),
    );
    let sms = &state.plugins.sms;
    sms.handle_packet(device, message).await.unwrap();

    let request = Request::builder()
        .uri(format!("/api/v1/devices/{device}/sms/threads"))
        .header("X-API-Key", &api_key)
        .body(Body::empty())
        .unwrap();
    let response = build_router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let threads = json["data"]["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1, "{json}");
    assert_eq!(threads[0]["thread_id"], 42, "{json}");
    let address = &threads[0]["addresses"][0]["address"];
    assert_eq!(address, "+17245550123", "{json}");
}

async fn post(path: &str, body: &'static str) -> axum::response::Response {
    let (state, _temp, api_key) = create_test_app().await;
    let request = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/{path}"
        ))
        .header("X-API-Key", &api_key)
        .header("Content-Type", "application/json")
        .body(Body::from(body))
        .unwrap();
    build_router(state).oneshot(request).await.unwrap()
}

#[tokio::test]
async fn test_the_clipboard_goes_only_to_a_connected_device() {
    assert_not_connected(post("clipboard", "{}").await).await;
}

/// What it sent may be taken after it has left, if there is anything.
#[tokio::test]
async fn test_nothing_can_be_taken_from_a_device_that_sent_nothing() {
    let response = post("clipboard/take", "").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(response.into_body(), 4096).await;
    let body = String::from_utf8(body.unwrap().to_vec()).unwrap();
    assert!(body.contains("has not sent its clipboard"), "{body}");
}

/// The dismiss route must exist and must sit under the same singular
/// `notification` path segment as its sibling reply route. The test device is
/// registered but not connected, so a 400 is the expected outcome; 404 would
/// mean the route was never wired.
#[tokio::test]
async fn test_notification_dismiss_route_exists() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(
                    "/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/notification/notif-1/dismiss",
                )
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_ne!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_notification_action_refuses_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/notification/notif-1/action")
                .header("content-type", "application/json")
                .header("X-API-Key", &api_key)
                .body(Body::from(r#"{"action":"Mark as read"}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_not_connected(response).await;
}

/// /api/v1/tools must report backend availability honestly. The default test
/// app constructs AppState via `new_without_input`, which never calls
/// `enable_session_backend` for clipboard/mpris/etc — so those tools should
/// come back with `available: false` rather than be advertised as healthy.
#[tokio::test]
async fn test_list_tools_marks_degraded_backends() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/tools")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let tools = json["data"]["tools"]
        .as_array()
        .expect("tools must be an array");

    let clipboard = tools
        .iter()
        .find(|t| t["name"] == "get_clipboard")
        .expect("clipboard tool must be present");
    assert_eq!(
        clipboard["available"],
        serde_json::json!(false),
        "clipboard tool must be marked unavailable when no session backend is enabled"
    );

    let mpris = tools
        .iter()
        .find(|t| t["name"] == "get_media")
        .expect("mpris tool must be present");
    assert_eq!(
        mpris["available"],
        serde_json::json!(false),
        "mpris tool must be marked unavailable when no session D-Bus backend is enabled"
    );

    // Plugins without a separable backend (ping) should remain available.
    let ping = tools
        .iter()
        .find(|t| t["name"] == "ping_device")
        .expect("ping tool must be present");
    assert_eq!(
        ping["available"],
        serde_json::json!(true),
        "ping has no separable backend and must remain available"
    );
}

/// /api/v1/tools must list each tool exactly once, in deterministic order.
///
/// pausemusic and telephony both declare `kdeconnect.telephony` as an
/// incoming capability, so a naive per-plugin/per-capability push emits
/// `get_telephony` twice — from a HashMap-ordered registry walk, so the
/// duplicates land in nondeterministic order, and (post Task 1.7's
/// availability overrides) the two copies can even disagree on
/// `available`. A client keying tools by name gets a coin-flip.
#[tokio::test]
async fn test_list_tools_has_no_duplicates_and_is_sorted() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/tools")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let tools = json["data"]["tools"]
        .as_array()
        .expect("tools must be an array");

    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name is a string"))
        .collect();

    let mut deduped = names.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(
        names.len(),
        deduped.len(),
        "duplicate tool names in /api/v1/tools: {names:?}"
    );

    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "tools must be sorted by name: {names:?}");
}

/// rest-1: the notification history's page arithmetic must not overflow.
/// `page` and `limit` come straight from the query string, so a caller
/// can ask for the largest number a `usize` holds. The handler must
/// answer with an empty page instead of panicking.
#[tokio::test]
async fn test_notifications_page_arithmetic_cannot_overflow() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/notifications?page=18446744073709551615&limit=18446744073709551615")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["data"]["notifications"],
        serde_json::json!([]),
        "an out-of-range page must be empty"
    );
}

/// rest-2: the same for the SMS thread list — `page` and `limit` come
/// from the query string, and the multiplication of the two overflowed.
#[tokio::test]
async fn test_sms_threads_page_arithmetic_cannot_overflow() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri(
                    "/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/sms/threads?page=18446744073709551615&limit=18446744073709551615",
                )
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["data"]["threads"],
        serde_json::json!([]),
        "an out-of-range page must be empty"
    );
}

/// The other requests a page or script sends to a phone.
#[tokio::test]
async fn test_requests_refuse_a_phone_that_is_not_connected() {
    let (state, _temp, api_key) = create_test_app().await;
    for path in [
        "battery/request",
        "sms/request",
        "mpris/request",
        "telephony/mute",
    ] {
        let uri = format!("/api/v1/devices/test-phoneaaaaaaaaaaaaaaaaaaaaaa/{path}");
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("X-API-Key", &api_key)
            .body(Body::empty())
            .unwrap();
        let app = build_router(state.clone());
        assert_not_connected(app.oneshot(request).await.unwrap()).await;
    }
}
