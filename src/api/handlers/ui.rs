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
    /// Android's message types (Telephony.TextBasedSmsColumns): 1 inbox,
    /// 2 sent, 3 draft, 4 outbox, 5 failed, 6 queued. Everything the user
    /// sent or tried to send (2, 4, 5, 6) reads as sent.
    #[test]
    fn the_thread_view_calls_outgoing_types_sent() {
        assert!(
            UI_HTML.contains("const type = [2, 4, 5, 6].includes(m.type) ? 'Sent' : 'Received';"),
            "types 2, 4, 5 and 6 are outgoing, the rest received"
        );
    }
}
