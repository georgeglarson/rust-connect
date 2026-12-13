//! API shared utilities
//!
//! Single Responsibility: Provide shared validation and error helpers for API handlers.

use axum::extract::rejection::{BytesRejection, FailedToBufferBody, JsonRejection};
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::Json;
use serde::de::DeserializeOwned;

use crate::api::types::ApiError;
use crate::utils::errors::Error;

/// `axum::Json` with its rejection inside the API envelope.
///
/// A syntactically invalid body, a missing `content-type`, or a body that
/// does not match the request struct used to come back as axum's own bare
/// 415/422 text, outside the `{status, error, metadata}` envelope every
/// other error uses (the same class as the 401/429 bodies fixed in the
/// 2026-09-02 audit, A6). Every JSON request extractor goes through this
/// so a client sees `INVALID_REQUEST` in the envelope whatever went wrong
/// with the body.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    Json<T>: FromRequest<S, Rejection = JsonRejection>,
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<ApiError>);

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(ApiJson(value)),
            // A body over the route's limit is a 413, not a malformed body.
            Err(JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
                FailedToBufferBody::LengthLimitError(e),
            ))) => Err(api_err(Error::PayloadTooLarge(e.body_text()))),
            Err(rejection) => Err(api_err(Error::InvalidRequest(format!(
                "Invalid JSON body: {}",
                rejection.body_text()
            )))),
        }
    }
}

/// [`ApiJson`] for a body that may be left out, and is the default then.
pub struct OptionalApiJson<T>(pub T);

impl<S, T> FromRequest<S> for OptionalApiJson<T>
where
    T: DeserializeOwned + Default,
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<ApiError>);

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        use axum::body::HttpBody;
        if req.body().is_end_stream() {
            return Ok(Self(T::default()));
        }
        ApiJson::<T>::from_request(req, state)
            .await
            .map(|ApiJson(value)| Self(value))
    }
}

/// Validates a device_id string against the Android wire requirements.
///
/// Single source of truth: `crate::protocol::crypto::validate_device_id`
/// (32–38 chars of `[a-zA-Z0-9_-]`, no traversal). The API layer used to
/// accept any 1–128 char string, which let non-wire ids deep into the
/// protocol layer before failing.
pub fn validate_device_id(device_id: &str) -> Result<(), Error> {
    // Pass the error THROUGH. `crypto::validate_device_id` already returns
    // `Error::InvalidRequest`, whose Display is "Invalid API request: {0}", so
    // re-wrapping `e.to_string()` in another `InvalidRequest` applied the
    // prefix twice (audit F-L4: "Invalid API request: Invalid API request:
    // device_id: ...").
    crate::protocol::crypto::validate_device_id(device_id)
}

/// Converts an Error into an axum response tuple.
///
/// The full error (which may embed absolute filesystem paths via
/// `Error::io` / `Error::not_found`) is logged server-side; the client body
/// gets the same message with any absolute-path token redacted, so the
/// host's filesystem layout never leaks to API callers.
pub fn api_err(e: Error) -> (StatusCode, Json<ApiError>) {
    let status = e.code().http_status();
    tracing::warn!(error = %e, code = e.code().as_str(), "API request failed");
    let api_error = ApiError::new(e.code(), sanitize_message(&e.to_string()));
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(api_error),
    )
}

/// 409 `PLUGIN_DISABLED` when the plugin is off for the device. Asked before
/// what the plugin knows of it: that is dropped when the plugin is turned
/// off, and "no such thing" would then hide the reason.
pub fn require_plugin(
    state: &crate::app::AppState,
    plugin: &str,
    device_id: &str,
) -> Result<(), (StatusCode, Json<ApiError>)> {
    if state.connection_manager.plugin_enabled(plugin, device_id) {
        return Ok(());
    }
    Err(api_err(Error::PluginDisabled {
        device_id: device_id.to_string(),
        plugin: plugin.to_string(),
    }))
}

/// Refuse a request that needs the device's link: 404 for a device we do
/// not know, 400 for one that is away.
pub async fn require_connected(
    state: &crate::app::AppState,
    device_id: &String,
) -> Result<(), (StatusCode, Json<ApiError>)> {
    if state.connection_manager.is_connected(device_id).await {
        return Ok(());
    }
    state.registry.get(device_id).await.map_err(api_err)?;
    Err(api_err(Error::InvalidRequest(
        "Device is not connected".to_string(),
    )))
}

/// Redacts whitespace-delimited tokens that look like absolute paths.
fn sanitize_message(message: &str) -> String {
    message
        .split_whitespace()
        .map(|token| {
            if token.starts_with('/') {
                "[path]"
            } else {
                token
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn test_device_not_paired_is_409_not_500() {
        // Audit F-M1. Unpairing a device that is not paired is a benign client
        // condition; 500 made monitoring read it as a server crash, and the
        // error code already said DEVICE_NOT_PAIRED (a client-error code).
        let (status, body) = api_err(Error::DeviceNotPaired("zzzz".to_string()));
        assert_eq!(status, StatusCode::CONFLICT, "body was {:?}", body.0.error);
        assert_eq!(body.0.error.code, "DEVICE_NOT_PAIRED");
    }

    #[tokio::test]
    async fn a_body_may_be_left_out() {
        let read = |body: &'static str, json: bool| async move {
            let mut request = Request::builder();
            if json {
                request = request.header("content-type", "application/json");
            }
            let request = request.body(body.into()).unwrap();
            let read = OptionalApiJson::<Vec<u8>>::from_request(request, &()).await;
            read.map(|value| value.0).map_err(|(status, _)| status)
        };
        assert_eq!(read("", false).await, Ok(vec![]));
        assert_eq!(read("", true).await, Ok(vec![]));
        assert_eq!(read("[1]", true).await, Ok(vec![1]));
        assert_eq!(read("[1]", false).await, Err(StatusCode::BAD_REQUEST));
        assert_eq!(read("{", true).await, Err(StatusCode::BAD_REQUEST));
    }

    #[test]
    fn test_unpair_status_matches_its_sibling_delete_class() {
        // The audit's actual complaint: unpair was the OUTLIER. Its siblings
        // return 4xx for the same unknown/absent id, so assert the class, not
        // just the number.
        for e in [
            Error::DeviceNotPaired("zzzz".to_string()),
            Error::DeviceAlreadyExists("zzzz".to_string()),
        ] {
            let (status, _) = api_err(e);
            assert!(status.is_client_error(), "expected 4xx, got {status}");
        }
    }

    #[test]
    fn test_plugin_disabled_is_409_with_the_plugin_in_the_message() {
        let (status, body) = api_err(Error::PluginDisabled {
            device_id: "phoneaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            plugin: "battery".to_string(),
        });
        assert_eq!(status, StatusCode::CONFLICT, "body was {:?}", body.0.error);
        assert_eq!(body.0.error.code, "PLUGIN_DISABLED");
        assert_eq!(
            body.0.error.message,
            "plugin 'battery' is turned off for this device"
        );
    }

    #[test]
    fn test_invalid_device_id_message_is_not_double_prefixed() {
        // Audit F-L4: the wrapper was applied twice.
        let err = validate_device_id("aaaa").expect_err("4 chars must be rejected");
        let message = err.to_string();
        assert_eq!(
            message.matches("Invalid API request").count(),
            1,
            "prefix applied more than once: {message}"
        );
    }

    #[test]
    fn test_invalid_device_id_still_reports_the_field_and_reason() {
        // Removing the wrapper must not cost the caller the useful part.
        let err = validate_device_id("aaaa").expect_err("4 chars must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("device_id"),
            "lost the field name: {message}"
        );
        let (status, _) = api_err(err);
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn test_api_err_redacts_filesystem_paths() {
        let path = "/home/alice/.local/share/rust-connect/paired.json";
        let err = Error::io(
            "Failed to persist pairing state".to_string(),
            Some(path.to_string()),
        );
        let (_status, body) = api_err(err);
        let message = &body.0.error.message;
        assert!(
            !message.contains(path),
            "response body must not leak the path: {message}"
        );
        assert!(!message.contains("/home"));
        assert!(message.contains("Failed to persist pairing state"));
        assert!(message.contains("[path]"));
    }

    #[test]
    fn test_api_err_not_found_redacts_path() {
        let err = Error::not_found("config", Some("/home/alice/secret.toml".to_string()));
        let (_status, body) = api_err(err);
        let message = &body.0.error.message;
        assert!(!message.contains("/home"));
        assert!(message.contains("config"));
    }

    #[test]
    fn test_api_err_keeps_pathless_messages_intact() {
        let (_status, body) = api_err(Error::InvalidRequest("bad input".to_string()));
        assert_eq!(body.0.error.message, "Invalid API request: bad input");
    }
}
