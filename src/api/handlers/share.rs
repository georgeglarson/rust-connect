//! Share API handlers
//!
//! Single Responsibility: Handle file sharing operations.

use axum::extract::{FromRequest, Path, Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use crate::api::extractors::ApiJson;
use crate::api::extractors::{api_err, validate_device_id};
use crate::api::types::ApiResponse;
#[allow(unused_imports)]
// utoipa `body = …` resolves schema names, not paths; the imports keep the names in scope for readers
use crate::api::types::{ApiError, ShareTextRequest, ShareUrlRequest};
use crate::app::AppState;
use crate::plugins::share::ReceivedFile;
use crate::protocol::types::Packet;
use crate::utils::errors::Error;

/// One received file as surfaced through `GET /api/v1/share/files`.
/// Mirrors the inline `serde_json::json!` mapping that used to live in
/// the handler — same fields, same casing. The path is the on-disk copy
/// the daemon kept.
#[derive(Debug, Serialize, ToSchema)]
pub struct SharedFile {
    pub device_id: String,
    pub filename: String,
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ShareFilesResponse {
    pub files: Vec<SharedFile>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ShareFileSentResponse {
    pub device_id: String,
    pub filename: String,
    pub size: u64,
    pub sent: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ShareTextSentResponse {
    pub device_id: String,
    pub bytes: usize,
    pub sent: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ShareUrlSentResponse {
    pub device_id: String,
    pub scheme: String,
    pub sent: bool,
}

#[utoipa::path(
    get,
    path = "/api/v1/share/files",
    tag = "share",
    responses(
        (status = 200, description = "List shared files received from devices", body = ApiResponse<ShareFilesResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn list_share_files(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<ShareFilesResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    let received: Vec<ReceivedFile> = state.plugins.share.received_files().await;
    let files: Vec<SharedFile> = received
        .into_iter()
        .map(|f| SharedFile {
            device_id: f.device_id,
            filename: f.filename,
            path: f.path.to_string_lossy().into_owned(),
            size: f.size,
        })
        .collect();

    Ok(Json(ApiResponse::ok(ShareFilesResponse { files })))
}

/// The body of an upload, for the API description: a file, not the list of
/// numbers `Vec<u8>` is described as.
#[derive(utoipa::ToSchema)]
#[schema(value_type = String, format = Binary)]
pub struct FileBytes(#[allow(dead_code)] Vec<u8>);

/// The same file as a form. The part may have any name; the first one that
/// carries a file name is sent.
#[derive(utoipa::ToSchema)]
pub struct FileForm {
    #[schema(value_type = String, format = Binary)]
    #[allow(dead_code)]
    file: Vec<u8>,
}

/// What is known of a file beside its content.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(default)]
#[into_params(parameter_in = Query)]
pub struct SendFileParams {
    /// The file's name. Goes before the one in a form.
    filename: Option<String>,
    /// When it was last changed, in milliseconds since 1970.
    last_modified: Option<u64>,
    /// When it was created, in milliseconds since 1970.
    creation_time: Option<u64>,
    /// Ask the device to open the file once it has it.
    open: bool,
    /// Any name, the same for each of several files sent one after the
    /// other: they are shown, and cancelled, as one transfer.
    batch: Option<String>,
    /// With `batch`: how many files there are.
    files: Option<u32>,
    /// With `batch`: their size together, in bytes.
    total_size: Option<u64>,
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/share/send",
    tag = "share",
    description = "Send a file to the device. A raw body with a Content-Length goes straight to the device as it comes in; anything else is stored first. There is no size limit. The answer comes when the device has the file: `GET /api/v1/transfers` tells how far it is.",
    params(
        ("device_id" = String, Path, description = "Device unique identifier"),
        SendFileParams,
    ),
    request_body(description = "Raw file bytes, or multipart/form-data with a single file part", content(
        (inline(FileBytes) = "application/octet-stream"),
        (inline(FileForm) = "multipart/form-data"),
    )),
    responses(
        (status = 200, description = "File sent to device", body = ApiResponse<ShareFileSentResponse>),
        (status = 400, description = "Invalid request, the device is not connected, or it does not take this packet type", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
        (status = 500, description = "The file could not be stored, or the transfer failed", body = ApiError),
        (status = 503, description = "The connection to the device broke, or the transfer was cancelled", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn send_file_to_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(params): Query<SendFileParams>,
    request: axum::extract::Request,
) -> Result<Json<ApiResponse<ShareFileSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;
    crate::api::extractors::require_connected(&state, &device_id).await?;

    // Refused before any of it is stored. What a client is already sending
    // is read first: it would otherwise see a broken pipe, not the 409. The
    // send below checks again for a switch turned off since.
    let share = crate::plugins::share::PLUGIN_NAME;
    if !state.connection_manager.plugin_enabled(share, &device_id) {
        drain_body(request).await;
        return Err(api_err(Error::PluginDisabled {
            device_id,
            plugin: share.to_string(),
        }));
    }

    // A client that goes away drops this handler. The transfer is told by
    // its content ending too early, and still has to say so.
    let sent = tokio::spawn(send_upload(state, device_id, params, request)).await;
    sent.map_err(|e| api_err(Error::Internal(format!("File transfer task failed: {e}"))))?
}

async fn send_upload(
    state: Arc<AppState>,
    device_id: String,
    params: SendFileParams,
    request: axum::extract::Request,
) -> Result<Json<ApiResponse<ShareFileSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    use axum::body::HttpBody;
    let sender = state.plugins.share.sender();
    let connections = &state.connection_manager;

    let size = request.body().size_hint().exact();
    if let Some(size) = size.filter(|_| !is_form(&request)) {
        let file = file_to_send(params, None, size)?;
        let response = sent_response(&device_id, &file);
        let content = request.into_body().into_data_stream();
        let content = futures::TryStreamExt::map_err(content, std::io::Error::other);
        let content = tokio_util::io::StreamReader::new(content);
        let sent = sender.send(connections, &device_id, file, content).await;
        return sent.map(|()| response).map_err(api_err);
    }

    // The device is told the size first, so this one is stored until it is
    // known. Not where files are kept in memory, as /tmp often is.
    let dir = tempfile::Builder::new()
        .prefix("rust-connect-share-")
        .tempdir_in("/var/tmp")
        .or_else(|_| tempfile::tempdir())
        .map_err(|e| {
            api_err(Error::io(
                format!("Failed to create temp directory: {e}"),
                None,
            ))
        })?;
    let path = dir.path().join("payload");
    let upload = stream_upload_to_file(request, &path).await?;
    let file = file_to_send(params, upload.name, upload.size)?;
    let response = sent_response(&device_id, &file);
    let content = tokio::fs::File::open(&path)
        .await
        .map_err(|e| api_err(Error::from(e)))?;
    let sent = sender.send(connections, &device_id, file, content).await;
    sent.map(|()| response).map_err(api_err)
}

fn sent_response(
    device_id: &str,
    file: &crate::plugins::share::FileToSend,
) -> Json<ApiResponse<ShareFileSentResponse>> {
    Json(ApiResponse::ok(ShareFileSentResponse {
        device_id: device_id.to_string(),
        filename: file.filename.clone(),
        size: file.size,
        sent: true,
    }))
}

fn file_to_send(
    params: SendFileParams,
    name: Option<String>,
    size: u64,
) -> Result<crate::plugins::share::FileToSend, (axum::http::StatusCode, Json<ApiError>)> {
    use crate::plugins::share::{BatchOf, FileToSend, SharePlugin};
    let filename = params.filename.or(name);
    let filename = filename.as_deref().unwrap_or("shared_file");
    let filename = SharePlugin::sanitize_filename(filename)
        .ok_or_else(|| api_err(Error::InvalidRequest("Invalid filename".to_string())))?;
    Ok(FileToSend {
        filename,
        size,
        modified: params.last_modified,
        created: params.creation_time,
        open: params.open,
        batch: params.batch.map(|name| BatchOf {
            name,
            files: params.files.unwrap_or(1),
            bytes: params.total_size.unwrap_or(size),
        }),
    })
}

/// How much is read of an upload that is refused, so that its client gets
/// to read why.
const MAX_DRAINED_BYTES: u64 = 100 * 1024 * 1024;

/// Result of streaming an upload to disk: the multipart part filename
/// (raw bodies: None — the caller falls back to ?filename= or a default)
/// and the bytes written.
#[derive(Debug)]
pub struct UploadMeta {
    pub name: Option<String>,
    pub size: u64,
}

/// Read a request body and drop it, unless the client asked before sending
/// it: reading would be the go-ahead.
async fn drain_body(request: axum::extract::Request) {
    if request.headers().contains_key(axum::http::header::EXPECT) {
        return;
    }
    use futures::StreamExt;
    let mut stream = request.into_body().into_data_stream();
    let mut read: u64 = 0;
    while let Some(Ok(chunk)) = stream.next().await {
        read += chunk.len() as u64;
        if read > MAX_DRAINED_BYTES {
            break;
        }
    }
}

/// RFC 2045 media types are case-insensitive.
fn is_form(request: &axum::extract::Request) -> bool {
    request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("multipart/form-data"))
}

/// Stream an upload body straight to `dest`. Two shapes: raw bytes and
/// multipart/form-data (curl -F / browser forms). For multipart, the
/// first part WITH a filename wins: browser forms often lead with plain
/// text fields, and sending the boundary framing as file content is the
/// bug this path exists to prevent.
pub async fn stream_upload_to_file(
    request: axum::extract::Request,
    dest: &std::path::Path,
) -> Result<UploadMeta, (axum::http::StatusCode, Json<ApiError>)> {
    use tokio::io::AsyncWriteExt;

    let is_multipart = is_form(&request);

    let mut file = tokio::fs::File::create(dest).await.map_err(|e| {
        api_err(Error::io(
            format!("Failed to create temp file: {}", e),
            Some(dest.display().to_string()),
        ))
    })?;
    let mut written: u64 = 0;

    let meta = if is_multipart {
        // Multipart's FromRequest impl is state-agnostic (S: Send + Sync).
        let mut multipart = axum::extract::Multipart::from_request(request, &())
            .await
            .map_err(|e| {
                api_err(Error::InvalidRequest(format!(
                    "Invalid multipart body: {}",
                    e
                )))
            })?;
        let field = loop {
            let Some(field) = multipart.next_field().await.map_err(|e| {
                api_err(Error::InvalidRequest(format!(
                    "Invalid multipart field: {}",
                    e
                )))
            })?
            else {
                return Err(api_err(Error::InvalidRequest(
                    "Multipart body has no file part".to_string(),
                )));
            };
            if field.file_name().is_some() {
                break field;
            }
        };
        let name = field.file_name().map(|s| s.to_string());
        let mut field = field;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    written += chunk.len() as u64;
                    file.write_all(&chunk).await.map_err(|e| {
                        api_err(Error::io(format!("Failed to write temp file: {}", e), None))
                    })?;
                }
                Ok(None) => break,
                Err(e) => {
                    return Err(api_err(Error::InvalidRequest(format!(
                        "Failed to read upload: {}",
                        e
                    ))));
                }
            }
        }
        UploadMeta {
            name,
            size: written,
        }
    } else {
        use futures::StreamExt;
        let mut stream = request.into_body().into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                api_err(Error::InvalidRequest(format!("Failed to read body: {}", e)))
            })?;
            written += chunk.len() as u64;
            file.write_all(&chunk).await.map_err(|e| {
                api_err(Error::io(format!("Failed to write temp file: {}", e), None))
            })?;
        }
        UploadMeta {
            name: None,
            size: written,
        }
    };

    // tokio's fs::File buffers writes internally (tokio 1.50) — a drop
    // without shutdown can discard buffered data. Flush explicitly before
    // the caller reads the staged file back.
    file.shutdown()
        .await
        .map_err(|e| api_err(Error::io(format!("Failed to flush temp file: {}", e), None)))?;
    Ok(meta)
}

/// A `kdeconnect.share.request` carrying text. Body key from
/// kdeconnect-kde shareplugin.cpp:296-298 and Android SharePlugin.java:340.
fn build_share_text_packet(text: &str) -> Packet {
    Packet::new(
        "kdeconnect.share.request".to_string(),
        serde_json::json!({ "text": text }),
    )
}

/// A `kdeconnect.share.request` carrying a URL. Body key from
/// shareplugin.cpp:282 and SharePlugin.java:340. Upstream chooses between the
/// two keys by whether the shared string parses as a URL
/// (SharePlugin.java:332-341); we let the caller choose by endpoint.
fn build_share_url_packet(url: &str) -> Packet {
    Packet::new(
        "kdeconnect.share.request".to_string(),
        serde_json::json!({ "url": url }),
    )
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/share/text",
    tag = "share",
    params(("device_id" = String, Path, description = "Device unique identifier")),
    request_body = ShareTextRequest,
    responses(
        (status = 200, description = "Text sent to device", body = ApiResponse<ShareTextSentResponse>),
        (status = 400, description = "Invalid request, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn send_text_to_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(body): ApiJson<ShareTextRequest>,
) -> Result<Json<ApiResponse<ShareTextSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    if body.text.is_empty() {
        return Err(api_err(Error::InvalidRequest(
            "text must not be empty".to_string(),
        )));
    }
    if body.text.len() > crate::plugins::share::MAX_SHARE_TEXT_BYTES {
        return Err(api_err(Error::InvalidRequest(format!(
            "text exceeds the {} byte cap",
            crate::plugins::share::MAX_SHARE_TEXT_BYTES
        ))));
    }
    crate::api::extractors::require_connected(&state, &device_id).await?;

    let packet = build_share_text_packet(&body.text);
    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(ShareTextSentResponse {
        device_id,
        bytes: body.text.len(),
        sent: true,
    })))
}

#[utoipa::path(
    post,
    path = "/api/v1/devices/{device_id}/share/url",
    tag = "share",
    params(("device_id" = String, Path, description = "Device unique identifier")),
    request_body = ShareUrlRequest,
    responses(
        (status = 200, description = "URL sent to device", body = ApiResponse<ShareUrlSentResponse>),
        (status = 400, description = "Invalid or disallowed URL, or the device is not connected", body = ApiError),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found", body = ApiError),
        (status = 409, description = "The plugin is turned off for this device", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn send_url_to_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    ApiJson(body): ApiJson<ShareUrlRequest>,
) -> Result<Json<ApiResponse<ShareUrlSentResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    let Some(scheme) = crate::plugins::share::allowed_url_scheme(&body.url) else {
        return Err(api_err(Error::InvalidRequest(
            "url must carry an http, https, ftp, ftps, mailto or tel scheme".to_string(),
        )));
    };
    crate::api::extractors::require_connected(&state, &device_id).await?;

    let packet = build_share_url_packet(&body.url);
    state
        .connection_manager
        .send_packet(&device_id, &packet)
        .await
        .map_err(api_err)?;

    Ok(Json(ApiResponse::ok(ShareUrlSentResponse {
        device_id,
        scheme,
        sent: true,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multipart_body(filename: &str, content: &str) -> String {
        format!(
            "--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n{}\r\n--BOUNDARY--\r\n",
            filename, content
        )
    }

    fn multipart_with_leading_text_field(filename: &str, content: &str) -> String {
        format!(
            "--BOUNDARY\r\nContent-Disposition: form-data; name=\"comment\"\r\n\r\njust text\r\n--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n{}\r\n--BOUNDARY--\r\n",
            filename, content
        )
    }

    async fn run_upload(
        request: axum::extract::Request,
    ) -> (UploadMeta, Vec<u8>, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().expect("create temp dir");
        let dest = dir.path().join("payload");
        let meta = stream_upload_to_file(request, &dest)
            .await
            .expect("upload streams");
        let bytes = std::fs::read(&dest).expect("read staged file");
        (meta, bytes, dir)
    }

    fn build_request(content_type: &str, body: String) -> axum::extract::Request {
        axum::http::Request::builder()
            .header(axum::http::header::CONTENT_TYPE, content_type)
            .body(axum::body::Body::from(body))
            .expect("build request")
    }

    #[tokio::test]
    async fn test_stream_upload_multipart_extracts_part_filename_and_content() {
        let request = build_request(
            "multipart/form-data; boundary=BOUNDARY",
            multipart_body("holiday photo.jpg", "real file bytes"),
        );
        let (meta, bytes, _dir) = run_upload(request).await;
        assert_eq!(meta.name.as_deref(), Some("holiday photo.jpg"));
        assert_eq!(bytes, b"real file bytes");
        assert_eq!(meta.size, bytes.len() as u64);
    }

    #[tokio::test]
    async fn test_stream_upload_multipart_skips_leading_text_fields() {
        let request = build_request(
            "multipart/form-data; boundary=BOUNDARY",
            multipart_with_leading_text_field("a.txt", "the actual file"),
        );
        let (meta, bytes, _dir) = run_upload(request).await;
        assert_eq!(meta.name.as_deref(), Some("a.txt"));
        assert_eq!(bytes, b"the actual file");
    }

    #[tokio::test]
    async fn test_stream_upload_multipart_content_type_is_case_insensitive() {
        let request = build_request(
            "Multipart/Form-Data; boundary=BOUNDARY",
            multipart_body("a.txt", "bytes"),
        );
        let (meta, bytes, _dir) = run_upload(request).await;
        assert_eq!(meta.name.as_deref(), Some("a.txt"));
        assert_eq!(bytes, b"bytes");
    }

    #[tokio::test]
    async fn test_stream_upload_raw_body_has_no_filename() {
        let request = build_request("application/octet-stream", "raw bytes".to_string());
        let (meta, bytes, _dir) = run_upload(request).await;
        assert_eq!(meta.name, None);
        assert_eq!(bytes, b"raw bytes");
    }

    #[tokio::test]
    async fn test_stream_upload_empty_multipart_rejected() {
        let request = build_request(
            "multipart/form-data; boundary=BOUNDARY",
            "--BOUNDARY--\r\n".to_string(),
        );
        let dir = tempfile::TempDir::new().expect("create temp dir");
        let dest = dir.path().join("payload");
        assert!(stream_upload_to_file(request, &dest).await.is_err());
    }

    #[test]
    fn test_share_text_request_deserializes() {
        let body: ShareTextRequest = serde_json::from_str(r#"{"text":"remember the milk"}"#)
            .expect("request body must parse");
        assert_eq!(body.text, "remember the milk");
    }

    #[test]
    fn test_share_url_request_deserializes() {
        let body: ShareUrlRequest =
            serde_json::from_str(r#"{"url":"https://kde.org/"}"#).expect("request body must parse");
        assert_eq!(body.url, "https://kde.org/");
    }

    /// Fixture: tests/fixtures/upstream-wire/share/text_share_request.json
    ///   kdeconnect-android@a88f6fa0 SharePlugin.java:339-340 sets `text`
    ///   (or `url`) on a kdeconnect.share.request packet; this is the
    ///   bare shape with no payload.
    #[test]
    fn test_outgoing_text_packet_matches_upstream_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/share/text_share_request.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read text-share fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let packet = build_share_text_packet("remember the milk");
        assert_eq!(packet.packet_type, "kdeconnect.share.request");
        assert_eq!(packet.body, upstream_body);
        assert!(packet.payload_size.is_none());
        assert!(packet.payload_transfer_info.is_none());
    }

    /// Fixture: tests/fixtures/upstream-wire/share/url_share_request.json
    ///   kdeconnect-android@a88f6fa0 SharePlugin.java:339-340 — `url` form.
    #[test]
    fn test_outgoing_url_packet_matches_upstream_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/share/url_share_request.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read url-share fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let packet = build_share_url_packet("https://kde.org/");
        assert_eq!(packet.packet_type, "kdeconnect.share.request");
        assert_eq!(packet.body, upstream_body);
    }

    #[test]
    fn test_outgoing_packets_survive_a_wire_round_trip() {
        for packet in [
            build_share_text_packet("hello"),
            build_share_url_packet("https://kde.org/"),
        ] {
            let bytes = crate::protocol::packet::PacketSerializer::serialize(&packet)
                .expect("serialization of known types cannot fail");
            let parsed = crate::protocol::packet::PacketSerializer::deserialize(&bytes)
                .expect("our own packet must parse");
            assert_eq!(parsed.packet_type, "kdeconnect.share.request");
        }
    }

    #[test]
    fn test_outgoing_url_allowlist_is_the_same_one() {
        assert!(crate::plugins::share::allowed_url_scheme("https://kde.org/").is_some());
        assert!(crate::plugins::share::allowed_url_scheme("file:///etc/passwd").is_none());
    }

    #[test]
    fn test_share_files_response_matches_legacy_shape() {
        let response = ShareFilesResponse { files: Vec::new() };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({ "files": [] });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_share_file_sent_response_matches_legacy_shape() {
        let response = ShareFileSentResponse {
            device_id: "phone-1".to_string(),
            filename: "doc.pdf".to_string(),
            size: 4096,
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "filename": "doc.pdf",
            "size": 4096,
            "sent": true
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_share_text_sent_response_matches_legacy_shape() {
        let response = ShareTextSentResponse {
            device_id: "phone-1".to_string(),
            bytes: 17,
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "bytes": 17,
            "sent": true
        });
        assert_eq!(typed, legacy);
    }

    #[test]
    fn test_share_url_sent_response_matches_legacy_shape() {
        let response = ShareUrlSentResponse {
            device_id: "phone-1".to_string(),
            scheme: "https".to_string(),
            sent: true,
        };
        let typed = serde_json::to_value(&response).expect("typed serialization");
        let legacy = serde_json::json!({
            "device_id": "phone-1",
            "scheme": "https",
            "sent": true
        });
        assert_eq!(typed, legacy);
    }
}
