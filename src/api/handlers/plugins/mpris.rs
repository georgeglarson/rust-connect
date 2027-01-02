use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::Json;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::ApiJson;
use crate::api::extractors::{api_err, require_connected, validate_device_id};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::mpris::{LocalPlayerState, MprisInfo, PlayerCommand};
use crate::utils::errors::Error;

/// GET /devices/{id}/mpris — phone-as-player-host snapshot list.
#[derive(Debug, Serialize, ToSchema)]
pub struct MprisPlayersResponse {
    pub device_id: String,
    pub players: Vec<MprisInfo>,
    /// The player that plays, or was the last to since the device connected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_played: Option<String>,
}

/// GET /mpris/local-players — control-role snapshot list (no device_id:
/// the local session is the host).
#[derive(Debug, Serialize, ToSchema)]
pub struct MprisLocalPlayersResponse {
    pub players: Vec<LocalPlayerState>,
}

/// POST /devices/{id}/mpris/{player}/action — echoes back the action
/// the desktop asked the phone to perform, if it did, so the caller can log
/// the {device_id, player, action} tuple against the side effect.
#[derive(Debug, Serialize, ToSchema)]
pub struct MprisActionResponse {
    pub device_id: String,
    pub player: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    pub sent: bool,
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/mpris",
    tag = "mpris",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Get MPRIS players from device", body = ApiResponse<MprisPlayersResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_mpris(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<MprisPlayersResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    let players = state.plugins.mpris.get_players(&device_id);
    let last_played = state.plugins.mpris.last_played(&device_id);
    Ok(Json(ApiResponse::ok(MprisPlayersResponse {
        device_id,
        players,
        last_played,
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/mpris/local-players",
    tag = "mpris",
    responses(
        (status = 200, description = "Get local (control-role) MPRIS players on this machine", body = ApiResponse<MprisLocalPlayersResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_local_players(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<MprisLocalPlayersResponse>>, (axum::http::StatusCode, Json<ApiError>)>
{
    // Control role: this machine's own players as tracked from the session
    // D-Bus (empty when no session backend is enabled).
    let players = state.plugins.mpris.local_players();
    Ok(Json(ApiResponse::ok(MprisLocalPlayersResponse { players })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/mpris/request",
    tag = "mpris",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "MPRIS request sent", body = ApiResponse<SentResponse>),
        (status = 400, description = "Device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn request_mpris(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<SentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_connected(&state, &device_id).await?;

    let packet = crate::protocol::types::Packet::new(
        "kdeconnect.mpris.request".to_string(),
        serde_json::json!({ "requestPlayerList": true }),
    );
    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(SentResponse {
        device_id,
        sent: true,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/mpris/{player}/action",
    tag = "mpris",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("player" = String, Path, description = "MPRIS player name")
    ),
    request_body = PlayerCommand,
    responses(
        (status = 200, description = "MPRIS action sent", body = ApiResponse<MprisActionResponse>),
        (status = 400, description = "Invalid request, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn mpris_action(
    State(state): State<Arc<AppState>>,
    axum::extract::Path((device_id, player)): axum::extract::Path<(String, String)>,
    ApiJson(command): ApiJson<PlayerCommand>,
) -> Result<Json<ApiResponse<MprisActionResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    require_connected(&state, &device_id).await?;

    let mpris = &state.plugins.mpris;
    mpris
        .command(&device_id, &player, &command)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(MprisActionResponse {
        device_id,
        player,
        action: command.action,
        sent: true,
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/mpris/{player}/album-art",
    tag = "mpris",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("player" = String, Path, description = "MPRIS player name")
    ),
    responses(
        (status = 200, description = "The picture of what plays: JPEG, PNG, GIF or WebP", body = Vec<u8>, content_type = "image/jpeg"),
        (status = 400, description = "Invalid device id", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "No such player, or no picture of what it plays has come yet", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_album_art(
    State(state): State<Arc<AppState>>,
    Path((device_id, player)): Path<(String, String)>,
) -> Result<axum::response::Response, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    let missing = || api_err(Error::not_found("album art", Some(player.clone())));
    let file = state.plugins.mpris.album_art(&device_id, &player);
    let file = file.ok_or_else(missing)?;
    let kind = match file.extension().and_then(|kind| kind.to_str()) {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/jpeg",
    };
    // It may have made room for another since.
    let picture = tokio::fs::read(&file).await.map_err(|_| missing())?;
    Ok(([(axum::http::header::CONTENT_TYPE, kind)], picture).into_response())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::config::settings::AppSettings;

    #[tokio::test]
    async fn test_get_local_players_without_session_backend_is_empty() {
        // AppState::new never enables the session D-Bus backend (the
        // production-only gate), so the control-role list degrades to
        // empty — the endpoint must still answer 200.
        let temp_dir = tempfile::tempdir().expect("Value expected to be present");
        let settings = AppSettings::new().with_data_dir(temp_dir.path().to_path_buf());
        let state = Arc::new(AppState::new(settings).expect("Value expected to be present"));

        let result = get_local_players(State(state)).await;
        let Json(response) = result.expect("local-players must answer even without a backend");
        let body = serde_json::to_value(&response).expect("Value expected to be present");
        let players = body
            .pointer("/data/players")
            .and_then(|v| v.as_array())
            .expect("players array must be present");
        assert!(players.is_empty());
    }

    #[tokio::test]
    async fn the_player_last_heard_is_told() {
        use crate::api::handlers::device_tests::{test_state, PEER_ID};
        use crate::plugins::plugin::Plugin;
        use crate::protocol::types::Packet;

        let (state, _dir) = test_state();
        for (player, is_playing) in [("Google", false), ("Music", true), ("Music", false)] {
            let body = serde_json::json!({ "player": player, "isPlaying": is_playing });
            let packet = Packet::new("kdeconnect.mpris".to_string(), body);
            let mpris = &state.plugins.mpris;
            mpris.handle_packet(PEER_ID, packet).await.expect("taken");
        }
        let told = get_device_mpris(State(state), Path(PEER_ID.to_string())).await;
        let told = serde_json::to_value(&told.expect("answers").0).expect("json");
        assert_eq!(told["data"]["last_played"], "Music");
    }

    #[tokio::test]
    async fn the_picture_of_what_plays_is_fetched_and_shown() {
        use crate::api::handlers::device_tests::{
            connect_paired_peer, test_state, OUR_ID, PEER_ID,
        };
        use crate::plugins::plugin::Plugin;
        use crate::protocol::payload_transfer::PayloadTransfer;
        use crate::protocol::types::{Packet, PayloadSize};

        let (state, _dir) = test_state();
        let (peer, server, _peer_dir) = connect_paired_peer(&state).await;
        let files = tempfile::tempdir().unwrap();
        let says = |body| {
            let packet = Packet::new("kdeconnect.mpris".to_string(), body);
            state.plugins.mpris.handle_packet(PEER_ID, packet)
        };
        let shown = || {
            let which = (PEER_ID.to_string(), "Music".to_string());
            get_album_art(State(state.clone()), Path(which))
        };
        let offer = |url: &'static str, bytes: Vec<u8>, size| {
            let (peer, file) = (peer.clone(), files.path().join(url));
            let mpris = &state.plugins.mpris;
            async move {
                std::fs::write(&file, &bytes).unwrap();
                let transfer = PayloadTransfer::new(peer.cert_manager.clone(), OUR_ID.to_string());
                let here = "127.0.0.1".parse().unwrap();
                let (info, sending) = transfer
                    .with_own_address(Some(here))
                    .send_file(&file)
                    .await
                    .unwrap();
                let body = serde_json::json!({ "player": "Music", "transferringAlbumArt": true, "albumArtUrl": url });
                let mut packet = Packet::new("kdeconnect.mpris".to_string(), body);
                packet.payload_size = Some(PayloadSize::Known(size));
                packet.payload_transfer_info = Some(serde_json::to_value(info).unwrap());
                mpris.handle_packet(PEER_ID, packet).await.unwrap();
                // In a list, so that nobody takes it for this future's end.
                [sending]
            }
        };
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let all = png.len() as u64;
        let song = |url: &str| serde_json::json!({ "player": "Music", "title": "Song", "albumArtUrl": url });

        // Neither what was not asked for, nor what is no picture, nor what
        // is too big for one.
        let mut unused = Vec::from(offer("unasked", png.clone(), all).await);
        for (url, bytes, size) in [
            ("text", b"<svg onload='x()'/>".to_vec(), 19),
            ("big", png.clone(), 5 * 1024 * 1024 + 1),
        ] {
            says(song(url)).await.unwrap();
            unused.extend(offer(url, bytes, size).await);
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        for url in ["unasked", "text", "big"] {
            says(song(url)).await.unwrap();
            let (status, _) = shown().await.expect_err("no picture");
            assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{url}");
        }

        says(song("art")).await.unwrap();
        let mut heard = state.plugin_events.subscribe();
        let [sending] = offer("art", png.clone(), all).await;
        sending.await.unwrap().unwrap();
        // Told once it is here.
        let told = tokio::time::timeout(std::time::Duration::from_secs(30), heard.recv());
        let told = told.await.unwrap().unwrap();
        let crate::plugins::events::PluginEvent::MprisUpdate { info, .. } = told else {
            panic!("{told:?}");
        };
        assert_eq!(info.title.as_deref(), Some("Song"));
        let picture = shown().await.expect("the picture");
        assert_eq!(picture.headers()["content-type"], "image/png");
        let bytes = axum::body::to_bytes(picture.into_body(), usize::MAX).await;
        assert_eq!(bytes.unwrap(), png);
        // Only what is shown is left lying about.
        let folder = state.settings.data_dir.join("album-art").join(PEER_ID);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        state.plugins.mpris.on_disconnected(PEER_ID).await;
        assert!(!folder.exists());
        server.abort();
    }

    #[test]
    fn test_mpris_players_response_matches_legacy_shape() {
        let response = MprisPlayersResponse {
            device_id: "phone-1".to_string(),
            players: Vec::new(),
            last_played: None,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "players": []
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_mpris_local_players_response_matches_legacy_shape() {
        let response = MprisLocalPlayersResponse {
            players: Vec::new(),
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({ "players": [] });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_mpris_action_response_matches_legacy_shape() {
        let response = MprisActionResponse {
            device_id: "phone-1".to_string(),
            player: "spotify".to_string(),
            action: Some("PlayPause".to_string()),
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "player": "spotify",
            "action": "PlayPause",
            "sent": true
        });
        assert_eq!(typed, legacy);
    }
}
