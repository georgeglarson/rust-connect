use axum::extract::{Path, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::{api_err, require_connected, validate_device_id};
use crate::api::extractors::{ApiJson, OptionalApiJson};
use crate::api::types::*;
use crate::app::AppState;
use crate::utils::errors::Error;

#[derive(Debug, Serialize, ToSchema)]
pub struct ClipboardContentResponse {
    /// `null` when the daemon has no clipboard content yet (a fresh
    /// process); the pre-typed literal emitted `\"content\": null` and
    /// consumers branch on it.
    pub content: Option<String>,
    /// The file on the clipboard, or the name a copied picture is sent
    /// under. Then there is no `content`.
    pub filename: Option<String>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct SendClipboardRequest {
    /// Send this instead of what is on the clipboard.
    pub content: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ClipboardTakenResponse {
    pub device_id: String,
    pub content: String,
    /// False when this computer has no clipboard to put it on.
    pub on_clipboard: bool,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetClipboardRequest {
    pub content: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ClipboardSetResponse {
    pub sent: bool,
    pub devices: usize,
    pub failed: usize,
}

#[utoipa::path(
    get,
    path = "/api/v1/clipboard",
    tag = "clipboard",
    responses(
        (status = 200, description = "Get current clipboard content", body = ApiResponse<ClipboardContentResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_clipboard(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<ClipboardContentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    let current = state.plugins.clipboard.current();
    Ok(Json(ApiResponse::ok(ClipboardContentResponse {
        content: current.as_ref().and_then(|c| Some(c.text()?.to_string())),
        filename: current.and_then(|c| c.filename()),
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/clipboard",
    tag = "clipboard",
    request_body = SetClipboardRequest,
    responses(
        (status = 200, description = "Set clipboard content on connected devices", body = ApiResponse<ClipboardSetResponse>),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn set_clipboard(
    State(state): State<Arc<AppState>>,
    // Raw value, not `Json<SetClipboardRequest>`: axum's extractor answers a
    // malformed body with its own bare 422, outside the envelope. The
    // struct documents the body in the spec; the handler validates it and
    // answers a 400 in the envelope, as it always has.
    ApiJson(body): ApiJson<serde_json::Value>,
) -> Result<Json<ApiResponse<ClipboardSetResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    let content = match body.get("content") {
        Some(serde_json::Value::String(s)) => s.as_str(),
        None => {
            return Err(api_err(Error::InvalidRequest(
                "content field required".to_string(),
            )))
        }
        Some(_) => {
            return Err(api_err(Error::InvalidRequest(
                "content field must be a string".to_string(),
            )))
        }
    };

    let packet = crate::protocol::types::Packet::new(
        "kdeconnect.clipboard".to_string(),
        serde_json::json!({ "content": content }),
    );

    // Only the devices the plugin is on for, and each send in the
    // plugin's name: a device the plugin is off for is no target, not a
    // failed one.
    let device_ids = state
        .connection_manager
        .connected_device_ids_with(crate::plugins::clipboard::PLUGIN_NAME)
        .await;
    let mut failed = 0usize;
    for device_id in &device_ids {
        if let Err(e) = state
            .connection_manager
            .send_packet_from(crate::plugins::clipboard::PLUGIN_NAME, device_id, &packet)
            .await
        {
            tracing::warn!(
                device_id = %device_id,
                error = %e,
                "Failed to send clipboard packet"
            );
            failed += 1;
        }
    }

    state
        .plugins
        .clipboard
        .update_content(None, content.to_string(), None);

    Ok(Json(ApiResponse::ok(ClipboardSetResponse {
        sent: true,
        devices: device_ids.len(),
        failed,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/clipboard",
    tag = "clipboard",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    request_body = SendClipboardRequest,
    responses(
        (status = 200, description = "The device has the given text, or what is on the clipboard here", body = ApiResponse<SentResponse>),
        (status = 400, description = "Device is not connected, takes no files for its clipboard, or the file is larger than its settings allow", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found, or nothing to send", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn send_clipboard(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    OptionalApiJson(request): OptionalApiJson<SendClipboardRequest>,
) -> Result<Json<ApiResponse<SentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_connected(&state, &device_id).await?;
    let clipboard = &state.plugins.clipboard;
    let sent = clipboard.send_to(&device_id, request.content.as_deref());
    sent.await.map_err(api_err)?;
    Ok(Json(ApiResponse::ok(SentResponse {
        device_id,
        sent: true,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/clipboard/take",
    tag = "clipboard",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The last text the device sent is on the clipboard here", body = ApiResponse<ClipboardTakenResponse>),
        (status = 400, description = "Invalid device ID", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "The device has not sent its clipboard yet", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn take_clipboard(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<ClipboardTakenResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    let taken = state.plugins.clipboard.take_from(&device_id).await;
    let (content, on_clipboard) = taken.map_err(api_err)?;
    Ok(Json(ApiResponse::ok(ClipboardTakenResponse {
        device_id,
        content,
        on_clipboard,
    })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn test_clipboard_content_response_matches_legacy_shape() {
        let resp = ClipboardContentResponse {
            content: Some("remember the milk".to_string()),
            filename: None,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({ "content": "remember the milk", "filename": null });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_clipboard_set_response_matches_legacy_shape() {
        let resp = ClipboardSetResponse {
            sent: true,
            devices: 3,
            failed: 1,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({
            "sent": true,
            "devices": 3,
            "failed": 1,
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_set_clipboard_request_parses() {
        let body: SetClipboardRequest =
            serde_json::from_str(r#"{"content":"x"}"#).expect("request body must parse");
        assert_eq!(body.content, "x");
    }
}
