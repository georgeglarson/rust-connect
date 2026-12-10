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

fn row<'a>(plugins: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
    plugins
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no row for {name}: {plugins:?}"))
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
        &uri,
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

/// A name no registered plugin answers to is a bad request (400), not a
/// missing route (404), and nothing is recorded for it.
#[tokio::test]
async fn put_an_unknown_plugin_is_400() {
    let (app, state, api_key, _temp) = create_test_app(PluginsConfig::default()).await;
    let uri = "/api/v1/devices/test-phone-aaaaaaaaaaaaaaaaaaaaaaa/plugins/no-such-plugin";

    let (status, json) = call(
        &app,
        Method::PUT,
        &uri,
        Some(&api_key),
        Some(r#"{"enabled": false}"#),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no-such-plugin"),
        "the message names the plugin: {}",
        json["error"]["message"]
    );
    assert_eq!(
        state.plugin_switches.source("no-such-plugin", DEVICE),
        rust_connect::plugins::SwitchSource::Default,
        "nothing was recorded"
    );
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
