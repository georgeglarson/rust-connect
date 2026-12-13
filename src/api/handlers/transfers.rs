//! Transfer API handlers
//!
//! Single Responsibility: the files being sent and received, and an end to
//! them.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

use crate::api::extractors::api_err;
use crate::api::types::{ApiError, ApiResponse};
use crate::app::AppState;
use crate::plugins::share::Transfer;
use crate::utils::errors::Error;

#[derive(Debug, Serialize, ToSchema)]
pub struct TransfersResponse {
    /// The oldest first: those that run, and the latest that are over.
    pub transfers: Vec<Transfer>,
}

#[utoipa::path(
    get,
    path = "/api/v1/transfers",
    tag = "share",
    responses(
        (status = 200, description = "Files being sent and received, and the latest that were", body = ApiResponse<TransfersResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn list_transfers(
    State(state): State<Arc<AppState>>,
) -> Json<ApiResponse<TransfersResponse>> {
    let transfers = state.plugins.share.transfers().all();
    Json(ApiResponse::ok(TransfersResponse { transfers }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CancelledTransfer {
    /// Its `id`.
    pub cancelled: u64,
}

#[utoipa::path(
    delete,
    path = "/api/v1/transfers/{id}",
    tag = "share",
    params(("id" = u64, Path, description = "The transfer's `id`")),
    responses(
        (status = 200, description = "It is being cancelled, the files still to come included", body = ApiResponse<CancelledTransfer>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "No such transfer is running", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn cancel_transfer(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<ApiResponse<CancelledTransfer>>, (StatusCode, Json<ApiError>)> {
    if !state.plugins.share.transfers().cancel(id) {
        return Err(api_err(Error::NotFound(format!("running transfer {id}"))));
    }
    Ok(Json(ApiResponse::ok(CancelledTransfer { cancelled: id })))
}
