use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;

use crate::api::extractors::{api_err, require_connected, validate_device_id};
use crate::api::types::{ApiError, ApiResponse};
use crate::app::AppState;
use crate::plugins::{virtualmonitor::PLUGIN_NAME, MonitorStatus};
use crate::utils::errors::Error;

type Answer = Result<Json<ApiResponse<MonitorStatus>>, (StatusCode, Json<ApiError>)>;

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/virtualmonitor",
    tag = "virtualmonitor",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Whether the device is a monitor of this computer", body = ApiResponse<MonitorStatus>),
        (status = 400, description = "Invalid device ID", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_virtual_monitor(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Answer {
    validate_device_id(&device_id).map_err(api_err)?;
    let status = state.plugins.virtualmonitor.status(&device_id);
    Ok(Json(ApiResponse::ok(status)))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/virtualmonitor",
    tag = "virtualmonitor",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The monitor is being made. If it cannot be, or ends, `plugin.virtual_monitor_update` says so", body = ApiResponse<MonitorStatus>),
        (status = 400, description = "The device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
        (status = 503, description = "This computer or the device lacks a program for it", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn start_virtual_monitor(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Answer {
    validate_device_id(&device_id).map_err(api_err)?;
    require_connected(&state, &device_id).await?;
    if !state.plugin_switches.is_enabled(PLUGIN_NAME, &device_id) {
        let plugin = PLUGIN_NAME.to_string();
        return Err(api_err(Error::PluginDisabled { device_id, plugin }));
    }
    let monitor = &state.plugins.virtualmonitor;
    let begun = monitor.start(&device_id);
    begun.map_err(|why| api_err(Error::ServiceUnavailable(why)))?;
    Ok(Json(ApiResponse::ok(monitor.status(&device_id))))
}

#[utoipa::path(
    delete,
    path = "/api/v1/devices/{device_id}/virtualmonitor",
    tag = "virtualmonitor",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The device is no monitor any more", body = ApiResponse<MonitorStatus>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn stop_virtual_monitor(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Answer {
    validate_device_id(&device_id).map_err(api_err)?;
    let monitor = &state.plugins.virtualmonitor;
    monitor.stop(&device_id);
    Ok(Json(ApiResponse::ok(monitor.status(&device_id))))
}
