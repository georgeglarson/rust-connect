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
    let defaults = json!({
        "receive_folder": null, "clipboard_send": true, "clipboard_send_passwords": true
    });
    assert_eq!(call(&app, "GET", &settings, None).await.1["data"], defaults);

    let folder = dir.path().join("from phone");
    let change = json!({ "receive_folder": folder, "clipboard_send_passwords": false });
    let (status, body) = call(&app, "PUT", &settings, Some(change)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let changed = json!({
        "receive_folder": folder, "clipboard_send": true, "clipboard_send_passwords": false
    });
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
    let left = json!({
        "receive_folder": null, "clipboard_send": true, "clipboard_send_passwords": false
    });
    assert_eq!(body["data"], left);
    assert_eq!(call(&app, "GET", &other, None).await.1["data"], defaults);
}

#[tokio::test]
async fn a_bad_change_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&dir).await;
    let settings = format!("{DEVICE}/settings");
    for bad in [
        json!({ "receive_folder": "pictures", "clipboard_send": false }),
        json!({ "clipboard_send": "off" }),
        json!({ "clipboard": false }),
    ] {
        let (status, body) = call(&app, "PUT", &settings, Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (_, body) = call(&app, "GET", &settings, None).await;
    let defaults = json!({
        "receive_folder": null, "clipboard_send": true, "clipboard_send_passwords": true
    });
    assert_eq!(body["data"], defaults);

    let ghost = "ghost-phone-aaaaaaaaaaaaaaaaaaaaaa/settings";
    for (method, body) in [("GET", None), ("PUT", Some(json!({})))] {
        assert_eq!(
            call(&app, method, ghost, body).await.0,
            StatusCode::NOT_FOUND
        );
    }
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
