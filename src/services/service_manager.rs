//! Service manager
//!
//! Single Responsibility: Start and stop long-running services (discovery, TCP listener, API).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::app::AppState;
use crate::protocol::discovery::Announcer;
use crate::protocol::DiscoveryService;
use crate::services::finding;
use crate::utils::{Error, Result};

/// Handles for all running services.
pub struct ServiceHandles {
    pub discovery: DiscoveryHandles,
    pub tcp: Option<tokio::task::JoinHandle<()>>,
    pub api: Option<tokio::task::JoinHandle<()>>,
}

/// Handles for the discovery service.
pub struct DiscoveryHandles {
    pub listen_handle: tokio::task::JoinHandle<()>,
    /// mDNS announce + browse (None when the mDNS daemon failed to start —
    /// UDP broadcast discovery still stands).
    pub mdns_handle: Option<tokio::task::JoinHandle<()>>,
    /// Network-change reactor (Task 2.2, vk #994): watches for interface/
    /// address changes and suspend/resume, re-announcing on each debounced
    /// event.
    pub network_change_handle: tokio::task::JoinHandle<()>,
    /// Bounded UDP-broadcast fallback (Task 2.2 piece 3, vk #994): fills
    /// the gap when mDNS is down and no device is connected. See
    /// `services::broadcast_fallback` module docs for the policy.
    pub fallback_handle: tokio::task::JoinHandle<()>,
    pub finding_handle: tokio::task::JoinHandle<()>,
}

/// A port that was taken meanwhile is tried again after this long.
const HEAR_AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Starts all services and returns their handles.
pub async fn start_services(
    state: Arc<AppState>,
    shutdown: CancellationToken,
) -> Result<ServiceHandles> {
    // Before anything is announced: a daemon that cannot start stays quiet.
    let api_listener = bind_api(&state).await?;
    let (tcp_listener, actual_port) =
        crate::protocol::listener::TcpListenerService::bind_port(state.settings.tcp_port)
            .await
            .map_err(|e| crate::utils::errors::Error::ConnectionError(e.to_string()))?;

    info!(
        port = actual_port,
        preferred = state.settings.tcp_port,
        event = "tcp_listener_bound",
        "TCP listener bound"
    );

    // What this computer announces carries the port it really listens on.
    state.connection_manager.set_tcp_port(actual_port);

    let discovery = start_discovery(&state, shutdown.clone()).await?;
    let tcp = start_tcp_listener(&state, tcp_listener, shutdown.clone());
    let api = api_listener.map(|listener| serve_api(&state, listener, shutdown.clone()));

    info!(event = "daemon_ready", "Daemon ready - all systems active");

    Ok(ServiceHandles {
        discovery,
        tcp,
        api,
    })
}

/// Stops all services and persists state to disk. Returns once devices have
/// seen that this computer is gone.
pub async fn stop_services(handles: ServiceHandles, state: &Arc<AppState>) {
    let timeout = std::time::Duration::from_secs(5);
    let _ = tokio::time::timeout(timeout, handles.discovery.listen_handle).await;
    if let Some(h) = handles.discovery.mdns_handle {
        let _ = tokio::time::timeout(timeout, h).await;
    }
    let _ = tokio::time::timeout(timeout, handles.discovery.network_change_handle).await;
    let _ = tokio::time::timeout(timeout, handles.discovery.fallback_handle).await;
    let _ = tokio::time::timeout(timeout, handles.discovery.finding_handle).await;
    if let Some(h) = handles.tcp {
        let _ = tokio::time::timeout(timeout, h).await;
    }
    if let Some(h) = handles.api {
        let _ = tokio::time::timeout(timeout, h).await;
    }

    if let Err(e) = state.registry.save_to_disk().await {
        warn!(error = %e, "Failed to persist device registry on shutdown");
    }
    if let Err(e) = state.pairing_handler.save_to_disk().await {
        warn!(error = %e, "Failed to persist pairing state on shutdown");
    }
    super::stay_away::stay_away(&state.connection_manager).await;
}

async fn ears(state: &AppState) -> Result<DiscoveryService> {
    let cm = &state.connection_manager;
    let identity = cm
        .get_identity()
        .ok_or_else(|| Error::Internal("this computer has no identity yet".into()))?;
    let ears = DiscoveryService::new(identity, state.settings.udp_port).await?;
    Ok(ears.with_asked(cm.asked.clone()))
}

/// Listen for devices that announce themselves, with no port open while the
/// network is turned off.
async fn hear(
    state: Arc<AppState>,
    mut bound: Option<DiscoveryService>,
    shutdown: CancellationToken,
) {
    let cm = &state.connection_manager;
    let hearing = async {
        loop {
            cm.network_turned(true).await;
            let listening = match bound.take() {
                Some(bound) => bound,
                None => match ears(&state).await {
                    Ok(again) => again,
                    Err(error) => {
                        warn!(%error, event = "discovery_not_on", "Could not listen for devices again; trying on");
                        tokio::time::sleep(HEAR_AGAIN).await;
                        continue;
                    }
                },
            };
            let told = state.clone();
            let found = move |identity, at| {
                super::discovery_handlers::on_device_discovered(told.clone(), identity, at)
            };
            tokio::select! {
                () = cm.network_turned(false) => {}
                () = listening.start_listening(found, shutdown.clone()) => return,
            }
        }
    };
    tokio::select! {
        () = shutdown.cancelled() => {}
        () = hearing => {}
    }
}

async fn start_discovery(
    state: &Arc<AppState>,
    shutdown: CancellationToken,
) -> Result<DiscoveryHandles> {
    // Bound here the first time: a daemon that cannot listen does not start.
    let ears = match state.connection_manager.uses_network() {
        true => Some(ears(state).await?),
        false => None,
    };
    let listen_handle = tokio::spawn(hear(state.clone(), ears, shutdown.clone()));

    info!(event = "discovery_ready", "Discovery service initialized");

    // mDNS: the PRIMARY discovery channel in both reference implementations
    // (see protocol::mdns_discovery docs). A resolve tells us where a peer
    // is; we answer with our UDP identity and they dial us — the same
    // handshake a UDP broadcast starts. Failure to start mDNS (no
    // multicast on the host) degrades to UDP-only — never fatal.
    let mdns: Option<Arc<crate::protocol::mdns_discovery::MdnsDiscoveryService>> =
        match crate::protocol::mdns_discovery::MdnsDiscoveryService::new() {
            Ok(mdns) => Some(Arc::new(mdns)),
            Err(e) => {
                warn!(error = %e, event = "mdns_start_failed", "mDNS discovery unavailable, continuing with UDP broadcast only");
                None
            }
        };

    // Tracks mDNS health for the broadcast-fallback policy (Task 2.2
    // piece 3, vk #994 — see services::broadcast_fallback module docs).
    // Starts false when mDNS failed to start at all; flipped false again
    // below if its run task ever exits before shutdown was requested.
    let mdns_healthy = Arc::new(AtomicBool::new(mdns.is_some()));

    let mdns_handle = mdns.clone().map(|mdns| {
        let (state, state_clone) = (state.clone(), state.clone());
        let mdns_shutdown = shutdown.clone();
        let mdns_healthy = mdns_healthy.clone();
        tokio::spawn(async move {
            mdns.run(
                move |peer| {
                    super::discovery_handlers::on_mdns_device_resolved(state_clone.clone(), peer)
                },
                state.connection_manager.network.subscribe(),
                mdns_shutdown.clone(),
            )
            .await;
            if !mdns_shutdown.is_cancelled() {
                // The run loop only returns early (before shutdown was
                // requested) when browsing failed to start or the daemon
                // channel closed — i.e. mDNS died on its own. See
                // MdnsDiscoveryService::run's doc comment for the exact
                // exit paths.
                mdns_healthy.store(false, Ordering::Relaxed);
                warn!(
                    event = "mdns_died",
                    "mDNS discovery stopped unexpectedly; UDP broadcast fallback will engage"
                );
            }
        })
    });

    let announcer = Announcer::on(state.settings.udp_port);
    state.finding.announce_with(announcer, mdns);
    // As upstream on start (kdeconnect-kde lanlinkprovider.cpp:149;
    // kdeconnect-android LanLinkProvider.java:567). Not waited for: an
    // address to look up can take a while.
    let announcing = state.clone();
    tokio::spawn(async move { finding::announce(&announcing).await });
    let finding_handle = tokio::spawn(finding::keep_looking(state.clone(), shutdown.clone()));

    // Network-change reactor (Task 2.2, vk #994): re-announce (UDP
    // broadcast once + mDNS reannounce) on a debounced network-change
    // event, closing the mdns_discovery.rs "restart announcing on network
    // change" TODO.
    let network_change_handle =
        crate::services::discovery_coordinator::spawn_network_change_reactor(
            state.clone(),
            shutdown.clone(),
        );

    // Bounded UDP-broadcast fallback (Task 2.2 piece 3, vk #994):
    // broadcasts on a backoff schedule ONLY while mDNS is down and no
    // device is connected. Replaces the old unconditional 60s-forever
    // broadcast loop (parity-checklist.md "Broadcast cadence" row) — a
    // healthy host now broadcasts only on start and on network change,
    // matching both references, with this as the documented divergence
    // covering mDNS absence. See services::broadcast_fallback module
    // docs for the full policy and its rationale.
    let fallback_handle =
        tokio::spawn(crate::services::broadcast_fallback::run_broadcast_fallback(
            state.clone(),
            mdns_healthy,
            shutdown.clone(),
        ));

    Ok(DiscoveryHandles {
        listen_handle,
        mdns_handle,
        network_change_handle,
        fallback_handle,
        finding_handle,
    })
}

fn start_tcp_listener(
    state: &Arc<AppState>,
    listener: tokio::net::TcpListener,
    shutdown: CancellationToken,
) -> Option<tokio::task::JoinHandle<()>> {
    let state = state.clone();
    Some(tokio::spawn(async move {
        let svc = crate::protocol::listener::TcpListenerService::new(state);
        if let Err(e) = svc.run_from_bound(listener, shutdown).await {
            warn!(error = %e, event = "tcp_listener_error", "TCP listener error");
        }
    }))
}

/// The API's port, or an error if it is taken. `None` without an API.
async fn bind_api(state: &AppState) -> Result<Option<tokio::net::TcpListener>> {
    if !state.settings.api_enabled {
        return Ok(None);
    }
    let api_port = state.settings.api_port;
    let api_bind = state.settings.api_bind.as_str();
    // Tuple form so IPv6 bind addresses ("::1") get correct bracket handling;
    // format!("{}:{}") would produce invalid "::1:9090".
    let listener = tokio::net::TcpListener::bind((api_bind, api_port))
        .await
        .map_err(|error| {
            Error::ConnectionError(format!(
                "failed to bind API port {api_port} on {api_bind}: {error}; another rust-connect instance is already running"
            ))
        })?;
    info!(
        bind = %api_bind,
        port = api_port,
        event = "api_server_starting",
        "Starting API server"
    );
    Ok(Some(listener))
}

fn serve_api(
    state: &Arc<AppState>,
    listener: tokio::net::TcpListener,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let api_state = state.clone();
    let router = crate::api::build_router(api_state);

    if state.settings.api_keys.is_empty() {
        warn!(
            event = "api_no_keys_configured",
            "No API keys configured: the API will reject ALL authenticated requests"
        );
    }

    tokio::spawn(async move {
        // into_make_service_with_connect_info provides ConnectInfo<SocketAddr>;
        // the rate limiter buckets per client IP and breaks without it.
        // A4 (2026-09-02 audit): without graceful shutdown this task never
        // ended and every daemon stop paid a 5 s join timeout for it.
        if let Err(e) = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
        {
            tracing::error!(error = %e, event = "api_server_failed", "API server stopped");
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::config::settings::AppSettings;

    const OUR_ID: &str = "svc-mgr-our-device-aaaaaaaaaaaaaaa";

    fn test_state() -> (Arc<AppState>, tempfile::TempDir) {
        let temp_dir = tempfile::TempDir::new().expect("Value expected to be present");
        let settings = AppSettings::new_with_data_dir(temp_dir.path().to_path_buf());
        let state =
            Arc::new(AppState::new_without_input(settings).expect("Value expected to be present"));
        state.connection_manager.set_device_identity(OUR_ID, "Us");
        (state, temp_dir)
    }

    /// As the system has it.
    fn is_open(port: u16) -> bool {
        let sockets = std::fs::read_to_string("/proc/net/udp").expect("sockets");
        sockets.contains(&format!("0100007F:{port:04X} "))
    }

    #[tokio::test]
    async fn no_port_is_open_for_devices_while_the_network_is_off() {
        let (base_state, _t) = test_state();
        let free = std::net::UdpSocket::bind("127.0.0.1:0").expect("a port");
        let port = free.local_addr().expect("address").port();
        drop(free);
        let mut settings = base_state.settings.clone();
        settings.udp_port = port;
        let state = Arc::new(AppState::new_without_input(settings).expect("state"));
        state.connection_manager.set_device_identity(OUR_ID, "Us");
        let network = &state.connection_manager.network;
        network.send_replace(false);
        let shutdown = CancellationToken::new();
        let hearing = tokio::spawn(hear(state.clone(), None, shutdown.clone()));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!is_open(port));
        for on in [true, false, true] {
            network.send_replace(on);
            crate::plugins::desktop_popup::fake::until(|| is_open(port) == on).await;
        }
        shutdown.cancel();
        hearing.await.expect("ended");
        assert!(!is_open(port));
    }

    #[tokio::test]
    async fn test_start_services_fails_when_api_port_is_taken() {
        let (base_state, _t) = test_state();
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Value expected to be present");
        let port = occupied
            .local_addr()
            .expect("Value expected to be present")
            .port();

        let mut settings = base_state.settings.clone();
        settings.tcp_port = 0;
        settings.udp_port = 0;
        settings.api_bind = "127.0.0.1".to_string();
        settings.api_port = port;
        let state =
            Arc::new(AppState::new_without_input(settings).expect("Value expected to be present"));
        state.connection_manager.set_device_identity(OUR_ID, "Us");
        let shutdown = CancellationToken::new();

        let error = match start_services(state, shutdown).await {
            Ok(_) => panic!("an enabled API port conflict must be fatal"),
            Err(error) => error,
        };

        assert!(error.to_string().contains(&port.to_string()));
        assert!(error
            .to_string()
            .contains("another rust-connect instance is already running"));
    }
    /// A4 (2026-09-02 audit): every stop of the daemon took exactly 15 s
    /// because the discovery listen loop, the TCP accept loop and the API
    /// server never observed the shutdown token, so `stop_services` burned
    /// three 5 s join timeouts before persisting anything. A cancelled
    /// token must bring every service task home promptly.
    #[tokio::test]
    async fn test_stop_services_returns_promptly_after_shutdown() {
        let (base_state, _t) = test_state();
        let mut settings = base_state.settings.clone();
        settings.tcp_port = 0;
        settings.udp_port = 0;
        settings.api_bind = "127.0.0.1".to_string();
        settings.api_port = 0;
        let state =
            Arc::new(AppState::new_without_input(settings).expect("Value expected to be present"));
        state.connection_manager.set_device_identity(OUR_ID, "Us");
        let shutdown = CancellationToken::new();

        let handles = start_services(state.clone(), shutdown.clone())
            .await
            .expect("services must start on ephemeral ports");

        shutdown.cancel();
        let started = std::time::Instant::now();
        stop_services(handles, &state).await;
        let took = started.elapsed();
        assert!(
            took < std::time::Duration::from_secs(2),
            "stop_services took {took:?}; the service tasks are not observing the shutdown token"
        );

        // Somebody was there until now.
        let shutdown = CancellationToken::new();
        let handles = start_services(state.clone(), shutdown.clone())
            .await
            .expect("services must start again");
        shutdown.cancel();
        drop(state.connection_manager.closing.begin());
        let closed = std::time::Instant::now();
        stop_services(handles, &state).await;
        assert!(closed.elapsed() >= std::time::Duration::from_millis(600));
    }
}
