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
    Ok(Json(ApiResponse::ok(Computer {
        // The sound ends a moment after it was told to.
        ringing_for: None,
        ..computer
    })))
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
