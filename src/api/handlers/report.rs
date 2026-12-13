//! Report handlers
//!
//! Single Responsibility: the detailed log for a report, over the API.

use std::sync::Arc;

use axum::extract::State;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;

use crate::api::extractors::{api_err, ApiJson};
use crate::api::types::{ApiError, ApiResponse};
use crate::app::AppState;
use crate::services::report::{self, Report, ReportChange};

#[utoipa::path(
    get,
    path = "/api/v1/report",
    tag = "computer",
    responses(
        (status = 200, description = "Whether a detailed log is being kept", body = ApiResponse<Report>),
        (status = 401, description = "Unauthorized", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn get_report(State(state): State<Arc<AppState>>) -> Json<ApiResponse<Report>> {
    Json(ApiResponse::ok(report::report(&state)))
}

#[utoipa::path(
    put,
    path = "/api/v1/report",
    tag = "computer",
    request_body = ReportChange,
    responses(
        (status = 200, description = "A new log is started, or the running one ended", body = ApiResponse<Report>),
        (status = 401, description = "Unauthorized", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn change_report(
    State(state): State<Arc<AppState>>,
    ApiJson(change): ApiJson<ReportChange>,
) -> Result<Json<ApiResponse<Report>>, (StatusCode, Json<ApiError>)> {
    let report = report::change(&state, &change).map_err(api_err)?;
    Ok(Json(ApiResponse::ok(report)))
}

#[utoipa::path(
    get,
    path = "/api/v1/report/log",
    tag = "computer",
    responses(
        (status = 200, description = "The log, without the names of this computer, its user and the devices", body = String, content_type = "text/plain"),
        (status = 401, description = "Unauthorized", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn get_report_log(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let headers = [
        (CONTENT_TYPE, "text/plain; charset=utf-8"),
        (
            CONTENT_DISPOSITION,
            "attachment; filename=\"rust-connect-log.txt\"",
        ),
    ];
    (headers, report::log(&state).await)
}
