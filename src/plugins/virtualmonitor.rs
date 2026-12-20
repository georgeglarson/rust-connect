//! One computer as an extra monitor of another
//!
//! Single Responsibility: the virtual monitors made here for devices, and
//! showing here the one a device makes. `plugins/virtualmonitor` in
//! kdeconnect-kde, whose programs it uses: KRDP makes the monitor
//! (`server`), and any program for `rdp:` links, such as KRDC, shows it. KDE
//! Connect's phone application has no part in this.

mod certificate;
mod server;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use rand::Rng;
use serde::Serialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::desktop_popup::DesktopPopups;
use super::events::{PluginEvent, PluginEventBroadcaster};
use super::peer_value::{self, action, display};
use super::plugin::Plugin;
use super::{Tool, ToolParameter};
use crate::config::alerts::Occasion;
use crate::protocol::connection::ConnectionManager;
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};
use crate::utils::screens::Screen;
pub(crate) use server::{Desktop, Ended, ThisDesktop};

pub const PLUGIN_NAME: &str = "virtualmonitor";
/// What a device can do, or that it could not.
const ABOUT: &str = "kdeconnect.virtualmonitor";
/// Show this.
const REQUEST: &str = "kdeconnect.virtualmonitor.request";

/// Where upstream starts to count.
const FIRST_PORT: u16 = 5901;

/// As often as upstream.
const TRIES: usize = 5;

/// What a device says of itself.
#[derive(Debug, Clone, Default, PartialEq)]
struct Peer {
    /// The size of its screen as `1920x1080@1.5`.
    screen: Option<String>,
    /// Whether it has a program to show a monitor with.
    shows: bool,
    session: Option<Session>,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
struct Session(CancellationToken, u64);

impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        self.1 == other.1
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct MonitorStatus {
    /// Whether the device is a monitor of this computer now.
    pub active: bool,
    /// Whether this computer has what makes one (KRDP).
    pub available: bool,
    /// Why the last one could not be made, or ended.
    pub last_error: Option<String>,
}

#[derive(Clone, Default)]
pub struct VirtualMonitorPlugin {
    peers: Arc<Mutex<HashMap<String, Peer>>>,
    /// None until [`Self::enable_session_backend`]: no test may make a
    /// monitor, or open a program, on the desktop of whoever runs it.
    desktop: Arc<OnceLock<Arc<dyn Desktop>>>,
    popups: Arc<DesktopPopups>,
    events: Option<Arc<PluginEventBroadcaster>>,
    connections: Option<Arc<ConnectionManager>>,
}

impl VirtualMonitorPlugin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_popups(mut self, popups: Arc<DesktopPopups>) -> Self {
        self.popups = popups;
        self
    }

    pub fn with_events(mut self, events: Arc<PluginEventBroadcaster>) -> Self {
        self.events = Some(events);
        self
    }

    pub fn with_connection_manager(mut self, connections: Arc<ConnectionManager>) -> Self {
        self.connections = Some(connections);
        self
    }

    /// Called from the production entry point only.
    pub fn enable_session_backend(&self, data_dir: &std::path::Path) {
        self.use_desktop(Arc::new(ThisDesktop {
            folder: data_dir.join("virtual-monitor"),
        }));
    }

    pub(crate) fn use_desktop(&self, desktop: Arc<dyn Desktop>) {
        let _ = self.desktop.set(desktop);
    }

    fn peers(&self) -> MutexGuard<'_, HashMap<String, Peer>> {
        self.peers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn status(&self, device_id: &str) -> MonitorStatus {
        let peer = self.peers().get(device_id).cloned().unwrap_or_default();
        MonitorStatus {
            active: peer.session.is_some(),
            available: self.desktop.get().is_some_and(|d| d.has_server()),
            last_error: peer.last_error,
        }
    }

    /// What it tells a device when it connects (virtualmonitorplugin.cpp:99-122).
    async fn about(desktop: Arc<dyn Desktop>) -> Packet {
        let shows = desktop.opens("rdp").await;
        let has_server = desktop.has_server();
        // It waits for the desktop.
        let screens = tokio::task::spawn_blocking(move || desktop.screens());
        let screens = screens.await.ok().and_then(std::io::Result::ok);
        let first = screens.and_then(|screens| screens.first().copied());
        let resolutions: Vec<Value> = first.iter().map(resolution).collect();
        let body = json!({
            "resolutions": resolutions,
            "supports_rdp": shows,
            "supports_virt_mon": has_server,
        });
        Packet::new(ABOUT.to_string(), body)
    }

    /// Make the device a monitor of this computer. It answers once the
    /// making has begun; how that goes on is in [`Self::status`].
    pub fn start(&self, device_id: &str) -> std::result::Result<(), String> {
        self.stop(device_id);
        let begun = self.begin(device_id);
        if let Err(why) = &begun {
            let mut peers = self.peers();
            peers.entry(device_id.to_string()).or_default().last_error = Some(why.clone());
        }
        self.tell(device_id);
        begun
    }

    fn begin(&self, device_id: &str) -> std::result::Result<(), String> {
        let desktop = self.desktop.get().filter(|d| d.has_server());
        let mut peers = self.peers();
        let peer = peers.entry(device_id.to_string()).or_default();
        let mut missing = Vec::new();
        if desktop.is_none() {
            missing.push(text!(
                "This computer needs KRDP (the program krdpserver) for that."
            ));
        }
        if !peer.shows {
            missing.push(text!(
                "The device has no program for remote desktops, such as KRDC."
            ));
        }
        if peer.screen.is_none() {
            missing.push(text!("The device has not said how large its screen is."));
        }
        let (Some(desktop), Some(screen), true) = (desktop, peer.screen.clone(), peer.shows) else {
            return Err(missing.join(" "));
        };
        let session = Session(CancellationToken::new(), rand::random());
        // Another start may have been faster.
        if let Some(other) = peer.session.replace(session.clone()) {
            other.0.cancel();
        }
        peer.last_error = None;
        let (this, desktop) = (self.clone(), desktop.clone());
        let device_id = device_id.to_string();
        tokio::spawn(async move {
            let ended = this.run(&*desktop, &device_id, &screen, &session.0).await;
            this.ends(&device_id, &session, ended).await;
        });
        Ok(())
    }

    pub fn stop(&self, device_id: &str) {
        let mut peers = self.peers();
        let Some(session) = peers.get_mut(device_id).and_then(|p| p.session.take()) else {
            return;
        };
        drop(peers);
        session.0.cancel();
        info!(device_id = %device_id, event = "virtual_monitor_stopped", "The device is no longer a monitor");
        self.tell(device_id);
    }

    /// Until it is stopped, or why it ended.
    async fn run(
        &self,
        desktop: &dyn Desktop,
        device_id: &str,
        screen: &str,
        stop: &CancellationToken,
    ) -> std::result::Result<(), String> {
        let mut tries = 0;
        loop {
            tries += 1;
            let port = (FIRST_PORT..=u16::MAX).find(|port| !desktop.is_taken(*port));
            let port = port.ok_or(text!("No port is free."))?;
            let password = password();
            let ready = async {
                let sent = self.request(device_id, port, &password).await;
                info!(device_id = %device_id, port, sent, event = "virtual_monitor_started", "Asked the device to show a monitor of this computer");
                sent
            };
            let ready = Box::pin(ready);
            match desktop.serve(screen, port, &password, ready, stop).await {
                Ended::Stopped => return Ok(()),
                // Another program was faster with the port, or it crashed.
                Ended::Failed { crashed, .. }
                    if tries < TRIES && (crashed || desktop.is_taken(port)) => {}
                Ended::Failed { why, .. } => return Err(why.replace(&password, "…")),
            }
        }
    }

    async fn request(&self, device_id: &str, port: u16, password: &str) -> bool {
        let body = json!({
            "protocol": "rdp",
            "username": server::USER,
            "password": password,
            // Text, as upstream sends it.
            "port": port.to_string(),
        });
        self.sends(device_id, &Packet::new(REQUEST.to_string(), body))
            .await
    }

    async fn sends(&self, device_id: &str, packet: &Packet) -> bool {
        let Some(connections) = &self.connections else {
            return false;
        };
        let device = device_id.to_string();
        let sent = connections.send_packet_from(PLUGIN_NAME, &device, packet);
        match sent.await {
            Ok(()) => true,
            // A phone, most of the time.
            Err(Error::CapabilityNotSupported { .. }) => false,
            Err(error) => {
                warn!(device_id = %device_id, error = %error, event = "virtual_monitor_not_sent", "Could not tell the device about monitors");
                false
            }
        }
    }

    async fn ends(
        &self,
        device_id: &str,
        session: &Session,
        ended: std::result::Result<(), String>,
    ) {
        {
            let mut peers = self.peers();
            let peer = peers.get_mut(device_id);
            let Some(peer) = peer.filter(|p| p.session.as_ref() == Some(session)) else {
                return;
            };
            peer.session = None;
            peer.last_error = ended.clone().err();
        }
        self.tell(device_id);
        if let Err(why) = ended {
            self.failed(device_id, &why).await;
        }
    }

    async fn failed(&self, device_id: &str, why: &str) {
        warn!(device_id = %device_id, why, event = "virtual_monitor_failed", "The device could not be a monitor");
        let summary = |name: &str| tr!("{name} is not a monitor", name);
        self.popups
            .show(
                device_id,
                Occasion::Problem,
                summary,
                crate::l10n::text(why),
            )
            .await;
    }

    fn tell(&self, device_id: &str) {
        if let Some(events) = &self.events {
            let status = self.status(device_id);
            events.broadcast(PluginEvent::VirtualMonitorUpdate {
                device_id: device_id.to_string(),
                active: status.active,
                last_error: status.last_error,
            });
        }
    }

    /// The device has a monitor for this computer to show. `None` once it is
    /// opened, else why not.
    async fn shows(&self, device_id: &str, body: &Value) -> Result<Option<&'static str>> {
        let text = Value::as_str;
        let protocol = |v| text(v).filter(|p| ["rdp", "vnc"].contains(p));
        // Any other kind of link would open any program here.
        let protocol = action(device_id, body, "protocol", protocol)?.unwrap_or("rdp");
        let user = action(device_id, body, "username", text)?.unwrap_or(server::USER);
        let port = action(device_id, body, "port", port)?.unwrap_or(FIRST_PORT);
        let Some(password) = peer_value::secret(device_id, body, "password", text)? else {
            return Err(peer_value::refuse(device_id, "password", "none"));
        };
        let Some(desktop) = self.desktop.get() else {
            return Ok(Some(text!("It has no desktop.")));
        };
        let device = device_id.to_string();
        let address = match &self.connections {
            Some(connections) => connections.get_peer_addr(&device).await,
            None => None,
        };
        let Some(address) = address else {
            return Ok(Some(text!("It is not on a network with this one.")));
        };
        if !desktop.opens(protocol).await {
            let summary = |name: &str| tr!("{name} wants to use this screen", name);
            let body = tr!("That needs a program for remote desktops, such as KRDC.");
            self.popups
                .show(device_id, Occasion::Problem, summary, body)
                .await;
            return Ok(Some(text!("It has no program for remote desktops.")));
        }
        let host = crate::protocol::address::with_port(address, port);
        let encoded = crate::utils::file_url::encode;
        let (user, password) = (encoded(user.as_bytes()), encoded(password.as_bytes()));
        // The sign before the network card's number has a meaning in a link.
        let at = host.to_string().replace('%', "%25");
        let url = format!("{protocol}://{user}:{password}@{at}");
        info!(device_id = %device_id, %host, event = "virtual_monitor_shown", "Showing a monitor of the device");
        let opened = desktop.open(&url).await;
        Ok((!opened).then_some(text!("It could not open the program for remote desktops.")))
    }

    async fn hears_about(&self, device_id: &str, body: &Value) {
        let flag = |key| display(device_id, body, key, Value::as_bool);
        let shows = flag("supports_rdp");
        let screen = display(device_id, body, "resolutions", screen);
        // Upstream sends the number 0.
        let failed = body.get("failed").filter(|failed| !failed.is_null());
        {
            let mut peers = self.peers();
            let peer = peers.entry(device_id.to_string()).or_default();
            peer.screen = screen.or(peer.screen.take());
            // Nothing is said of it when something failed.
            peer.shows = shows.unwrap_or(peer.shows && failed.is_some());
        }
        let Some(failed) = failed else {
            return;
        };
        let why = failed.as_str().filter(|why| !why.is_empty());
        let why: String = why.unwrap_or(text!("The device could not show it.")).into();
        let why: String = why.chars().filter(|c| !c.is_control()).take(300).collect();
        self.stop(device_id);
        self.peers()
            .entry(device_id.to_string())
            .or_default()
            .last_error = Some(why.clone());
        self.tell(device_id);
        self.failed(device_id, &why).await;
    }
}

fn password() -> String {
    // As long as upstream's. KRDP takes no longer ones.
    let mut password = format!("{:032x}", rand::thread_rng().gen::<u128>());
    password.truncate(20);
    password
}

fn resolution(screen: &Screen) -> Value {
    let scale = screen.scale();
    let pixels = |units: i32| (f64::from(units) * scale).round() as i32;
    let (width, height) = (pixels(screen.width), pixels(screen.height));
    json!({ "resolution": format!("{width}x{height}"), "scale": scale })
}

/// The first of `resolutions`, as KRDP takes it.
fn screen(resolutions: &Value) -> Option<String> {
    let first = resolutions.as_array()?.first()?;
    let (width, height) = first.get("resolution")?.as_str()?.split_once('x')?;
    let pixels = |text: &str| {
        let is_number = text.bytes().all(|b| b.is_ascii_digit());
        let pixels: u32 = text.parse().ok().filter(|_| is_number)?;
        (1..=32768).contains(&pixels).then_some(pixels)
    };
    let (width, height) = (pixels(width)?, pixels(height)?);
    let scale = first.get("scale").map_or(Some(1.0), Value::as_f64)?;
    (0.1..=10.0)
        .contains(&scale)
        .then(|| format!("{width}x{height}@{scale}"))
}

/// Upstream sends text and reads either.
fn port(value: &Value) -> Option<u16> {
    let number = match value {
        Value::String(text) => text.parse().ok(),
        _ => value.as_u64().and_then(|port| port.try_into().ok()),
    };
    number.filter(|port| *port > 0)
}

#[async_trait::async_trait]
impl Plugin for VirtualMonitorPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![ABOUT.to_string(), REQUEST.to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![ABOUT.to_string(), REQUEST.to_string()]
    }

    fn tools(&self) -> Vec<Tool> {
        let tool = |name: &str, method: &str, description: &str| Tool {
            name: name.to_string(),
            description: description.to_string(),
            capability: REQUEST.to_string(),
            endpoint: "/api/v1/devices/{device_id}/virtualmonitor".to_string(),
            method: method.to_string(),
            parameters: vec![ToolParameter {
                name: "device_id".to_string(),
                param_type: "string".to_string(),
                required: true,
                description: "Target device ID".to_string(),
            }],
            available: true,
        };
        vec![
            tool(
                "start_virtual_monitor",
                "POST",
                "Use another computer as an extra monitor of this one",
            ),
            tool(
                "stop_virtual_monitor",
                "DELETE",
                "Stop using it as a monitor",
            ),
        ]
    }

    /// Each time anew: the programs may have been installed meanwhile.
    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        if let Some(desktop) = self.desktop.get().cloned() {
            let (this, device_id) = (self.clone(), device_id.to_string());
            tokio::spawn(async move {
                let about = Self::about(desktop).await;
                this.sends(&device_id, &about).await;
            });
        }
        Vec::new()
    }

    async fn on_disconnected(&self, device_id: &str) {
        self.stop(device_id);
        // One that was started since ends as well.
        let gone = self.peers().remove(device_id);
        if let Some(session) = gone.and_then(|peer| peer.session) {
            session.0.cancel();
        }
    }

    async fn forget(&self, device_id: &str) {
        self.stop(device_id);
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        if packet.packet_type == ABOUT {
            self.hears_about(device_id, &packet.body).await;
            return Ok(None);
        }
        let Some(why) = self.shows(device_id, &packet.body).await? else {
            return Ok(None);
        };
        warn!(device_id = %device_id, why, event = "virtual_monitor_not_shown", "Could not show a monitor of the device");
        // Upstream sends only that, and forgets the rest of what it was told.
        let mut reply = match self.desktop.get() {
            Some(desktop) => Self::about(desktop.clone()).await,
            None => Packet::new(ABOUT.to_string(), json!({})),
        };
        reply.body["failed"] = why.into();
        Ok(Some(vec![reply]))
    }
}

#[cfg(test)]
mod tests;
