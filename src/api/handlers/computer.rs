//! This computer handlers
//!
//! Single Responsibility: what this computer is to other devices, and
//! looking for them.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;

use crate::api::extractors::{api_err, ApiJson};
use crate::api::types::{ApiError, ApiResponse};
use crate::app::AppState;
use crate::services::finding::{self, Computer, ComputerChange};
use crate::services::update_check::{self, Checked};
use crate::utils::errors::ErrorCode;

type Answer = Result<Json<ApiResponse<Computer>>, (StatusCode, Json<ApiError>)>;

#[utoipa::path(
    get,
    path = "/api/v1/computer",
    tag = "computer",
    responses(
        (status = 200, description = "This computer's name, whether it can be found, and where else it announces itself", body = ApiResponse<Computer>),
        (status = 401, description = "Unauthorized", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn get_computer(State(state): State<Arc<AppState>>) -> Answer {
    let computer = finding::computer(&state).map_err(api_err)?;
    Ok(Json(ApiResponse::ok(computer)))
}

#[utoipa::path(
    put,
    path = "/api/v1/computer",
    tag = "computer",
    request_body = ComputerChange,
    responses(
        (status = 200, description = "Changed, saved and announced", body = ApiResponse<Computer>),
        (status = 400, description = "A name or an address that cannot be one", body = ApiError),
        (status = 401, description = "Unauthorized", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn change_computer(
    State(state): State<Arc<AppState>>,
    ApiJson(change): ApiJson<ComputerChange>,
) -> Answer {
    let computer = finding::change(&state, change).await.map_err(api_err)?;
    Ok(Json(ApiResponse::ok(computer)))
}

#[utoipa::path(
    post,
    path = "/api/v1/search",
    tag = "computer",
    responses(
        (status = 200, description = "This computer announced itself; devices that hear it connect within seconds", body = ApiResponse<Computer>),
        (status = 401, description = "Unauthorized", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn search(State(state): State<Arc<AppState>>) -> Answer {
    let computer = finding::computer(&state).map_err(api_err)?;
    tokio::spawn(async move { finding::announce(&state).await });
    Ok(Json(ApiResponse::ok(computer)))
}

#[utoipa::path(
    post,
    path = "/api/v1/computer/found",
    tag = "computer",
    responses(
        (status = 200, description = "It stops ringing for the device that looks for it, if it does", body = ApiResponse<Computer>),
        (status = 401, description = "Unauthorized", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn computer_found(State(state): State<Arc<AppState>>) -> Answer {
    state.plugins.findthisdevice.stop();
    let computer = finding::computer(&state).map_err(api_err)?;
    Ok(Json(ApiResponse::ok(computer)))
}

#[utoipa::path(
    post,
    path = "/api/v1/computer/check-for-updates",
    tag = "computer",
    responses(
        (status = 200, description = "Asked GitHub just now, also when the hourly check is turned off. `update` is the newer version there is, or null when this is the latest. Nothing is downloaded or installed", body = ApiResponse<Checked>),
        (status = 401, description = "Unauthorized", body = ApiError),
        (status = 503, description = "GitHub did not say what the latest version is", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn check_for_updates(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<Checked>>, (StatusCode, Json<ApiError>)> {
    let checked = update_check::check_now(&state).await;
    let checked = checked.map_err(|why| {
        let error = ApiError::new(ErrorCode::ServiceUnavailable, why.to_string());
        (StatusCode::SERVICE_UNAVAILABLE, Json(error))
    })?;
    Ok(Json(ApiResponse::ok(checked)))
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ChosenFolder {
    pub folder: Option<String>,
}

#[utoipa::path(
    post,
    path = "/api/v1/computer/choose-folder",
    tag = "computer",
    responses(
        (status = 200, description = "The folder chosen in a dialog on this computer's screen, or null when it was closed; answers once it was", body = ApiResponse<ChosenFolder>),
        (status = 400, description = "The folder's name is not UTF-8", body = ApiError),
        (status = 401, description = "Unauthorized", body = ApiError),
        (status = 503, description = "The desktop has no such dialog", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn choose_folder() -> Result<Json<ApiResponse<ChosenFolder>>, (StatusCode, Json<ApiError>)>
{
    let folder = crate::services::folder_chooser::choose_folder().await;
    let folder = folder.map_err(api_err)?.map(|folder| {
        // A path that is not UTF-8 could not be set either.
        folder.into_os_string().into_string().map_err(|_| {
            let error = "the folder's name is not UTF-8".to_string();
            api_err(crate::Error::InvalidRequest(error))
        })
    });
    let folder = folder.transpose()?;
    Ok(Json(ApiResponse::ok(ChosenFolder { folder })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::config::settings::AppSettings;
    use crate::plugins::findthisdevice::{FindThisDevicePlugin, RingBackend};
    use crate::plugins::plugin::Plugin;
    use crate::protocol::types::Packet;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    const DEVICE: &str = "device1";
    const API_KEY: &str = "test-api-key";

    /// Rings until it is told to stop.
    struct Rings;

    #[async_trait::async_trait]
    impl RingBackend for Rings {
        async fn ring(
            &self,
            _: Option<&std::path::Path>,
            _: bool,
            stop: &CancellationToken,
        ) -> bool {
            stop.cancelled().await;
            true
        }
    }

    /// Asking for the computer to be found ends the ring it began.
    #[tokio::test]
    async fn the_found_route_ends_the_ring() {
        let temp = tempfile::TempDir::new().unwrap();
        let settings = AppSettings::new_with_data_dir(temp.path().to_path_buf())
            .with_api_keys(vec![API_KEY.to_string()]);
        let mut state = Arc::new(AppState::new_without_input(settings).unwrap());
        state
            .connection_manager
            .set_device_identity("us-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Us");
        let plugin = Arc::new(FindThisDevicePlugin::new().with_backend(Arc::new(Rings)));
        Arc::get_mut(&mut state).unwrap().plugins.findthisdevice = plugin.clone();
        let app = crate::api::build_router(state);

        let asked = Packet::new(
            "kdeconnect.findmyphone.request".to_string(),
            serde_json::json!({}),
        );
        plugin.handle_packet(DEVICE, asked).await.unwrap();
        assert_eq!(plugin.ringing_for().as_deref(), Some(DEVICE));

        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/computer/found")
            .header("X-API-Key", API_KEY)
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(plugin.ringing_for(), None);
    }
}
