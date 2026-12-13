//! Opening the web page signed in, over a real connection: who is at the
//! other end of it counts.

use std::net::SocketAddr;
use std::sync::Arc;

use rust_connect::api::build_router;
use rust_connect::app::AppState;
use rust_connect::config::settings::AppSettings;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Daemon {
    address: SocketAddr,
    _data: tempfile::TempDir,
}

impl Daemon {
    async fn start(ui_enabled: bool, knows_who: bool) -> Self {
        let data = tempfile::tempdir().expect("tempdir");
        let settings = AppSettings {
            api_keys: vec!["the-key".to_string()],
            ui_enabled,
            ..AppSettings::default().with_data_dir(data.path().to_path_buf())
        };
        let state = Arc::new(AppState::new_without_input(settings).expect("state"));
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = listener.expect("listens");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            if knows_who {
                let app = app.into_make_service_with_connect_info::<SocketAddr>();
                axum::serve(listener, app).await
            } else {
                axum::serve(listener, app).await
            }
        });
        Self {
            address,
            _data: data,
        }
    }

    async fn post(&self, path: &str, key: Option<&str>, body: Value) -> (u16, Value) {
        let body = body.to_string();
        let key = key.map_or_else(String::new, |key| format!("X-API-Key: {key}\r\n"));
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\n{key}Content-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.address,
            body.len()
        );
        let mut stream = TcpStream::connect(self.address).await.expect("connects");
        stream.write_all(request.as_bytes()).await.expect("asks");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.expect("answers");
        let (head, body) = answer.split_once("\r\n\r\n").expect("an answer");
        let status = head.split(' ').nth(1).and_then(|s| s.parse().ok());
        let body = serde_json::from_str(body).expect("json");
        (status.expect("a status"), body)
    }

    /// The code in a new address of the page.
    async fn code(&self) -> String {
        let wanted = json!({ "place": "commands=a" });
        let (status, answer) = self.post("/api/v1/page", Some("the-key"), wanted).await;
        assert_eq!(status, 200, "{answer}");
        let url = answer["data"]["url"].as_str().expect("an address");
        let (place, code) = url.split_once("&signin=").expect("a code");
        assert!(place.ends_with("/ui/#commands=a"), "{place}");
        assert!(!url.contains("the-key"));
        code.to_string()
    }

    async fn sign_in(&self, code: &str) -> (u16, Value) {
        let code = json!({ "code": code });
        self.post("/api/v1/page/sign-in", None, code).await
    }
}

#[tokio::test]
async fn a_code_is_worth_the_key_once() {
    let daemon = Daemon::start(true, true).await;
    let code = daemon.code().await;
    assert_eq!(daemon.sign_in("another").await.0, 401);
    let (status, answer) = daemon.sign_in(&code).await;
    assert_eq!(status, 200);
    assert_eq!(answer["data"]["api_key"], "the-key");
    assert_eq!(daemon.sign_in(&code).await.0, 401);
}

#[tokio::test]
async fn an_address_is_only_for_those_who_have_the_key() {
    let daemon = Daemon::start(true, true).await;
    assert_eq!(daemon.post("/api/v1/page", None, json!({})).await.0, 401);
    for place in ["a b", "a#b", "a\"b", "a\nb"] {
        let wanted = json!({ "place": place });
        let (status, _) = daemon.post("/api/v1/page", Some("the-key"), wanted).await;
        assert_eq!(status, 400, "{place:?}");
    }
}

#[tokio::test]
async fn nobody_is_signed_in_where_it_is_not_known_who_asks() {
    let daemon = Daemon::start(true, false).await;
    let code = daemon.code().await;
    assert_eq!(daemon.sign_in(&code).await.0, 401);
}

#[tokio::test]
async fn there_is_no_address_of_a_page_that_is_off() {
    let daemon = Daemon::start(false, true).await;
    let (status, _) = daemon
        .post("/api/v1/page", Some("the-key"), json!({}))
        .await;
    assert_eq!(status, 404);
    assert_eq!(daemon.sign_in("x").await.0, 401);
}

/// The page names each plugin as its users would.
#[tokio::test]
async fn the_page_has_words_for_every_plugin() {
    let data = tempfile::tempdir().expect("tempdir");
    let settings = AppSettings::new_with_data_dir(data.path().to_path_buf());
    let state = Arc::new(AppState::new_without_input(settings).expect("state"));
    state.init_plugins().await;
    let page = include_str!("../src/api/ui/index.html");
    let named = page.split_once("const FEATURES = {").expect("there").1;
    let named = named.split_once("};").expect("its end").0;
    let plugins = state.plugin_registry.list().await;
    let has = |name: &String| {
        let plain = format!("\n            {name}: [");
        named.contains(&plain) || named.contains(&format!("'{name}': ["))
    };
    let missing: Vec<&String> = plugins.iter().filter(|name| !has(name)).collect();
    assert!(missing.is_empty(), "{missing:?}");
    assert_eq!(named.matches(": [").count(), plugins.len(), "no others");
}
