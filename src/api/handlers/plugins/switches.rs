use axum::extract::{Path, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::{api_err, validate_device_id, ApiJson};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::{PluginSwitches, SwitchSource, DEFAULT_OFF};
use crate::utils::errors::Error;

// No doc comments on the three types below: they are in the OpenAPI spec,
// and a doc comment would become a schema description there.

#[derive(Debug, Serialize, ToSchema)]
pub struct DevicePluginSwitch {
    pub name: String,
    pub enabled: bool,
    pub source: SwitchSource,
    pub default_enabled: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DevicePluginsResponse {
    pub device_id: String,
    pub plugins: Vec<DevicePluginSwitch>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DevicePluginSwitchRequest {
    pub enabled: bool,
}

impl DevicePluginSwitch {
    /// The row for one plugin and one device, as the switches see them now.
    fn of(switches: &PluginSwitches, plugin: &str, device_id: &str) -> Self {
        let (enabled, source) = switches.state(plugin, device_id);
        Self {
            name: plugin.to_string(),
            enabled,
            source,
            // Not part of that state: the plugin's own default, the same
            // for every device.
            default_enabled: !DEFAULT_OFF.contains(&plugin),
        }
    }
}

/// Answer 404 when the device registry does not know `device_id` — the
/// check `get_device` makes.
pub(super) async fn require_known_device(
    state: &AppState,
    device_id: &str,
) -> Result<(), (axum::http::StatusCode, Json<ApiError>)> {
    state
        .registry
        .get(&device_id.to_string())
        .await
        .map(|_| ())
        .map_err(api_err)
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/plugins",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "one row per registered plugin, sorted by name", body = ApiResponse<DevicePluginsResponse>),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_plugins(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<DevicePluginsResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;

    let mut names = state.plugin_registry.list().await;
    names.sort();
    let plugins = names
        .iter()
        .map(|name| DevicePluginSwitch::of(&state.plugin_switches, name, &device_id))
        .collect();

    Ok(Json(ApiResponse::ok(DevicePluginsResponse {
        device_id,
        plugins,
    })))
}

#[utoipa::path(
    put,
    path = "/api/v1/devices/{device_id}/plugins/{name}",
    tag = "plugins",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("name" = String, Path, description = "Plugin names are the strings each plugin's Plugin::name() returns")
    ),
    request_body = DevicePluginSwitchRequest,
    responses(
        (status = 200, description = "the updated row", body = ApiResponse<DevicePluginSwitch>),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device or plugin not found", body = ApiError),
        (status = 500, description = "The setting could not be saved", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn set_device_plugin_switch(
    State(state): State<Arc<AppState>>,
    Path((device_id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<DevicePluginSwitchRequest>,
) -> Result<Json<ApiResponse<DevicePluginSwitch>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known_device(&state, &device_id).await?;
    // The device check above answers the envelope's own 404; a name no
    // plugin answers to is the same answer, with its own code.
    if state.plugin_registry.get(&name).await.is_none() {
        return Err(api_err(Error::PluginNotFound(name)));
    }

    let (enabled, source) =
        crate::services::plugin_switch::set_plugin_switch(&state, &device_id, &name, body.enabled)
            .await
            .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(DevicePluginSwitch {
        default_enabled: !DEFAULT_OFF.contains(&name.as_str()),
        name,
        enabled,
        source,
    })))
}
