//! API response types
//!
//! Single Responsibility: Define API request/response structures.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::device::types::{Device, DeviceState, DeviceType};
use crate::utils::errors::ErrorCode;

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiResponse<T: Serialize> {
    pub status: &'static str,
    pub data: T,
    pub metadata: ResponseMetadata,
}

/// Shared acknowledgement for fire-and-forget "I sent a packet" handlers.
///
/// `kdeconnect.*.request` packets have no reply path on the phone (the
/// phone is too busy to answer), so every request/trigger/send endpoint
/// has historically replied `{"device_id": "...", "sent": true}`. This
/// is that shape; the spec calls it `SentResponseWrapper`.
///
/// Handlers whose acknowledgement carries more than `device_id`+`sent`
/// (e.g. `mpris_action` adds `player` and `action`, `set_volume` adds
/// `volume`/`muted`) get their own struct; reusing this one would erase
/// information the spec is supposed to describe.
#[derive(Debug, Serialize, ToSchema)]
pub struct SentResponse {
    pub device_id: String,
    pub sent: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiError {
    pub status: &'static str,
    pub error: ApiErrorBody,
    pub metadata: ResponseMetadata,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ResponseMetadata {
    pub timestamp: Timestamp,
    pub request_id: String,
}

impl Default for ResponseMetadata {
    fn default() -> Self {
        Self::new()
    }
}

impl ResponseMetadata {
    pub fn new() -> Self {
        Self {
            timestamp: Timestamp::now(),
            // Inside a request: the id the logging middleware minted, so
            // header, body, and log lines agree. Outside one (tests, the
            // CLI rendering an envelope): a fresh id.
            request_id: crate::api::middleware::REQUEST_ID
                .try_with(|id| id.clone())
                .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string()),
        }
    }
}

impl<T: Serialize> ApiResponse<T> {
    pub fn ok(data: T) -> Self {
        Self {
            status: "ok",
            data,
            metadata: ResponseMetadata::new(),
        }
    }
}

impl ApiError {
    pub fn new(code: ErrorCode, message: String) -> Self {
        Self {
            status: "error",
            error: ApiErrorBody {
                code: code.as_str().to_string(),
                message,
            },
            metadata: ResponseMetadata::new(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceListResponse {
    pub devices: Vec<DeviceSummary>,
    pub total: usize,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceSummary {
    pub id: String,
    pub name: String,
    pub device_type: DeviceType,
    pub state: DeviceState,
    pub last_seen: Timestamp,
    /// Stamped by the pairing store (authoritative), None when unpaired.
    pub paired_at: Option<Timestamp>,
    /// Pairing lifecycle state, overlaid from the pairing store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_state: Option<String>,
    /// SAS verification key, present only while a pairing is pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_key: Option<String>,
    /// Why the last pairing came to nothing, for a few minutes after it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_failure: Option<crate::device::types::PairingFailure>,
}

impl From<&Device> for DeviceSummary {
    fn from(d: &Device) -> Self {
        Self {
            id: d.id.clone(),
            name: d.name.clone(),
            device_type: d.device_type,
            state: d.state,
            last_seen: d.last_seen,
            paired_at: d.paired_at,
            pair_state: d.pair_state.clone(),
            verification_key: d.verification_key.clone(),
            pairing_failure: d.pairing_failure,
        }
    }
}

/// Query parameters shared by the paginated list endpoints
/// (`GET /api/v1/devices`, `GET /api/v1/notifications`). Parsed leniently:
/// a missing or unparseable value falls back to the default rather than
/// failing the request, so the envelope contract holds (axum's own
/// `Query` rejection is plain text). This struct exists so the two
/// parameters are in the OpenAPI spec (2026-09-06 audit B6: `/devices`
/// honoured them undocumented).
#[derive(Debug, Clone, Copy, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Pagination {
    /// Page number, 1-based. Default 1.
    pub page: Option<usize>,
    /// Page size. Default 50.
    pub limit: Option<usize>,
}

impl Pagination {
    pub const DEFAULT_PAGE: usize = 1;
    pub const DEFAULT_LIMIT: usize = 50;

    /// Lenient parse from a raw query map: bad values become defaults.
    pub fn from_query(params: &std::collections::HashMap<String, String>) -> Self {
        Self {
            page: params.get("page").and_then(|s| s.parse().ok()),
            limit: params.get("limit").and_then(|s| s.parse().ok()),
        }
    }

    pub fn page(&self) -> usize {
        self.page.unwrap_or(Self::DEFAULT_PAGE)
    }

    pub fn limit(&self) -> usize {
        self.limit.unwrap_or(Self::DEFAULT_LIMIT)
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PairRequest {
    pub device_id: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SendPingRequest {
    pub device_id: String,
    /// What the device shows instead of "Ping!".
    pub message: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PluginListResponse {
    pub plugins: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CapabilitiesResponse {
    pub capabilities: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PairResponse {
    pub device_id: String,
    pub status: &'static str,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn test_api_response_serialization() {
        let resp = ApiResponse::ok(vec!["a", "b"]);
        let json = serde_json::to_string(&resp).expect("Serialization of known types cannot fail");
        assert!(json.contains("\"status\":\"ok\""));
        assert!(json.contains("\"data\":[\"a\",\"b\"]"));
        assert!(json.contains("\"timestamp\""));
        assert!(json.contains("\"request_id\""));
    }

    #[test]
    fn test_api_error_serialization() {
        let err = ApiError::new(ErrorCode::DeviceNotFound, "not here".to_string());
        let json = serde_json::to_string(&err).expect("Serialization of known types cannot fail");
        assert!(json.contains("\"status\":\"error\""));
        assert!(json.contains("\"code\":\"DEVICE_NOT_FOUND\""));
        assert!(json.contains("\"message\":\"not here\""));
    }

    #[test]
    fn test_metadata_has_unique_ids() {
        let m1 = ResponseMetadata::new();
        let m2 = ResponseMetadata::new();
        assert_ne!(m1.request_id, m2.request_id);
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
// A misspelt name is said, not a message sent without it.
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendSmsRequest {
    /// Who it goes to: this number, all of `addresses`, or everybody in the
    /// conversation `threadId`. One of the three.
    pub phone_number: Option<String>,
    pub addresses: Option<Vec<String>>,
    pub thread_id: Option<i64>,
    /// Can be left out when there are `attachments`.
    #[serde(default)]
    pub message_body: String,
    /// At most 20 MB together.
    #[serde(default)]
    pub attachments: Vec<crate::plugins::sms::sending::SmsFile>,
    /// The SIM to use, as the phone numbers them (`subscription_id` of a
    /// conversation). Default: the one `threadId` uses, or the phone's
    /// choice.
    pub sub_id: Option<i32>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SendNotificationRequest {
    pub title: String,
    pub text: String,
    #[serde(default = "default_app_name")]
    pub app_name: String,
    /// What the phone shows. Default: `title`, then `": "` and `text` when
    /// `text` is not empty.
    #[serde(default)]
    pub ticker: Option<String>,
    #[serde(default = "default_true")]
    pub is_clearable: bool,
    #[serde(default)]
    pub silent: bool,
}

fn default_app_name() -> String {
    "Agent".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LockDeviceRequest {
    pub action: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct VolumeControlRequest {
    /// Absolute integer on the sink's own scale, ceiling `maxVolume`
    /// (kdeconnect-kde plugins/systemvolume/systemvolumeplugin-pulse.cpp:44
    /// reads the request with `np.get<int>("volume")`; the ceiling is
    /// PulseAudioQt::normalVolume() == 65536, :94). Not a 0.0-1.0 fraction.
    pub volume: Option<i64>,
    pub muted: Option<bool>,
    /// `true` makes it the output the computer uses.
    pub enabled: Option<bool>,
    /// Which output, by the `name` in `GET /devices/{id}/volume`.
    pub name: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplyNotificationRequest {
    pub message: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationActionRequest {
    pub action: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShareTextRequest {
    pub text: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShareUrlRequest {
    pub url: String,
}
