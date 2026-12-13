use axum::extract::{Path, State};
use axum::Json;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::ApiJson;
use crate::api::extractors::{api_err, validate_device_id};
use crate::api::types::*;
use crate::app::AppState;
use crate::utils::errors::Error;

#[derive(Debug, Serialize, ToSchema)]
pub struct LockCommandSentResponse {
    pub device_id: String,
    pub action: String,
    pub sent: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LockStateResponse {
    pub device_id: String,
    /// `null` until the device says it.
    pub is_locked: Option<bool>,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/lock",
    tag = "lock",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Whether the device is locked", body = ApiResponse<LockStateResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_lock(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<LockStateResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    let is_locked = state.plugins.lock.is_locked(&device_id).await;
    Ok(Json(ApiResponse::ok(LockStateResponse {
        device_id,
        is_locked,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/lock",
    tag = "lock",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    request_body = LockDeviceRequest,
    responses(
        (status = 200, description = "Lock command sent to device", body = ApiResponse<LockCommandSentResponse>),
        (status = 400, description = "Invalid request, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn lock_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(body): ApiJson<LockDeviceRequest>,
) -> Result<Json<ApiResponse<LockCommandSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    crate::api::extractors::require_connected(&state, &device_id).await?;

    let action = match body.action.as_str() {
        "lock" => true,
        "unlock" => false,
        _ => {
            return Err(api_err(Error::InvalidRequest(
                "action must be 'lock' or 'unlock'".to_string(),
            )));
        }
    };

    let packet = crate::protocol::types::Packet::new(
        "kdeconnect.lock.request".to_string(),
        serde_json::json!({
            "setLocked": action
        }),
    );

    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(LockCommandSentResponse {
        device_id,
        action: body.action,
        sent: true,
    })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn test_lock_command_sent_response_matches_legacy_shape() {
        let response = LockCommandSentResponse {
            device_id: "phone-1".to_string(),
            action: "lock".to_string(),
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "action": "lock",
            "sent": true
        });
        assert_eq!(typed, legacy);
    }
}
