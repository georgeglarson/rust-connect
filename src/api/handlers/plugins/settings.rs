use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
use std::sync::Arc;
use utoipa::ToSchema;

use super::switches::require_known_device;
use crate::api::extractors::{api_err, validate_device_id, ApiJson};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::DeviceSettings;
use crate::services::device_settings::{change_device_settings, DeviceSettingsChange};

// No doc comments on the fields: they would become schema descriptions. An
// absent field stays as it is; an empty `receive_folder` is the Downloads
// folder again.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceSettingsRequest {
    pub receive_folder: Option<String>,
    pub clipboard_send: Option<bool>,
    pub clipboard_send_passwords: Option<bool>,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/settings",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "the device's settings; a null receive_folder is the Downloads folder", body = ApiResponse<DeviceSettings>),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_settings(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<DeviceSettings>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;
    Ok(Json(ApiResponse::ok(state.device_settings.get(&device_id))))
}

#[utoipa::path(
    put,
    path = "/api/v1/devices/{device_id}/settings",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    request_body = DeviceSettingsRequest,
    responses(
        (status = 200, description = "the device's settings after the change", body = ApiResponse<DeviceSettings>),
        (status = 400, description = "Invalid request, or a folder that cannot be written to", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 500, description = "The settings could not be saved", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn set_device_settings(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(body): ApiJson<DeviceSettingsRequest>,
) -> Result<Json<ApiResponse<DeviceSettings>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;
    let change = DeviceSettingsChange {
        receive_folder: body.receive_folder,
        clipboard_send: body.clipboard_send,
        clipboard_send_passwords: body.clipboard_send_passwords,
    };
    let settings = change_device_settings(&state, &device_id, change)
        .await
        .map_err(api_err)?;
    Ok(Json(ApiResponse::ok(settings)))
}
