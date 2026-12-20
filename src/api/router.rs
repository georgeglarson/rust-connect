//! API router
//!
//! Single Responsibility: Route mapping only.

use std::sync::Arc;

use axum::http::HeaderValue;
use axum::middleware;
use axum::routing::{delete, get, post, put};
use axum::Router;
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};
use utoipa_swagger_ui::SwaggerUi;

use crate::api::handlers;
use crate::api::middleware::request_logger;
use crate::app::AppState;

/// True for a bind address that only this host can reach. An unparseable
/// value (a hostname) counts as reachable, so the limiter stays on.
pub fn api_bind_is_loopback(api_bind: &str) -> bool {
    api_bind
        .parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

pub fn build_router(state: Arc<AppState>) -> Router {
    // CORS is deny-by-default: an empty allowed_origins list builds a layer
    // that matches no origin, so browsers get no Access-Control-Allow-Origin.
    // "*" opts in to any origin (see the field docs in settings.rs).
    let cors = if state.settings.allowed_origins.iter().any(|o| o == "*") {
        CorsLayer::new()
            .allow_origin(tower_http::cors::Any)
            .allow_methods(AllowMethods::list([
                axum::http::Method::GET,
                axum::http::Method::POST,
                axum::http::Method::DELETE,
                axum::http::Method::PUT,
                axum::http::Method::PATCH,
            ]))
            .allow_headers(AllowHeaders::list([
                axum::http::header::HeaderName::from_static("x-api-key"),
                axum::http::header::HeaderName::from_static("content-type"),
            ]))
    } else {
        let origins: Vec<HeaderValue> = state
            .settings
            .allowed_origins
            .iter()
            .filter_map(|o| o.parse::<HeaderValue>().ok())
            .collect();
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods(AllowMethods::list([
                axum::http::Method::GET,
                axum::http::Method::POST,
                axum::http::Method::DELETE,
                axum::http::Method::PUT,
                axum::http::Method::PATCH,
            ]))
            .allow_headers(AllowHeaders::list([
                axum::http::header::HeaderName::from_static("x-api-key"),
                axum::http::header::HeaderName::from_static("content-type"),
            ]))
    };

    let api_router = Router::new()
        .route("/api/v1/devices", get(handlers::list_devices))
        .route("/api/v1/devices/{device_id}", get(handlers::get_device))
        .route(
            "/api/v1/devices/{device_id}/pair",
            post(handlers::pair_device).delete(handlers::cancel_pairing),
        )
        .route(
            "/api/v1/devices/{device_id}/encryption",
            get(handlers::get_device_encryption),
        )
        .route(
            "/api/v1/devices/{device_id}/unpair",
            delete(handlers::unpair_device),
        )
        .route(
            "/api/v1/computer",
            get(handlers::get_computer).put(handlers::change_computer),
        )
        .route(
            "/api/v1/computer/choose-folder",
            post(handlers::choose_folder),
        )
        .route("/api/v1/computer/found", post(handlers::computer_found))
        .route(
            "/api/v1/computer/check-for-updates",
            post(handlers::check_for_updates),
        )
        .route(
            "/api/v1/report",
            get(handlers::get_report).put(handlers::change_report),
        )
        .route("/api/v1/report/log", get(handlers::get_report_log))
        .route("/api/v1/search", post(handlers::search))
        .route("/api/v1/page", post(handlers::get_page_address))
        .route("/api/v1/ping", post(handlers::send_ping))
        .route("/api/v1/plugins", get(handlers::list_plugins))
        .route(
            "/api/v1/devices/{device_id}/plugins",
            get(handlers::get_device_plugins),
        )
        .route(
            "/api/v1/devices/{device_id}/plugins/{name}",
            put(handlers::set_device_plugin_switch),
        )
        .route(
            "/api/v1/devices/{device_id}/settings",
            get(handlers::get_device_settings).put(handlers::set_device_settings),
        )
        .route(
            "/api/v1/plugins/capabilities",
            get(handlers::get_capabilities),
        )
        .route("/api/v1/tools", get(handlers::list_tools))
        .route("/api/v1/share/files", get(handlers::list_share_files))
        .route("/api/v1/transfers", get(handlers::list_transfers))
        .route("/api/v1/transfers/{id}", delete(handlers::cancel_transfer))
        .route("/api/v1/clipboard", get(handlers::get_clipboard))
        .route("/api/v1/clipboard", post(handlers::set_clipboard))
        .route(
            "/api/v1/devices/{device_id}/clipboard",
            post(handlers::send_clipboard),
        )
        .route(
            "/api/v1/devices/{device_id}/clipboard/take",
            post(handlers::take_clipboard),
        )
        .route(
            "/api/v1/devices/{device_id}/battery",
            get(handlers::get_device_battery),
        )
        .route(
            "/api/v1/devices/{device_id}/battery/request",
            post(handlers::request_device_battery),
        )
        .route(
            "/api/v1/devices/{device_id}/sms/threads",
            get(handlers::get_sms_threads),
        )
        .route(
            "/api/v1/devices/{device_id}/sms/threads/{thread_id}",
            get(handlers::get_sms_thread).delete(handlers::forget_sms_thread),
        )
        .route(
            "/api/v1/devices/{device_id}/sms/threads/{thread_id}/request",
            post(handlers::request_sms_thread),
        )
        .route(
            "/api/v1/devices/{device_id}/sms/request",
            post(handlers::request_sms_threads),
        )
        .route(
            "/api/v1/devices/{device_id}/sms/send",
            // Room for the attached files, which grow by a third.
            post(handlers::send_sms)
                .route_layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/v1/devices/{device_id}/sms/attachments/{part_id}",
            get(handlers::get_sms_attachment),
        )
        .route(
            "/api/v1/mpris/local-players",
            get(handlers::get_local_players),
        )
        .route(
            "/api/v1/devices/{device_id}/mpris",
            get(handlers::get_device_mpris),
        )
        .route(
            "/api/v1/devices/{device_id}/mpris/request",
            post(handlers::request_mpris),
        )
        .route(
            "/api/v1/devices/{device_id}/remotecommands",
            get(handlers::get_remotecommands),
        )
        .route(
            "/api/v1/devices/{device_id}/remotecommands/edit",
            post(handlers::edit_remotecommands),
        )
        .route(
            "/api/v1/devices/{device_id}/remotecommands/{key}/trigger",
            post(handlers::trigger_remotecommand),
        )
        .route(
            "/api/v1/devices/{device_id}/remotekeyboard",
            get(handlers::get_remotekeyboard),
        )
        .route(
            "/api/v1/devices/{device_id}/remotekeyboard/keypress",
            post(handlers::send_remotekeyboard_keypress),
        )
        .route(
            "/api/v1/devices/{device_id}/remotecontrol/pointer",
            post(handlers::send_remotecontrol_pointer),
        )
        .route(
            "/api/v1/devices/{device_id}/mpris/{player}/action",
            post(handlers::mpris_action),
        )
        .route(
            "/api/v1/devices/{device_id}/mpris/{player}/album-art",
            get(handlers::get_album_art),
        )
        .route(
            "/api/v1/devices/{device_id}/telephony",
            get(handlers::get_device_telephony),
        )
        .route(
            "/api/v1/devices/{device_id}/telephony/mute",
            post(handlers::mute_device_call),
        )
        .route(
            "/api/v1/devices/{device_id}/lock",
            get(handlers::get_device_lock).post(handlers::lock_device),
        )
        .route(
            "/api/v1/devices/{device_id}/virtualmonitor",
            get(handlers::get_virtual_monitor)
                .post(handlers::start_virtual_monitor)
                .delete(handlers::stop_virtual_monitor),
        )
        .route(
            "/api/v1/devices/{device_id}/findmyphone",
            post(handlers::find_my_phone),
        )
        .route(
            "/api/v1/devices/{device_id}/settings/notify-apps",
            get(handlers::get_notifying_apps),
        )
        .route(
            "/api/v1/devices/{device_id}/settings/commands",
            get(handlers::get_offered_commands),
        )
        .route(
            "/api/v1/devices/{device_id}/settings/ring-sound/play",
            post(handlers::ring_this_computer),
        )
        .route(
            "/api/v1/devices/{device_id}/contacts",
            get(handlers::get_contacts),
        )
        .route(
            "/api/v1/devices/{device_id}/contacts/{uid}/photo",
            get(handlers::get_contact_photo),
        )
        .route(
            "/api/v1/devices/{device_id}/contacts/sync",
            post(handlers::sync_contacts),
        )
        .route(
            "/api/v1/devices/{device_id}/volume",
            get(handlers::get_device_volume).post(handlers::set_volume),
        )
        .route("/api/v1/systemvolume/sinks", get(handlers::get_local_sinks))
        .route(
            "/api/v1/systemvolume/sinks/{name}/control",
            post(handlers::set_local_sink_control),
        )
        .route(
            "/api/v1/devices/{device_id}/sftp/request",
            post(handlers::request_sftp),
        )
        .route(
            "/api/v1/devices/{device_id}/sftp/browse",
            post(handlers::browse_files),
        )
        .route(
            "/api/v1/devices/{device_id}/sftp/mount",
            post(handlers::mount_sftp).delete(handlers::unmount_sftp),
        )
        .route(
            "/api/v1/devices/{device_id}/sftp",
            get(handlers::get_sftp_info),
        )
        .route(
            "/api/v1/devices/{device_id}/connectivity",
            get(handlers::get_device_connectivity),
        )
        .route(
            "/api/v1/devices/{device_id}",
            delete(handlers::delete_device),
        )
        .route(
            "/api/v1/devices/{device_id}/connect",
            post(handlers::connect_device),
        )
        .route(
            "/api/v1/devices/{device_id}/disconnect",
            post(handlers::disconnect_device),
        )
        .route(
            "/api/v1/devices/{device_id}/state",
            get(handlers::get_device_state),
        )
        .route(
            "/api/v1/devices/connected",
            get(handlers::list_connected_devices),
        )
        .route(
            "/api/v1/devices/{device_id}/share/send",
            // Files of any size: none of it is held in memory.
            post(handlers::send_file_to_device)
                .route_layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/api/v1/devices/{device_id}/share/text",
            post(handlers::send_text_to_device),
        )
        .route(
            "/api/v1/devices/{device_id}/share/url",
            post(handlers::send_url_to_device),
        )
        .route(
            "/api/v1/devices/{device_id}/notification",
            post(handlers::send_notification),
        )
        .route(
            "/api/v1/devices/{device_id}/notification/{notification_id}/reply",
            post(handlers::reply_notification),
        )
        .route(
            "/api/v1/devices/{device_id}/notification/{notification_id}/action",
            post(handlers::activate_notification_action),
        )
        .route(
            "/api/v1/devices/{device_id}/notification/{notification_id}/dismiss",
            post(handlers::dismiss_notification),
        )
        .route("/api/v1/notifications", get(handlers::get_notifications))
        .route(
            "/api/v1/devices/{device_id}/notification-icons/{icon_hash}",
            get(handlers::get_notification_icon),
        )
        .route("/api/v1/events", get(crate::api::sse::sse_events))
        // Inside the auth layer: what the API has is only for who has the
        // key (security-audit-2026-08 API-1).
        .route("/api-docs/openapi.json", get(handlers::get_description))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::api::middleware::auth_middleware,
        ));

    let mut router = Router::new()
        .route("/api/v1/health", get(handlers::health))
        // For a page that has no key yet: the code in its address stands in
        // for one.
        .route("/api/v1/page/sign-in", post(handlers::sign_in))
        // A browser opens a page without the key. These are the files of
        // Swagger UI; our script gets the description with the key.
        .route(
            "/docs/swagger-initializer.js",
            get(handlers::serve_docs_script),
        )
        .merge(SwaggerUi::new("/docs"))
        .merge(api_router)
        .layer(cors)
        .layer(middleware::from_fn(
            crate::api::middleware::security_headers,
        ));
    // The per-IP limiter only means something when more than one IP can
    // reach the API. On the default loopback bind every caller — agents,
    // the CLI, the web UI — is 127.0.0.1 and shared one 100/min bucket
    // (2026-09-06 audit B5); a non-loopback bind keeps it.
    if !api_bind_is_loopback(&state.settings.api_bind) {
        router = router.layer(middleware::from_fn(crate::api::middleware::rate_limiter));
    }
    router = router.layer(middleware::from_fn(request_logger));

    if state.settings.ui_enabled {
        router = router
            .route("/", get(handlers::redirect_to_ui))
            .route("/ui", get(handlers::serve_ui))
            .route("/ui/", get(handlers::serve_ui))
            .route("/ui/index.html", get(handlers::serve_ui));
    }

    router.with_state(state)
}
