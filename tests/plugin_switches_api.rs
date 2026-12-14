//! Integration tests for the per-device plugin switch endpoints:
//! `GET /api/v1/devices/{device_id}/plugins` and
//! `PUT /api/v1/devices/{device_id}/plugins/{name}`.
//!
//! Each request goes through the real router (auth included) with the
//! `oneshot` adapter, so a handler that is not wired, or wired but not in
//! the OpenAPI spec, shows up here as well as in the lints.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use std::sync::Arc;
use tower::ServiceExt;

use rust_connect::api::build_router;
use rust_connect::app::AppState;
use rust_connect::config::settings::{AppSettings, PluginsConfig};
use rust_connect::device::{Device, DeviceType};

/// A wire-format device id (32-38 chars of `[a-zA-Z0-9_-]`).
const DEVICE: &str = "test-phone-aaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_DEVICE: &str = "other-phone-aaaaaaaaaaaaaaaaaaaaaa";
const UNKNOWN_DEVICE: &str = "ghost-phone-aaaaaaaaaaaaaaaaaaaaa";

async fn create_test_app(
    plugins: PluginsConfig,
) -> (Router, Arc<AppState>, String, tempfile::TempDir) {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let api_key = "test-api-key".to_string();
    let mut settings = AppSettings::default()
        .with_data_dir(temp_dir.path().to_path_buf())
        .with_api_keys(vec![api_key.clone()]);
    settings.plugins = plugins;
    let state = Arc::new(AppState::new_without_input(settings).unwrap());
    state.init_plugins().await;
    for id in [DEVICE, OTHER_DEVICE] {
        state
            .registry
            .add(Device::new(
                id.to_string(),
                "Test Phone".to_string(),
                DeviceType::Phone,
                7,
            ))
            .await
            .unwrap();
    }
    (build_router(state.clone()), state, api_key, temp_dir)
}

/// Send one request through the router; return the status and the parsed
/// JSON body.
async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    api_key: Option<&str>,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(api_key) = api_key {
        request = request.header("X-API-Key", api_key);
    }
    let request = match body {
        Some(body) => request
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "body is not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, json)
}

/// Read what the far end of a link received, or `None` when nothing
/// arrives in time for a loopback send.
async fn received_by(
    peer: &rust_connect::protocol::ConnectionManager,
    device_id: &str,
) -> Option<rust_connect::Packet> {
    tokio::time::timeout(
        std::time::Duration::from_millis(300),
        peer.recv_packet(&device_id.to_string()),
    )
    .await
    .ok()
    .and_then(|result| result.ok())
}

fn row<'a>(plugins: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
    plugins
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no row for {name}: {plugins:?}"))
}

/// A live link between the daemon and a far end that answers as
/// `device_id`. A handler that sends reaches the plugin gate — which sits
/// after the connection lookup — only over a real connection.
///
/// The two ends share the daemon's certificates, as the in-crate
/// `live_link_pair` fixture has them; the far end keeps its own listener
/// task, which the returned handle keeps alive.
async fn connect_peer(
    state: &Arc<AppState>,
    device_id: &str,
) -> (
    Arc<rust_connect::protocol::ConnectionManager>,
    tokio::task::JoinHandle<()>,
) {
    use rust_connect::protocol::ConnectionManager;

    let peer = Arc::new(ConnectionManager::new(state.cert_manager.clone()).unwrap());
    peer.set_device_identity("switch-test-daemon-aaaaaaaaaaaaaaa", "Daemon");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = peer.clone();
    let accepted_as = device_id.to_string();
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        server.accept_test(accepted_as, stream).await.unwrap();
        std::future::pending::<()>().await
    });

    state
        .connection_manager
        .connect(&device_id.to_string(), addr)
        .await
        .unwrap();
    // Nothing is sent to a device that is not paired, or whose link does
    // not carry the certificate it was paired with.
    let id = device_id.to_string();
    let cert = state.connection_manager.get_peer_certificate(&id).await;
    state
        .cert_manager
        .store_peer_certificate(device_id, &cert.unwrap())
        .unwrap();
    state
        .pairing_handler
        .paired_handle()
        .write()
        .await
        .insert(device_id.to_string(), jiff::Timestamp::now());
    (peer, handle)
}

const PLUGINS_URI: &str = "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/plugins";
const BATTERY_URI: &str = "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/plugins/battery";

/// GET lists one row per registered plugin, sorted by name, each with its
/// effective state and where that state comes from.
#[tokio::test]
async fn get_lists_every_registered_plugin_sorted_with_its_source() {
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;

    let (status, json) = call(&app, Method::GET, PLUGINS_URI, Some(&api_key), None).await;

    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["status"], "ok");
    let data = &json["data"];
    assert_eq!(data["device_id"], DEVICE);
    let plugins = data["plugins"].as_array().expect("plugins is a list");
    assert_eq!(
        plugins.len(),
        state.plugin_registry.list().await.len(),
        "one row per registered plugin"
    );
    let names: Vec<String> = plugins
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_string())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "sorted by name");
    let unique: std::collections::HashSet<&String> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "no plugin is listed twice");

    let battery = row(plugins, "battery");
    assert_eq!(
        *battery,
        serde_json::json!({"name": "battery", "enabled": true, "source": "default", "default_enabled": true}),
        "a plugin that is on by default"
    );
    for name in [
        "screensaver-inhibit",
        "sendnotifications",
        "shareinputdevices",
    ] {
        assert_eq!(
            *row(plugins, name),
            serde_json::json!({"name": name, "enabled": false, "source": "default", "default_enabled": false}),
            "{name} is off by default, as in KDE Connect"
        );
    }
}

/// The `source` follows the resolution order: the device's own override,
/// else the config list, else the default.
#[tokio::test]
async fn get_reports_where_each_plugins_state_comes_from() {
    let config = PluginsConfig {
        enable: vec!["screensaver-inhibit".to_string()],
        disable: vec!["battery".to_string()],
    };
    let (app, state, api_key, _temp) = create_test_app(config).await;
    state
        .plugin_switches
        .set(DEVICE, "battery", true)
        .await
        .unwrap();

    let (status, json) = call(&app, Method::GET, PLUGINS_URI, Some(&api_key), None).await;

    assert_eq!(status, StatusCode::OK, "{json}");
    let plugins = json["data"]["plugins"].as_array().unwrap();
    assert_eq!(row(plugins, "battery")["enabled"], true);
    assert_eq!(
        row(plugins, "battery")["source"],
        "device",
        "the device's own override wins"
    );
    assert_eq!(row(plugins, "screensaver-inhibit")["enabled"], true);
    assert_eq!(row(plugins, "screensaver-inhibit")["source"], "config");
    assert_eq!(row(plugins, "sendnotifications")["enabled"], false);
    assert_eq!(row(plugins, "sendnotifications")["source"], "default");
    assert_eq!(row(plugins, "ping")["source"], "default");
}

/// PUT answers with the updated row; a later GET shows the same state; it
/// is on disk; and it is this device's alone.
#[tokio::test]
async fn put_round_trips() {
    let (app, state, api_key, temp) = create_test_app(PluginsConfig::default()).await;

    let (status, json) = call(
        &app,
        Method::PUT,
        BATTERY_URI,
        Some(&api_key),
        Some(r#"{"enabled": false}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["status"], "ok");
    assert_eq!(
        json["data"],
        serde_json::json!({"name": "battery", "enabled": false, "source": "device", "default_enabled": true}),
        "the updated row"
    );

    let (_, json) = call(&app, Method::GET, PLUGINS_URI, Some(&api_key), None).await;
    let plugins = json["data"]["plugins"].as_array().unwrap();
    assert_eq!(row(plugins, "battery")["enabled"], false);
    assert_eq!(row(plugins, "battery")["source"], "device");

    let on_disk: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("plugin-settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(on_disk, serde_json::json!({DEVICE: {"battery": false}}));

    assert!(
        state.plugin_switches.is_enabled("battery", OTHER_DEVICE),
        "another device is not touched"
    );

    // A default-off plugin turned on for this device only.
    let uri = "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/plugins/sendnotifications";
    let (status, json) = call(
        &app,
        Method::PUT,
        uri,
        Some(&api_key),
        Some(r#"{"enabled": true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json["data"],
        serde_json::json!({"name": "sendnotifications", "enabled": true, "source": "device", "default_enabled": false})
    );
    assert!(state
        .plugin_switches
        .is_enabled("sendnotifications", DEVICE));
    assert!(!state
        .plugin_switches
        .is_enabled("sendnotifications", OTHER_DEVICE));

    // And back on for the first one.
    let (status, json) = call(
        &app,
        Method::PUT,
        BATTERY_URI,
        Some(&api_key),
        Some(r#"{"enabled": true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["data"]["enabled"], true);
    assert_eq!(
        json["data"]["source"], "device",
        "the device's answer is kept, not dropped"
    );
}

/// A name no registered plugin answers to is not found: 404
/// `PLUGIN_NOT_FOUND` in the envelope (it used to be a 400
/// `INVALID_REQUEST`), and nothing is recorded for it.
#[tokio::test]
async fn put_an_unknown_plugin_is_404() {
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let uri = "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/plugins/no-such-plugin";

    let (status, json) = call(
        &app,
        Method::PUT,
        uri,
        Some(&api_key),
        Some(r#"{"enabled": false}"#),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{json}");
    assert_eq!(json["status"], "error", "{json}");
    assert_eq!(json["error"]["code"], "PLUGIN_NOT_FOUND", "{json}");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no-such-plugin"),
        "the message names the plugin: {}",
        json["error"]["message"]
    );
    assert_eq!(
        state.plugin_switches.state("no-such-plugin", DEVICE),
        (true, rust_connect::plugins::SwitchSource::Default),
        "nothing was recorded"
    );
}

/// A change that cannot be saved is the daemon's failure to report: 500
/// in the envelope, with the switch left as it was.
#[tokio::test]
async fn put_a_change_that_cannot_be_saved_is_500() {
    let (app, state, api_key, temp) = create_test_app(PluginsConfig::default()).await;
    // A directory where the save writes its temp file: the save fails.
    std::fs::create_dir_all(temp.path().join("plugin-settings.json.tmp")).unwrap();

    let (status, json) = call(
        &app,
        Method::PUT,
        BATTERY_URI,
        Some(&api_key),
        Some(r#"{"enabled": false}"#),
    )
    .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{json}");
    assert_eq!(json["status"], "error", "{json}");
    assert_eq!(
        state.plugin_switches.state("battery", DEVICE),
        (true, rust_connect::plugins::SwitchSource::Default),
        "a change that was not saved is not switched"
    );
}

/// The spec lists what the switch PUT answers beyond 200 and 401: 400, a
/// 404 that covers the plugin as well as the device, and a 500 for a
/// change that could not be saved — each with the error envelope.
#[test]
fn the_spec_documents_the_switch_puts_404_and_500() {
    use utoipa::OpenApi;
    let spec = serde_json::to_value(rust_connect::api::openapi::ApiDoc::openapi()).unwrap();
    let responses =
        &spec["paths"]["/api/v1/devices/{device_id}/plugins/{name}"]["put"]["responses"];

    for (status, description) in [
        ("400", "Invalid request"),
        ("404", "Device or plugin not found"),
        ("500", "The setting could not be saved"),
    ] {
        assert_eq!(
            responses[status]["description"], description,
            "{status}: {}",
            responses[status]
        );
        assert_eq!(
            responses[status]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ApiError",
            "{status}: {}",
            responses[status]
        );
    }
}

/// Both endpoints answer 404 for a device the registry does not know —
/// the envelope, so it is the handler's answer and not axum's bare 404.
#[tokio::test]
async fn an_unknown_device_is_404_on_both_endpoints() {
    let (app, _state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let list = format!("/api/v1/devices/{UNKNOWN_DEVICE}/plugins");
    let one = format!("/api/v1/devices/{UNKNOWN_DEVICE}/plugins/battery");

    let (status, json) = call(&app, Method::GET, &list, Some(&api_key), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{json}");
    assert_eq!(json["error"]["code"], "DEVICE_NOT_FOUND");

    let (status, json) = call(
        &app,
        Method::PUT,
        &one,
        Some(&api_key),
        Some(r#"{"enabled": false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{json}");
    assert_eq!(json["error"]["code"], "DEVICE_NOT_FOUND");
}

/// Both endpoints sit behind the API key.
#[tokio::test]
async fn both_endpoints_require_the_api_key() {
    let (app, _state, _api_key, _temp) = create_test_app(PluginsConfig::default()).await;

    let (status, _) = call(&app, Method::GET, PLUGINS_URI, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        Method::PUT,
        BATTERY_URI,
        None,
        Some(r#"{"enabled": false}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A body that is not `{"enabled": bool}` is refused in the error
/// envelope, and a device id off the wire format is a bad request.
#[tokio::test]
async fn malformed_input_is_400_in_the_envelope() {
    let (app, _state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;

    for body in [r#"{"enabled": "yes"}"#, "{}", "not json"] {
        let (status, json) = call(&app, Method::PUT, BATTERY_URI, Some(&api_key), Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {json}");
        assert_eq!(json["error"]["code"], "INVALID_REQUEST", "{body}: {json}");
        assert_eq!(json["status"], "error", "{body}: {json}");
    }

    let (status, json) = call(
        &app,
        Method::GET,
        "/api/v1/devices/abc/plugins",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
}

/// The phone's notification, as the daemon holds it once the phone sent
/// it: it carries two actions and a reply handle.
async fn phone_notification_with_actions(state: &AppState) {
    use rust_connect::plugins::Plugin;
    let packet = rust_connect::Packet::new(
        "kdeconnect.notification".to_string(),
        serde_json::json!({
            "id": "0|com.signal|1|null|10203",
            "appName": "Signal",
            "title": "Alice",
            "text": "on my way",
            "isCancel": false,
            "isClearable": true,
            "silent": true,
            "actions": ["Reply", "Mark as read"],
            "requestReplyId": "reply-handle-1",
        }),
    );
    state
        .plugins
        .notification
        .handle_packet(DEVICE, packet)
        .await
        .unwrap();
}

const ACTION_URI: &str =
    "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/notification/0%7Ccom.signal%7C1%7Cnull%7C10203/action";

/// `POST .../notification/{id}/action` is the notification plugin's: while
/// that plugin is off for the device it answers 409 `PLUGIN_DISABLED` and
/// nothing reaches the phone. No plugin declares
/// `kdeconnect.notification.action`, so the send used to go out whatever
/// the switch said.
#[tokio::test]
async fn an_action_is_refused_while_the_notification_plugin_is_off() {
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;
    phone_notification_with_actions(&state).await;
    let action = || {
        (
            Method::POST,
            ACTION_URI,
            Some(r#"{"action": "Mark as read"}"#),
        )
    };

    // On (the default): the action goes out.
    let (method, uri, body) = action();
    let (status, json) = call(&app, method, uri, Some(&api_key), body).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let packet = phone.recv_packet(&DEVICE.to_string()).await.unwrap();
    assert_eq!(packet.packet_type, "kdeconnect.notification.action");

    rust_connect::services::plugin_switch::set_plugin_switch(
        &state,
        &DEVICE.to_string(),
        "notification",
        false,
    )
    .await
    .unwrap();
    let (method, uri, body) = action();
    let (status, json) = call(&app, method, uri, Some(&api_key), body).await;

    assert_eq!(status, StatusCode::CONFLICT, "{json}");
    assert_eq!(json["status"], "error", "{json}");
    assert_eq!(json["error"]["code"], "PLUGIN_DISABLED", "{json}");
    assert!(
        received_by(&phone, DEVICE).await.is_none(),
        "nothing reaches the phone while the plugin is off"
    );
}

/// The dismissal is the notification plugin's own send, so that plugin's
/// switch decides it — not the packet's type. In the daemon the
/// notification plugin is the only declared sender of
/// `kdeconnect.notification.request`, so there the two gates always
/// agree; this test adds a second sender to the index to make them
/// disagree. With notification off and the other sender on, the route
/// answers 409 and nothing reaches the phone (judged by type, the packet
/// went out). With the switches the other way round it still goes.
#[tokio::test]
async fn a_dismissal_follows_the_notification_plugins_switch_alone() {
    use rust_connect::services::plugin_switch::set_plugin_switch;

    let config = PluginsConfig {
        enable: vec!["sendnotifications".to_string()],
        disable: Vec::new(),
    };
    let (app, state, api_key, _temp) = create_test_app(config).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;
    let uri = format!("/api/v1/devices/{DEVICE}/notification/{NOTIFICATION_SEGMENT}/dismiss");
    state.plugin_switches.register_outgoing(
        "sendnotifications",
        &["kdeconnect.notification.request".to_string()],
    );

    set_plugin_switch(&state, &DEVICE.to_string(), "notification", false)
        .await
        .unwrap();

    let (status, json) = call(&app, Method::POST, &uri, Some(&api_key), None).await;

    assert_eq!(status, StatusCode::CONFLICT, "{json}");
    assert_eq!(json["error"]["code"], "PLUGIN_DISABLED", "{json}");
    assert!(
        received_by(&phone, DEVICE).await.is_none(),
        "nothing reaches the phone while the notification plugin is off"
    );

    set_plugin_switch(&state, &DEVICE.to_string(), "notification", true)
        .await
        .unwrap();
    set_plugin_switch(&state, &DEVICE.to_string(), "sendnotifications", false)
        .await
        .unwrap();
    let (status, json) = call(&app, Method::POST, &uri, Some(&api_key), None).await;

    assert_eq!(status, StatusCode::OK, "{json}");
    let packet = phone.recv_packet(&DEVICE.to_string()).await.unwrap();
    assert_eq!(packet.packet_type, "kdeconnect.notification.request");
}

/// `POST /api/v1/clipboard` goes to the connected devices the clipboard
/// plugin is on for, in the plugin's name. A device the plugin is off for
/// is no target: it is neither sent to nor counted as a failure, so
/// `devices` is the number of devices the content went to. It answers
/// 200, which is why it is not in `send_routes`.
#[tokio::test]
async fn setting_the_clipboard_reaches_only_the_devices_the_plugin_is_on_for() {
    use rust_connect::services::plugin_switch::set_plugin_switch;

    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let (on_phone, _on_link) = connect_peer(&state, DEVICE).await;
    let (off_phone, _off_link) = connect_peer(&state, OTHER_DEVICE).await;
    set_plugin_switch(&state, &OTHER_DEVICE.to_string(), "clipboard", false)
        .await
        .unwrap();

    let (status, json) = call(
        &app,
        Method::POST,
        "/api/v1/clipboard",
        Some(&api_key),
        Some(r#"{"content": "remember the milk"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json["data"],
        serde_json::json!({"sent": true, "devices": 1, "failed": 0}),
        "one device was sent to, and none failed"
    );
    let packet = on_phone.recv_packet(&DEVICE.to_string()).await.unwrap();
    assert_eq!(packet.packet_type, "kdeconnect.clipboard");
    assert_eq!(packet.body["content"], "remember the milk");
    assert!(
        received_by(&off_phone, OTHER_DEVICE).await.is_none(),
        "the device the plugin is off for is not sent to"
    );
}

/// `POST /api/v1/devices/{device_id}/notification` belongs to
/// sendnotifications, the plugin that sends notifications to the phone
/// (in kdeconnect-kde the notifications plugin only receives
/// `kdeconnect.notification`). So it follows that plugin's switch alone:
/// with the defaults (sendnotifications off, notification on) it answers
/// 409 and nothing reaches the phone; with sendnotifications on and
/// notification off it sends. In the daemon sendnotifications is the
/// type's only declared sender, so a send judged by type would answer the
/// same; the test makes notification a second sender (all three of its
/// types: the call replaces its list) so the two gates disagree.
#[tokio::test]
async fn a_notification_follows_the_sendnotifications_switch_alone() {
    use rust_connect::services::plugin_switch::set_plugin_switch;

    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;
    state.plugin_switches.register_outgoing(
        "notification",
        &[
            "kdeconnect.notification".to_string(),
            "kdeconnect.notification.request".to_string(),
            "kdeconnect.notification.reply".to_string(),
        ],
    );
    let uri = format!("/api/v1/devices/{DEVICE}/notification");
    let body = Some(r#"{"title": "Alice", "text": "on my way"}"#);

    let (status, json) = call(&app, Method::POST, &uri, Some(&api_key), body).await;

    assert_eq!(status, StatusCode::CONFLICT, "{json}");
    assert_eq!(json["error"]["code"], "PLUGIN_DISABLED", "{json}");
    assert!(
        json["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("sendnotifications")),
        "the refusal names the switch to turn on: {json}"
    );
    assert!(
        received_by(&phone, DEVICE).await.is_none(),
        "nothing reaches the phone while sendnotifications is off"
    );

    set_plugin_switch(&state, &DEVICE.to_string(), "sendnotifications", true)
        .await
        .unwrap();
    set_plugin_switch(&state, &DEVICE.to_string(), "notification", false)
        .await
        .unwrap();
    let (status, json) = call(&app, Method::POST, &uri, Some(&api_key), body).await;

    assert_eq!(status, StatusCode::OK, "{json}");
    let packet = phone.recv_packet(&DEVICE.to_string()).await.unwrap();
    assert_eq!(packet.packet_type, "kdeconnect.notification");
    assert_eq!(packet.body["title"], "Alice");
    assert_eq!(packet.body["text"], "on my way");
    // Android shows only the ticker, so the text has to be in it.
    assert_eq!(packet.body["ticker"], "Alice: on my way");
}

/// With no text the notification goes out as upstream's sendnotifications
/// sends one: the ticker is the title alone and there is no `text` field
/// (kdeconnect-kde dbusnotificationslistener.cpp:301-304,327-329).
#[tokio::test]
async fn a_notification_without_text_is_the_title_alone() {
    let config = PluginsConfig {
        enable: vec!["sendnotifications".to_string()],
        disable: Vec::new(),
    };
    let (app, state, api_key, _temp) = create_test_app(config).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;
    let uri = format!("/api/v1/devices/{DEVICE}/notification");
    let body = Some(r#"{"title": "Alice", "text": ""}"#);

    let (status, json) = call(&app, Method::POST, &uri, Some(&api_key), body).await;

    assert_eq!(status, StatusCode::OK, "{json}");
    let packet = phone.recv_packet(&DEVICE.to_string()).await.unwrap();
    assert_eq!(packet.body["ticker"], "Alice");
    assert!(packet.body.get("text").is_none(), "{}", packet.body);
}

/// One route whose handler sends a packet to a device, with a request
/// that gets past the handler's own checks and reaches the send.
struct SendRoute {
    method: &'static str,
    /// The path as the spec names it.
    path: &'static str,
    /// The same path, addressed to `DEVICE` and to its notification.
    uri: String,
    content_type: Option<&'static str>,
    body: Vec<u8>,
}

/// The phone's notification as a path segment.
const NOTIFICATION_SEGMENT: &str = "0%7Ccom.signal%7C1%7Cnull%7C10203";

impl SendRoute {
    /// A route taking a JSON body — or none, with `None`.
    fn json(method: &'static str, path: &'static str, body: Option<String>) -> Self {
        Self {
            method,
            path,
            uri: path
                .replace("{device_id}", DEVICE)
                .replace("{player}", "VLC")
                .replace("{key}", "lock")
                .replace("{notification_id}", NOTIFICATION_SEGMENT),
            content_type: body.as_ref().map(|_| "application/json"),
            body: body.unwrap_or_default().into_bytes(),
        }
    }

    fn label(&self) -> String {
        format!("{} {}", self.method.to_uppercase(), self.path)
    }
}

/// Every route whose handler sends a packet to a device and lets the
/// send's error reach the caller.
///
/// Not here: `POST /api/v1/clipboard`, which answers 200 — it leaves the
/// devices the plugin is off for out of its targets
/// (`setting_the_clipboard_reaches_only_the_devices_the_plugin_is_on_for`).
fn send_routes() -> Vec<SendRoute> {
    let ping = format!(r#"{{"device_id": "{DEVICE}"}}"#);
    let json = SendRoute::json;
    vec![
        json("post", "/api/v1/ping", Some(ping)),
        json("post", "/api/v1/devices/{device_id}/battery/request", None),
        json("post", "/api/v1/devices/{device_id}/sms/request", None),
        json(
            "post",
            "/api/v1/devices/{device_id}/sms/send",
            Some(r#"{"phoneNumber": "+15550100", "messageBody": "hi"}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/clipboard",
            Some(r#"{"content": "hi"}"#.to_string()),
        ),
        json("post", "/api/v1/devices/{device_id}/mpris/request", None),
        json(
            "post",
            "/api/v1/devices/{device_id}/mpris/{player}/action",
            Some(r#"{"action": "PlayPause"}"#.to_string()),
        ),
        json("post", "/api/v1/devices/{device_id}/telephony/mute", None),
        json(
            "post",
            "/api/v1/devices/{device_id}/lock",
            Some(r#"{"action": "lock"}"#.to_string()),
        ),
        json("post", "/api/v1/devices/{device_id}/findmyphone", None),
        json("post", "/api/v1/devices/{device_id}/virtualmonitor", None),
        json("post", "/api/v1/devices/{device_id}/contacts/sync", None),
        json(
            "post",
            "/api/v1/devices/{device_id}/volume",
            Some(r#"{"name": "sink-0", "volume": 16384}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/remotecommands/{key}/trigger",
            None,
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/remotekeyboard/keypress",
            Some(r#"{"key": "a"}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/remotecontrol/pointer",
            Some(r#"{"action": "move", "dx": 1.0, "dy": 1.0}"#.to_string()),
        ),
        json("post", "/api/v1/devices/{device_id}/sftp/request", None),
        // The file send takes raw bytes, not JSON.
        SendRoute {
            method: "post",
            path: "/api/v1/devices/{device_id}/share/send",
            uri: format!("/api/v1/devices/{DEVICE}/share/send?filename=note.txt"),
            content_type: None,
            body: b"hello".to_vec(),
        },
        json(
            "post",
            "/api/v1/devices/{device_id}/share/text",
            Some(r#"{"text": "hi"}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/share/url",
            Some(r#"{"url": "https://example.com"}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/notification",
            Some(r#"{"title": "Alice", "text": "on my way"}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/notification/{notification_id}/reply",
            Some(r#"{"message": "ok"}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/notification/{notification_id}/action",
            Some(r#"{"action": "Mark as read"}"#.to_string()),
        ),
        json(
            "post",
            "/api/v1/devices/{device_id}/notification/{notification_id}/dismiss",
            None,
        ),
    ]
}

/// Send one route's request through the router.
async fn send_route(
    app: &Router,
    route: &SendRoute,
    api_key: &str,
) -> (StatusCode, serde_json::Value) {
    let method = Method::from_bytes(route.method.to_uppercase().as_bytes()).unwrap();
    let mut builder = Request::builder()
        .method(method)
        .uri(&route.uri)
        .header("X-API-Key", api_key);
    if let Some(content_type) = route.content_type {
        builder = builder.header("Content-Type", content_type);
    }
    let request = builder.body(Body::from(route.body.clone())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "{} answered {} with a body that is not JSON ({e}): {}",
            route.label(),
            status,
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, json)
}

/// A daemon with a connected phone and every plugin turned off for it,
/// so that the plugin gate refuses each packet a handler tries to send.
async fn app_with_every_plugin_off_for_the_phone() -> (
    Router,
    String,
    Arc<rust_connect::protocol::ConnectionManager>,
    tempfile::TempDir,
) {
    use rust_connect::services::plugin_switch::set_plugin_switch;
    let (app, state, api_key, temp) = create_test_app(PluginsConfig::default()).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;
    phone_notification_with_actions(&state).await;
    let plugins = state.plugin_registry.list().await;
    assert!(!plugins.is_empty());
    for name in plugins {
        set_plugin_switch(&state, &DEVICE.to_string(), &name, false)
            .await
            .unwrap();
    }
    (app, api_key, phone, temp)
}

/// Every route whose handler sends a packet answers 409 `PLUGIN_DISABLED`
/// in the envelope while the plugin that sends it is off for the device,
/// and nothing reaches the phone.
#[tokio::test]
async fn every_send_route_answers_409_while_the_plugin_is_off() {
    let (app, api_key, phone, _temp) = app_with_every_plugin_off_for_the_phone().await;

    for route in send_routes() {
        let (status, json) = send_route(&app, &route, &api_key).await;
        assert_eq!(status, StatusCode::CONFLICT, "{}: {json}", route.label());
        assert_eq!(json["status"], "error", "{}: {json}", route.label());
        assert_eq!(
            json["error"]["code"],
            "PLUGIN_DISABLED",
            "{}: {json}",
            route.label()
        );
    }

    assert!(
        received_by(&phone, DEVICE).await.is_none(),
        "no packet reached the phone"
    );
}

/// The plugin whose switch refuses each send route: the one that sends
/// its packet. The remotecontrol pointer route sends by packet type, and
/// is refused by remotekeyboard's switch because remotekeyboard is the
/// only plugin that declares `kdeconnect.mousepad.request`; rust-connect
/// has no remotecontrol plugin of its own.
fn owner_of(route: &SendRoute) -> &'static str {
    match route.path {
        "/api/v1/ping" => "ping",
        "/api/v1/devices/{device_id}/battery/request" => "battery",
        "/api/v1/devices/{device_id}/sms/request" | "/api/v1/devices/{device_id}/sms/send" => "sms",
        "/api/v1/devices/{device_id}/clipboard" => "clipboard",
        "/api/v1/devices/{device_id}/mpris/request"
        | "/api/v1/devices/{device_id}/mpris/{player}/action" => "mpris",
        "/api/v1/devices/{device_id}/telephony/mute" => "telephony",
        "/api/v1/devices/{device_id}/lock" => "lock",
        "/api/v1/devices/{device_id}/findmyphone" => "findmyphone",
        "/api/v1/devices/{device_id}/virtualmonitor" => "virtualmonitor",
        "/api/v1/devices/{device_id}/contacts/sync" => "contacts",
        "/api/v1/devices/{device_id}/volume" => "systemvolume",
        "/api/v1/devices/{device_id}/remotecommands/{key}/trigger" => "remotecommands",
        "/api/v1/devices/{device_id}/remotekeyboard/keypress"
        | "/api/v1/devices/{device_id}/remotecontrol/pointer" => "remotekeyboard",
        "/api/v1/devices/{device_id}/sftp/request" => "sftp",
        "/api/v1/devices/{device_id}/share/send"
        | "/api/v1/devices/{device_id}/share/text"
        | "/api/v1/devices/{device_id}/share/url" => "share",
        "/api/v1/devices/{device_id}/notification" => "sendnotifications",
        "/api/v1/devices/{device_id}/notification/{notification_id}/reply"
        | "/api/v1/devices/{device_id}/notification/{notification_id}/action"
        | "/api/v1/devices/{device_id}/notification/{notification_id}/dismiss" => "notification",
        other => panic!("no owner listed for {other}"),
    }
}

/// Each send route is refused by its own plugin's switch. Every plugin is
/// on for the phone (the default-off ones through `[plugins] enable`)
/// except the route's owner, and the route answers 409 naming that owner.
/// A route wired to another plugin's switch would go through here, which
/// the test with every plugin off cannot tell.
#[tokio::test]
async fn each_send_route_is_refused_by_its_own_plugins_switch() {
    use rust_connect::plugins::DEFAULT_OFF;
    use rust_connect::services::plugin_switch::set_plugin_switch;
    let every_plugin_on = PluginsConfig {
        enable: DEFAULT_OFF.iter().map(|s| s.to_string()).collect(),
        disable: Vec::new(),
    };
    let (app, state, api_key, _temp) = create_test_app(every_plugin_on).await;
    let (_phone, _link) = connect_peer(&state, DEVICE).await;
    for route in send_routes() {
        let owner = owner_of(&route);
        // Turning notification off wipes the phone's notifications: put one
        // back each time, so the reply, action and dismiss routes find one.
        phone_notification_with_actions(&state).await;
        set_plugin_switch(&state, &DEVICE.to_string(), owner, false)
            .await
            .unwrap();

        let (status, json) = send_route(&app, &route, &api_key).await;
        assert_eq!(status, StatusCode::CONFLICT, "{}: {json}", route.label());
        assert_eq!(
            json["error"]["code"],
            "PLUGIN_DISABLED",
            "{}: {json}",
            route.label()
        );
        assert_eq!(
            json["error"]["message"],
            format!("plugin '{owner}' is turned off for this device"),
            "{}",
            route.label()
        );
        set_plugin_switch(&state, &DEVICE.to_string(), owner, true)
            .await
            .unwrap();
    }
}

/// Every one of those routes refuses a phone that is away, and a device
/// nobody has heard of, in the same words, and the spec says so.
#[tokio::test]
async fn every_send_route_refuses_a_phone_that_is_not_there() {
    use rust_connect::plugins::DEFAULT_OFF;
    use utoipa::OpenApi;
    let spec = serde_json::to_value(rust_connect::api::openapi::ApiDoc::openapi()).unwrap();
    let every_plugin_on = PluginsConfig {
        enable: DEFAULT_OFF.iter().map(|s| s.to_string()).collect(),
        disable: Vec::new(),
    };
    let (app, state, api_key, _temp) = create_test_app(every_plugin_on).await;
    phone_notification_with_actions(&state).await;
    for mut route in send_routes() {
        let (status, json) = send_route(&app, &route, &api_key).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}: {json}", route.label());
        let message = json["error"]["message"].as_str().unwrap();
        let refused = "Device is not connected";
        assert!(message.contains(refused), "{}: {json}", route.label());

        route.uri = route.uri.replace(DEVICE, UNKNOWN_DEVICE);
        if route.path == "/api/v1/ping" {
            route.body = format!(r#"{{"device_id": "{UNKNOWN_DEVICE}"}}"#).into();
        }
        let (status, json) = send_route(&app, &route, &api_key).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}: {json}", route.label());

        let answers = &spec["paths"][route.path][route.method]["responses"];
        for status in ["400", "404"] {
            assert!(answers[status].is_object(), "{}: {status}", route.label());
        }
    }
}

/// A share to a device the share plugin is off for is refused before the
/// upload is taken in: no transfer slot, no temp file. The body is still
/// read to its end (a client mid-upload would otherwise see a broken
/// pipe), so even a body the upload path would reject is answered 409.
#[tokio::test]
async fn a_share_to_a_device_share_is_off_for_is_refused_before_the_upload() {
    let (app, api_key, _phone, _temp) = app_with_every_plugin_off_for_the_phone().await;
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/devices/{DEVICE}/share/send"))
        .header("X-API-Key", &api_key)
        .header("Content-Type", "multipart/form-data; boundary=x")
        .body(Body::from("--x--\r\n"))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
}

/// Over a real socket, a client that uploads a large file to a device
/// the share plugin is off for gets the 409 back. A refusal sent before
/// the body is read makes the server close on a client still writing,
/// which the CLI reports as a broken pipe and "daemon unreachable".
#[tokio::test]
async fn a_large_share_refused_by_the_switch_still_gets_its_409_over_a_socket() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (app, api_key, _phone, _temp) = app_with_every_plugin_off_for_the_phone().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    const SIZE: usize = 16 * 1024 * 1024;
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST /api/v1/devices/{DEVICE}/share/send?filename=big.bin HTTP/1.1\r\n\
         Host: {addr}\r\nX-API-Key: {api_key}\r\n\
         Content-Type: application/octet-stream\r\nContent-Length: {SIZE}\r\n\
         Connection: close\r\n\r\n"
    );
    // `Connection: close`: whatever the server answers, it closes after,
    // so a wrong answer ends the read loop below and fails the test
    // instead of leaving it waiting on a kept-alive connection.
    stream.write_all(head.as_bytes()).await.unwrap();
    let chunk = vec![0u8; 64 * 1024];
    for _ in 0..SIZE / chunk.len() {
        stream
            .write_all(&chunk)
            .await
            .expect("the whole upload is taken in, not cut off");
    }
    let mut response = Vec::new();
    let mut buf = [0u8; 4096];
    while !String::from_utf8_lossy(&response).contains("PLUGIN_DISABLED") {
        let n = stream.read(&mut buf).await.expect("the answer arrives");
        assert!(
            n > 0,
            "closed before answering: {}",
            String::from_utf8_lossy(&response)
        );
        response.extend_from_slice(&buf[..n]);
    }
    assert!(
        String::from_utf8_lossy(&response).starts_with("HTTP/1.1 409"),
        "{}",
        String::from_utf8_lossy(&response)
    );
    server.abort();
}

/// The command line asks first, so it gets that answer whatever the size.
#[tokio::test]
async fn the_command_line_is_told_that_share_is_off() {
    let (app, api_key, _phone, temp) = app_with_every_plugin_off_for_the_phone().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    // Larger than what the daemon reads of a refused upload.
    let file = temp.path().join("big");
    std::fs::File::create(&file)
        .unwrap()
        .set_len(1 << 30)
        .unwrap();
    let asked = tokio::task::spawn_blocking(move || {
        use rust_connect::cli::{client, execute, Command};
        let client = client::ApiClient::new(client::ClientConfig { base_url, api_key });
        let share = Command::Share {
            device_id: DEVICE.to_string(),
            files: vec![file],
            open: false,
            text: None,
        };
        execute(&client, &share, false, &mut Vec::new())
    });
    let error = asked.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("turned off"), "{error}");
    server.abort();
}

/// The spec lists that 409 on each of those routes, with the error
/// envelope as its body: what is not in the spec does not exist
/// (docs/constitution.md). Every route uses the shared wording except
/// the notification send, whose plugin is not the one its path names.
#[test]
fn the_spec_documents_the_409_on_every_send_route() {
    use utoipa::OpenApi;
    let spec = serde_json::to_value(rust_connect::api::openapi::ApiDoc::openapi()).unwrap();

    for route in send_routes() {
        let refused = &spec["paths"][route.path][route.method]["responses"]["409"];
        let expected = if route.path == "/api/v1/devices/{device_id}/notification" {
            "The plugin is turned off for this device: sendnotifications, which is off by default and, once on, also forwards this desktop's notifications to the device"
        } else {
            "The plugin is turned off for this device"
        };
        assert_eq!(
            refused["description"],
            expected,
            "{}: {refused}",
            route.label()
        );
        assert_eq!(
            refused["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ApiError",
            "{}: {refused}",
            route.label()
        );
    }
}

/// Opening a conversation on the web page asks the phone for that
/// conversation's history: the packet must reach the phone with the
/// thread asked for (review finding on #197: the route test only
/// checked for not-404).
#[tokio::test]
async fn the_history_route_sends_the_phone_a_conversation_request() {
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;
    let (status, json) = call(
        &app,
        Method::POST,
        "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/sms/threads/928/request",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    // The link keeps order: a ping sent after the request marks the point
    // by which the request must have arrived. No clock in the wait.
    let (status, json) = call(
        &app,
        Method::POST,
        "/api/v1/ping",
        Some(&api_key),
        Some(r#"{"device_id": "test-phone-aaaaaaaaaaaaaaaaaaaaaaa"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let mut seen = Vec::new();
    loop {
        let packet = phone.recv_packet(&DEVICE.to_string()).await.unwrap();
        if packet.packet_type == "kdeconnect.sms.request_conversation" {
            assert_eq!(packet.body["threadID"], 928, "{:?}", packet.body);
            assert_eq!(packet.body["numberToRequest"], 500, "{:?}", packet.body);
            return;
        }
        if packet.packet_type == "kdeconnect.ping" {
            panic!("no conversation request before the ping; the phone got {seen:?}");
        }
        seen.push(packet.packet_type);
    }
}

/// Two JSON values with every number read as f64, so `3` and `3.0` are one.
fn same_json(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    match (left, right) {
        (serde_json::Value::Number(a), serde_json::Value::Number(b)) => a.as_f64() == b.as_f64(),
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| same_json(value, other)))
        }
        (serde_json::Value::Array(a), serde_json::Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_json(x, y))
        }
        _ => left == right,
    }
}

/// A wire fixture as it is on disk: type and body.
fn fixture(name: &str) -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/upstream-wire")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Locking and unlocking ask the phone to lock and unlock: the request is
/// `kdeconnect.lock.request` with `setLocked` saying which.
#[tokio::test]
async fn locking_sends_the_device_a_lock_request() {
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;

    for (action, set_locked) in [("lock", true), ("unlock", false)] {
        let (status, json) = call(
            &app,
            Method::POST,
            "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/lock",
            Some(&api_key),
            Some(&format!(r#"{{"action": "{action}"}}"#)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{action}: {json}");
        let packet = received_by(&phone, DEVICE)
            .await
            .unwrap_or_else(|| panic!("the phone must get the {action} request"));
        assert_eq!(packet.packet_type, "kdeconnect.lock.request", "{action}");
        assert_eq!(
            packet.body,
            serde_json::json!({ "setLocked": set_locked }),
            "{action}: {:?}",
            packet.body
        );
    }
}

/// A move of the pointer is the mousepad request upstream sends: the
/// packet is the one of tests/fixtures/upstream-wire/remotecontrol/pointer_motion.json.
#[tokio::test]
async fn the_pointer_route_sends_what_the_mouse_does() {
    let wire = fixture("remotecontrol/pointer_motion.json");
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;

    let (status, json) = call(
        &app,
        Method::POST,
        "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/remotecontrol/pointer",
        Some(&api_key),
        Some(r#"{"action": "move", "dx": 3, "dy": -4}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let packet = received_by(&phone, DEVICE)
        .await
        .expect("the phone must get the move");
    assert_eq!(packet.packet_type, wire["type"], "{:?}", packet);
    assert!(
        same_json(&packet.body, &wire["body"]),
        "{:?} is not {:?}",
        packet.body,
        wire["body"]
    );
}

/// A device that takes only pings must not be sent a lock request: the
/// route says what it does not take, and sends nothing.
#[tokio::test]
async fn a_send_route_tells_what_the_device_does_not_take() {
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let (phone, _link) = connect_peer(&state, DEVICE).await;
    state
        .connection_manager
        .record_peer_capabilities(
            &DEVICE.to_string(),
            &["kdeconnect.ping".to_string()],
            &["kdeconnect.ping".to_string()],
        )
        .await;

    let (status, json) = call(
        &app,
        Method::POST,
        "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/lock",
        Some(&api_key),
        Some(r#"{"action": "lock"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert_eq!(json["error"]["code"], "CAPABILITY_NOT_SUPPORTED", "{json}");
    assert!(
        received_by(&phone, DEVICE).await.is_none(),
        "the peer must get nothing"
    );
}
