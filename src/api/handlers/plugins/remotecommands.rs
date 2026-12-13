// utoipa `body = …` resolves schema names, not paths; the import keeps the name in scope for readers.
#[allow(unused_imports)]
use axum::{
    extract::{Path, State},
    Json,
};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use utoipa::ToSchema;

use crate::{
    api::{
        extractors::validate_device_id,
        types::{ApiError, ApiResponse},
    },
    app::AppState,
    plugins::remotecommands::RemoteCommand,
    protocol::types::Packet,
};

#[derive(Debug, Serialize, ToSchema)]
pub struct RemoteCommandsResponse {
    pub commands: HashMap<String, RemoteCommand>,
    /// The peer accepts an add-command request (kdeconnect-kde
    /// plugins/runcommand/runcommandplugin.cpp:165).
    pub can_add_command: bool,
}

/// The device was asked to let its user change its commands, on its screen.
#[derive(Debug, Serialize, ToSchema)]
pub struct RemoteCommandsEditResponse {
    pub status: &'static str,
}

/// POST /devices/{id}/remotecommands/{key}/trigger — confirmation that
/// the trigger packet went out. The phone accepts the packet
/// (`runcommandplugin.cpp:165`) but answers nothing, so this is the only
/// signal the desktop gets; the UI keys off the `status` string to
/// surface a "triggered" toast.
#[derive(Debug, Serialize, ToSchema)]
pub struct RemoteCommandTriggerResponse {
    pub status: &'static str,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/remotecommands",
    tag = "remotecommands",
    responses(
        (status = 200, description = "The commands the device offers; those it told of last, while it is away", body = ApiResponse<RemoteCommandsResponse>),
        (status = 400, description = "Invalid device ID", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_remotecommands(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<RemoteCommandsResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(crate::api::extractors::api_err)?;

    let known = state.registry.get(&device_id).await;
    known.map_err(crate::api::extractors::api_err)?;

    let commands = state
        .plugins
        .remotecommands
        .get_commands(&device_id)
        .unwrap_or_default();

    let can_add_command = state.plugins.remotecommands.can_add_command(&device_id);

    Ok(Json(ApiResponse::ok(RemoteCommandsResponse {
        commands,
        can_add_command,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/remotecommands/{key}/trigger",
    tag = "remotecommands",
    responses(
        (status = 200, description = "Command triggered", body = ApiResponse<RemoteCommandTriggerResponse>),
        (status = 400, description = "Invalid device ID, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn trigger_remotecommand(
    State(state): State<Arc<AppState>>,
    Path((device_id, key)): Path<(String, String)>,
) -> Result<Json<ApiResponse<RemoteCommandTriggerResponse>>, (axum::http::StatusCode, Json<ApiError>)>
{
    validate_device_id(&device_id).map_err(crate::api::extractors::api_err)?;

    crate::api::extractors::require_connected(&state, &device_id).await?;

    let payload = serde_json::json!({
        "key": key,
    });
    let packet = Packet::new("kdeconnect.runcommand.request".to_string(), payload);

    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(crate::api::extractors::api_err)?;

    Ok(Json(ApiResponse::ok(RemoteCommandTriggerResponse {
        status: "triggered",
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/remotecommands/edit",
    tag = "remotecommands",
    responses(
        (status = 200, description = "The device was asked to open its list of commands on its own screen", body = ApiResponse<RemoteCommandsEditResponse>),
        (status = 400, description = "Invalid device ID, the device is not connected, or its commands cannot be changed this way", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn edit_remotecommands(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<RemoteCommandsEditResponse>>, (axum::http::StatusCode, Json<ApiError>)>
{
    use crate::api::extractors::api_err;
    validate_device_id(&device_id).map_err(api_err)?;
    crate::api::extractors::require_connected(&state, &device_id).await?;
    let plugin = crate::plugins::Plugin::name(&*state.plugins.remotecommands);
    crate::api::extractors::require_plugin(&state, plugin, &device_id)?;
    if !state.plugins.remotecommands.can_add_command(&device_id) {
        return Err(api_err(crate::utils::errors::Error::InvalidRequest(
            "The device does not let its commands be changed from here".to_string(),
        )));
    }
    // kdeconnect-kde remotecommandsplugin.cpp:60-64.
    let packet = Packet::new(
        "kdeconnect.runcommand.request".to_string(),
        serde_json::json!({ "setup": true }),
    );
    let sent = state.connection_manager.send_packet(&device_id, &packet);
    sent.await.map_err(api_err)?;
    Ok(Json(ApiResponse::ok(RemoteCommandsEditResponse {
        status: "asked",
    })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
    use crate::plugins::plugin::Plugin;

    #[tokio::test]
    async fn the_editor_is_asked_for_where_there_is_one() {
        let (state, _dir) = test_state();
        let (peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let device = || Path(PEER_ID.to_string());
        let edit = || edit_remotecommands(State(state.clone()), device());
        assert!(edit().await.is_err());
        let list = serde_json::json!({ "commandList": "{}", "canAddCommand": true });
        let list = Packet::new("kdeconnect.runcommand".to_string(), list);
        let plugin = &state.plugins.remotecommands;
        plugin.handle_packet(PEER_ID, list).await.unwrap();
        let _ = edit().await.unwrap();
        let us = OUR_ID.to_string();
        let asked = tokio::time::timeout(std::time::Duration::from_secs(30), peer.recv_packet(&us));
        let asked = asked.await.unwrap().unwrap();
        assert_eq!(asked.packet_type, "kdeconnect.runcommand.request");
        assert_eq!(asked.body, serde_json::json!({ "setup": true }));
        let switches = &state.plugin_switches;
        switches
            .set(PEER_ID, "remotecommands", false)
            .await
            .unwrap();
        plugin.on_disconnected(PEER_ID).await;
        let (status, _) = edit().await.err().unwrap();
        assert_eq!(status, axum::http::StatusCode::CONFLICT);
        server.abort();
    }

    /// A device that is away has its commands; one nobody knows has none.
    #[tokio::test]
    async fn the_list_is_there_while_the_device_is_away() {
        use crate::device::types::{Device, DeviceType};
        let (state, _dir) = test_state();
        let get = || get_remotecommands(State(state.clone()), Path(PEER_ID.to_string()));
        assert!(get().await.is_err());
        let device = Device::new(
            PEER_ID.to_string(),
            "Laptop".to_string(),
            DeviceType::Laptop,
            8,
        );
        state.registry.add(device).await.unwrap();
        let list =
            serde_json::json!({ "commandList": r#"{"a":{"name":"Sleep","command":"zzz"}}"# });
        let list = Packet::new("kdeconnect.runcommand".to_string(), list);
        let plugin = &state.plugins.remotecommands;
        plugin.handle_packet(PEER_ID, list).await.unwrap();
        plugin.on_disconnected(PEER_ID).await;
        let shown = get().await.unwrap().0.data;
        assert_eq!(
            serde_json::to_value(shown).unwrap()["commands"]["a"]["name"],
            "Sleep"
        );
    }
}
