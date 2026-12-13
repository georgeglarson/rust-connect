use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::Json;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::{api_err, validate_device_id};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::contacts::Contact;

/// POST /devices/{id}/contacts/sync — adds the human-readable `message`
/// the UI shows while it waits for the phone's vCard reply; the shared
/// `SentResponse` does not carry that.
#[derive(Debug, Serialize, ToSchema)]
pub struct ContactsSyncResponse {
    pub device_id: String,
    pub sent: bool,
    pub message: String,
}

/// GET /devices/{id}/contacts — stored contacts the desktop has
/// already pulled from the phone.
#[derive(Debug, Serialize, ToSchema)]
pub struct ContactsListResponse {
    pub device_id: String,
    pub contacts: Vec<Contact>,
    pub count: usize,
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/contacts/sync",
    tag = "contacts",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Contacts sync requested from device", body = ApiResponse<ContactsSyncResponse>),
        (status = 400, description = "Invalid request or device not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn sync_contacts(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<ContactsSyncResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    let plugin = &state.plugins.contacts;
    if plugin.uses_computers(&device_id) {
        plugin.read_address_book_again();
        plugin.get_contacts(&device_id);
        return Ok(Json(ApiResponse::ok(ContactsSyncResponse {
            device_id,
            sent: false,
            message: "This computer's address book is read again.".to_string(),
        })));
    }
    crate::api::extractors::require_connected(&state, &device_id).await?;

    // Empty body per upstream: kdeconnect-kde
    // plugins/contacts/contactsplugin.cpp:169-176. The phone answers with
    // response_uids_timestamps, and the plugin then pulls vCards for new or
    // changed uids automatically.
    let packet = plugin.request_all_uids_timestamps();
    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(ContactsSyncResponse {
        device_id,
        sent: true,
        message: "Contacts sync requested. Contacts will appear once the device responds."
            .to_string(),
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/contacts",
    tag = "contacts",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Stored contacts for the device", body = ApiResponse<ContactsListResponse>),
        (status = 400, description = "Invalid device id", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_contacts(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<ContactsListResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    let contacts = state.plugins.contacts.get_contacts(&device_id);
    let count = contacts.len();

    Ok(Json(ApiResponse::ok(ContactsListResponse {
        device_id,
        contacts,
        count,
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/contacts/{uid}/photo",
    tag = "contacts",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        ("uid" = String, Path, description = "The contact's `uid`")
    ),
    responses(
        (status = 200, description = "The contact's picture: JPEG, PNG, GIF or WebP", body = Vec<u8>, content_type = "image/jpeg"),
        (status = 400, description = "Invalid device id", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "No such contact, or it has no picture", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_contact_photo(
    State(state): State<Arc<AppState>>,
    Path((device_id, uid)): Path<(String, String)>,
) -> Result<axum::response::Response, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    let contact = state.plugins.contacts.get_contact(&device_id, &uid);
    let Some((kind, photo)) = contact.and_then(|contact| contact.photo()) else {
        let missing = crate::utils::errors::Error::not_found("contact photo", Some(uid));
        return Err(api_err(missing));
    };
    let kind = [(axum::http::header::CONTENT_TYPE, kind)];
    Ok((kind, photo).into_response())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn test_contacts_sync_response_matches_legacy_shape() {
        let response = ContactsSyncResponse {
            device_id: "phone-1".to_string(),
            sent: true,
            message: "Contacts sync requested.".to_string(),
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "sent": true,
            "message": "Contacts sync requested."
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_contacts_list_response_matches_legacy_shape() {
        let response = ContactsListResponse {
            device_id: "phone-1".to_string(),
            contacts: Vec::new(),
            count: 0,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "contacts": [],
            "count": 0
        });
        assert_eq!(typed, legacy);
    }

    #[tokio::test]
    async fn a_contacts_picture_is_served_as_what_it_is() {
        use crate::plugins::Plugin;
        use crate::protocol::types::Packet;
        const PHONE: &str = "contacts-phone-aaaaaaaaaaaaaaaaaaa";

        let (state, _dir) = crate::api::handlers::device_tests::test_state();
        for (kind, body) in [
            (
                "uids_timestamps",
                serde_json::json!({ "uids": ["a/1", "2"], "a/1": "1", "2": "1" }),
            ),
            (
                "vcards",
                serde_json::json!({
                    "uids": ["a/1", "2"],
                    "a/1": "FN:A\nPHOTO;ENCODING=b:iVBORwECAw==",
                    "2": "FN:B",
                }),
            ),
        ] {
            let packet = Packet::new(format!("kdeconnect.contacts.response_{kind}"), body);
            let contacts = &state.plugins.contacts;
            contacts.handle_packet(PHONE, packet).await.unwrap();
        }
        let photo_of = |uid: &str| {
            let path = Path((PHONE.to_string(), uid.to_string()));
            get_contact_photo(State(state.clone()), path)
        };
        let photo = photo_of("a/1").await.unwrap();
        assert_eq!(photo.headers()["content-type"], "image/png");
        let bytes = axum::body::to_bytes(photo.into_body(), 100).await.unwrap();
        assert_eq!(&bytes[..4], b"\x89PNG");
        for uid in ["2", "3"] {
            let missing = photo_of(uid).await.unwrap_err();
            assert_eq!(missing.0, axum::http::StatusCode::NOT_FOUND, "{uid}");
        }
    }
}
