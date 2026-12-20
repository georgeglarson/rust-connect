use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityScheme};
use utoipa::openapi::RefOr;
use utoipa::{Modify, OpenApi};

use crate::api::handlers;
use crate::api::sse;
use crate::api::types::*;
use crate::device::types::{Device, DeviceState, DeviceType};

#[derive(OpenApi)]
#[openapi(
    paths(
        handlers::health,
        handlers::list_devices,
        handlers::get_device,
        handlers::get_device_state,
        handlers::list_connected_devices,
        handlers::delete_device,
        handlers::connect_device,
        handlers::disconnect_device,
        handlers::pair_device,
        handlers::cancel_pairing,
        handlers::get_device_encryption,
        handlers::get_computer,
        handlers::change_computer,
        handlers::computer_found,
        handlers::check_for_updates,
        handlers::get_report,
        handlers::change_report,
        handlers::get_report_log,
        handlers::get_page_address,
        handlers::sign_in,
        handlers::choose_folder,
        handlers::search,
        handlers::unpair_device,
        handlers::send_ping,
        sse::sse_events,
        handlers::get_remotecommands,
        handlers::trigger_remotecommand,
        handlers::edit_remotecommands,
        handlers::send_remotekeyboard_keypress,
        handlers::get_remotekeyboard,
        handlers::get_virtual_monitor,
        handlers::start_virtual_monitor,
        handlers::stop_virtual_monitor,
        handlers::list_plugins,
        handlers::get_device_plugins,
        handlers::set_device_plugin_switch,
        handlers::get_device_settings,
        handlers::set_device_settings,
        handlers::get_notifying_apps,
        handlers::get_offered_commands,
        handlers::ring_this_computer,
        handlers::get_capabilities,
        handlers::list_tools,
        handlers::get_device_battery,
        handlers::request_device_battery,
        handlers::mute_device_call,
        handlers::send_remotecontrol_pointer,
        handlers::get_sms_threads,
        handlers::get_sms_thread,
        handlers::request_sms_threads,
        handlers::request_sms_thread,
        handlers::forget_sms_thread,
        handlers::get_sms_attachment,
        handlers::send_sms,
        handlers::get_clipboard,
        handlers::set_clipboard,
        handlers::send_clipboard,
        handlers::take_clipboard,
        handlers::get_device_mpris,
        handlers::get_local_players,
        handlers::request_mpris,
        handlers::mpris_action,
        handlers::get_album_art,
        handlers::get_device_telephony,
        handlers::lock_device,
        handlers::get_device_lock,
        handlers::find_my_phone,
        handlers::sync_contacts,
        handlers::get_contacts,
        handlers::get_contact_photo,
        handlers::get_device_volume,
        handlers::set_volume,
        handlers::get_local_sinks,
        handlers::set_local_sink_control,
        handlers::get_notifications,
        handlers::send_notification,
        handlers::reply_notification,
        handlers::dismiss_notification,
        handlers::activate_notification_action,
        handlers::get_notification_icon,
        handlers::get_device_connectivity,

        handlers::request_sftp,
        handlers::mount_sftp,
        handlers::browse_files,
        handlers::unmount_sftp,
        handlers::get_sftp_info,
        handlers::send_file_to_device,
        handlers::send_text_to_device,
        handlers::send_url_to_device,
        handlers::list_share_files,
        handlers::list_transfers,
        handlers::cancel_transfer,
    ),
    components(schemas(
        ApiError,
        ApiErrorBody,
        ResponseMetadata,
        DeviceListResponse,
        DeviceSummary,
        Device,
        DeviceState,
        DeviceType,
        PairRequest,
        PairResponse,
        SendPingRequest,
        PluginListResponse,
        handlers::plugins::switches::DevicePluginsResponse,
        handlers::plugins::switches::DevicePluginSwitch,
        handlers::plugins::switches::DevicePluginSwitchRequest,
        crate::plugins::SwitchSource,
        crate::plugins::DeviceSettings,
        crate::plugins::DeviceSettingsChange,
        crate::plugins::CommandEntry,
        crate::plugins::NotifyApp,
        crate::plugins::NotifyAppChange,
        crate::plugins::ScreenEdge,
        crate::plugins::MonitorStatus,
        crate::plugins::PresenterPointer,
        crate::plugins::CallVolume,
        crate::plugins::Urgency,
        handlers::plugins::settings::NotifyingApp,
        handlers::plugins::settings::NotifyingAppsResponse,
        handlers::plugins::settings::OfferedCommand,
        handlers::plugins::settings::OfferedCommandsResponse,
        handlers::plugins::settings::RingingResponse,
        handlers::HealthResponse,
        handlers::BuildInfo,
        CapabilitiesResponse,
        handlers::plugins::ToolsResponse,
        crate::plugins::Tool,
        crate::plugins::ToolParameter,
        crate::plugins::systemvolume::SinkState,
        crate::plugins::remotecommands::RemoteCommand,
        handlers::plugins::remotecontrol::PointerAction,
        SendSmsRequest,
        SendNotificationRequest,
        LockDeviceRequest,
        VolumeControlRequest,
        handlers::LocalSinksResponse,
        handlers::LocalSinkControlRequest,
        ReplyNotificationRequest,
        NotificationActionRequest,
        ShareTextRequest,
        ShareUrlRequest,
        handlers::SendKeypressRequest,
        handlers::RemoteCommandsResponse,
        SentResponse,
        handlers::plugins::battery::BatteryResponse,
        handlers::plugins::connectivity::ConnectivityResponse,
        handlers::plugins::lock::LockStateResponse,
        handlers::plugins::telephony::TelephonyCallsResponse,
        crate::plugins::telephony::TelephonyInfo,
        handlers::plugins::sftp::SftpRequestResponse,
        handlers::plugins::sftp::SftpInfoResponse,
        handlers::plugins::sftp::SftpMountResponse,
        handlers::plugins::sftp::BrowseRequest,
        handlers::plugins::sftp::BrowseResponse,
        crate::plugins::sftp::Folder,
        handlers::plugins::sftp::SftpUnmountResponse,
        handlers::plugins::sms::SmsThreadsResponse,
        handlers::plugins::sms::SmsThreadResponse,
        handlers::plugins::sms::SmsSentResponse,
        crate::plugins::sms::sending::SmsFile,
        crate::plugins::sms::SmsAddress,
        crate::plugins::sms::SmsMessage,
        crate::plugins::sms::SmsThread,
        handlers::plugins::mpris::MprisPlayersResponse,
        handlers::plugins::mpris::MprisLocalPlayersResponse,
        handlers::plugins::mpris::MprisActionResponse,
        crate::plugins::mpris::MprisInfo,
        crate::plugins::mpris::PlayerCommand,
        crate::plugins::mpris::LocalPlayerState,
        handlers::plugins::contacts::ContactsSyncResponse,
        handlers::plugins::contacts::ContactsListResponse,
        crate::plugins::contacts::Contact,
        handlers::plugins::remotecommands::RemoteCommandTriggerResponse,
        handlers::plugins::remotecommands::RemoteCommandsEditResponse,
        handlers::plugins::notification::NotificationsListResponse,
        handlers::plugins::notification::NotificationSentResponse,
        handlers::plugins::notification::NotificationReplyResponse,
        handlers::plugins::notification::NotificationActionTriggeredResponse,
        handlers::plugins::notification::NotificationDismissedResponse,
        crate::plugins::notification::NotificationEntry,
        handlers::plugins::lock::LockCommandSentResponse,
        handlers::plugins::findmyphone::FindMyPhoneResponse,
        handlers::plugins::volume::VolumeControlSentResponse,
        handlers::plugins::volume::DeviceVolumeResponse,
        handlers::share::ShareFilesResponse,
        handlers::transfers::TransfersResponse,
        handlers::transfers::CancelledTransfer,
        crate::plugins::share::Transfer,
        crate::plugins::share::TransferState,
        crate::plugins::share::Direction,
        handlers::share::SharedFile,
        handlers::share::ShareFileSentResponse,
        handlers::share::ShareTextSentResponse,
        handlers::share::ShareUrlSentResponse,
        handlers::plugins::clipboard::ClipboardContentResponse,
        handlers::plugins::clipboard::ClipboardSetResponse,
        handlers::plugins::clipboard::SetClipboardRequest,
        handlers::plugins::clipboard::SendClipboardRequest,
        handlers::plugins::clipboard::ClipboardTakenResponse,
        handlers::plugins::systemvolume::LocalSinkControlResponse,
        handlers::plugins::remotecontrol::PointerActionSentResponse,
        handlers::plugins::remotekeyboard::KeypressSentResponse,
        handlers::plugins::remotekeyboard::RemoteKeyboardStatus,
        handlers::PingSentResponse,
        handlers::DeviceRemovedResponse,
        handlers::ConnectDeviceRequest,
        handlers::DeviceConnectedResponse,
        handlers::DeviceDisconnectedResponse,
        handlers::DeviceStateResponse,
        handlers::ConnectedDeviceEntry,
        handlers::ConnectedDevicesResponse,
    )),
    modifiers(&SecurityAddon, &ResponseNames),
    tags(
        (name = "health", description = "Service health check"),
        (name = "devices", description = "Device discovery and management"),
        (name = "computer", description = "This computer, as other devices see it, and looking for them"),
        (name = "pairing", description = "Device pairing operations"),
        (name = "events", description = "Server-Sent Events stream"),
        (name = "plugins", description = "Plugin information"),
        (name = "battery", description = "Battery monitoring"),
        (name = "sms", description = "SMS messaging"),
        (name = "clipboard", description = "Clipboard synchronization"),
        (name = "mpris", description = "Media player control"),
        (name = "telephony", description = "Telephony events"),
        (name = "lock", description = "Device lock control"),
        (name = "findmyphone", description = "Ring a paired device to locate it"),
        (name = "contacts", description = "Contacts synchronization"),
        (name = "volume", description = "Volume control"),
        (name = "systemvolume", description = "Local audio sink (systemvolume provider)"),
        (name = "notifications", description = "Notification management"),
        (name = "connectivity", description = "Connectivity report"),
        (name = "sftp", description = "SFTP filesystem browsing"),
        (name = "share", description = "File sharing"),
        (name = "remotecommands", description = "Remote commands management"),
        (name = "remotekeyboard", description = "Send keypresses to device"),
        (name = "virtualmonitor", description = "Use another computer as a monitor"),
    ),
    security(
        ("api_key" = [])
    ),
    info(
        title = "Rust Connect API",
        version = "0.1.0",
        description = "REST API for KDE Connect-compatible device management. Every endpoint except `GET /api/v1/health` requires the API key in an `x-api-key` header; `GET /api/v1/events` also accepts it as the `api_key` query parameter, for `EventSource` clients that cannot set headers.\n\n\
                       # Server-Sent Events\n\n\
                       `GET /api/v1/events` is a `text/event-stream` of four frame shapes:\n\n\
                       - **`event: snapshot`** (named) — first frame on every (re)connect. Data is the same JSON `GET /api/v1/devices` returns in its `data` envelope (full `pair_state` + `verification_key` overlay). Use it to render the device pane on connect and after a `lagged` frame, without a follow-up REST call.\n\n\
                       - **unnamed data frame** — `data: <json>\\n\\n` carrying one device or plugin event. The JSON object includes a `kind` discriminator (snake-cased `<enum>.<variant>`), the existing legacy `event_type`/`type` field for backward compatibility, and the original payload keys. Possible `kind` values: `device.discovered`, `device.state_changed`, `device.paired`, `device.unpaired`, `device.plugin_settings_changed`, `device.pair_requested`, `device.pairing_failed`, `device.connected`, `device.disconnected`, `device.removed`, `plugin.notification`, `plugin.battery`, `plugin.lock_update`, `plugin.ringing`, `plugin.virtual_monitor_update`, `plugin.connectivity_update`, `plugin.mpris_update`, `plugin.telephony_update`, `plugin.clipboard_update`, `plugin.clipboard_file`, `plugin.sftp_update`, `plugin.remote_keyboard_echo`, `plugin.remote_keyboard_state`, `plugin.remote_commands_update`, `plugin.share_text`, `plugin.share_url`, `plugin.transfer_update`, `plugin.system_volume_update`, `plugin.device_volume_update`, `plugin.sms_threads_update`, `plugin.contacts_update`.\n\n\
                       - **`event: lagged`** (named) — broadcast channel dropped `N` events before delivery. Data is `{\"dropped\": N}`, and the frame is followed in the same chunk by a fresh `snapshot`, so the client re-renders without a REST call.\n\n\
                       - **keepalive comment** — `: keepalive\\n\\n` every 15s. SSE consumers ignore comment lines; the wire sees traffic so a dead upstream surfaces as a closed connection within ~15s rather than a half-open socket.\n\n\
                       Snapshot, event, and lagged frames carry an `id: <n>` line: a per-connection counter that starts at 1 and has no gaps (keepalives carry none and consume none), for correlating frames in a client log. The drop signal is the `lagged` frame, not an id gap. `Last-Event-ID` resume is not implemented.",
    )
)]
pub struct ApiDoc;

/// Keeps the names the v1 description has always given its responses.
/// The generator names `ApiResponse<PairResponse>` after its parts; clients
/// made from the description know it as `PairResponseWrapper`.
struct ResponseNames;

impl ResponseNames {
    fn for_data(data: &str) -> String {
        match data {
            "DeviceListResponse" => "DevicesResponse".to_string(),
            "Device" => "DeviceResponse".to_string(),
            "PluginListResponse" => "PluginsResponse".to_string(),
            _ => format!("{data}Wrapper"),
        }
    }
}

impl Modify for ResponseNames {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.schemas = std::mem::take(&mut components.schemas)
                .into_iter()
                .map(|(name, schema)| match name.strip_prefix("ApiResponse_") {
                    Some(data) => (Self::for_data(data), schema),
                    None => (name, schema),
                })
                .collect();
        }
        let operations = openapi.paths.paths.values_mut().flat_map(|path| {
            [
                &mut path.get,
                &mut path.put,
                &mut path.post,
                &mut path.delete,
                &mut path.patch,
            ]
        });
        for response in operations
            .flatten()
            .flat_map(|operation| operation.responses.responses.values_mut())
        {
            let RefOr::T(response) = response else {
                continue;
            };
            for content in response.content.values_mut() {
                let RefOr::T(content) = content else {
                    continue;
                };
                if let Some(RefOr::Ref(to)) = &mut content.schema {
                    if let Some((at, data)) = to.ref_location.split_once("ApiResponse_") {
                        to.ref_location = format!("{at}{}", Self::for_data(data));
                    }
                }
            }
        }
    }
}

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "api_key",
                SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("x-api-key"))),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn test_openapi_spec_is_valid_json() {
        let spec = ApiDoc::openapi();
        let json = serde_json::to_value(&spec).expect("OpenAPI spec should serialize to JSON");
        assert!(json.is_object());
    }

    #[test]
    fn test_openapi_spec_contains_expected_paths() {
        let spec = ApiDoc::openapi();
        let paths = spec.paths.paths.keys().cloned().collect::<Vec<_>>();

        assert!(
            paths.iter().any(|p| p == "/api/v1/devices"),
            "missing /api/v1/devices"
        );
        assert!(
            paths.iter().any(|p| p == "/api/v1/devices/{device_id}"),
            "missing device detail path"
        );
        assert!(
            paths
                .iter()
                .any(|p| p == "/api/v1/devices/{device_id}/pair"),
            "missing pair path"
        );
        assert!(
            paths
                .iter()
                .any(|p| p == "/api/v1/devices/{device_id}/unpair"),
            "missing unpair path"
        );
        assert!(
            paths.iter().any(|p| p == "/api/v1/ping"),
            "missing /api/v1/ping"
        );
        assert!(
            paths.iter().any(|p| p == "/api/v1/plugins"),
            "missing /api/v1/plugins"
        );
    }

    /// Renaming a response breaks the clients made from the description.
    #[test]
    fn responses_keep_the_names_they_have_had_since_v1() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = spec["components"]["schemas"].as_object().unwrap();
        for (method, path, name) in [
            ("get", "/api/v1/devices", "DevicesResponse"),
            ("get", "/api/v1/devices/{device_id}", "DeviceResponse"),
            ("get", "/api/v1/plugins", "PluginsResponse"),
            (
                "post",
                "/api/v1/devices/{device_id}/pair",
                "PairResponseWrapper",
            ),
            ("post", "/api/v1/ping", "PingSentResponseWrapper"),
            (
                "get",
                "/api/v1/devices/{device_id}/plugins",
                "DevicePluginsResponseWrapper",
            ),
            (
                "put",
                "/api/v1/devices/{device_id}/plugins/{name}",
                "DevicePluginSwitchWrapper",
            ),
            (
                "get",
                "/api/v1/devices/{device_id}/settings",
                "DeviceSettingsWrapper",
            ),
            (
                "put",
                "/api/v1/devices/{device_id}/settings",
                "DeviceSettingsWrapper",
            ),
        ] {
            let body = &spec["paths"][path][method]["responses"]["200"]["content"];
            assert_eq!(
                body["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{name}"),
                "{method} {path}"
            );
            assert!(schemas.contains_key(name), "{name}");
        }
        let generated = spec.to_string().matches("ApiResponse_").count();
        assert_eq!(generated, 0, "a name made by the generator is left");
    }

    /// A client made from the description has to send the file's bytes.
    #[test]
    fn an_upload_is_described_as_a_file() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let body = &spec["paths"]["/api/v1/devices/{device_id}/share/send"]["post"]["requestBody"];
        let raw = &body["content"]["application/octet-stream"]["schema"];
        let form = &body["content"]["multipart/form-data"]["schema"];
        for schema in [raw, &form["properties"]["file"]] {
            assert_eq!(schema["type"], "string", "{body}");
            assert_eq!(schema["format"], "binary", "{body}");
        }
    }

    #[test]
    fn test_openapi_spec_documents_sse() {
        // Audit 2026-09-06 item 5: SSE moved from a deliberately
        // undocumented channel to a documented contract — the four
        // frame shapes (snapshot, data-with-kind, lagged, keepalive)
        // are listed in the OpenAPI info.description so a generated
        // TypeScript / OpenAPI consumer can wire the stream.
        let spec = ApiDoc::openapi();
        let description = spec
            .info
            .description
            .as_deref()
            .expect("OpenAPI info.description must include the SSE frame-shape contract");

        // The description must enumerate every frame shape and the
        // `kind` vocabulary — checked by the markers below.
        let markers = ["snapshot", "data", "kind", "lagged", "keepalive", "api_key"];
        for marker in markers
            .iter()
            .copied()
            .chain(crate::api::sse::ALL_KINDS.iter().copied())
        {
            assert!(
                description.contains(marker),
                "info.description must mention `{marker}` for the SSE contract; got: {description}"
            );
        }

        // The path itself must be in the spec (was deliberately excluded
        // before this audit; route_table_lint.rs was updated alongside).
        assert!(
            spec.paths.paths.contains_key("/api/v1/events"),
            "/api/v1/events must be in the OpenAPI spec's paths"
        );
    }

    /// The call times the API returns are in the published schema
    /// (review finding on #200: skip_deserializing hid them).
    #[test]
    fn test_openapi_call_schema_lists_the_times() {
        let json = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let props = &json["components"]["schemas"]["TelephonyInfo"]["properties"];
        for key in ["receivedAt", "endedAt", "phoneNumber", "event"] {
            assert!(props.get(key).is_some(), "{key} missing from {props}");
        }
    }

    /// Null is how a command is removed.
    #[test]
    fn test_openapi_lets_a_command_be_null() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = &spec["components"]["schemas"];
        let request = schemas["DeviceSettingsRequest"]["properties"]["commands"].clone();
        assert_eq!(
            request["additionalProperties"]["oneOf"],
            serde_json::json!([
                { "type": "null" },
                { "$ref": "#/components/schemas/CommandEntry" },
            ])
        );
    }

    #[test]
    fn test_openapi_spec_has_security_scheme() {
        let spec = ApiDoc::openapi();
        let components = spec
            .components
            .as_ref()
            .expect("spec should have components");
        assert!(
            components.security_schemes.contains_key("api_key"),
            "missing api_key security scheme"
        );
    }

    #[test]
    fn test_openapi_spec_title_and_version() {
        let spec = ApiDoc::openapi();
        assert_eq!(spec.info.title, "Rust Connect API");
        assert_eq!(spec.info.version, "0.1.0");
    }

    #[test]
    fn test_openapi_spec_has_all_tags() {
        let spec = ApiDoc::openapi();
        let tags = spec.tags.as_ref().expect("spec should have tags");
        let tag_names: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
        assert!(tag_names.contains(&"devices"));
        assert!(tag_names.contains(&"pairing"));
        assert!(tag_names.contains(&"plugins"));
    }

    #[test]
    fn test_openapi_spec_contains_share_text_and_url_paths() {
        let spec = ApiDoc::openapi();
        let paths = spec.paths.paths.keys().cloned().collect::<Vec<_>>();
        assert!(
            paths
                .iter()
                .any(|p| p == "/api/v1/devices/{device_id}/share/text"),
            "missing share/text path"
        );
        assert!(
            paths
                .iter()
                .any(|p| p == "/api/v1/devices/{device_id}/share/url"),
            "missing share/url path"
        );
    }
}
