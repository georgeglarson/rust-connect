use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::ApiJson;
use crate::api::extractors::{api_err, require_connected, validate_device_id};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::sms::sending::Outgoing;
use crate::plugins::sms::{SmsMessage, SmsThread};
use crate::utils::errors::Error;

/// GET /devices/{id}/sms/threads — paginated thread list.
#[derive(Debug, Serialize, ToSchema)]
pub struct SmsThreadsResponse {
    pub device_id: String,
    pub threads: Vec<SmsThread>,
    pub total: usize,
    pub page: usize,
    pub limit: usize,
}

/// GET /devices/{id}/sms/threads/{thread_id} — single thread messages.
#[derive(Debug, Serialize, ToSchema)]
pub struct SmsThreadResponse {
    pub device_id: String,
    pub thread_id: i64,
    pub messages: Vec<SmsMessage>,
    pub total: usize,
}

/// POST /devices/{id}/sms/send — echoed back the SMS the desktop asked
/// the phone to send. `phoneNumber` and `messageBody` are camelCase to
/// match the kdeconnect.sms.request body the phone receives
/// (see `send_sms`'s outgoing packet) — that's the wire convention.
#[derive(Debug, Serialize, ToSchema)]
pub struct SmsSentResponse {
    pub device_id: String,
    /// The first of `addresses`.
    #[serde(rename = "phoneNumber")]
    pub phone_number: String,
    /// Everybody it goes to.
    pub addresses: Vec<String>,
    #[serde(rename = "messageBody")]
    pub message_body: String,
    pub sent: bool,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/sms/threads",
    tag = "sms",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("page" = Option<usize>, Query, description = "Page number (default 1)"),
        ("limit" = Option<usize>, Query, description = "Maximum number of threads to return (default 50)")
    ),
    responses(
        (status = 200, description = "Get SMS threads from device", body = ApiResponse<SmsThreadsResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_sms_threads(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<ApiResponse<SmsThreadsResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    let page: usize = params.get("page").and_then(|s| s.parse().ok()).unwrap_or(1);
    let limit: usize = params
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);

    let all_threads = state.plugins.sms.get_threads(&device_id);
    let total = all_threads.len();
    let start = page.saturating_sub(1).saturating_mul(limit);
    // Names only for the page returned.
    let contacts = state.plugins.contacts.get_contacts(&device_id);
    let threads: Vec<SmsThread> = all_threads
        .into_iter()
        .skip(start)
        .take(limit)
        .map(|mut t| {
            t.name = crate::plugins::sms::thread_display_name(&t.addresses, &contacts);
            t
        })
        .collect();

    Ok(Json(ApiResponse::ok(SmsThreadsResponse {
        device_id,
        threads,
        total,
        page,
        limit,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/sms/request",
    tag = "sms",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "SMS threads request sent", body = ApiResponse<SentResponse>),
        (status = 400, description = "Device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn request_sms_threads(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<SentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_connected(&state, &device_id).await?;

    let packet = conversations_request_packet();
    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(SentResponse {
        device_id,
        sent: true,
    })))
}

/// Ask the phone for its conversation list.
///
/// Must NOT be `kdeconnect.sms.request`. On the phone that type is the
/// send-an-SMS path: `SMSPlugin.kt:271-286` reads `messageBody` and `addresses`
/// off the packet and calls `sendMessage(...)`. Asking for conversations with it
/// is at best a phone-side exception and at worst an outbound text.
/// `kdeconnect.sms.request_conversations` is the request-side type
/// (`SMSPlugin.kt:365`, in `supportedPacketTypes`).
fn conversations_request_packet() -> crate::protocol::types::Packet {
    crate::protocol::types::Packet::new(
        "kdeconnect.sms.request_conversations".to_string(),
        serde_json::json!({}),
    )
}

#[cfg(test)]
mod conversations_request_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn test_conversations_request_does_not_use_the_send_packet_type() {
        let packet = conversations_request_packet();
        assert_ne!(
            packet.packet_type, "kdeconnect.sms.request",
            "kdeconnect.sms.request makes the phone SEND an SMS (SMSPlugin.kt:284 \
             sendMessage). It must never be used to request conversations."
        );
        assert_eq!(packet.packet_type, "kdeconnect.sms.request_conversations");
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/sms/threads/{thread_id}/request",
    tag = "sms",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("thread_id" = i64, Path, description = "SMS thread ID"),
        ("before" = Option<i64>, Query, description = "Ask for older messages: the newest up to this time, in milliseconds since the epoch")
    ),
    responses(
        (status = 200, description = "Asked the phone for up to 500 messages of this conversation; they arrive as a plugin.sms_threads_update event, also when there are none that were not here", body = ApiResponse<SentResponse>),
        (status = 400, description = "Device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn request_sms_thread(
    State(state): State<Arc<AppState>>,
    Path((device_id, thread_id)): Path<(String, i64)>,
    Query(history): Query<History>,
) -> Result<Json<ApiResponse<SentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_connected(&state, &device_id).await?;

    let sms = &state.plugins.sms;
    let packet = sms.request_thread(&device_id, thread_id, history.before);
    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(SentResponse {
        device_id,
        sent: true,
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/sms/threads/{thread_id}",
    tag = "sms",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("thread_id" = i64, Path, description = "SMS thread ID")
    ),
    responses(
        (status = 200, description = "Get SMS thread messages", body = ApiResponse<SmsThreadResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_sms_thread(
    State(state): State<Arc<AppState>>,
    axum::extract::Path((device_id, thread_id)): axum::extract::Path<(String, i64)>,
) -> Result<Json<ApiResponse<SmsThreadResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    let messages = state.plugins.sms.get_thread(&device_id, thread_id);
    Ok(Json(ApiResponse::ok(SmsThreadResponse {
        device_id,
        thread_id,
        total: messages.len(),
        messages,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/sms/send",
    tag = "sms",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    request_body = SendSmsRequest,
    responses(
        (status = 200, description = "SMS sent to device", body = ApiResponse<SmsSentResponse>),
        (status = 400, description = "Invalid request, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn send_sms(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(body): ApiJson<SendSmsRequest>,
) -> Result<Json<ApiResponse<SmsSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    crate::api::extractors::require_connected(&state, &device_id).await?;

    let (addresses, sim) = match (body.phone_number, body.addresses, body.thread_id) {
        (Some(number), None, None) => (vec![number], None),
        (None, Some(addresses), None) => (addresses, None),
        (None, None, Some(thread_id)) => {
            let sms = &state.plugins.sms;
            sms.reply_to(&device_id, thread_id).map_err(api_err)?
        }
        _ => {
            let why = "Give one of phoneNumber, addresses and threadId";
            return Err(api_err(Error::InvalidRequest(why.to_string())));
        }
    };
    let message = Outgoing {
        addresses,
        text: body.message_body,
        files: body.attachments,
        sim: body.sub_id.or(sim),
    };
    let packet = message.packet().map_err(api_err)?;

    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(SmsSentResponse {
        device_id,
        phone_number: message.addresses[0].clone(),
        addresses: message.addresses,
        message_body: message.text,
        sent: true,
    })))
}

#[derive(Debug, Deserialize)]
pub struct History {
    before: Option<i64>,
}

/// Forget a conversation on this computer. The phone keeps it, and sends
/// it again when something new is written in it or when it connects.
#[utoipa::path(
    delete,
    path = "/api/v1/devices/{device_id}/sms/threads/{thread_id}",
    tag = "sms",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("thread_id" = i64, Path, description = "SMS thread ID")
    ),
    responses(
        (status = 204, description = "The conversation is no longer on this computer; the phone keeps it"),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "No such conversation", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn forget_sms_thread(
    State(state): State<Arc<AppState>>,
    Path((device_id, thread_id)): Path<(String, i64)>,
) -> Result<StatusCode, (StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    if state.plugins.sms.forget_thread(&device_id, thread_id) {
        return Ok(StatusCode::NO_CONTENT);
    }
    let thread = Some(thread_id.to_string());
    Err(api_err(Error::not_found("conversation", thread)))
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/sms/attachments/{part_id}",
    tag = "sms",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("part_id" = i64, Path, description = "The `part_id` in a message's `attachments`")
    ),
    responses(
        (status = 200, description = "The file in full, fetched from the phone unless it was before", body = Vec<u8>, content_type = "application/octet-stream"),
        (status = 400, description = "Device is not connected, and the file is not here", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "No message here has such a file", body = ApiError),
        (status = 503, description = "The device did not send the file", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_sms_attachment(
    State(state): State<Arc<AppState>>,
    Path((device_id, part_id)): Path<(String, i64)>,
) -> Result<axum::response::Response, (StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    let file = state.plugins.sms.attachment(&device_id, part_id).await;
    let file = file.map_err(api_err)?;
    let content = tokio::fs::File::open(&file.path).await;
    let content = content.map_err(|e| api_err(e.into()))?;
    let size = content.metadata().await.map_err(|e| api_err(e.into()))?;
    // The name and the type are the phone's word, and a browser may act on
    // them: never a page, and always a file to save.
    let headers = [
        (
            header::CONTENT_TYPE,
            shown_type(&file.mime_type).to_string(),
        ),
        (header::CONTENT_LENGTH, size.len().to_string()),
        (header::CONTENT_DISPOSITION, disposition(&file.name)),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
    ];
    let stream = tokio_util::io::ReaderStream::new(content);
    Ok((headers, axum::body::Body::from_stream(stream)).into_response())
}

/// Pictures, sound and film as what they are; all else is only bytes. An
/// SVG picture can hold a script.
fn shown_type(mime_type: &str) -> &str {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "/+-.".contains(c);
    let is_media = ["image/", "audio/", "video/"]
        .iter()
        .any(|kind| mime_type.starts_with(kind));
    if is_media && !mime_type.contains("svg") && mime_type.chars().all(is_plain) {
        mime_type
    } else {
        "application/octet-stream"
    }
}

/// RFC 6266 with the name percent-encoded (RFC 8187).
fn disposition(name: &str) -> String {
    use std::fmt::Write as _;
    let mut out = "attachment; filename*=UTF-8''".to_string();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._".contains(&byte) {
            out.push(byte.into());
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn test_sms_threads_response_matches_legacy_shape() {
        let response = SmsThreadsResponse {
            device_id: "phone-1".to_string(),
            threads: Vec::new(),
            total: 0,
            page: 1,
            limit: 50,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "threads": [],
            "total": 0,
            "page": 1,
            "limit": 50
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_sms_thread_response_matches_legacy_shape() {
        let response = SmsThreadResponse {
            device_id: "phone-1".to_string(),
            thread_id: 42,
            messages: Vec::new(),
            total: 0,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "thread_id": 42,
            "messages": [],
            "total": 0
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn a_browser_is_told_of_nothing_it_would_run() {
        assert_eq!(shown_type("image/jpeg"), "image/jpeg");
        assert_eq!(shown_type("video/3gpp"), "video/3gpp");
        for other in [
            "text/html",
            "image/svg+xml",
            "image/png\nX: y",
            "",
            "image/a;b",
        ] {
            assert_eq!(shown_type(other), "application/octet-stream", "{other}");
        }
        let name = "a \"é\n.jpg";
        let said = "attachment; filename*=UTF-8''a%20%22%C3%A9%0A.jpg";
        assert_eq!(disposition(name), said);
    }

    #[test]
    fn test_sms_sent_response_uses_camel_case_to_match_wire() {
        let response = SmsSentResponse {
            device_id: "phone-1".to_string(),
            phone_number: "+15551234567".to_string(),
            addresses: vec!["+15551234567".to_string()],
            message_body: "hi".to_string(),
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "phoneNumber": "+15551234567",
            "addresses": ["+15551234567"],
            "messageBody": "hi",
            "sent": true
        });
        assert_eq!(typed, legacy);
    }
}
