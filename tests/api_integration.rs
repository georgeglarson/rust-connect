//! Integration tests for REST API endpoints

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use rust_connect::api::build_router;
use rust_connect::app::AppState;
use rust_connect::config::settings::AppSettings;
use rust_connect::device::{Device, DeviceType};
use utoipa::OpenApi;

async fn create_test_app() -> (Arc<AppState>, tempfile::TempDir, String) {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let api_key = "test-api-key".to_string();
    let settings = AppSettings::default()
        .with_data_dir(temp_dir.path().to_path_buf())
        .with_api_keys(vec![api_key.clone()]);
    let state = Arc::new(AppState::new_without_input(settings).unwrap());
    state.init_plugins().await;
    (state, temp_dir, api_key)
}

/// The daemon a test builds never pops a notification on the desktop of
/// whoever runs the tests. The phone notifications the tests feed in
/// ("Alice: on my way" in `plugin_switches_api.rs`) used to appear on the
/// developer's screen, once for every test that sent one. Integration
/// tests build the library with the `test-helpers` feature and without
/// `cfg(test)`, so this is checked here.
#[tokio::test]
async fn the_test_daemon_shows_no_desktop_popups() {
    let (state, _temp, _api_key) = create_test_app().await;
    assert!(!state.plugins.notification.shows_desktop());
}

async fn create_test_app_with_keys(keys: Vec<String>) -> (Arc<AppState>, tempfile::TempDir) {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let settings =
        AppSettings::new_with_data_dir(temp_dir.path().to_path_buf()).with_api_keys(keys);
    let state = Arc::new(AppState::new_without_input(settings).unwrap());
    (state, temp_dir)
}

/// Stage a synthetic peer cert and accept a pairing. Mirrors the
/// production flow that drives `accept_pairing` via the cert-anchor
/// gate (vk #1056): the cert is staged in the handler's pending_certs
/// map so the accept call sees either a pending or a pinned cert.
async fn receive_and_accept_with_cert(state: &AppState, device_id: &str) {
    use rust_connect::protocol::crypto::CertificateManager;
    let cert_dir = tempfile::TempDir::new().unwrap();
    let cm_for_cert = std::sync::Arc::new(CertificateManager::new(cert_dir.path().to_path_buf()));
    let (cert_pem, _) = cm_for_cert.generate_certificate(device_id, "Peer").unwrap();
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .unwrap()
        .to_der()
        .unwrap();
    state
        .pairing_handler
        .receive_pair_request(&device_id.to_string(), Some(1_700_000_000))
        .await
        .unwrap();
    state
        .pairing_handler
        .set_pending_peer_cert(&device_id.to_string(), cert_der)
        .await;
    state
        .pairing_handler
        .accept_pairing(&device_id.to_string())
        .await
        .unwrap();
}

#[tokio::test]
async fn test_list_devices_empty() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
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

    assert_eq!(json["status"], "ok");
    assert_eq!(json["data"]["total"], 0);
}

#[tokio::test]
async fn test_list_devices_with_data() {
    let (state, _temp, api_key) = create_test_app().await;

    let device = Device::new(
        "test-phone".to_string(),
        "Test Phone".to_string(),
        DeviceType::Phone,
        7,
    );
    state.registry.add(device).await.unwrap();

    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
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

    assert_eq!(json["status"], "ok");
    assert_eq!(json["data"]["total"], 1);
    assert_eq!(json["data"]["devices"][0]["id"], "test-phone");
}

#[tokio::test]
async fn test_list_plugins() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/plugins")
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

    assert_eq!(json["status"], "ok");
    let plugins = json["data"]["plugins"].as_array().unwrap();
    assert!(plugins.len() >= 6);
}

#[tokio::test]
async fn test_api_key_auth_rejects_no_key() {
    let (state, _temp) = create_test_app_with_keys(vec!["secret-key".to_string()]).await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// A6 (2026-09-02 audit): docs/constitution.md promises every response is
/// `{status, data|error, metadata}` with a machine-readable `error.code`.
/// The 401 body was a bare `{"error": {...}}` — the single most common
/// failure any client hits.
#[tokio::test]
async fn test_unauthorized_response_uses_the_error_envelope() {
    let (state, _temp) = create_test_app_with_keys(vec!["secret-key".to_string()]).await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "error", "body: {json}");
    assert_eq!(json["error"]["code"], "UNAUTHORIZED", "body: {json}");
    assert!(json["metadata"].is_object(), "metadata missing: {json}");
}

/// The page of `/docs` opens in a browser, which sends no header. What the
/// API has is still only for who has the key (security-audit-2026-08 API-1).
#[tokio::test]
async fn the_docs_page_opens_without_a_key_and_the_description_does_not() {
    let (state, _temp, api_key) = create_test_app().await;
    let get = |uri: &'static str, key: Option<String>| {
        let app = build_router(state.clone());
        async move {
            let mut request = Request::builder().uri(uri);
            if let Some(key) = key {
                request = request.header("X-API-Key", key);
            }
            let request = request.body(Body::empty()).unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX);
            (
                status,
                String::from_utf8_lossy(&body.await.unwrap()).into_owned(),
            )
        }
    };

    let (status, _) = get("/docs", None).await;
    assert!(status.is_redirection(), "/docs: {status}");
    let (status, page) = get("/docs/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("./swagger-initializer.js"), "{page}");
    let (status, script) = get("/docs/swagger-initializer.js", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(script, include_str!("../src/api/ui/docs.js"));
    for text in [page, script] {
        assert!(!text.contains("/api/v1/"), "tells what the API has: {text}");
    }

    let (status, _) = get("/api-docs/openapi.json", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, description) = get("/api-docs/openapi.json", Some(api_key)).await;
    assert_eq!(status, StatusCode::OK);
    let description: serde_json::Value = serde_json::from_str(&description).unwrap();
    assert!(description["paths"]["/api/v1/devices"].is_object());
}

#[tokio::test]
async fn test_api_key_auth_accepts_valid_key() {
    let (state, _temp) = create_test_app_with_keys(vec!["secret-key".to_string()]).await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
                .header("X-API-Key", "secret-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_api_key_auth_empty_key_list_rejects() {
    // Fail closed: with no keys configured, any presented key must be rejected.
    let (state, _temp) = create_test_app_with_keys(vec![]).await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
                .header("X-API-Key", "any-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

// security-audit-2026-08-20 P3: query-string `api_key` is honored on every
// route today. EventSource cannot set headers, so the SSE route MUST keep
// accepting the query form; everywhere else the header is mandatory and a
// leaked query key must NOT authenticate a non-SSE call.
#[tokio::test]
async fn test_query_api_key_rejected_on_non_sse_routes() {
    let (state, _temp) = create_test_app_with_keys(vec!["secret-key".to_string()]).await;
    let app = build_router(state);

    // No X-API-Key header, only ?api_key= in the query — must NOT 200.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices?api_key=secret-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "?api_key= must not authenticate a non-SSE route; otherwise a key \
         leaked via Referer or server access logs can pair, share, or lock."
    );

    // Same query on a different non-SSE route — same rejection.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/clipboard?api_key=secret-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // The X-API-Key header path must still 200 on the same route — the
    // restriction is on the query form, not on auth overall.
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
                .header("X-API-Key", "secret-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

// security-audit-2026-08-20 P3: the SSE route (`/api/v1/events`) must keep
// honoring `?api_key=` because EventSource cannot set request headers. A
// regression here would silently break the live UI's event stream.
#[tokio::test]
async fn test_query_api_key_accepted_on_sse_route() {
    let (state, _temp) = create_test_app_with_keys(vec!["secret-key".to_string()]).await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/events?api_key=secret-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::OK,
        "SSE route must accept ?api_key=; EventSource cannot set X-API-Key."
    );

    let content_type = response
        .headers()
        .get("Content-Type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(content_type.contains("text/event-stream"));
}

#[tokio::test]
async fn test_cors_denied_by_default() {
    // allowed_origins defaults to empty: no cross-origin access is granted.
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .header("Origin", "https://evil.example")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(response
        .headers()
        .get("Access-Control-Allow-Origin")
        .is_none());
}

#[tokio::test]
async fn test_cors_wildcard_when_configured() {
    // An explicit "*" must keep working for callers that opt in.
    let (state, _temp, api_key) = create_test_app().await;
    let mut settings = state.settings.clone();
    settings.allowed_origins = vec!["*".to_string()];
    let state = Arc::new(AppState::new_without_input(settings).unwrap());
    state.init_plugins().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .header("Origin", "https://example.com")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response
            .headers()
            .get("Access-Control-Allow-Origin")
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
}

#[tokio::test]
async fn test_get_device_returns_404() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/does-not-existaaaaaaaaaaaaaaaaaa")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_get_device_returns_device() {
    let (state, _temp, api_key) = create_test_app().await;

    let device = Device::new(
        "testphoneaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Test Phone".to_string(),
        DeviceType::Phone,
        8,
    );
    state.registry.add(device.clone()).await.unwrap();

    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/testphoneaaaaaaaaaaaaaaaaaaaaaaa")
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

    assert_eq!(json["status"], "ok");
    assert_eq!(json["data"]["id"], "testphoneaaaaaaaaaaaaaaaaaaaaaaa");
}

#[tokio::test]
async fn test_cannot_bind_same_port_twice() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let result = tokio::net::TcpListener::bind(format!("127.0.0.1:{}", port)).await;
    assert!(result.is_err(), "Second bind to same port should fail");
    drop(listener);
}

#[tokio::test]
async fn a_device_out_of_reach_is_not_asked_to_pair() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state.clone());
    let pair = |method: &str| {
        let request = Request::builder()
            .method(method)
            .uri("/api/v1/devices/test-deviceaaaaaaaaaaaaaaaaaaaaa/pair")
            .header("X-API-Key", &api_key)
            .body(Body::empty())
            .unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap().status() }
    };
    for method in ["POST", "DELETE"] {
        assert_eq!(pair(method).await, StatusCode::NOT_FOUND, "{method}");
    }
    let device = Device::new(
        "test-deviceaaaaaaaaaaaaaaaaaaaaa".to_string(),
        "Phone".to_string(),
        DeviceType::Phone,
        8,
    );
    state.registry.add_announced(device).await.unwrap();
    assert_eq!(pair("POST").await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(pair("DELETE").await, StatusCode::CONFLICT);
    let pairing = &state.pairing_handler;
    let device = "test-deviceaaaaaaaaaaaaaaaaaaaaa".to_string();
    assert!(!pairing.has_pending_request(&device).await);
}

#[tokio::test]
async fn test_pair_device_invalid_id() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/devices/invalid%20device/pair")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_unpair_device() {
    let (state, _temp, api_key) = create_test_app().await;

    receive_and_accept_with_cert(&state, "unpair-meaaaaaaaaaaaaaaaaaaaaaaa").await;
    assert!(
        state
            .pairing_handler
            .is_paired(&"unpair-meaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );

    let app = build_router(state.clone());

    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/v1/devices/unpair-meaaaaaaaaaaaaaaaaaaaaaaa/unpair")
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
    assert_eq!(json["data"]["status"], "unpaired");

    assert!(
        !state
            .pairing_handler
            .is_paired(&"unpair-meaaaaaaaaaaaaaaaaaaaaaaa".to_string())
            .await
    );
}

/// Unpair must release SFTP credentials and any tracked mount, even
/// when the device is not currently connected. Mirrors the lifecycle
/// matrix in the lane brief.
/// B4 (2026-09-02 audit): unpair revokes trust, so nothing a device sent
/// while trusted may remain servable under its id afterwards. The REST
/// unpair cleaned only SFTP state; notification history (and its icons)
/// survived, and the notification plugin had no disconnect handler at all.
#[tokio::test]
async fn test_unpair_drops_notification_state() {
    use rust_connect::plugins::Plugin;
    let (state, _temp, api_key) = create_test_app().await;
    let device_id = "unpair-notif-aaaaaaaaaaaaaaaaaaaa";
    state
        .pairing_handler
        .paired_handle()
        .write()
        .await
        .insert(device_id.to_string(), jiff::Timestamp::now());

    let pkt = rust_connect::protocol::types::Packet::new(
        "kdeconnect.notification".to_string(),
        serde_json::json!({
            "id": "n-1",
            "appName": "Mail",
            "title": "hello",
            "text": "world",
            "ticker": "hello: world"
        }),
    );
    state
        .plugins
        .notification
        .handle_packet(device_id, pkt)
        .await
        .expect("handle notification packet");
    assert_eq!(
        state
            .plugins
            .notification
            .get_history(Some(device_id), 10)
            .len(),
        1,
        "precondition: the notification was stored"
    );

    let app = build_router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/devices/{device_id}/unpair"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    assert!(
        state
            .plugins
            .notification
            .get_history(Some(device_id), 10)
            .is_empty(),
        "notification history must not survive unpair"
    );
}

#[tokio::test]
async fn test_unpair_drops_sftp_credentials() {
    let (state, _temp, api_key) = create_test_app().await;
    let device_id = "unpair-sftp-aaaaaaaaaaaaaaaaaaaaa";

    // Plant pairing + SFTP creds as if the device had connected and
    // sent an sftp packet.
    receive_and_accept_with_cert(&state, device_id).await;
    state.plugins.sftp.plant_connection_for_test(
        device_id,
        rust_connect::plugins::sftp::SftpConnectionInfo {
            ip: "192.168.1.50".to_string(),
            port: 1740,
            user: "kdeconnect".to_string(),
            password: "device-secret-7c3".to_string(),
            path: "/storage/emulated/0".to_string(),
            multi_paths: vec![],
            path_names: vec![],
        },
    );
    assert!(state.plugins.sftp.get_connection(device_id).is_some());

    let app = build_router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/devices/{device_id}/unpair"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // SFTP credentials and mount state must be gone after the unpair.
    assert!(
        state.plugins.sftp.get_connection(device_id).is_none(),
        "unpair must drop SFTP credentials"
    );
    assert_eq!(
        state.plugins.sftp.get_mount_status(device_id).state,
        rust_connect::plugins::sftp::MountState::Unmounted
    );
}

/// Daemon-shutdown cleanup: cleanup_all must release every tracked
/// SFTP mount + drop every stored credential.
#[tokio::test]
async fn test_daemon_shutdown_releases_sftp() {
    let (state, _temp, _api_key) = create_test_app().await;
    let device_id = "shutdown-sftp-aaaaaaaaaaaaaaaaaa";
    state.plugins.sftp.plant_connection_for_test(
        device_id,
        rust_connect::plugins::sftp::SftpConnectionInfo {
            ip: "192.168.1.51".to_string(),
            port: 1740,
            user: "kdeconnect".to_string(),
            password: "shutdown-secret".to_string(),
            path: "/".to_string(),
            multi_paths: vec![],
            path_names: vec![],
        },
    );
    assert!(state.plugins.sftp.get_connection(device_id).is_some());

    state.plugins.sftp.cleanup_all().await;
    assert!(state.plugins.sftp.get_connection(device_id).is_none());
    assert_eq!(
        state.plugins.sftp.get_mount_status(device_id).state,
        rust_connect::plugins::sftp::MountState::Unmounted
    );
}

/// POST /api/v1/devices/{id}/sftp/mount without creds → 4xx. The
/// specific code depends on whether sshfs is on PATH (400 with a
/// credentials hint, or 503 for backend unavailable). Both are
/// legitimate "client must /sftp/request first OR install sshfs"
/// outcomes per the lane brief.
#[tokio::test]
async fn test_sftp_mount_without_credentials_returns_4xx() {
    let (state, _temp, api_key) = create_test_app().await;
    let device_id = "no-creds-sftp-device-aaaaaaaaaaaa";
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/devices/{device_id}/sftp/mount"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::SERVICE_UNAVAILABLE,
        "expected 400 or 503, got {status}"
    );
}

/// DELETE /api/v1/devices/{id}/sftp/mount when nothing is mounted → 404.
#[tokio::test]
async fn test_sftp_unmount_when_not_mounted_returns_404() {
    let (state, _temp, api_key) = create_test_app().await;
    let device_id = "not-mounted-sftp-aaaaaaaaaaaaaaa";
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/devices/{device_id}/sftp/mount"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// A known device that shared nothing yet, but whose files are mounted:
/// GET /sftp answers 200 with `available: false` and `mounted: true`.
#[tokio::test]
async fn test_sftp_info_with_a_mount_and_no_credentials() {
    let (state, _temp, api_key) = create_test_app().await;
    let device_id = "sftp-mount-no-creds-aaaaaaaaaaaa";
    state
        .registry
        .add(Device::new(
            device_id.into(),
            "Phone".into(),
            DeviceType::Phone,
            7,
        ))
        .await
        .unwrap();
    state.plugins.sftp.plant_mount_for_test(device_id);
    assert!(state.plugins.sftp.get_connection(device_id).is_none());
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/devices/{device_id}/sftp"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["data"]["available"], false, "{body}");
    assert_eq!(body["data"]["mounted"], true, "{body}");
}

/// GET /api/v1/devices/{id}/sftp response now carries `mounted` and
/// `mount_point` (and `mount_state`).
#[tokio::test]
async fn test_sftp_info_response_includes_mount_state() {
    let (state, _temp, api_key) = create_test_app().await;
    let device_id = "sftp-info-state-aaaaaaaaaaaaaaaa";
    state
        .registry
        .add(Device::new(
            device_id.into(),
            "Phone".into(),
            DeviceType::Phone,
            7,
        ))
        .await
        .unwrap();
    // Plant credentials so the endpoint returns 200 with details.
    state.plugins.sftp.plant_connection_for_test(
        device_id,
        rust_connect::plugins::sftp::SftpConnectionInfo {
            ip: "192.168.1.55".to_string(),
            port: 1740,
            user: "kdeconnect".to_string(),
            password: "state-secret".to_string(),
            path: "/storage/emulated/0".to_string(),
            multi_paths: vec![],
            path_names: vec![],
        },
    );
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/devices/{device_id}/sftp"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let data = &body["data"];
    // The mount-state surface is always present.
    assert!(data.get("mounted").is_some(), "missing mounted: {data}");
    assert!(
        data.get("mount_point").is_some(),
        "missing mount_point: {data}"
    );
    assert!(
        data.get("mount_state").is_some(),
        "missing mount_state: {data}"
    );
    // And the password is NOT in the response.
    let serialized = serde_json::to_string(&body).unwrap();
    assert!(
        !serialized.contains("state-secret"),
        "password leaked in API response: {serialized}"
    );
}

/// A known device that has shared nothing is not an error: the page asks
/// on every visit and must get a plain "not shared" answer.
#[tokio::test]
async fn test_sftp_info_for_a_known_device_with_nothing_shared_is_200() {
    let (state, _temp, api_key) = create_test_app().await;
    let device_id = "sftpnoneaaaaaaaaaaaaaaaaaaaaaaaa";
    state
        .registry
        .add(Device::new(
            device_id.into(),
            "Phone".into(),
            DeviceType::Phone,
            7,
        ))
        .await
        .unwrap();
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/devices/{device_id}/sftp"))
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(json["data"]["available"], false);
    assert_eq!(json["data"]["mounted"], false);
    assert_eq!(json["data"]["mount_state"], "unmounted");
    assert!(json["data"]["ip"].is_null());
}

/// An unknown device still answers 404 with the device error code.
#[tokio::test]
async fn test_sftp_info_for_an_unknown_device_is_404() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/sftp")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(json["error"]["code"], "DEVICE_NOT_FOUND");
}

/// Both new endpoints appear in the OpenAPI spec.
#[test]
fn test_sftp_mount_endpoints_in_openapi() {
    let spec = rust_connect::api::openapi::ApiDoc::openapi();
    let paths: Vec<&str> = spec.paths.paths.keys().map(|s| s.as_str()).collect();
    assert!(
        paths.contains(&"/api/v1/devices/{device_id}/sftp/mount"),
        "mount path missing from OpenAPI: {paths:?}"
    );
}

/// The sftp plugin must take its mount root from the app's data dir,
/// NOT a hardcoded fallback. Live validation (2026-08-06) caught the
/// loader wiring `with_events` (temp-dir fallback) instead of
/// `with_events_and_data_dir`: every mount point landed under
/// /tmp/rust-connect-sftp-fallback — inside the service's PrivateTmp
/// and outside the sandbox's ReadWritePaths.
#[tokio::test]
async fn test_sftp_mount_point_uses_app_data_dir() {
    let (state, temp, _api_key) = create_test_app().await;
    let mp = state
        .plugins
        .sftp
        .mount_point("sftpdatadiraaaaaaaaaaaaaaaa");
    assert!(
        mp.starts_with(temp.path()),
        "sftp mount point {mp:?} must live under the app data dir {:?}",
        temp.path()
    );
}

/// /api/v1/tools honesty: the browse_sftp tool's `available` flag MUST
/// match the mounter's live backend probe on whatever host runs the
/// suite. Asserting a fixed true/false would bake in a host assumption
/// (this broke on 2026-08-06 when sshfs was installed on the dev host);
/// the invariant under test is end-to-end agreement between the /tools
/// surface and the probe. Both absolute legs are covered by the
/// fake-runner mounter tests.
#[tokio::test]
async fn test_sftp_tool_availability_matches_backend_probe() {
    let expected = rust_connect::plugins::sftp::mounter::Mounter::new(std::sync::Arc::new(
        rust_connect::plugins::sftp::mounter::SystemCommandRunner::new(),
    ))
    .is_available();
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/tools")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let tools = body["data"]["tools"].as_array().expect("tools array");
    let sftp_tool = tools
        .iter()
        .find(|t| t["name"] == "browse_sftp")
        .expect("browse_sftp tool must appear in /tools");
    // The tool is always listed (discoverability); its availability
    // flag must equal the probe's verdict on this host.
    assert_eq!(
        sftp_tool["available"],
        serde_json::Value::Bool(expected),
        "browse_sftp availability must match the backend probe"
    );
    assert_eq!(
        sftp_tool["endpoint"],
        "/api/v1/devices/{device_id}/sftp/browse"
    );
}

#[tokio::test]
async fn test_unpair_device_not_paired() {
    // Idempotent: a device that was never paired (or was already unpaired
    // by a peer-initiated pair=false) returns 200 with status="unpaired"
    // because the desired outcome — the device is unpaired — is already
    // achieved. M2 finding (vk #991): the test's `kde_unpair` first
    // roundtrip triggers the rust-side unpair via pair=false; the
    // harness's own DELETE then arrived, hit DeviceNotPaired, and the
    // 500 broke the M2 dance. See src/api/handlers/device.rs:unpair_device.
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/v1/devices/never-pairedaaaaaaaaaaaaaaaaaaaa/unpair")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert!(response.status() == StatusCode::OK);
}

#[tokio::test]
async fn test_send_ping_validates_device_id() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let body = serde_json::json!({"device_id": "invalid device!"});
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ping")
                .header("X-API-Key", &api_key)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_send_ping_no_auth() {
    let (state, _temp, _api_key) = create_test_app().await;
    let app = build_router(state);

    let body = serde_json::json!({"device_id": "any-device"});
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ping")
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_sse_events_requires_auth() {
    let (state, _temp, _api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_sse_events_returns_stream_content_type() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/events")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get("Content-Type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.contains("text/event-stream"),
        "Expected text/event-stream, got: {}",
        content_type
    );
    assert_eq!(
        response
            .headers()
            .get("Cache-Control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
}

/// #973: the installed daemon trailed main for six days once and three
/// days again this week, caught only by comparing file mtimes. The health
/// endpoint carries the build's git sha so a lint can compare it to
/// origin/main.
#[tokio::test]
async fn test_health_reports_the_build_git_sha() {
    let (state, _temp, _key) = create_test_app().await;
    let app = build_router(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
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
    let sha = json["build"]["git_sha"].as_str().unwrap_or("");
    assert!(
        sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit()),
        "health must carry the build git sha; got {json}"
    );
    assert_eq!(
        json["build"]["version"],
        env!("CARGO_PKG_VERSION"),
        "{json}"
    );
}

#[tokio::test]
async fn test_health_endpoint_no_auth_required() {
    let (state, _temp, _api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_security_headers_present() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("X-Content-Type-Options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        response
            .headers()
            .get("X-Frame-Options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        response
            .headers()
            .get("Referrer-Policy")
            .and_then(|v| v.to_str().ok()),
        Some("strict-origin-when-cross-origin")
    );
    assert_eq!(
        response
            .headers()
            .get("Permissions-Policy")
            .and_then(|v| v.to_str().ok()),
        Some("geolocation=(), microphone=(), camera=()")
    );
}

#[tokio::test]
async fn test_device_endpoints_expose_pair_state_for_incoming_request() {
    let (state, _temp, api_key) = create_test_app().await;

    // Generate and store own certificate so we can compute verification keys
    state
        .cert_manager
        .ensure_own_certificate("test-daemon-aaaaaaaaaaaaaaaaaaaaaa", "Test Daemon")
        .expect("Value expected to be present");

    let device_id = "pairstate-peer-aaaaaaaaaaaaaaaaaa".to_string();
    let device = Device::new(
        device_id.clone(),
        "test phone".to_string(),
        DeviceType::Phone,
        8,
    );
    state.registry.add(device).await.unwrap();

    // Stage an incoming request carrying its peer cert — the connection-loop
    // order — so the verification key is computable while it is pending.
    let (cert_pem, _) = state
        .cert_manager
        .generate_certificate(&device_id, "Peer")
        .unwrap();
    let cert_der = openssl::x509::X509::from_pem(&cert_pem)
        .unwrap()
        .to_der()
        .unwrap();
    state
        .pairing_handler
        .receive_pair_request_with_cert(
            &device_id,
            Some(jiff::Timestamp::now().as_second()),
            Some(cert_der),
        )
        .await
        .unwrap();

    let app = build_router(state.clone());

    // Detail endpoint: pair_state + verification_key both present.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/devices/{device_id}"))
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
    assert_eq!(data["pair_state"], "requested_by_peer");
    assert!(
        data["verification_key"].is_string(),
        "SAS must be exposed while the incoming request is pending: {data}"
    );

    // List endpoint: same two fields on the summary.
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices")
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
    let listed = &json["data"]["devices"][0];
    assert_eq!(listed["pair_state"], "requested_by_peer");
    assert!(listed["verification_key"].is_string());
}

/// 2026-09-06 audit B2: the `X-Request-ID` header and the envelope's
/// `metadata.request_id` were minted independently, so nothing correlated
/// a response with its `api_request` / `api_response` log lines. They must
/// be the same id. Fails before the fix on every request.
#[tokio::test]
async fn test_request_id_header_matches_envelope_metadata() {
    let (state, _temp_dir, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/plugins")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let header = response
        .headers()
        .get("X-Request-ID")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .expect("X-Request-ID header present");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["metadata"]["request_id"].as_str(),
        Some(header.as_str()),
        "envelope request_id must equal the X-Request-ID header"
    );
}

/// 2026-09-06 audit B5: on the default loopback bind every local client
/// is 127.0.0.1 and shared one 100/min bucket, so two agents polling
/// tripped 429 in under a minute. A loopback-bound API is not
/// rate-limited. Fails before the fix at the 101st request.
#[tokio::test]
async fn test_loopback_bind_is_not_rate_limited() {
    let (state, _temp_dir, api_key) = create_test_app().await;
    assert!(rust_connect::api::router::api_bind_is_loopback(
        &state.settings.api_bind
    ));
    let app = build_router(state);

    for i in 1..=150 {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .header("X-API-Key", &api_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "request {i} on a loopback bind must not be rate-limited"
        );
    }
}

/// The limiter is still armed for a bind other hosts can reach. Without
/// `ConnectInfo` (oneshot) every request shares one bucket, which is what
/// makes the 101st deterministic here.
#[tokio::test]
async fn test_non_loopback_bind_keeps_the_rate_limiter() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let api_key = "test-api-key".to_string();
    let mut settings = AppSettings::default()
        .with_data_dir(temp_dir.path().to_path_buf())
        .with_api_keys(vec![api_key.clone()]);
    settings.api_bind = "0.0.0.0".to_string();
    assert!(!rust_connect::api::router::api_bind_is_loopback(
        &settings.api_bind
    ));
    let state = Arc::new(AppState::new_without_input(settings).unwrap());
    let app = build_router(state);

    let mut saw_429 = false;
    for _ in 1..=101 {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .header("X-API-Key", &api_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
            break;
        }
    }
    assert!(
        saw_429,
        "a non-loopback bind must still rate-limit within 101 requests"
    );
}

/// A malformed body must be answered inside the envelope with a 400, not
/// by axum's bare 422 (review finding on #43: typed `Json<T>` extractors
/// had replaced the raw-value parsing on two handlers).
#[tokio::test]
async fn test_malformed_bodies_get_the_error_envelope_not_a_bare_422() {
    let (state, _temp_dir, api_key) = create_test_app().await;
    let app = build_router(state);

    let connect = "/api/v1/devices/0123456789abcdef0123456789abcdef/connect";
    // (uri, body, content-type): schema mismatch, wrong-typed field,
    // syntactically invalid JSON, and a missing content-type. Before the
    // `ApiJson` extractor the last two came back as axum's bare 422/415.
    for (uri, body, content_type) in [
        ("/api/v1/clipboard", "{}", Some("application/json")),
        (
            "/api/v1/clipboard",
            "{\"content\": 1}",
            Some("application/json"),
        ),
        ("/api/v1/clipboard", "{", Some("application/json")),
        ("/api/v1/clipboard", "{\"content\": \"x\"}", None),
        (connect, "{}", Some("application/json")),
        (connect, "{\"address\": 123}", Some("application/json")),
        (connect, "{", Some("application/json")),
        ("/api/v1/ping", "{", Some("application/json")),
    ] {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header("X-API-Key", &api_key);
        if let Some(ct) = content_type {
            builder = builder.header("content-type", ct);
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri} {body}");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{uri}: not JSON ({e})"));
        assert_eq!(json["status"], "error", "{uri} {body}");
        assert_eq!(json["error"]["code"], "INVALID_REQUEST", "{uri} {body}");
        assert!(json["metadata"].is_object(), "{uri} {body}");
    }
}

/// A body over the route's limit is a 413 in the envelope with its own
/// code, not a 400 `INVALID_REQUEST` (review finding on #43: `ApiJson`
/// had folded axum's length-limit rejection into the malformed-body case).
#[tokio::test]
async fn test_oversized_body_gets_a_413_envelope() {
    let (state, _temp_dir, api_key) = create_test_app().await;
    let app = build_router(state);
    // The default axum body limit is 2 MiB; 3 MiB of a syntactically valid
    // JSON string trips it before any parsing.
    let mut body = String::with_capacity(3 * 1024 * 1024 + 16);
    body.push_str("{\"content\": \"");
    body.push_str(&"a".repeat(3 * 1024 * 1024));
    body.push_str("\"}");
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/clipboard")
                .header("X-API-Key", &api_key)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("envelope JSON");
    assert_eq!(json["status"], "error");
    assert_eq!(json["error"]["code"], "PAYLOAD_TOO_LARGE");
    assert!(json["metadata"].is_object());
}

/// rest-11: an unknown device's state is a 404, the same answer every
/// other device endpoint gives. Reading the registry's not-found error
/// as "no state recorded" made an unknown device look like a known one
/// that had never changed state.
#[tokio::test]
async fn test_get_device_state_for_an_unknown_device_is_404() {
    let (state, _temp, api_key) = create_test_app().await;
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/devices/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/state")
                .header("X-API-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "an unknown device must answer 404, not 200 with nulls"
    );

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"]["code"], "DEVICE_NOT_FOUND");
}

#[tokio::test]
async fn this_computer_is_renamed_hidden_and_searched_from() {
    let (state, _temp, api_key) = create_test_app().await;
    let id = "ouridaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    state.connection_manager.set_device_identity(id, "before");
    let ask = |method: &'static str, path: &'static str, body: &'static str| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("X-API-Key", &api_key)
            .header("Content-Type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let app = build_router(state.clone());
        async move {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
            let body: serde_json::Value = serde_json::from_slice(&body.unwrap()).unwrap();
            (status, body["data"].clone())
        }
    };
    let change = r#"{"name":"Desk","visible":false,"addresses":["192.0.2.7"]}"#;
    let (status, changed) = ask("PUT", "/api/v1/computer", change).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changed["name"], "Desk");
    assert_eq!(changed["id"], id);
    for (method, path) in [("GET", "/api/v1/computer"), ("POST", "/api/v1/search")] {
        assert_eq!(
            ask(method, path, "").await,
            (StatusCode::OK, changed.clone())
        );
    }
    let identity = state.connection_manager.get_identity().unwrap();
    assert_eq!(identity.device_name, "Desk");

    for bad in [
        r#"{"name":"a;b"}"#,
        r#"{"addresses":["fe80::1"]}"#,
        r#"{"nmae":"x"}"#,
    ] {
        assert_eq!(
            ask("PUT", "/api/v1/computer", bad).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    assert_eq!(ask("GET", "/api/v1/computer", "").await.1, changed);

    // One at a time, the rest stays.
    let one = r#"{"add_addresses":["box"],"alerts":{"ping":{"sound":true}}}"#;
    let (_, now) = ask("PUT", "/api/v1/computer", one).await;
    assert_eq!(now["addresses"], serde_json::json!(["192.0.2.7", "box"]));
    let one = r#"{"remove_addresses":["192.0.2.7"],"alerts":{"ping":{"popup":false}}}"#;
    let (_, now) = ask("PUT", "/api/v1/computer", one).await;
    assert_eq!(now["addresses"], serde_json::json!(["box"]));
    let ping = serde_json::json!({ "popup": false, "sound": true, "sound_file": "" });
    assert_eq!(now["alerts"]["ping"], ping);

    // Browsers are told only where there is one.
    let on = r#"{"browser":true}"#;
    let with_name = r#"{"browser":true,"name":"Table"}"#;
    let refused = ask("PUT", "/api/v1/computer", with_name).await;
    assert_eq!(refused.0, StatusCode::SERVICE_UNAVAILABLE);
    let now = ask("GET", "/api/v1/computer", "").await.1;
    assert_eq!(now["name"], "Table", "the rest is done");
    let firefox = state.settings.data_dir.join("home/.mozilla");
    std::fs::create_dir_all(&firefox).unwrap();
    assert_eq!(ask("PUT", "/api/v1/computer", on).await.1["browser"], true);
    assert_eq!(ask("GET", "/api/v1/computer", "").await.1["browser"], true);
    let off = ask("PUT", "/api/v1/computer", r#"{"browser":false}"#).await;
    assert_eq!(off.1["browser"], false);

    // No test has who does the checks.
    let check = ask("POST", "/api/v1/computer/check-for-updates", "").await;
    assert_eq!(check.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(off.1["update_check"], true, "on unless it is turned off");
    let off = ask("PUT", "/api/v1/computer", r#"{"update_check":false}"#).await;
    assert_eq!(off.1["update_check"], false);
    let kept = std::fs::read_to_string(state.settings.data_dir.join("computer.json")).unwrap();
    let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept["update_check"], false);
}
