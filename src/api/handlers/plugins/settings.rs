use axum::extract::{Path, State};
use axum::Json;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

use super::switches::require_known_device;
use crate::api::extractors::{api_err, validate_device_id, ApiJson};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::{DeviceSettings, DeviceSettingsChange, NotifyApp};
use crate::services::device_settings::change_device_settings;

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/settings",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "the device's settings; a null receive_folder is the Downloads folder, a null ring_sound the default sound", body = ApiResponse<DeviceSettings>),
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
    request_body = DeviceSettingsChange,
    responses(
        (status = 200, description = "the device's settings after the change", body = ApiResponse<DeviceSettings>),
        (status = 400, description = "Invalid request, a folder that cannot be written to, a sound that cannot be read, or an exception that is not a regular expression", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 500, description = "The settings could not be saved", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn set_device_settings(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(change): ApiJson<DeviceSettingsChange>,
) -> Result<Json<ApiResponse<DeviceSettings>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;
    let settings = change_device_settings(&state, &device_id, change)
        .await
        .map_err(api_err)?;
    Ok(Json(ApiResponse::ok(settings)))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NotifyingApp {
    pub name: String,
    #[serde(flatten)]
    pub set: NotifyApp,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NotifyingAppsResponse {
    pub device_id: String,
    pub apps: Vec<NotifyingApp>,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/settings/notify-apps",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The applications that have shown a notification on this computer or are set apart for the device, by name, and whether the device is sent theirs; change them with notify_apps in the device's settings", body = ApiResponse<NotifyingAppsResponse>),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_notifying_apps(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<NotifyingAppsResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;
    let mut apps = state.device_settings.get(&device_id).notify_apps;
    for name in state.plugins.sendnotifications.apps().names() {
        apps.entry(name).or_default();
    }
    let apps = apps
        .into_iter()
        .map(|(name, set)| NotifyingApp { name, set })
        .collect();
    Ok(Json(ApiResponse::ok(NotifyingAppsResponse {
        device_id,
        apps,
    })))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RingingResponse {
    pub device_id: String,
    pub ringing: bool,
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/settings/ring-sound/play",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "This computer makes the sound it makes when the device looks for it; ringing is false if it was making one already", body = ApiResponse<RingingResponse>),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn ring_this_computer(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<RingingResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;
    let ringing = state.plugins.findthisdevice.ring_for(&device_id);
    Ok(Json(ApiResponse::ok(RingingResponse {
        device_id,
        ringing,
    })))
}
