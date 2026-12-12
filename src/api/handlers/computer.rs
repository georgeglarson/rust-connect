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
