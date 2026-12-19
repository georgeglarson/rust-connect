//! UI handlers
//!
//! Single Responsibility: Serve the web dashboard UI.

use axum::http::header;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::Json;
use utoipa::OpenApi;

use crate::api::openapi::ApiDoc;
use crate::l10n;

const UI_HTML: &str = include_str!("../ui/index.html");
const DOCS_JS: &str = include_str!("../ui/docs.js");

/// What starts the page at `/docs`.
pub async fn serve_docs_script() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript")], DOCS_JS)
}

/// The description of the API, which that page shows.
pub async fn get_description() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

/// The page, with its texts in the language the browser asks for.
pub async fn serve_ui(headers: HeaderMap) -> impl IntoResponse {
    let wanted = headers.get(header::ACCEPT_LANGUAGE);
    let wanted = wanted.and_then(|wanted| wanted.to_str().ok());
    let page = match wanted.and_then(l10n::of_browser) {
        Some(language) => page_in(language),
        None => UI_HTML.to_string(),
    };
    ([(header::VARY, header::ACCEPT_LANGUAGE)], Html(page))
}

const NO_TEXTS: &str = r#"<script id="texts" type="application/json">{}<"#;
const ENGLISH: &str = r#"<html lang="en">"#;

fn page_in(language: &str) -> String {
    let texts = serde_json::to_string(&l10n::texts(language)).unwrap_or_default();
    // Nothing in them ends the element they are in.
    let texts = texts.replace('<', "\\u003c");
    let texts = NO_TEXTS.replace("{}", &texts);
    let right_to_left = l10n::is_right_to_left(language);
    let direction = if right_to_left { "rtl" } else { "ltr" };
    let tag = language.replace(['@', '_'], "-");
    let html = format!(r#"<html lang="{tag}" dir="{direction}">"#);
    UI_HTML
        .replacen(ENGLISH, &html, 1)
        .replacen(NO_TEXTS, &texts, 1)
}

pub async fn redirect_to_ui() -> impl IntoResponse {
    (StatusCode::FOUND, [(header::LOCATION, "/ui/")])
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn page(asks: &'static str) -> (String, String) {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT_LANGUAGE,
            header::HeaderValue::from_static(asks),
        );
        let answer = serve_ui(headers).await.into_response();
        let vary = format!("{:?}", answer.headers()[header::VARY]);
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
        (
            vary,
            String::from_utf8_lossy(&body.unwrap_or_default()).into(),
        )
    }

    #[tokio::test]
    async fn the_page_is_in_the_language_of_the_browser() {
        let (vary, english) = page("en-US,en;q=0.9,de;q=0.8").await;
        assert_eq!(vary, "\"accept-language\"");
        assert!(english.contains(ENGLISH) && english.contains(NO_TEXTS));
        let (_, german) = page("de-AT").await;
        assert!(german.contains(r#"<html lang="de" dir="ltr">"#));
        assert!(german.contains(r#""Sign in":"Anmelden""#));
        assert!(!german.contains(NO_TEXTS));
        let data = german.split(r#"type="application/json">"#).nth(1);
        let data = data.and_then(|data| data.split("</script>").next());
        let data: serde_json::Value =
            serde_json::from_str(data.unwrap_or_default()).unwrap_or_default();
        assert_eq!(data["Sign in"], "Anmelden");
    }
}
