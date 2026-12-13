//! Integration tests for `GET` and `PUT /api/v1/devices/{device_id}/settings`,
//! through the real router.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use rust_connect::api::build_router;
use rust_connect::app::AppState;
use rust_connect::config::settings::AppSettings;
use rust_connect::device::{Device, DeviceType};

const DEVICE: &str = "test-phone-aaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "other-phone-aaaaaaaaaaaaaaaaaaaaaa";
const KEY: &str = "test-api-key";

/// What a device has that nothing was set for, with `changed` in it.
fn settings_with(changed: Value) -> Value {
    let mut settings = json!({
        "receive_folder": null,
        "receive_files": true,
        "open_links": "links",
        "contacts_from": "phone",
        "clipboard_send": true,
        "clipboard_send_passwords": true,
        "call_popup": true,
        "call_ringing_pause": true,
        "call_ringing_volume": "keep",
        "call_talking_pause": true,
        "call_talking_volume": "keep",
        "call_talking_microphone": false,
        "call_resume": true,
        "battery_low": true,
        "mount_files": false,
        "clipboard_receive": true,
        "clipboard_max_mb": 50,
        "battery_full": false,
        "battery_at": 0,
        "ring_sound": null,
        "ring_until_found": true,
        "show_players": true,
        "share_players": true,
        "notify_icon": true,
        "notify_text": true,
        "notify_min_urgency": "low",
        "notify_lasting_only": false,
        "notify_away_only": false,
        "notify_apps": {},
        "commands": {},
        "unlock_computer": false,
        "screen_edge": "left",
        "presenter_pointer": "red_dot",
    });
    let changed = changed.as_object().unwrap().clone();
    settings.as_object_mut().unwrap().extend(changed);
    settings
}

async fn app(dir: &tempfile::TempDir) -> Router {
    let settings = AppSettings::default()
        .with_data_dir(dir.path().to_path_buf())
        .with_api_keys(vec![KEY.to_string()]);
    let state = Arc::new(AppState::new_without_input(settings).unwrap());
    for id in [DEVICE, OTHER] {
        let device = Device::new(id.to_string(), "Phone".to_string(), DeviceType::Phone, 7);
        state.registry.add(device).await.unwrap();
    }
    build_router(state)
}

async fn call(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/v1/devices/{path}"))
        .header("X-API-Key", KEY)
        .header("Content-Type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_change_is_kept_for_that_device_alone() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir).await;
    let (settings, other) = (format!("{DEVICE}/settings"), format!("{OTHER}/settings"));
    let defaults = settings_with(json!({}));
    assert_eq!(call(&app, "GET", &settings, None).await.1["data"], defaults);

    let folder = dir.path().join("from phone");
    let change = json!({ "receive_folder": folder, "clipboard_send_passwords": false });
    let (status, body) = call(&app, "PUT", &settings, Some(change)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let changed =
        settings_with(json!({ "receive_folder": folder, "clipboard_send_passwords": false }));
    assert_eq!(body["data"], changed);
    assert!(folder.is_dir(), "the folder is created");

    // Only what is named changes, and an empty folder is Downloads again.
    let (_, body) = call(
        &app,
        "PUT",
        &settings,
        Some(json!({ "receive_folder": "" })),
    )
    .await;
    let left = settings_with(json!({ "clipboard_send_passwords": false }));
    assert_eq!(body["data"], left);
    assert_eq!(call(&app, "GET", &other, None).await.1["data"], defaults);
}

/// Every setting can be changed on its own, and back.
#[tokio::test]
async fn each_setting_changes_alone() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir).await;
    let settings = format!("{DEVICE}/settings");
    let sound = dir.path().join("ring.ogg");
    std::fs::write(&sound, "x").unwrap();
    let defaults = settings_with(json!({}));
    for (name, default) in defaults.as_object().unwrap() {
        let (value, back) = match default {
            Value::Bool(on) => (json!(!on), default.clone()),
            _ if name == "notify_min_urgency" => (json!("critical"), default.clone()),
            Value::Number(_) => (json!(99), default.clone()),
            _ if name.ends_with("_volume") => (json!("lower"), default.clone()),
            _ if name == "open_links" => (json!("never"), default.clone()),
            _ if name == "contacts_from" => (json!("computer"), default.clone()),
            _ if name == "screen_edge" => (json!("top"), default.clone()),
            _ if name == "presenter_pointer" => (json!("mouse"), default.clone()),
            _ if name == "notify_apps" => (
                json!({ "Signal": { "send": false, "except": null } }),
                json!({ "Signal": { "send": true } }),
            ),
            _ if name == "commands" => (
                json!({ "k": { "name": "Hi", "command": "echo hi" } }),
                json!({ "k": null }),
            ),
            _ if name == "ring_sound" => (json!(sound), json!("")),
            _ => (json!(dir.path()), json!("")),
        };
        let (status, body) = call(&app, "PUT", &settings, Some(json!({ name: value }))).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
        assert_eq!(body["data"], settings_with(json!({ name: value })));
        let (_, body) = call(&app, "PUT", &settings, Some(json!({ name: back }))).await;
        assert_eq!(body["data"], defaults, "{name}");
    }
}

#[tokio::test]
async fn a_bad_change_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir).await;
    let settings = format!("{DEVICE}/settings");
    for bad in [
        json!({ "receive_folder": "pictures", "clipboard_send": false }),
        json!({ "ring_sound": dir.path(), "clipboard_send": false }),
        json!({ "clipboard_send": "off" }),
        json!({ "clipboard": false }),
        json!({ "battery_at": 100, "clipboard_send": false }),
        json!({ "clipboard_max_mb": 0, "clipboard_send": false }),
        json!({ "clipboard_max_mb": 100001, "clipboard_send": false }),
    ] {
        let (status, body) = call(&app, "PUT", &settings, Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (_, body) = call(&app, "GET", &settings, None).await;
    let defaults = settings_with(json!({}));
    assert_eq!(body["data"], defaults);

    let ghost = "ghost-phone-aaaaaaaaaaaaaaaaaaaaaa/settings";
    for (method, body) in [("GET", None), ("PUT", Some(json!({})))] {
        assert_eq!(
            call(&app, method, ghost, body).await.0,
            StatusCode::NOT_FOUND
        );
    }
    let ring = "ghost-phone-aaaaaaaaaaaaaaaaaaaaaa/settings/ring-sound/play";
    assert_eq!(
        call(&app, "POST", ring, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn removing_a_device_drops_its_settings() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir).await;
    let change = json!({ "clipboard_send": false });
    call(&app, "PUT", &format!("{DEVICE}/settings"), Some(change)).await;
    let file = dir.path().join("device-settings.json");
    assert!(std::fs::read_to_string(&file).unwrap().contains(DEVICE));

    assert_eq!(call(&app, "DELETE", DEVICE, None).await.0, StatusCode::OK);
    assert!(!std::fs::read_to_string(&file).unwrap().contains(DEVICE));
}

/// The list has what notified here and what was set apart; a change to one
/// application leaves the others, and the rest of that one, as they are.
#[tokio::test]
async fn applications_are_listed_and_changed_one_by_one() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("notifying-apps.json"),
        r#"["Firefox", "Signal"]"#,
    )
    .unwrap();
    let app = app(&dir).await;
    let settings = format!("{DEVICE}/settings");
    let list = format!("{settings}/notify-apps");
    let one = |name: &str, send: bool, except: Value| json!({ "name": name, "send": send, "except": except });
    for change in [
        json!({ "Signal": { "except": "^Code" }, "Slack": { "send": false } }),
        json!({ "Signal": { "send": false } }),
    ] {
        let change = json!({ "notify_apps": change });
        let (status, body) = call(&app, "PUT", &settings, Some(change)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (_, body) = call(&app, "GET", &list, None).await;
    let expected = json!([
        one("Firefox", true, json!(null)),
        one("Signal", false, json!("^Code")),
        one("Slack", false, json!(null)),
    ]);
    assert_eq!(body["data"]["apps"], expected);

    for wrong in [json!({ "except": "(" }), json!({ "sned": true })] {
        let change = json!({ "notify_apps": { "Signal": wrong } });
        let (status, _) = call(&app, "PUT", &settings, Some(change)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        call(&app, "GET", &list, None).await.1["data"]["apps"],
        expected
    );
}

/// A command is there as soon as it is set, for that device alone.
#[tokio::test]
async fn commands_are_added_changed_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir).await;
    let settings = format!("{DEVICE}/settings");
    let list = format!("{settings}/commands");
    let entry = |name: &str| json!({ "name": name, "command": "true" });
    for (key, name) in [("k1", "b"), ("k2", "A"), ("k1", "c")] {
        let change = json!({ "commands": { key: entry(name) } });
        let (status, _) = call(&app, "PUT", &settings, Some(change)).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (_, body) = call(&app, "GET", &list, None).await;
    let row = |key: &str, name: &str| json!({ "key": key, "name": name, "command": "true", "shared": false });
    assert_eq!(
        body["data"]["commands"],
        json!([row("k2", "A"), row("k1", "c")])
    );
    let ready: Vec<_> = body["data"]["ready_made"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["name"])
        .collect();
    assert_eq!(
        ready,
        ["Lock", "Restart", "Log Out", "Power Off", "Suspend"]
    );
    let (_, other) = call(&app, "GET", &list.replace(DEVICE, OTHER), None).await;
    assert_eq!(other["data"]["commands"], json!([]));

    for wrong in [
        json!({ "k": { "name": " ", "command": "true" } }),
        json!({ "k": { "name": "x", "command": "" } }),
        json!({ "k": { "name": "x", "command": "a\u{0}b" } }),
        json!({ "": entry("x") }),
        json!({ "k": { "name": "x" } }),
    ] {
        let (status, _) = call(&app, "PUT", &settings, Some(json!({ "commands": wrong }))).await;
        assert!(status.is_client_error(), "{wrong}: {status}");
    }

    let gone = json!({ "commands": { "k1": null, "k2": null, "never": null } });
    let (status, body) = call(&app, "PUT", &settings, Some(gone)).await;
    assert_eq!(
        (status, &body["data"]),
        (StatusCode::OK, &settings_with(json!({})))
    );
}
