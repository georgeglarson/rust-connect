use axum::extract::{Path, State};
use axum::Json;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::ApiJson;
use crate::api::extractors::{api_err, validate_device_id};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::systemvolume::SinkState;

/// `volume` and `muted` mirror the request body's optional fields: the
/// desktop asked for the volume to be at integer `volume` (`null` means
/// "don't touch volume") and the muted flag to be `muted` (`null` means
/// "don't touch muted"). The targeted sink `name` goes on the wire packet
/// only; the response never carried it.
#[derive(Debug, Serialize, ToSchema)]
pub struct VolumeControlSentResponse {
    pub device_id: String,
    /// Echo of the request; `null` when the caller did not set it, as
    /// the legacy literal emitted. The legacy body carried no `name`.
    pub volume: Option<i64>,
    pub muted: Option<bool>,
    pub sent: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceVolumeResponse {
    pub device_id: String,
    pub outputs: Vec<SinkState>,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/volume",
    tag = "volume",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The outputs of another computer, and how loud each is; phones have none to tell of", body = ApiResponse<DeviceVolumeResponse>),
        (status = 400, description = "Invalid device id", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_volume(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<DeviceVolumeResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    let outputs = state.plugins.systemvolume.get_sinks(&device_id);
    Ok(Json(ApiResponse::ok(DeviceVolumeResponse {
        device_id,
        outputs,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/volume",
    tag = "volume",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    request_body = VolumeControlRequest,
    responses(
        (status = 200, description = "Volume control command sent to device", body = ApiResponse<VolumeControlSentResponse>),
        (status = 400, description = "Invalid request, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn set_volume(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(body): ApiJson<VolumeControlRequest>,
) -> Result<Json<ApiResponse<VolumeControlSentResponse>>, (axum::http::StatusCode, Json<ApiError>)>
{
    validate_device_id(&device_id).map_err(api_err)?;

    crate::api::extractors::require_connected(&state, &device_id).await?;

    let mut packet_body = serde_json::json!({
        "name": body.name
    });

    if let Some(volume) = body.volume {
        packet_body["volume"] = serde_json::json!(volume);
    }

    if let Some(muted) = body.muted {
        packet_body["muted"] = serde_json::json!(muted);
    }

    if let Some(enabled) = body.enabled {
        packet_body["enabled"] = serde_json::json!(enabled);
    }

    let packet = crate::protocol::types::Packet::new(
        "kdeconnect.systemvolume.request".to_string(),
        packet_body,
    );

    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(VolumeControlSentResponse {
        device_id,
        volume: body.volume,
        muted: body.muted,
        sent: true,
    })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[tokio::test]
    async fn another_computers_outputs_are_shown_and_changed() {
        use crate::api::handlers::device_tests::{
            connect_paired_peer, test_state, OUR_ID, PEER_ID,
        };
        use crate::plugins::plugin::Plugin;
        use crate::protocol::types::Packet;

        let (state, _dir) = test_state();
        let (peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let list = serde_json::json!({ "sinkList": [
            { "name": "b", "description": "Speakers", "volume": 5, "maxVolume": 10, "muted": true, "enabled": true },
            { "name": "a" },
        ] });
        let list = Packet::new("kdeconnect.systemvolume".to_string(), list);
        let told = state.plugins.systemvolume.handle_packet(PEER_ID, list);
        told.await.unwrap();
        let shown = get_device_volume(State(state.clone()), Path(PEER_ID.to_string())).await;
        let shown = serde_json::to_value(&shown.unwrap().0.data).unwrap();
        assert_eq!(shown["outputs"][0]["name"], "a");
        assert_eq!(
            shown["outputs"][1],
            serde_json::json!({ "name": "b", "description": "Speakers", "volume": 5, "maxVolume": 10, "muted": true, "enabled": true })
        );
        for change in [
            serde_json::json!({ "name": "a", "volume": 7 }),
            serde_json::json!({ "name": "b", "muted": false }),
            serde_json::json!({ "name": "a", "enabled": true }),
        ] {
            let body = serde_json::from_value(change.clone()).unwrap();
            let device = Path(PEER_ID.to_string());
            let sent = set_volume(State(state.clone()), device, ApiJson(body)).await;
            let _ = sent.unwrap();
            let us = OUR_ID.to_string();
            let asked = peer.recv_packet(&us);
            let asked = tokio::time::timeout(std::time::Duration::from_secs(30), asked);
            let asked = asked.await.unwrap().unwrap();
            assert_eq!(asked.packet_type, "kdeconnect.systemvolume.request");
            assert_eq!(asked.body, change);
        }
        server.abort();
    }

    #[test]
    fn test_volume_control_sent_response_matches_legacy_shape() {
        let response = VolumeControlSentResponse {
            device_id: "phone-1".to_string(),
            volume: Some(50),
            muted: Some(false),
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "volume": 50,
            "muted": false,
            "sent": true
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_volume_control_sent_response_emits_null_for_unset_controls() {
        let response = VolumeControlSentResponse {
            device_id: "phone-1".to_string(),
            volume: Some(50),
            muted: None,
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "volume": 50,
            "muted": null,
            "sent": true
        });
        assert_eq!(typed, legacy);
    }
}
