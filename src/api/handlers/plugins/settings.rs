use axum::extract::{Path, State};
use axum::Json;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

use super::switches::require_known_device;
use crate::api::extractors::{api_err, validate_device_id, ApiJson};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::{CommandEntry, DeviceSettings, DeviceSettingsChange, NotifyApp};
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
        (status = 400, description = "Invalid request, a folder that cannot be written to, a sound that cannot be read, an exception that is not a regular expression, or a command without a name or anything to run", body = ApiError),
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
pub struct OfferedCommand {
    pub key: String,
    #[serde(flatten)]
    pub entry: CommandEntry,
    /// From the config file: for every device, and changed there.
    pub shared: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OfferedCommandsResponse {
    pub device_id: String,
    pub commands: Vec<OfferedCommand>,
    /// Common ones, to add as they are.
    pub ready_made: Vec<CommandEntry>,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/settings/commands",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The commands the device may run on this computer, by name; change them with commands in the device's settings", body = ApiResponse<OfferedCommandsResponse>),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_offered_commands(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<OfferedCommandsResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;
    let offered = state.plugins.runcommand.commands_for(&device_id);
    let mut commands: Vec<_> = offered
        .into_iter()
        .map(|(key, offered)| OfferedCommand {
            key,
            entry: offered.entry,
            shared: offered.shared,
        })
        .collect();
    commands.sort_by_key(|c| c.entry.name.to_lowercase());
    Ok(Json(ApiResponse::ok(OfferedCommandsResponse {
        device_id,
        commands,
        ready_made: crate::plugins::runcommand::ready_made(),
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
    let plugin = &state.plugins.findthisdevice;
    let ringing = plugin.ring_for(&device_id, false).await;
    Ok(Json(ApiResponse::ok(RingingResponse {
        device_id,
        ringing,
    })))
}
