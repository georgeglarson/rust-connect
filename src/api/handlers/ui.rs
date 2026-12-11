//! UI handlers
//!
//! Single Responsibility: Serve the web dashboard UI.

use axum::http::header;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};

const UI_HTML: &str = include_str!("../ui/index.html");

pub async fn serve_ui() -> impl IntoResponse {
    Html(UI_HTML)
}

pub async fn redirect_to_ui() -> impl IntoResponse {
    (StatusCode::FOUND, [(header::LOCATION, "/ui/")])
}

#[cfg(test)]
mod tests {
    use super::UI_HTML;

    /// The SMS thread view labels each message by Android's message type:
    /// 1 is the inbox (received), 2 is sent (Telephony.TextBasedSmsColumns
    /// MESSAGE_TYPE_INBOX / MESSAGE_TYPE_SENT).
    #[test]
    fn the_thread_view_calls_type_2_sent() {
        assert!(
            UI_HTML.contains("const type = m.type === 2 ? 'Sent' : 'Received';"),
            "type 2 is sent, type 1 is received"
        );
    }
}
