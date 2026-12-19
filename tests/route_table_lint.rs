//! Route-table lint
//!
//! Honest surfaces: an advertised control that 404s is a defect of the same
//! class as an advertised capability with no backend. This file holds three
//! invariants, each with a clear pass condition and a clear failure message:
//!
//! 1. Every path declared in the generated OpenAPI spec is wired in the
//!    router, and every router path appears in the OpenAPI spec.
//!    (`test_router_paths_match_openapi_paths`)
//!
//! 2. Every `/api/v1/...` URL referenced from the web UI is wired in the
//!    router.
//!    (`test_ui_endpoints_are_wired`)
//!
//! 3. (Sanity) The OpenAPI spec and live router agree on the set of paths,
//!    the SSE channel (`/api/v1/events`) included since 2026-09-06.
//!    (`test_router_paths_match_openapi_paths`)
//!
//! Why this is a lint, not a runtime test: the routes a build compiles in
//! are the surface a caller sees; if the source declares a route but the
//! router doesn't, the next caller 404s. Catching it at `cargo test` time is
//! the gate this whole task is built for — "the next unwired button fails
//! CI".

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use rust_connect::api::openapi::ApiDoc;
use rust_connect::app::AppState;
use rust_connect::config::settings::AppSettings;
use rust_connect::plugins::tool::Tool;
use rust_connect::plugins::Plugin;
use utoipa::OpenApi;

/// Extract every `.route("...")` path string from a router source file.
/// Handles both the one-line form `.route("/path", method(handler))` and the
/// multi-line form where the path appears on the line following `.route(`.
fn extract_router_paths(source: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(".route(") {
            // One-line form: .route("path", method(...))
            if let Some(path) = quoted_first_string(rest) {
                paths.push(path.to_string());
                continue;
            }
            // Multi-line form: look for "path" on the next line.
            if let Some(next) = lines.peek() {
                let next_trimmed = next.trim_start();
                if let Some(path) = quoted_first_string(next_trimmed) {
                    paths.push(path.to_string());
                    lines.next();
                }
            }
        }
    }
    paths
}

/// Return the first `"..."`-quoted string slice in `s`, or None.
fn quoted_first_string(s: &str) -> Option<&str> {
    let start = s.find('"')?;
    let after = &s[start + 1..];
    let end_rel = after.find('"')?;
    Some(&after[..end_rel])
}

/// Locate the repo root from CARGO_MANIFEST_DIR (which is the crate root for
/// integration tests in this crate).
fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

/// True for paths that the lint treats as known divergences between the
/// router and the OpenAPI spec. Each entry here must have a written reason
/// in a comment above the function — adding a path to this list is the
/// equivalent of marking it `INTENTIONAL-DIVERGENCE` in the feature ledger.
fn is_excluded_path(path: &str) -> bool {
    // UI plumbing: mounted only when settings.ui_enabled; never carries
    // an OpenAPI annotation because it's not API surface. SSE used to
    // sit in this list (utoipa's earlier shapes couldn't model the
    // event stream); audit 2026-09-06 item 5 lifted it into the spec
    // as a documented contract, so the parity check now covers it.
    // The last two are always mounted: the description does not describe
    // itself, nor the script of the page that shows it.
    matches!(
        path,
        "/" | "/ui"
            | "/ui/"
            | "/ui/index.html"
            | "/api-docs/openapi.json"
            | "/docs/swagger-initializer.js"
    )
}

/// Every route in `src/api/router.rs` must appear in the OpenAPI spec, and
/// every OpenAPI path (the SSE channel included) must appear in the router.
/// Both write a path parameter as `{device_id}`.
#[test]
fn test_router_paths_match_openapi_paths() {
    let router_source = fs::read_to_string(repo_path("src/api/router.rs"))
        .expect("src/api/router.rs must be readable");
    let router_paths: BTreeSet<String> = extract_router_paths(&router_source)
        .into_iter()
        // UI routes are not part of the API surface and never appear in
        // OpenAPI by design; skip them. SSE used to be in this skip
        // list too (utoipa's earlier shapes couldn't model the event
        // stream); audit 2026-09-06 item 5 lifted it into the spec as
        // a documented contract, so the parity check now covers it.
        .filter(|p| !is_excluded_path(p))
        .collect();

    let openapi_spec = ApiDoc::openapi();
    let openapi_paths: BTreeSet<String> = openapi_spec.paths.paths.keys().cloned().collect();

    let only_in_router: BTreeSet<&String> = router_paths
        .iter()
        .filter(|p| !openapi_paths.contains(p.as_str()))
        .collect();
    assert!(
        only_in_router.is_empty(),
        "paths declared in router.rs but missing from the OpenAPI spec:\n  {}\n\
         either add the handler to src/api/openapi.rs `paths(...)` or \
         remove the route.",
        only_in_router
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );

    let only_in_openapi: BTreeSet<&String> = openapi_paths
        .iter()
        .filter(|p| !router_paths.contains(p.as_str()))
        .collect();
    assert!(
        only_in_openapi.is_empty(),
        "paths declared in the OpenAPI spec but missing from router.rs:\n  {}\n\
         either add the .route(\"...\", ...) entry to src/api/router.rs or \
         remove the OpenAPI annotation.",
        only_in_openapi
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}

/// The API paths in the web page's script: the string literals that start
/// with a slash, and those that start with `${API_BASE}`. Without the query.
fn extract_ui_paths(source: &str) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for (i, quote) in source.match_indices(['\'', '"', '`']) {
        let rest = &source[i + 1..];
        let rest = rest.strip_prefix("${API_BASE}").unwrap_or(rest);
        let is_path = rest
            .strip_prefix('/')
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_lowercase()));
        // The helpers that put the name they are given into a path.
        for (call, after) in [
            ("action(", ""),
            ("refreshData(", ""),
            ("requestData(", "/request"),
        ] {
            if let (true, Some(end)) = (source[..i].ends_with(call), rest.find(quote)) {
                let path = match &rest[..end] {
                    // These three have paths of their own.
                    "ping" | "notifications" | "clipboard" => continue,
                    "sms" if call == "refreshData(" => continue,
                    name => format!("/devices/${{id}}/{name}{after}"),
                };
                paths.insert(path);
            }
        }
        if let (true, Some(end)) = (is_path, rest.find(quote)) {
            let path = rest[..end].split('?').next().unwrap_or_default();
            // The value of API_BASE itself.
            if path != "/api/v1" {
                paths.insert(path.to_string());
            }
        }
    }
    paths
}

/// A `${...}` in a page path can stand for any one segment of a route.
fn is_wired(ui_path: &str, route: &str) -> bool {
    let Some(route) = route.strip_prefix("/api/v1") else {
        return false;
    };
    let (ui, route): (Vec<_>, Vec<_>) = (ui_path.split('/').collect(), route.split('/').collect());
    ui.len() == route.len()
        && ui
            .iter()
            .zip(&route)
            .all(|(u, r)| (u.starts_with("${") && u.ends_with('}')) || u == r)
}

/// Every API path in the web UI must be wired in the router. The UI is
/// built up by hand against these paths; an unwired path means the button
/// on the page silently 404s.
#[test]
fn test_ui_endpoints_are_wired() {
    let ui_source = fs::read_to_string(repo_path("src/api/ui/index.html"))
        .expect("src/api/ui/index.html must be readable");
    let router_source = fs::read_to_string(repo_path("src/api/router.rs"))
        .expect("src/api/router.rs must be readable");

    let ui_paths = extract_ui_paths(&ui_source);
    for known in [
        "/devices",
        "/events",
        "/devices/${device}/share/send",
        "/devices/${device}/lock",
        "/devices/${id}/battery",
        "/devices/${id}/mpris/request",
    ] {
        assert!(ui_paths.contains(known), "{known} not seen: {ui_paths:?}");
    }

    let routes = extract_router_paths(&router_source);
    let unwired: Vec<&String> = ui_paths
        .iter()
        .filter(|p| !routes.iter().any(|r| is_wired(p, r)))
        .collect();
    assert!(
        unwired.is_empty(),
        "the web page uses these paths, which the router does not have; \
         the matching button gets a 404: {unwired:?}"
    );
}

// =====================================================================
// Tool catalogue ratchets
//
// These tests pin the agent-facing surface at `GET /api/v1/tools`. The
// catalogue moved from a hand-written match in `list_tools` (audit
// 2026-09-06 §7) onto `Plugin::tools()`; both tests below are the
// witness for that move and the tripwire that catches a future
// drift in either direction.
// =====================================================================

/// First-segment after `/api/v1/devices/{device_id}/` in the router is the
/// plugin-ish segment we care about. Used to drive the ratchet below.
fn device_route_first_segment(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    // /api/v1/devices/{device_id}/<segment>[/...]
    //   0    1    2    3         4          5        ...
    if parts.len() >= 6 && parts[0..4] == ["", "api", "v1", "devices"] && parts[4].starts_with('{')
    {
        Some(parts[5].to_string())
    } else {
        None
    }
}

/// Audit 2026-09-06 §7: every registered plugin that owns a route under
/// `/api/v1/devices/{device_id}/<plugin-ish segment>` must advertise at
/// least one entry from `tools()`. The pin counts the plugins that own
/// such a route but DO NOT advertise — i.e. the catalogue drift.
///
/// Pin may only go down. New device-routed plugins SHOULD add a `tools()`
/// entry; the ratchet catches when one forgets. Removing the entry from a
/// plugin whose route was removed is the only sanctioned reason the pin
/// drops.
/// Every registered plugin, from the same `PluginRegistry` walk
/// `list_tools` performs (`plugin_registry.list()` then `get(name)`), after
/// the production loader has registered them. A plugin added tomorrow is
/// in the ratchet's subject set without anyone editing this file, and a
/// plugin constructed but never registered is not silently counted
/// (review findings on PR #41).
async fn every_registered_plugin() -> Vec<Arc<dyn Plugin>> {
    let temp_dir = tempfile::TempDir::new().expect("temp data dir");
    let settings = AppSettings::new_with_data_dir(temp_dir.path().to_path_buf());
    let state = AppState::new_without_input(settings).expect("AppState without desktop input");
    let state = Arc::new(state);
    state.init_plugins().await;
    let mut plugins = Vec::new();
    for name in state.plugin_registry.list().await {
        if let Some(plugin) = state.plugin_registry.get(&name).await {
            plugins.push(plugin);
        }
    }
    assert_eq!(
        plugins.len(),
        state.plugins.all().len(),
        "the registry must hold every plugin the loader built"
    );
    plugins
}

#[tokio::test]
async fn test_plugins_with_device_routes_advertise_tools_ratchet() {
    // Today's seven: sms, share, lock, remotekeyboard, findmyphone,
    // contacts, connectivity. Each owns at least one device route but
    // contributes no `tools()` entry. Pin = 7 (computed 2026-09-06). A
    // device route is one whose first segment after
    // `/api/v1/devices/{device_id}/` names a registered plugin; segments
    // like `connect`, `pair`, `state` name no plugin and are outside the
    // ratchet.
    const EXPECTED_PIN: usize = 7;

    let router_source = fs::read_to_string(repo_path("src/api/router.rs"))
        .expect("src/api/router.rs must be readable");
    let device_segments: BTreeSet<String> = extract_router_paths(&router_source)
        .into_iter()
        .filter_map(|p| device_route_first_segment(&p))
        .collect();

    let plugins = every_registered_plugin().await;
    let plugin_names: BTreeSet<String> = plugins.iter().map(|p| p.name().to_string()).collect();
    let routed_plugins: BTreeSet<&String> = device_segments
        .iter()
        .filter(|seg| plugin_names.contains(*seg))
        .collect();
    assert!(
        !routed_plugins.is_empty(),
        "no device-route segment names a registered plugin; the segment rule or the router changed"
    );

    let mut unserved: Vec<String> = plugins
        .iter()
        .filter(|p| routed_plugins.contains(&p.name().to_string()) && p.tools().is_empty())
        .map(|p| p.name().to_string())
        .collect();
    unserved.sort_unstable();

    assert_eq!(
        unserved.len(),
        EXPECTED_PIN,
        "ratchet pin drifted: today {} plugins own a device route but contribute no `tools()` entry — {unserved:?}; expected {} (pin may only go down; lower it in the same change that adds a tool)",
        unserved.len(),
        EXPECTED_PIN,
    );
}

/// Behaviour pin: the union of `tools()` across all plugins that
/// contribute an entry today, sorted and deduped by name. Any change to
/// that list (add, remove, rename, re-order) is a behavioural change to
/// `GET /api/v1/tools` and must be intentional — update the pin in the
/// same change.
#[tokio::test]
async fn test_list_tools_yields_todays_names_sorted() {
    const EXPECTED: &[&str] = &[
        "browse_sftp",
        "get_battery",
        "get_clipboard",
        "get_media",
        "get_notifications",
        "get_remotecommands",
        "get_telephony",
        "list_local_sinks",
        "ping_device",
        "start_virtual_monitor",
        "stop_virtual_monitor",
    ];

    let plugins = every_registered_plugin().await;

    let mut names: Vec<String> = plugins
        .iter()
        .flat_map(|p| p.tools())
        .map(|t: Tool| t.name)
        .collect();
    names.sort_unstable();
    names.dedup();

    let actual: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(
        actual, EXPECTED,
        "tool catalogue drifted; update the pin in the same change"
    );
}

/// Red test: `Plugin::tools()` default is empty. Plugins that don't
/// expose a REST route don't override, so the catalogue walk in
/// `list_tools` is a no-op for them. This test uses a stub plugin that
/// doesn't override; if the default ever changes this catches it.
#[test]
fn test_plugin_tools_default_is_empty() {
    use rust_connect::protocol::types::Packet;
    use rust_connect::utils::errors::Result;

    struct NoTools;

    #[async_trait::async_trait]
    impl Plugin for NoTools {
        fn name(&self) -> &str {
            "no-tools"
        }
        fn incoming_capabilities(&self) -> Vec<String> {
            vec![]
        }
        fn outgoing_capabilities(&self) -> Vec<String> {
            vec![]
        }
        async fn handle_packet(
            &self,
            _device_id: &str,
            _packet: Packet,
        ) -> Result<Option<Vec<Packet>>> {
            Ok(None)
        }
    }

    let plugin = NoTools;
    assert!(
        plugin.tools().is_empty(),
        "default Plugin::tools() must be empty; plugins that don't expose a REST route should not override"
    );
}
