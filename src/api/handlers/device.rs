//! Device API handlers
//!
//! Single Responsibility: Handle device lifecycle operations.

use axum::extract::{Path, State};
use axum::Json;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::ApiJson;
use crate::api::extractors::{api_err, validate_device_id};
use crate::api::types::*;
use crate::app::AppState;
use crate::device::types::{Device, DeviceState};
use crate::services::pairing::Paired;
use crate::utils::errors::Error;

async fn reconcile_rendered_connection_state(state: &AppState, device: &mut Device) {
    let live_connected = state.connection_manager.is_connected(&device.id).await;
    let rendered_state = if live_connected {
        DeviceState::Connected
    } else if device.state == DeviceState::Connected {
        DeviceState::Disconnected
    } else {
        device.state
    };

    if rendered_state != device.state {
        tracing::debug!(
            device_id = %device.id,
            registry_state = ?device.state,
            live_connected,
            rendered_state = ?rendered_state,
            event = "device_render_state_reconciled",
            "Rendering live connection state over stale registry state"
        );
        device.state = rendered_state;
    }
}

/// Build the `DeviceListResponse` shape that `/api/v1/devices` returns
/// in its `data` envelope — same overlay the SSE snapshot frame ships —
/// so the two paths cannot drift. Page + limit are taken from the
/// caller; SSE passes page 1 + `usize::MAX` to get the whole list in
/// one frame.
///
/// Pulled out of `list_devices` for the SSE handler to reuse (audit
/// 2026-09-06 item 5: snapshot on connect). Without it the snapshot
/// would reimplement the overlay loop and the two would drift the
/// first time someone added a new overlay field.
pub(crate) async fn render_device_list(
    state: &AppState,
    page: usize,
    limit: usize,
) -> DeviceListResponse {
    let devices = state.registry.list().await;
    let total = devices.len();
    // The registry can shrink between a client's page requests — an
    // out-of-range page must return empty, not panic the slice. Saturating
    // mul: page/limit are user-controlled, ordinary mul can overflow.
    let start = page.saturating_sub(1).saturating_mul(limit).min(total);
    let end = start.saturating_add(limit).min(total);
    let mut page_devices: Vec<DeviceSummary> = Vec::with_capacity(end - start);
    for device in &devices[start..end] {
        // The pairing store owns paired_at (same overlay as get_device);
        // without it the list forces N+1 detail fetches on every client.
        let mut device = device.clone();
        reconcile_rendered_connection_state(state, &mut device).await;
        device.reconcile_paired_at(state.pairing_handler.paired_since(&device.id).await);
        device.set_pair_state(
            state
                .pairing_handler
                .pair_state(&device.id)
                .await
                .as_api_str()
                .to_string(),
        );
        if let Ok(Some(key)) = state.pairing_handler.get_verification_key(&device.id).await {
            device.set_verification_key(key);
        }
        device.pairing_failure = state.pairing_handler.failure(&device.id);
        page_devices.push(DeviceSummary::from(&device));
    }

    DeviceListResponse {
        devices: page_devices,
        total,
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/devices",
    tag = "devices",
    params(Pagination),
    responses(
        (status = 200, description = "List all known devices", body = ApiResponse<DeviceListResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn list_devices(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<ApiResponse<DeviceListResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    let pagination = Pagination::from_query(&params);
    let page = pagination.page();
    let limit = pagination.limit();

    let response = render_device_list(&state, page, limit).await;
    Ok(Json(ApiResponse::ok(response)))
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}",
    tag = "devices",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Device details", body = ApiResponse<Device>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<crate::device::Device>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    let mut device = state.registry.get(&device_id).await.map_err(api_err)?;

    if let Ok(Some(key)) = state.pairing_handler.get_verification_key(&device_id).await {
        device.set_verification_key(key);
    }

    device.pairing_failure = state.pairing_handler.failure(&device_id);
    device.set_pair_state(
        state
            .pairing_handler
            .pair_state(&device_id)
            .await
            .as_api_str()
            .to_string(),
    );

    // The pairing store owns paired_at; the record's own copy could not
    // self-correct because a reconnecting paired device never re-enters the
    // Paired lifecycle state. Same overlay shape as the verification key above.
    device.reconcile_paired_at(state.pairing_handler.paired_since(&device_id).await);
    reconcile_rendered_connection_state(&state, &mut device).await;

    Ok(Json(ApiResponse::ok(device)))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/pair",
    tag = "pairing",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Pairing initiated", body = ApiResponse<PairResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "Pairing refused: no peer certificate presented", body = ApiError),
        (status = 503, description = "Pairing timeout", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn pair_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<PairResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known(&state, &device_id).await?;

    // Run apart from the request, and wait for it, as in `delete_device`: cut
    // off after the yes is sent, the phone would be paired and we would not.
    let id = device_id.clone();
    let paired =
        tokio::spawn(async move { crate::services::pairing::accept_or_ask(&state, &id).await })
            .await
            .map_err(|e| stopped_partway(&device_id, &e))?
            .map_err(api_err)?;
    Ok(Json(ApiResponse::ok(PairResponse {
        device_id,
        status: match paired {
            Paired::Now => "paired",
            Paired::Asked => "pairing_initiated",
        },
    })))
}

/// A device that is on record, or linked just now.
async fn require_known(
    state: &AppState,
    device_id: &String,
) -> Result<(), (axum::http::StatusCode, Json<ApiError>)> {
    if state.connection_manager.is_connected(device_id).await {
        return Ok(());
    }
    let known = state.registry.get(device_id).await;
    known.map(drop).map_err(api_err)
}

fn stopped_partway(
    device_id: &str,
    error: &tokio::task::JoinError,
) -> (axum::http::StatusCode, Json<ApiError>) {
    tracing::error!(
        device_id = %device_id,
        error = %error,
        event = "pair_device_task_failed",
        "The pairing stopped partway"
    );
    api_err(Error::Internal("the pairing stopped partway".into()))
}

/// What secures the connection with a paired device, to compare with what
/// the device shows.
#[derive(Debug, Serialize, ToSchema)]
pub struct EncryptionInfo {
    /// The key both sides showed when they paired. Absent for a device
    /// paired before rust-connect kept it, or over protocol 7.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_key: Option<String>,
    /// SHA-256 of this computer's certificate.
    pub own_fingerprint: String,
    /// SHA-256 of the device's certificate.
    pub device_fingerprint: String,
    pub protocol_version: u32,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/encryption",
    tag = "pairing",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The key and certificate fingerprints of a paired device", body = ApiResponse<EncryptionInfo>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "Device not paired", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_encryption(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<EncryptionInfo>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    let device = state.registry.get(&device_id).await.map_err(api_err)?;
    if !state.pairing_handler.is_paired(&device_id).await {
        return Err(api_err(Error::DeviceNotPaired(device_id)));
    }
    let certificates = &state.cert_manager;
    Ok(Json(ApiResponse::ok(EncryptionInfo {
        verification_key: certificates.pairing_key(&device_id),
        own_fingerprint: certificates.own_fingerprint().map_err(api_err)?,
        device_fingerprint: certificates
            .load_peer_fingerprint(&device_id)
            // The device is there; its certificate should be too.
            .map_err(|e| api_err(Error::Internal(e.to_string())))?,
        protocol_version: device.protocol_version,
    })))
}

#[utoipa::path(
    delete,
    path = "/api/v1/devices/{device_id}/pair",
    tag = "pairing",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "The device's pairing request was rejected, or ours taken back", body = ApiResponse<PairResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "No pairing request is waiting", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn cancel_pairing(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<PairResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_known(&state, &device_id).await?;
    let id = device_id.clone();
    // Apart from the request, as in `pair_device`.
    tokio::spawn(async move { crate::services::pairing::end(&state, &id).await })
        .await
        .map_err(|e| stopped_partway(&device_id, &e))?
        .map_err(api_err)?;
    Ok(Json(ApiResponse::ok(PairResponse {
        device_id,
        status: "cancelled",
    })))
}

#[utoipa::path(
    delete,
    path = "/api/v1/devices/{device_id}/unpair",
    tag = "pairing",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Device unpaired", body = ApiResponse<PairResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "Device is not paired (DEVICE_NOT_PAIRED)", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn unpair_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<PairResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    crate::services::device_removal::notify_peer_unpair(&state, &device_id).await;
    // The same no ends a request that was waiting.
    if state.pairing_handler.has_pending_request(&device_id).await {
        let _ = state.pairing_handler.reject_pairing(&device_id).await;
    }

    // Generation-scoped forced teardown (audit §C). The
    // registry-level guard stands down `notify_disconnected` while a
    // live generation exists for the device; unpair must NEVER skip the
    // trust-boundary teardown, so mirror `delete_device`'s pattern —
    // disconnect owns the slot, the guard then passes, plugins drop
    // what the device sent while trusted.
    if state.connection_manager.is_connected(&device_id).await {
        let generation = state.connection_manager.get_generation(&device_id).await;
        if let Some(gen) = generation {
            let _ = state.connection_manager.disconnect(&device_id, gen).await;
        }
    }

    // Unpair tears down the trust relationship; any SFTP credentials
    // and mount belong to the previous pairing. Drop them on the way
    // out so a fresh pairing starts clean.
    state.plugins.sftp.cleanup_device(&device_id).await;
    // B4 (2026-09-02 audit): every plugin drops what the device sent while
    // trusted (notification history and icons, lock state, …).
    state.plugin_registry.notify_disconnected(&device_id).await;

    // Idempotent: a peer-initiated `pair=false` may already have cleared
    // our local pair state by the time the harness's DELETE arrives — the
    // desired outcome (the device is unpaired) is already achieved, so
    // 200 is the honest response rather than 500. M2 surface (vk #991):
    // the test calls `kde_unpair` first; the rust side's pair_rejected_
    // unpair code path drops state before the harness's own DELETE
    // roundtrips, and the previous 500 broke the M2 dance.
    //
    // An unpair whose certificate cleanup failed leaves the device
    // unpaired in memory but its pin on disk, and only a further unpair
    // can finish that cleanup, so it runs for leftover files too.
    let has_work = state.pairing_handler.is_paired(&device_id).await
        || state.pairing_handler.has_leftover_certificates(&device_id);
    // The device's plugin switches stay, as in KDE Connect: paired again,
    // it comes back with the plugins it had. Removing the device drops them.
    if has_work {
        match state.pairing_handler.unpair(&device_id).await {
            Ok(()) => {}
            Err(Error::DeviceNotPaired(_)) => {}
            Err(e) => return Err(api_err(e)),
        }
    }

    Ok(Json(ApiResponse::ok(PairResponse {
        device_id,
        status: "unpaired",
    })))
}

/// Acknowledgement for `POST /api/v1/ping`. Distinct from the shared
/// `SentResponse` so the spec names the surface — `data: { device_id, sent }`.
#[derive(Debug, Serialize, ToSchema)]
pub struct PingSentResponse {
    pub device_id: String,
    pub sent: bool,
}

#[utoipa::path(
    post,
    path = "/api/v1/ping",
    tag = "devices",
    request_body = SendPingRequest,
    responses(
        (status = 200, description = "Ping sent to device", body = ApiResponse<PingSentResponse>),
        (status = 400, description = "Invalid device ID, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
        (status = 503, description = "Connection error", body = ApiError),
        (status = 500, description = "Internal error", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn send_ping(
    State(state): State<Arc<AppState>>,
    ApiJson(body): ApiJson<SendPingRequest>,
) -> Result<Json<ApiResponse<PingSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&body.device_id).map_err(api_err)?;

    crate::api::extractors::require_connected(&state, &body.device_id).await?;

    let mut packet = crate::protocol::types::Packet::ping();
    if let Some(message) = body.message.filter(|message| !message.is_empty()) {
        packet.body["message"] = serde_json::json!(message);
    }
    state
        .connection_manager
        .send_packet(&body.device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(PingSentResponse {
        device_id: body.device_id,
        sent: true,
    })))
}

/// Acknowledgement for `DELETE /api/v1/devices/{device_id}`.
#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceRemovedResponse {
    pub device_id: String,
    pub removed: bool,
}

#[utoipa::path(
    delete,
    path = "/api/v1/devices/{device_id}",
    tag = "devices",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Device removed", body = ApiResponse<DeviceRemovedResponse>),
        (status = 400, description = "Invalid device ID", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 500, description = "Internal error: the removal stopped partway", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn delete_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<DeviceRemovedResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    // Run apart from the request, and wait for it: a client that hangs up
    // drops this handler, and a removal cut off between the device record
    // and its plugin switches would leave the switches for a device seen
    // again later.
    let task_state = Arc::clone(&state);
    let id = device_id.clone();
    tokio::spawn(
        async move { crate::services::device_removal::remove_device(&task_state, &id).await },
    )
    .await
    .map_err(|e| {
        tracing::error!(
            device_id = %device_id,
            error = %e,
            event = "delete_device_task_failed",
            "The device removal stopped partway"
        );
        api_err(Error::Internal("the device removal stopped partway".into()))
    })?
    .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(DeviceRemovedResponse {
        device_id,
        removed: true,
    })))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ConnectDeviceRequest {
    /// `host:port` of the device's TCP listener (kdeconnect-android
    /// opens 1716 on the desktop-visible address).
    pub address: String,
}

/// Acknowledgement for `POST /api/v1/devices/{device_id}/connect`. The
/// returned `device_id` is what the device itself says. Another device at
/// that address hangs up, as the connection is not for it.
#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceConnectedResponse {
    pub device_id: String,
    pub connected: bool,
    pub generation: u64,
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/connect",
    tag = "devices",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    request_body = ConnectDeviceRequest,
    responses(
        (status = 200, description = "Connection established", body = ApiResponse<DeviceConnectedResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn connect_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    // Raw value, not `Json<ConnectDeviceRequest>`: axum's extractor answers
    // a malformed body with a bare 422 outside the envelope. The struct
    // documents the body in the spec; the handler validates it and answers
    // a 400 in the envelope, as it always has.
    ApiJson(body): ApiJson<serde_json::Value>,
) -> Result<Json<ApiResponse<DeviceConnectedResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    if state.connection_manager.is_connected(&device_id).await {
        return Err(api_err(Error::InvalidRequest(
            "Device is already connected".to_string(),
        )));
    }

    let address = match body.get("address") {
        Some(serde_json::Value::String(s)) => s.as_str(),
        None => {
            return Err(api_err(Error::InvalidRequest(
                "address field required".to_string(),
            )))
        }
        Some(_) => {
            return Err(api_err(Error::InvalidRequest(
                "address field must be a string".to_string(),
            )))
        }
    };

    let addr: std::net::SocketAddr = address.parse().map_err(|_| {
        api_err(Error::InvalidRequest(format!(
            "Invalid address: {}",
            address
        )))
    })?;

    let its_version = match state.registry.get(&device_id).await {
        Ok(known) => known.protocol_version,
        Err(_) => crate::protocol::types::PROTOCOL_VERSION,
    };
    let identity = state
        .connection_manager
        .get_identity()
        .ok_or_else(|| api_err(Error::Internal("No device identity configured".to_string())))?
        .addressed_to(&device_id, its_version);

    // It may answer by connecting here itself.
    let asked = &state.connection_manager.asked;
    asked.remember_if(addr.ip(), || true);
    let (connected_id, generation) =
        crate::services::connection_orchestrator::connect_and_spawn_loop(state, identity, addr)
            .await
            .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(DeviceConnectedResponse {
        device_id: connected_id,
        connected: true,
        generation,
    })))
}

/// Acknowledgement for `POST /api/v1/devices/{device_id}/disconnect`.
#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceDisconnectedResponse {
    pub device_id: String,
    pub disconnected: bool,
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/disconnect",
    tag = "devices",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Device disconnected", body = ApiResponse<DeviceDisconnectedResponse>),
        (status = 400, description = "Invalid device ID, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn disconnect_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<DeviceDisconnectedResponse>>, (axum::http::StatusCode, Json<ApiError>)>
{
    validate_device_id(&device_id).map_err(api_err)?;

    crate::api::extractors::require_connected(&state, &device_id).await?;

    let generation = state.connection_manager.get_generation(&device_id).await;

    if let Some(gen) = generation {
        // Teardown only when the disconnect actually owned the link: a
        // same-cert redial between get_generation and disconnect makes it
        // return false, and the live replacement owns lifecycle/plugin
        // state (same ownership gate as run_packet_loop's exit arms).
        if let Ok(true) = state.connection_manager.disconnect(&device_id, gen).await {
            state
                .lifecycle
                .try_transition(&device_id, DeviceState::Disconnected)
                .await;
            state.plugin_registry.notify_disconnected(&device_id).await;
        }
    }

    Ok(Json(ApiResponse::ok(DeviceDisconnectedResponse {
        device_id,
        disconnected: true,
    })))
}

/// Body for `GET /api/v1/devices/{device_id}/state`. A successful
/// response always carries both `state` and `state_since`; an unknown
/// device is a 404, like every other device endpoint. The fields stay
/// `Option` in the schema so existing clients that accept `null` keep
/// working.
#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceStateResponse {
    pub device_id: String,
    /// Never `null` on a 200 (see the struct doc).
    pub state: Option<String>,
    pub state_since: Option<Timestamp>,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/state",
    tag = "devices",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Device state", body = ApiResponse<DeviceStateResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_state(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<DeviceStateResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    // An unknown device must answer like every other device endpoint
    // answers for one: 404. Swallowing the not-found error into `null`
    // made "no such device" indistinguishable from "no state recorded".
    let (device_state, state_since) = state
        .lifecycle
        .get_state_with_since(&device_id)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(DeviceStateResponse {
        device_id,
        state: Some(format!("{:?}", device_state)),
        state_since: Some(state_since),
    })))
}

/// One connected device. The `generation` is the same monotonic counter
/// that `disconnect` carries: a redial bumps it, so the pair
/// `(device_id, generation)` names the specific link the daemon has
/// open right now.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectedDeviceEntry {
    pub device_id: String,
    /// `null` when the link vanished between the id listing and the
    /// generation lookup; the legacy literal emitted the key either way.
    pub generation: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectedDevicesResponse {
    pub connected_devices: Vec<ConnectedDeviceEntry>,
    pub count: usize,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/connected",
    tag = "devices",
    responses(
        (status = 200, description = "List of connected devices", body = ApiResponse<ConnectedDevicesResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn list_connected_devices(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<ConnectedDevicesResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    let device_ids = state.connection_manager.connected_device_ids().await;
    let mut devices = Vec::with_capacity(device_ids.len());
    for id in device_ids {
        let generation = state.connection_manager.get_generation(&id).await;
        devices.push(ConnectedDeviceEntry {
            device_id: id,
            generation,
        });
    }
    let count = devices.len();
    Ok(Json(ApiResponse::ok(ConnectedDevicesResponse {
        connected_devices: devices,
        count,
    })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn test_ping_sent_response_matches_legacy_shape() {
        let resp = PingSentResponse {
            device_id: "phone-1".to_string(),
            sent: true,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "sent": true,
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_device_removed_response_matches_legacy_shape() {
        let resp = DeviceRemovedResponse {
            device_id: "phone-1".to_string(),
            removed: true,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "removed": true,
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_connect_device_request_parses() {
        let body: ConnectDeviceRequest = serde_json::from_str(r#"{"address":"10.0.0.2:1716"}"#)
            .expect("connect request must parse");
        assert_eq!(body.address, "10.0.0.2:1716");
    }

    #[test]
    fn test_device_connected_response_round_trip() {
        let resp = DeviceConnectedResponse {
            device_id: "phone-1".to_string(),
            connected: true,
            generation: 7,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "connected": true,
            "generation": 7,
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_device_disconnected_response_matches_legacy_shape() {
        let resp = DeviceDisconnectedResponse {
            device_id: "phone-1".to_string(),
            disconnected: true,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "disconnected": true,
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_device_state_response_emits_null_state() {
        let resp = DeviceStateResponse {
            device_id: "phone-1".to_string(),
            state: None,
            state_since: None,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "state": null,
            "state_since": null
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_connected_devices_response_matches_legacy_shape() {
        let resp = ConnectedDevicesResponse {
            connected_devices: vec![ConnectedDeviceEntry {
                device_id: "phone-1".to_string(),
                generation: Some(3),
            }],
            count: 1,
        };
        let typed = serde_json::to_value(&resp).expect("typed serialization");
        let legacy = serde_json::json!({
            "connected_devices": [{
                "device_id": "phone-1",
                "generation": 3,
            }],
            "count": 1,
        });
        assert_eq!(typed, legacy);
    }
}
