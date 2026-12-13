use crate::api::extractors::ApiJson;
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use crate::{
    api::{
        extractors::validate_device_id,
        types::{ApiError, ApiResponse},
    },
    app::AppState,
    protocol::types::Packet,
};

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct SendKeypressRequest {
    pub key: String,
    #[serde(default)]
    pub special_key: i32,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    /// Meta/Windows key. kdeconnect-kde sends it on every request
    /// (plugins/remotekeyboard/remotekeyboardplugin.cpp:92) and reads it back
    /// off the echo at :74.
    #[serde(default)]
    pub super_key: bool,
    #[serde(default)]
    pub send_ack: bool,
}

/// Acknowledgement for `POST /remotekeyboard/keypress`. The handler does
/// not echo the key back to the caller — only that the packet went out.
#[derive(Debug, Serialize, ToSchema)]
pub struct KeypressSentResponse {
    pub status: &'static str,
}

/// The `kdeconnect.mousepad.request` body.
///
/// Key set and order follow kdeconnect-kde
/// plugins/remotekeyboard/remotekeyboardplugin.cpp:86-93.
fn keypress_payload(req: &SendKeypressRequest) -> serde_json::Value {
    serde_json::json!({
        "key": req.key,
        "specialKey": req.special_key,
        "shift": req.shift,
        "ctrl": req.ctrl,
        "alt": req.alt,
        "super": req.super_key,
        "sendAck": req.send_ack,
    })
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/remotekeyboard/keypress",
    tag = "remotekeyboard",
    request_body = SendKeypressRequest,
    responses(
        (status = 200, description = "Keypress sent successfully", body = ApiResponse<KeypressSentResponse>),
        (status = 400, description = "Invalid device ID, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn send_remotekeyboard_keypress(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(req): ApiJson<SendKeypressRequest>,
) -> Result<Json<ApiResponse<KeypressSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(crate::api::extractors::api_err)?;

    crate::api::extractors::require_connected(&state, &device_id).await?;

    let payload = keypress_payload(&req);
    let packet = Packet::new("kdeconnect.mousepad.request".to_string(), payload);

    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(crate::api::extractors::api_err)?;

    Ok(Json(ApiResponse::ok(KeypressSentResponse {
        status: "sent",
    })))
}

/// Whether what is typed for the device arrives anywhere.
#[derive(Debug, Serialize, ToSchema)]
pub struct RemoteKeyboardStatus {
    /// The device has said that its keyboard is ready: on a phone, that a
    /// text field is open with KDE Connect's keyboard.
    pub ready: bool,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/remotekeyboard",
    tag = "remotekeyboard",
    params(("device_id" = String, Path, description = "Device unique identifier")),
    responses(
        (status = 200, description = "Whether the device's keyboard is ready. Changes come as `plugin.remote_keyboard_state`", body = ApiResponse<RemoteKeyboardStatus>),
        (status = 400, description = "Invalid device ID", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_remotekeyboard(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<RemoteKeyboardStatus>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(crate::api::extractors::api_err)?;
    let known = state.registry.get(&device_id).await;
    known.map_err(crate::api::extractors::api_err)?;
    let ready = state.plugins.remotekeyboard.takes_keys(&device_id);
    Ok(Json(ApiResponse::ok(RemoteKeyboardStatus { ready })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn test_keypress_payload_carries_super() {
        let req = SendKeypressRequest {
            key: "e".to_string(),
            special_key: 0,
            shift: false,
            ctrl: false,
            alt: false,
            super_key: true,
            send_ack: true,
        };
        let payload = keypress_payload(&req);
        assert_eq!(payload.get("super").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(payload.get("key").and_then(|v| v.as_str()), Some("e"));
        assert_eq!(payload.get("sendAck").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(payload.get("specialKey").and_then(|v| v.as_i64()), Some(0));
    }

    #[test]
    fn test_keypress_payload_defaults_super_false() {
        let req = SendKeypressRequest {
            key: "a".to_string(),
            special_key: 12,
            shift: true,
            ctrl: false,
            alt: false,
            super_key: false,
            send_ack: false,
        };
        let payload = keypress_payload(&req);
        assert_eq!(payload.get("super").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(payload.get("shift").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(payload.get("specialKey").and_then(|v| v.as_i64()), Some(12));
    }

    #[test]
    fn test_keypress_sent_response_matches_legacy_shape() {
        let resp = KeypressSentResponse { status: "sent" };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({ "status": "sent" });
        assert_eq!(typed, legacy);
    }
}
