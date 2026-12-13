//! Web page handlers
//!
//! Single Responsibility: open the web page signed in (see
//! `services::web_page`).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::api::extractors::{api_err, ApiJson};
use crate::api::types::{ApiError, ApiResponse};
use crate::app::AppState;
use crate::utils::errors::Error;

type Answer<T> = Result<Json<ApiResponse<T>>, (StatusCode, Json<ApiError>)>;

#[derive(Debug, Deserialize, ToSchema)]
pub struct PagePlace {
    /// Where in the page, as after the `#` of its address. Empty for its
    /// start.
    #[serde(default)]
    pub place: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PageAddress {
    /// For a browser on this computer, once and within two minutes.
    pub url: String,
}

#[utoipa::path(
    post,
    path = "/api/v1/page",
    tag = "computer",
    request_body = PagePlace,
    responses(
        (status = 200, description = "An address that opens the web page signed in", body = ApiResponse<PageAddress>),
        (status = 400, description = "A place that cannot be in an address", body = ApiError),
        (status = 401, description = "Unauthorized", body = ApiError),
        (status = 404, description = "The web page is turned off", body = ApiError)
    ),
    security(("api_key" = []))
)]
pub async fn get_page_address(
    State(state): State<Arc<AppState>>,
    ApiJson(wanted): ApiJson<PagePlace>,
) -> Answer<PageAddress> {
    let in_address = |c: char| c.is_ascii_graphic() && !"\"<>\\^`{|}#".contains(c);
    if !wanted.place.chars().all(in_address) {
        let why = "that cannot be in an address: percent-encode it";
        return Err(api_err(Error::InvalidRequest(why.to_string())));
    }
    let page = state.page.as_ref().ok_or_else(|| {
        let why = "the web page is turned off (ui_enabled)";
        api_err(Error::NotFound(why.to_string()))
    })?;
    let url = page.address(&wanted.place);
    Ok(Json(ApiResponse::ok(PageAddress { url })))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SignIn {
    pub code: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SignedIn {
    pub api_key: String,
}

#[utoipa::path(
    post,
    path = "/api/v1/page/sign-in",
    tag = "computer",
    request_body = SignIn,
    responses(
        (status = 200, description = "The API key, for the code in the page's address", body = ApiResponse<SignedIn>),
        (status = 401, description = "Not a code that can be used (any more), or not by this user", body = ApiError)
    ),
    security(())
)]
pub async fn sign_in(
    State(state): State<Arc<AppState>>,
    from: Option<Extension<ConnectInfo<SocketAddr>>>,
    ApiJson(given): ApiJson<SignIn>,
) -> Answer<SignedIn> {
    let key = match (&state.page, from) {
        (Some(page), Some(Extension(ConnectInfo(from)))) => page.sign_in(&given.code, from),
        _ => None,
    };
    let key = key.ok_or_else(|| {
        let why = "the code was used already, or is too old";
        api_err(Error::Unauthorized(why.to_string()))
    })?;
    let api_key = key.to_string();
    Ok(Json(ApiResponse::ok(SignedIn { api_key })))
}
