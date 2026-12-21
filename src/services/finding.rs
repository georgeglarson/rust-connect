//! Finding other devices, and being found
//!
//! Single Responsibility: decide whom this computer announces itself to,
//! who may find it, and which devices are still there to be listed.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::app::AppState;
use crate::config::alerts::{self, AlertChanges, Alerts, Occasion};
use crate::config::computer::{shown_name, usable_name, ComputerStore};
use crate::config::settings::{AppSettings, DEFAULT_DEVICE_NAME};
use crate::device::types::{DeviceEvent, DeviceId};
use crate::device::DeviceState;
use crate::plugins::desktop_popup::{Popup, Stays};
use crate::protocol::address::with_port;
use crate::protocol::discovery::Announcer;
use crate::protocol::mdns_discovery::MdnsDiscoveryService;
use crate::protocol::types::{peer_udp_ports, Identity};
use crate::protocol::udp_unicast::unicast_identity;
use crate::protocol::PairState;
use crate::services::device_settings::readable_file;
use crate::services::shortcuts::Shortcuts;
use crate::services::update_check::{Asking, Update};
use crate::utils::errors::{Error, Result};

/// How often a paired device that is away is told we are here.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// How long a device that announced itself has to connect.
const TIME_TO_CONNECT: i64 = 10;
/// A name server that cannot be reached does not answer at all.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Strangers connected at once that make a network one to hide on, as in
/// GSConnect (manager.js, `_ensureDevice`).
const TOO_MANY_STRANGERS: usize = 4;

pub struct Finding {
    settings: ComputerStore,
    /// The name without one set while running.
    default_name: String,
    /// The default name is from the command line and goes first, for this
    /// run.
    name_given: AtomicBool,
    /// The strangers that are here were too many already.
    crowded: AtomicBool,
    /// Held through a change, so that what is announced is what was saved
    /// last.
    changing: tokio::sync::Mutex<()>,
    /// Held while mDNS is told to announce this computer or to stop.
    announcing: tokio::sync::Mutex<()>,
    announcers: OnceLock<Announcers>,
    /// Told when the devices are looked for at once.
    pub(crate) looking: tokio::sync::Notify,
    /// Whether the tray icon is wanted.
    tray: tokio::sync::watch::Sender<bool>,
    shortcuts: tokio::sync::watch::Sender<bool>,
    bluetooth: tokio::sync::watch::Sender<bool>,
    /// Why there is no Bluetooth although it is wanted.
    bluetooth_problem: std::sync::Mutex<Option<String>>,
    update_check: tokio::sync::watch::Sender<bool>,
    /// A newer version of this program, if there is one.
    /// With it, when GitHub last said which version is the latest.
    update: std::sync::Mutex<(Option<Update>, Option<jiff::Timestamp>)>,
    /// Whether there is a desktop that this program is no part of.
    desktop_missed: AtomicBool,
    /// To who does the checks, for one at once.
    pub(crate) checker: OnceLock<tokio::sync::mpsc::Sender<Asking>>,
    /// Told each time something set for this computer was changed.
    pub(crate) changed: tokio::sync::watch::Sender<()>,
}

struct Announcers {
    announcer: Announcer,
    mdns: Option<Arc<MdnsDiscoveryService>>,
}

/// This computer, as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Computer {
    pub id: String,
    pub name: String,
    pub device_type: String,
    /// Whether devices that are not paired can find it.
    pub visible: bool,
    /// Where it announces itself besides its own networks.
    pub addresses: Vec<String>,
    /// Whether there is an icon in the desktop's tray.
    pub tray: bool,
    pub shortcuts: Shortcuts,
    /// Whether devices connect over the network.
    pub lan: bool,
    /// Whether devices also connect over Bluetooth.
    pub bluetooth: bool,
    /// Why they cannot now, although it is turned on.
    pub bluetooth_problem: Option<String>,
    /// Whether the GSConnect extension of a browser sends pages with this
    /// daemon.
    pub browser: bool,
    /// Whether GitHub is asked once an hour for a new version of this program.
    // A daemon from before an update does not say.
    #[serde(default)]
    pub update_check: bool,
    /// The newer version there is.
    pub update: Option<Update>,
    /// When GitHub last said which version is the latest. Not while the
    /// check is turned off.
    #[serde(default)]
    pub update_checked: Option<jiff::Timestamp>,
    /// Whether there is a desktop that the daemon is not connected to, so that
    /// its clipboard and notifications do not work.
    #[serde(default)]
    pub desktop_missed: bool,
    /// What tells the user of each kind of event.
    pub alerts: Alerts,
    /// The port devices connect to.
    pub port: Option<u16>,
    /// The device that looks for it and has it ring.
    pub ringing_for: Option<String>,
}

/// What is `None` stays as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputerChange {
    /// `""` is the name it had before it was given one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    /// All of them: IP addresses or host names, with a port if it is not
    /// the usual one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addresses: Option<Vec<String>>,
    /// Added to those there are. One that is there already is fine, and one
    /// that is also in `remove_addresses` stays.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_addresses: Vec<String>,
    /// Taken out of those there are. One that is not there is fine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_addresses: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tray: Option<bool>,
    /// Keys for what can be done with each device. Turned on, the desktop
    /// asks which.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcuts: Option<bool>,
    /// Have devices connect over the network. Off, this computer neither
    /// looks for any there nor listens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lan: Option<bool>,
    /// Have devices that are paired in the Bluetooth settings also connect
    /// that way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bluetooth: Option<bool>,
    /// Have the GSConnect extension of the user's browsers send pages with
    /// this daemon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<bool>,
    /// Ask GitHub once an hour for a new version of this program, and say so
    /// if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_check: Option<bool>,
    /// What is left out, a kind or a part of one, stays as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alerts: Option<AlertChanges>,
}

impl Finding {
    pub fn new(settings: &AppSettings) -> Self {
        let default_name = match shown_name(&settings.device_name) {
            name if name.is_empty() => DEFAULT_DEVICE_NAME.to_string(),
            name => name,
        };
        let settings = ComputerStore::new(settings.data_dir.join("computer.json"));
        Self {
            tray: tokio::sync::watch::Sender::new(settings.get().tray),
            shortcuts: tokio::sync::watch::Sender::new(settings.get().shortcuts),
            bluetooth: tokio::sync::watch::Sender::new(settings.get().bluetooth),
            bluetooth_problem: std::sync::Mutex::default(),
            update_check: tokio::sync::watch::Sender::new(settings.get().update_check),
            update: std::sync::Mutex::default(),
            desktop_missed: AtomicBool::new(false),
            checker: OnceLock::new(),
            looking: tokio::sync::Notify::new(),
            changed: tokio::sync::watch::Sender::new(()),
            settings,
            default_name,
            name_given: AtomicBool::new(false),
            crowded: AtomicBool::new(false),
            changing: tokio::sync::Mutex::default(),
            announcing: tokio::sync::Mutex::default(),
            announcers: OnceLock::new(),
        }
    }

    pub fn keep_default_name(&self) {
        self.name_given.store(true, Ordering::Relaxed);
    }

    /// The name to start with.
    pub fn name(&self) -> String {
        let name = self.settings.get().name;
        name.filter(|_| !self.name_given.load(Ordering::Relaxed))
            .unwrap_or_else(|| self.default_name.clone())
    }

    pub fn visible(&self) -> bool {
        self.settings.get().visible
    }

    pub(crate) fn lan(&self) -> bool {
        self.settings.get().lan
    }

    pub(crate) fn alerts(&self) -> Alerts {
        self.settings.get().alerts
    }

    pub(crate) fn shortcuts(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shortcuts.subscribe()
    }

    pub(crate) fn bluetooth(&self) -> tokio::sync::watch::Receiver<bool> {
        self.bluetooth.subscribe()
    }

    pub(crate) fn set_bluetooth_problem(&self, problem: Option<String>) {
        let mut now = self
            .bluetooth_problem
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *now != problem {
            *now = problem;
            self.changed.send_replace(());
        }
    }

    fn bluetooth_problem(&self) -> Option<String> {
        self.bluetooth_problem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn update_check(&self) -> tokio::sync::watch::Receiver<bool> {
        self.update_check.subscribe()
    }

    pub(crate) fn set_update(&self, update: Option<Update>, checked: Option<jiff::Timestamp>) {
        let mut now = self.update.lock().unwrap_or_else(|e| e.into_inner());
        let is_news = now.0 != update;
        *now = (update, checked);
        if is_news {
            self.changed.send_replace(());
        }
    }

    pub(crate) fn update(&self) -> (Option<Update>, Option<jiff::Timestamp>) {
        let update = self.update.lock().unwrap_or_else(|e| e.into_inner());
        update.clone()
    }

    /// Whether that is news.
    pub(crate) fn set_desktop_missed(&self, missed: bool) -> bool {
        let is_news = self.desktop_missed.swap(missed, Ordering::Relaxed) != missed;
        if is_news {
            self.changed.send_replace(());
        }
        is_news
    }

    pub(crate) fn tray(&self) -> tokio::sync::watch::Receiver<bool> {
        self.tray.subscribe()
    }

    pub fn announce_with(&self, announcer: Announcer, mdns: Option<Arc<MdnsDiscoveryService>>) {
        let _ = self.announcers.set(Announcers { announcer, mdns });
    }
}

pub fn computer(state: &AppState) -> Result<Computer> {
    let identity = own_identity(state)?;
    let settings = state.finding.settings.get();
    let (update, update_checked) = match settings.update_check {
        true => state.finding.update(),
        false => (None, None),
    };
    Ok(Computer {
        id: identity.device_id,
        name: identity.device_name,
        device_type: identity.device_type,
        visible: settings.visible,
        addresses: settings.addresses,
        tray: settings.tray,
        shortcuts: state.shortcuts.now(),
        lan: settings.lan,
        bluetooth: settings.bluetooth,
        bluetooth_problem: state.finding.bluetooth_problem(),
        browser: super::browsers::is_on(&state.settings),
        update_check: settings.update_check,
        update,
        update_checked,
        desktop_missed: state.finding.desktop_missed.load(Ordering::Relaxed),
        alerts: alerts::all(&settings.alerts),
        port: identity.tcp_port,
        ringing_for: state.plugins.findthisdevice.ringing_for(),
    })
}

fn own_identity(state: &AppState) -> Result<Identity> {
    state
        .connection_manager
        .get_identity()
        .ok_or_else(|| Error::Internal("this computer has no identity yet".into()))
}

/// Apply `change`, tell the other devices, and answer what it left.
pub async fn change(state: &Arc<AppState>, mut change: ComputerChange) -> Result<Computer> {
    let name = match change.name.as_deref() {
        Some("") => Some(None),
        Some(name) => Some(Some(usable_name(name)?)),
        None => None,
    };
    let addresses = change.addresses.map(checked_addresses).transpose()?;
    let added = checked_addresses(change.add_addresses)?;
    let removed = change.remove_addresses;
    let alerts = change.alerts.iter_mut().flat_map(|a| a.values_mut());
    for file in alerts.filter_map(|alert| alert.sound_file.as_mut()) {
        if !file.is_empty() {
            *file = readable_file(file).await?;
        }
    }
    let state = Arc::clone(state);
    // In a task of its own: a client that hangs up does not stop it halfway.
    tokio::spawn(async move {
        let _one_at_a_time = state.finding.changing.lock().await;
        let announced_as = own_identity(&state).map(|us| us.device_name).ok();
        let renamed = name.clone();
        let [before, now] = state
            .finding
            .settings
            .change(|settings| {
                if let Some(name) = name {
                    settings.name = name;
                }
                if let Some(visible) = change.visible {
                    settings.visible = visible;
                }
                if let Some(addresses) = addresses {
                    settings.addresses = addresses;
                }
                let is_removed = |kept: &String| removed.iter().any(|a| a.trim() == kept);
                settings.addresses.retain(|kept| !is_removed(kept));
                for address in added {
                    if !settings.addresses.contains(&address) {
                        settings.addresses.push(address);
                    }
                }
                if let Some(tray) = change.tray {
                    settings.tray = tray;
                }
                if let Some(shortcuts) = change.shortcuts {
                    settings.shortcuts = shortcuts;
                }
                if let Some(lan) = change.lan {
                    settings.lan = lan;
                }
                if let Some(bluetooth) = change.bluetooth {
                    settings.bluetooth = bluetooth;
                }
                if let Some(update_check) = change.update_check {
                    settings.update_check = update_check;
                }
                for (occasion, alert) in change.alerts.unwrap_or_default() {
                    settings.alerts.entry(occasion).or_default().change(alert);
                }
            })
            .await?;
        state.finding.tray.send_replace(now.tray);
        if before.shortcuts != now.shortcuts {
            state.shortcuts.wanted(now.shortcuts);
            state.finding.shortcuts.send_replace(now.shortcuts);
        }
        let turn = |to: &tokio::sync::watch::Sender<bool>, now| {
            to.send_if_modified(|was| std::mem::replace(was, now) != now);
        };
        turn(&state.connection_manager.network, now.lan);
        turn(&state.finding.bluetooth, now.bluetooth);
        turn(&state.finding.update_check, now.update_check);
        state.popups.set_alerts(now.alerts.clone());
        if let Some(name) = renamed {
            let name = name.unwrap_or_else(|| state.finding.default_name.clone());
            state.connection_manager.set_device_name(&name);
        }
        if before.addresses != now.addresses {
            // Asked again below, those that are left.
            state.connection_manager.asked.forget_all();
        }
        // The rest stands, also when this cannot be done.
        let browser = match change.browser {
            Some(browser) => super::browsers::set(&state.settings, browser).await,
            None => Ok(()),
        };
        let computer = computer(&state)?;
        let changed = before != now || announced_as.as_ref() != Some(&computer.name);
        info!(
            changed,
            visible = now.visible,
            event = "computer_settings_changed",
            "What is set for this computer was changed"
        );
        if changed {
            state.finding.changed.send_replace(());
            let state = state.clone();
            tokio::spawn(async move { announce(&state).await });
        }
        browser.map(|()| computer)
    })
    .await
    .map_err(|e| Error::Internal(format!("the change was cut off: {e}")))?
}

/// The addresses without repeats, if each can be one.
fn checked_addresses(addresses: Vec<String>) -> Result<Vec<String>> {
    let mut checked: Vec<String> = Vec::new();
    for address in addresses {
        let address = address.trim().to_string();
        host_and_port(&address)?;
        if !checked.contains(&address) {
            checked.push(address);
        }
    }
    Ok(checked)
}

/// `192.168.1.7`, `laptop.example` or `fd00::7`, or any of them with a port:
/// `laptop.example:1717`, `[fd00::7]:1717`.
fn host_and_port(address: &str) -> Result<(&str, Option<u16>)> {
    let refused = |why: &str| Err(Error::InvalidRequest(format!("{address:?} {why}")));
    let colon_after = match address.strip_prefix('[') {
        Some(rest) => rest.split_once(']'),
        None if address.matches(':').count() > 1 => Some((address, "")),
        None => None,
    };
    let is_v6 = colon_after.is_some();
    let (host, port) = match colon_after {
        Some((host, "")) => (host, None),
        Some((host, rest)) => (host, Some(rest.strip_prefix(':').unwrap_or_default())),
        None => match address.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (address, None),
        },
    };
    let port = match port.map(str::parse::<u16>) {
        None => None,
        Some(Ok(port)) if port > 0 => Some(port),
        Some(_) => return refused("has no usable port after the colon"),
    };
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if is_v6 {
        let (ip, card) = match host.split_once('%') {
            Some((ip, card)) => (ip, Some(card)),
            None => (host, None),
        };
        let Ok(ip) = ip.parse::<std::net::Ipv6Addr>() else {
            return refused("is not an IP address or a host name");
        };
        if card.is_some_and(|card| card.is_empty() || !card.chars().all(name)) {
            return refused("does not name a network card after the %");
        }
        match (ip.is_unicast_link_local(), card) {
            (true, None) => {
                return refused("is only good with the network card it is behind: fe80::7%wlan0")
            }
            (false, Some(_)) => return refused("is good without a network card after it"),
            _ => {}
        }
    } else if host.is_empty() || host.len() > 253 || !host.chars().all(name) {
        return refused("is not an IP address or a host name");
    }
    Ok((host, port))
}

/// Tell every device that may find this computer that it is here: on start,
/// when the network or what is set here changes, and when someone searches.
pub async fn announce(state: &AppState) {
    tokio::select! {
        () = state.shutdown.cancelled() => {}
        () = announce_everywhere(state) => {}
    }
}

async fn announce_everywhere(state: &AppState) {
    // Also over Bluetooth, if that is on.
    state.finding.looking.notify_one();
    if let Some(announcers) = state.finding.announcers.get() {
        if let Some(mdns) = &announcers.mdns {
            // What is announced is read once it is our turn: of two at
            // once, the last says what is set now.
            let _one_at_a_time = state.finding.announcing.lock().await;
            if !is_announced(state) {
                mdns.stop_announcing();
            } else if let Err(e) = own_identity(state).and_then(|us| mdns.announce(&us)) {
                warn!(error = %e, event = "mdns_announce_failed", "Could not announce this computer over mDNS");
            }
        }
        broadcast(state).await;
    }
    reach(state, true).await;
}

/// Whether everyone on its networks may know of this computer.
fn is_announced(state: &AppState) -> bool {
    state.finding.visible() && state.connection_manager.uses_network()
}

/// Announce this computer to everyone on its networks, unless it is hidden.
pub async fn broadcast(state: &AppState) {
    if !is_announced(state) {
        return;
    }
    let (Ok(identity), Some(announcers)) = (own_identity(state), state.finding.announcers.get())
    else {
        return;
    };
    if let Err(e) = announcers.announcer.broadcast(&identity).await {
        warn!(error = %e, event = "broadcast_failed", "Could not broadcast this computer's identity");
    }
}

/// Tell the devices whose address is known that this computer is here, so
/// that they connect: those set by address, and paired ones. The ones that
/// are connected hear it too if `connected`.
async fn reach(state: &AppState, connected: bool) {
    if !state.connection_manager.uses_network() {
        return;
    }
    let Ok(identity) = own_identity(state) else {
        return;
    };
    let cm = &state.connection_manager;
    let usual_ports = peer_udp_ports(cm.discovery_udp_port());
    let mut linked: HashMap<DeviceId, SocketAddr> = HashMap::new();
    for id in cm.connected_device_ids().await {
        if let Some(address) = cm.get_peer_addr(&id).await {
            linked.insert(id, with_port(address, 0));
        }
    }

    let mut targets: Vec<(SocketAddr, Vec<u16>)> = Vec::new();
    let set = state.finding.settings.get().addresses;
    let found = futures::future::join_all(set.iter().map(|address| look_up(address))).await;
    for (address, (found, port)) in set.iter().zip(found) {
        let ports = port.map_or_else(|| usual_ports.clone(), |port| vec![port]);
        for there in found {
            // If it still is one of them.
            let wanted = || state.finding.settings.get().addresses.contains(address);
            cm.asked.remember_if(there.ip(), wanted);
            targets.push((there, ports.clone()));
        }
    }
    for id in state.pairing_handler.paired_devices().await {
        let last = match linked.get(&id) {
            Some(address) => Some(*address),
            None => match state.registry.get(&id).await {
                Ok(device) => device.address.map(|a| with_port(a, 0)),
                Err(_) => None,
            },
        };
        if let Some(there) = last {
            // It may be a public one, and what is asked here may answer.
            cm.asked.remember_if(there.ip(), || true);
            targets.push((there, usual_ports.clone()));
        }
    }

    let mut told = HashSet::new();
    for (there, ports) in targets {
        if !connected && linked.values().any(|linked| *linked == there) {
            continue;
        }
        for port in ports {
            if !told.insert((there, port)) {
                continue;
            }
            // A network that is not there answers with an error every time.
            if let Err(e) = unicast_identity(&identity, there, port).await {
                debug!(address = %there, port, error = %e, event = "reach_failed", "Could not tell an address that this computer is here");
            }
        }
    }
}

/// Where a set address is now, and its port if it has one.
async fn look_up(address: &str) -> (Vec<SocketAddr>, Option<u16>) {
    // Checked when it was set; the file may have been edited since.
    let Ok((host, port)) = host_and_port(address) else {
        warn!(
            address,
            event = "address_unusable",
            "Not an address a device can be at"
        );
        return (Vec::new(), None);
    };
    let lookup = tokio::time::timeout(LOOKUP_TIMEOUT, tokio::net::lookup_host((host, 0)));
    let found = match lookup.await {
        Ok(Ok(found)) => found.map(|a| with_port(a, 0)).collect(),
        not_found => {
            let why = not_found.map(|found| found.map(drop));
            debug!(
                address,
                ?why,
                event = "address_not_found",
                "No such host now"
            );
            Vec::new()
        }
    };
    (found, port)
}

/// Whether this device may connect. Hidden, this computer talks to paired
/// devices, to one it is pairing with, and to what it asked itself.
pub(crate) async fn admits(state: &AppState, device_id: &DeviceId, address: IpAddr) -> bool {
    let cm = &state.connection_manager;
    cm.uses_network() && (cm.asked.holds(address) || may_meet(state, device_id).await)
}

/// [`admits`], wherever it is.
pub(crate) async fn may_meet(state: &AppState, device_id: &DeviceId) -> bool {
    if state.finding.visible() || state.pairing_handler.is_paired(device_id).await {
        return true;
    }
    let admitted = state.pairing_handler.pair_state(device_id).await != PairState::NotPaired;
    if !admitted {
        debug!(device_id = %device_id, event = "stranger_ignored", "This computer is hidden; not talking to a device that is not paired");
    }
    admitted
}

/// Until shutdown: look for paired devices that are away, and drop the ones
/// that are neither paired nor here.
pub(crate) async fn keep_looking(state: Arc<AppState>, shutdown: CancellationToken) {
    let mut events = state.broadcaster.subscribe();
    let mut look = tokio::time::interval(LOOK_AGAIN);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is now, and starting announces this computer already.
    look.tick().await;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = look.tick() => {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = reach(&state, false) => {}
                }
                forget_the_gone(&state).await;
                // One that moved to another network without leaving this
                // one first did not connect anew.
                for device_id in state.connection_manager.connected_device_ids().await {
                    remember_address(&state, &device_id).await;
                }
            }
            event = events.recv() => match event {
                Ok(DeviceEvent::StateChanged { device_id, new_state: DeviceState::Connected, .. }) => {
                    remember_address(&state, &device_id).await;
                    hide_among_strangers(&state, strangers(&state).await).await;
                }
                Ok(DeviceEvent::StateChanged { device_id, new_state: DeviceState::Disconnected, .. }
                    | DeviceEvent::Unpaired { device_id }) => forget_if_gone(&state, &device_id).await,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
        }
    }
}

/// Keep where a device is, to find it there again.
async fn remember_address(state: &AppState, device_id: &DeviceId) {
    let Some(address) = state.connection_manager.get_peer_addr(device_id).await else {
        return;
    };
    let moved = state
        .registry
        .modify(device_id, |device| {
            let moved = device.address.map(|a| with_port(a, 0)) != Some(with_port(address, 0));
            device.address = Some(address);
            Ok(moved)
        })
        .await;
    if matches!(moved, Ok(true)) {
        if let Err(e) = state.registry.save_to_disk().await {
            warn!(device_id = %device_id, error = %e, event = "address_not_saved", "Could not keep where a device is");
        }
    }
}

/// How many connected devices are not paired.
async fn strangers(state: &AppState) -> usize {
    let mut strangers = 0;
    for id in state.connection_manager.connected_device_ids().await {
        strangers += usize::from(!state.pairing_handler.is_paired(&id).await);
    }
    strangers
}

/// On a network full of strangers, stop being found by more of them.
async fn hide_among_strangers(state: &Arc<AppState>, strangers: usize) {
    const SHOW: &str = "show";
    // Once someone shows this computer again, more of the same crowd do not
    // hide it again.
    let crowded = strangers >= TOO_MANY_STRANGERS;
    let was_crowded = state.finding.crowded.swap(crowded, Ordering::Relaxed);
    if !crowded || was_crowded || !state.finding.visible() {
        return;
    }
    let visible = |visible| ComputerChange {
        visible: Some(visible),
        ..ComputerChange::default()
    };
    if let Err(e) = change(state, visible(false)).await {
        // The next stranger is another chance.
        state.finding.crowded.store(false, Ordering::Relaxed);
        warn!(error = %e, event = "hiding_failed", "Could not hide this computer from a network of strangers");
        return;
    }
    warn!(
        strangers,
        event = "hidden_among_strangers",
        "Many devices here are not paired; new ones can no longer find this computer"
    );
    let popup = Popup {
        summary: tr!("New devices can no longer find this computer").to_string(),
        body: tr!("There are many devices on this network that it is not paired with. Paired devices still connect.").to_string(),
        buttons: vec![(SHOW, tr!("Let them find it"))],
        stays: Stays::OnScreen,
        about: Some(Occasion::Problem),
        ..Popup::default()
    };
    let state = state.clone();
    tokio::spawn(async move {
        let button = state.popups.ask("", popup, state.shutdown.clone()).await;
        if button.as_deref() == Some(SHOW) {
            if let Err(e) = change(&state, visible(true)).await {
                warn!(error = %e, event = "showing_failed", "Could not show this computer again");
            }
        }
    });
}

/// Drop every device that is neither paired nor here. One that announced
/// itself gets a moment to connect.
async fn forget_the_gone(state: &AppState) {
    let heard_since = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(TIME_TO_CONNECT);
    for device in state.registry.list().await {
        if device.last_seen < heard_since {
            forget_if_gone(state, &device.id).await;
        }
    }
}

/// Drop the device if it is neither paired, nor pairing, nor connected, as
/// KDE Connect does (daemon.cpp, `onDeviceStatusChanged`).
async fn forget_if_gone(state: &AppState, device_id: &DeviceId) {
    let cm = &state.connection_manager;
    if cm.is_connected(device_id).await
        || state.pairing_handler.pair_state(device_id).await != PairState::NotPaired
    {
        return;
    }
    let Ok(mut device) = state.registry.remove(device_id).await else {
        return;
    };
    // It came back just now, and found its record there.
    if cm.is_connected(device_id).await {
        device.state = DeviceState::Connected;
        let _ = state.registry.add(device).await;
        return;
    }
    info!(device_id = %device_id, event = "device_gone", "Dropped a device that is not paired and no longer here");
    state.broadcaster.broadcast(DeviceEvent::Removed {
        device_id: device_id.clone(),
    });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_peer, test_state, OUR_ID, PEER_ID};
    use crate::device::{Device, DeviceType};
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::protocol::packet::PacketSerializer;
    use serde_json::json;

    const AWAY: &str = "awayaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    /// Hears what is announced to one port of this computer.
    struct Ear {
        socket: tokio::net::UdpSocket,
        port: u16,
    }

    impl Ear {
        async fn new() -> Self {
            let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await;
            let socket = socket.expect("bind");
            let port = socket.local_addr().expect("address").port();
            Self { socket, port }
        }

        /// The names announced since the last call, sent before it.
        fn heard(&self) -> Vec<String> {
            let mut names = Vec::new();
            let mut buffer = vec![0; 65536];
            // Loopback datagrams are there once they are sent.
            while let Ok(length) = self.socket.try_recv(&mut buffer) {
                let packet = PacketSerializer::deserialize(&buffer[..length]).expect("packet");
                names.push(Identity::from_packet(packet).expect("identity").device_name);
            }
            names
        }
    }

    /// As try_recv answers "would block" until the runtime saw the socket.
    async fn heard(ear: &Ear) -> Vec<String> {
        let moment = Duration::from_millis(200);
        let _ = tokio::time::timeout(moment, ear.socket.readable()).await;
        ear.heard()
    }

    fn with_identity() -> (Arc<AppState>, tempfile::TempDir) {
        let (state, dir) = test_state();
        let name = state.finding.name();
        state.connection_manager.set_device_identity(OUR_ID, &name);
        (state, dir)
    }

    fn set(visible: Option<bool>, addresses: Option<&[String]>) -> ComputerChange {
        ComputerChange {
            visible,
            addresses: addresses.map(<[String]>::to_vec),
            ..ComputerChange::default()
        }
    }

    fn named(name: &str) -> ComputerChange {
        ComputerChange {
            name: Some(name.to_string()),
            ..ComputerChange::default()
        }
    }

    async fn pair(state: &AppState, id: &str) {
        let paired = state.pairing_handler.paired_handle();
        let now = jiff::Timestamp::now();
        paired.write().await.insert(id.to_string(), now);
    }

    async fn known(state: &AppState, id: &str, address: Option<&str>, seen_secs_ago: i64) {
        let mut device = Device::new(id.to_string(), "Phone".into(), DeviceType::Phone, 8);
        device.address = address.map(|a| a.parse().expect("address"));
        device.last_seen = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seen_secs_ago);
        state.registry.add(device).await.expect("new");
    }

    #[tokio::test]
    async fn a_new_name_is_announced_at_once_and_kept() {
        let (state, dir) = with_identity();
        let ear = Ear::new().await;
        let there = [format!("127.0.0.1:{}", ear.port)];
        change(&state, set(None, Some(&there))).await.expect("set");
        let first = state.finding.name();
        assert_eq!(heard(&ear).await, std::slice::from_ref(&first));

        let computer = change(&state, named(" Desk 2 ")).await.expect("renamed");
        assert_eq!(computer.name, "Desk 2");
        assert_eq!(heard(&ear).await, ["Desk 2"]);
        change(&state, named("it's")).await.expect_err("refused");
        assert_eq!(super::computer(&state).expect("computer").name, "Desk 2");

        // As read on the next start; a name from the command line goes first.
        let mut settings = AppSettings::new_with_data_dir(dir.path().to_path_buf());
        assert_eq!(Finding::new(&settings).name(), "Desk 2");
        settings.device_name = "given.today".into();
        let given = Finding::new(&settings);
        given.keep_default_name();
        assert_eq!(given.name(), "giventoday");

        // Started under another name, the one that is saved is news.
        state.connection_manager.set_device_name("given today");
        change(&state, named("Desk 2")).await.expect("same");
        assert_eq!(heard(&ear).await, ["Desk 2"]);

        change(&state, named("")).await.expect("reset");
        assert_eq!(heard(&ear).await, [first]);
    }

    #[tokio::test]
    async fn what_tells_of_one_kind_of_event_leaves_the_others() {
        let (state, dir) = with_identity();
        let sound = dir.path().join("ring.ogg");
        std::fs::write(&sound, "").expect("written");
        let sound = sound.display().to_string();
        let set = |kind, file: &str| ComputerChange {
            alerts: Some(AlertChanges::from([(
                kind,
                alerts::AlertChange {
                    popup: Some(false),
                    sound: Some(true),
                    sound_file: Some(file.to_string()),
                },
            )])),
            ..ComputerChange::default()
        };
        change(&state, set(Occasion::Call, &sound))
            .await
            .expect("set");
        change(&state, set(Occasion::Ping, "/no/such"))
            .await
            .expect_err("no such file");
        let now = change(&state, set(Occasion::Ping, "")).await.expect("set");
        assert_eq!(now.alerts.len(), 10);
        assert_eq!(now.alerts[&Occasion::Call].sound_file, sound);
        assert!(now.alerts[&Occasion::Lock].popup && !now.alerts[&Occasion::Ping].popup);
        // In use at once, and on the next start.
        assert!(!state.popups.alert(Occasion::Ping).popup);
        let settings = AppSettings::new_with_data_dir(dir.path().to_path_buf());
        assert_eq!(alerts::all(&Finding::new(&settings).alerts()), now.alerts);
    }

    /// As a client sends it.
    fn sent(change: serde_json::Value) -> ComputerChange {
        serde_json::from_value(change).expect("a change")
    }

    #[tokio::test]
    async fn what_is_left_out_of_an_alert_stays() {
        let (state, dir) = with_identity();
        let file = dir.path().join("ring.ogg");
        std::fs::write(&file, "").expect("written");
        let all = json!({ "popup": false, "sound": true, "sound_file": file });
        let parts = [
            json!({ "popup": true }),
            json!({ "sound": false }),
            json!({ "sound_file": "" }),
        ];
        for part in parts {
            let set = json!({ "alerts": { "ping": all } });
            change(&state, sent(set)).await.expect("set");
            let one = json!({ "alerts": { "ping": part } });
            let now = change(&state, sent(one)).await.expect("changed");
            let mut expected = all.clone();
            for (name, value) in part.as_object().expect("an object") {
                expected[name] = value.clone();
            }
            assert_eq!(json!(now.alerts[&Occasion::Ping]), expected);
        }
        // Of one never set, it is the default.
        let call = sent(json!({ "alerts": { "call": { "sound": true } } }));
        let now = change(&state, call).await.expect("changed");
        let call = &now.alerts[&Occasion::Call];
        assert!(call.popup && call.sound && call.sound_file.is_empty());
    }

    #[tokio::test]
    async fn addresses_are_added_to_and_taken_out_of_those_held() {
        let (state, dir) = with_identity();
        let held = [
            (json!({ "addresses": ["a", "b"] }), vec!["a", "b"]),
            (
                json!({ "add_addresses": [" c ", "c"] }),
                vec!["a", "b", "c"],
            ),
            // Again, as after an answer that was lost.
            (json!({ "add_addresses": ["c"] }), vec!["a", "b", "c"]),
            (json!({ "remove_addresses": [" b "] }), vec!["a", "c"]),
            (json!({ "remove_addresses": ["b"] }), vec!["a", "c"]),
            (
                json!({ "add_addresses": ["a", "d"], "remove_addresses": ["a"] }),
                vec!["c", "a", "d"],
            ),
            (
                json!({ "addresses": ["x", "y"], "add_addresses": ["z"], "remove_addresses": ["x"] }),
                vec!["y", "z"],
            ),
        ];
        for (asked, expected) in held {
            let now = change(&state, sent(asked.clone())).await.expect("changed");
            assert_eq!(now.addresses, expected, "{asked}");
        }
        // One that cannot be one refuses the rest as well.
        let bad =
            json!({ "name": "Desk", "add_addresses": ["w", "a b"], "remove_addresses": ["y"] });
        change(&state, sent(bad)).await.expect_err("refused");
        let now = super::computer(&state).expect("computer");
        assert_eq!(now.addresses, ["y", "z"]);
        assert_ne!(now.name, "Desk");
        let settings = AppSettings::new_with_data_dir(dir.path().to_path_buf());
        assert_eq!(Finding::new(&settings).settings.get().addresses, ["y", "z"]);
    }

    #[tokio::test]
    async fn addresses_changed_at_the_same_time_all_count() {
        let (state, _dir) = with_identity();
        let first = sent(json!({ "addresses": ["old"] }));
        change(&state, first).await.expect("set");
        let adds = (0..10).map(|n| json!({ "add_addresses": [format!("box{n}")] }));
        let all = adds.chain([json!({ "remove_addresses": ["old"] })]);
        let all = all.map(|asked| change(&state, sent(asked)));
        for done in futures::future::join_all(all).await {
            done.expect("changed");
        }
        let mut now = super::computer(&state).expect("computer").addresses;
        now.sort();
        let expected: Vec<_> = (0..10).map(|n| format!("box{n}")).collect();
        assert_eq!(now, expected);
    }

    #[tokio::test]
    async fn addresses_that_cannot_be_one_are_refused() {
        let (state, _dir) = with_identity();
        for bad in [
            "",
            "a b",
            "fe80::7",
            "[fe80::7%wlan0",
            "[fd00::7]1716",
            "[fd00::7]:0",
            "[box]:1716",
            "fd00::7%a/b",
            "fd00::7%",
            "[fd00::7%]:1717",
            "fd00::7%wlan0",
            "fe80::7%a/b",
            "fd00::7::1",
            "box:0",
            "box:port",
            "box:99999",
            "a/b",
        ] {
            let bad = [bad.to_string()];
            change(&state, set(None, Some(&bad)))
                .await
                .expect_err(&bad[0]);
        }
        let good = ["192.0.2.7", " box.example:1717 ", "192.0.2.7"].map(String::from);
        let computer = change(&state, set(None, Some(&good))).await.expect("set");
        assert_eq!(computer.addresses, ["192.0.2.7", "box.example:1717"]);
        let newer = [
            "fd00::7",
            "[fd00::7]:1717",
            "fe80::7%wlan0",
            "[fe80::7%2]:1717",
        ];
        let newer = newer.map(String::from);
        let computer = change(&state, set(None, Some(&newer))).await.expect("set");
        assert_eq!(computer.addresses, newer);
        assert_eq!(
            host_and_port(&newer[1]).expect("good"),
            ("fd00::7", Some(1717))
        );
        let found = look_up("[fe80::7%2]:1717").await;
        assert_eq!(
            found,
            (vec!["[fe80::7%2]:0".parse().expect("address")], Some(1717))
        );
    }

    /// Hidden, nothing is broadcast; paired devices are told where they were
    /// last.
    #[tokio::test]
    async fn a_hidden_computer_tells_paired_devices_only() {
        let (state, _dir) = with_identity();
        let everyone = Ear::new().await;
        let paired = Ear::new().await;
        state.connection_manager.set_discovery_udp_port(paired.port);
        let announcer = Announcer::on(everyone.port);
        state.finding.announce_with(announcer, None);
        pair(&state, AWAY).await;
        known(&state, AWAY, Some("127.0.0.1:40000"), 0).await;

        announce(&state).await;
        assert_eq!(heard(&everyone).await.len(), 1);
        assert_eq!(heard(&paired).await.len(), 1);

        change(&state, set(Some(false), None))
            .await
            .expect("hidden");
        assert_eq!(heard(&paired).await.len(), 1);
        broadcast(&state).await;
        assert!(heard(&everyone).await.is_empty());

        // Off the network nobody is told, and nobody let in.
        let network = |lan| ComputerChange {
            visible: Some(true),
            lan: Some(lan),
            ..ComputerChange::default()
        };
        change(&state, network(false)).await.expect("off");
        announce(&state).await;
        assert!(heard(&everyone).await.is_empty());
        assert!(heard(&paired).await.is_empty());
        let here = "127.0.0.1".parse().expect("address");
        assert!(!admits(&state, &AWAY.to_string(), here).await);
        // That of Bluetooth is another matter.
        assert!(may_meet(&state, &AWAY.to_string()).await);
        change(&state, network(true)).await.expect("on");
        assert_eq!(heard(&paired).await.len(), 1);
        assert!(admits(&state, &AWAY.to_string(), here).await);
    }

    /// The regular look is for devices that are away.
    #[tokio::test]
    async fn looking_again_leaves_connected_devices_alone() {
        let (state, _dir) = with_identity();
        let ear = Ear::new().await;
        state.connection_manager.set_discovery_udp_port(ear.port);
        pair(&state, AWAY).await;
        known(&state, AWAY, Some("127.0.0.1:40000"), 0).await;
        let here = "127.0.0.1".parse().expect("address");
        assert!(!state.connection_manager.asked.holds(here));
        reach(&state, false).await;
        assert_eq!(heard(&ear).await.len(), 1);
        // Asked to connect, it may, also from a public address.
        assert!(state.connection_manager.asked.holds(here));

        // Its address is now that of a device that is connected.
        let (_peer, server, _peer_dir) = connect_peer(&state).await;
        reach(&state, false).await;
        assert!(heard(&ear).await.is_empty());
        reach(&state, true).await;
        assert_eq!(heard(&ear).await.len(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn a_hidden_computer_lets_in_whom_it_knows_or_asked() {
        let (state, _dir) = with_identity();
        let (id, here) = (AWAY.to_string(), "192.0.2.9".parse().expect("address"));
        assert!(admits(&state, &id, here).await);
        change(&state, set(Some(false), None))
            .await
            .expect("hidden");
        assert!(!admits(&state, &id, here).await);

        state.connection_manager.asked.remember_if(here, || true);
        // The same address, as a socket that takes both kinds shows it.
        let mapped = "::ffff:192.0.2.9".parse().expect("address");
        assert!(admits(&state, &id, mapped).await);

        // Taken off the list, an address is a stranger's again.
        let listed = ["192.0.2.11".to_string()];
        let there = "192.0.2.11".parse().expect("address");
        change(&state, set(None, Some(&listed))).await.expect("set");
        state.connection_manager.asked.remember_if(there, || true);
        assert!(admits(&state, &id, there).await);
        change(&state, set(None, Some(&[]))).await.expect("set");
        assert!(!admits(&state, &id, there).await);

        // So it is once it had time to answer.
        state.connection_manager.asked.remember_if(there, || true);
        state.connection_manager.asked.make_old(there);
        assert!(!admits(&state, &id, there).await);

        let elsewhere = "192.0.2.10".parse().expect("address");
        assert!(!admits(&state, &id, elsewhere).await);
        pair(&state, AWAY).await;
        assert!(admits(&state, &id, elsewhere).await);
    }

    #[tokio::test]
    async fn many_strangers_hide_this_computer_until_someone_shows_it() {
        let (state, dir) = with_identity();
        let (_peer, server, _peer_dir) = connect_peer(&state).await;
        assert_eq!(strangers(&state).await, 1);
        pair(&state, PEER_ID).await;
        assert_eq!(strangers(&state).await, 0);
        server.abort();

        let desktop = Desktop::start().await;
        desktop.show(&state.popups, state.registry.clone()).await;
        hide_among_strangers(&state, 3).await;
        assert!(state.finding.visible());
        let in_the_way = dir.path().join("computer.json.tmp");
        std::fs::create_dir(&in_the_way).expect("made");
        hide_among_strangers(&state, 4).await;
        assert!(state.finding.visible(), "could not be saved");
        std::fs::remove_dir(&in_the_way).expect("gone");
        // The fifth may have come before the fourth was counted.
        hide_among_strangers(&state, 5).await;
        assert!(!state.finding.visible());
        let popup = desktop.popup(1).await;
        assert!(
            popup.summary.contains("no longer find"),
            "{}",
            popup.summary
        );
        desktop.press(1, "show").await;
        until(|| state.finding.visible()).await;
        hide_among_strangers(&state, 6).await;
        assert!(state.finding.visible());
        assert_eq!(desktop.count(), 1);
        // Another network, another crowd.
        hide_among_strangers(&state, 0).await;
        hide_among_strangers(&state, 4).await;
        assert!(!state.finding.visible());
    }

    /// As KDE Connect: a device that is neither paired nor here is not
    /// listed.
    #[tokio::test]
    async fn a_device_that_is_not_paired_leaves_the_list_when_it_goes() {
        let (state, _dir) = with_identity();
        let mut events = state.broadcaster.subscribe();
        let before = state.broadcaster.subscriber_count();
        let looking = tokio::spawn(keep_looking(state.clone(), state.shutdown.clone()));
        until(|| state.broadcaster.subscriber_count() > before).await;

        let (_peer, server, _peer_dir) = connect_peer(&state).await;
        known(&state, PEER_ID, None, 0).await;
        let peer = PEER_ID.to_string();
        let to = |to| state.lifecycle.transition(&peer, to);
        to(DeviceState::Connected).await.expect("connected");
        let mut address = None;
        while address.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
            address = state.registry.get(&peer).await.expect("listed").address;
        }
        // Still linked, it stays whatever its state says.
        forget_if_gone(&state, &peer).await;
        assert!(state.registry.contains(&peer).await);

        let cm = &state.connection_manager;
        let generation = cm.get_generation(&peer).await.expect("linked");
        cm.disconnect(&peer, generation).await.expect("closed");
        to(DeviceState::Disconnected).await.expect("disconnected");
        loop {
            match events.recv().await.expect("event") {
                DeviceEvent::Removed { device_id } => break assert_eq!(device_id, peer),
                _ => continue,
            }
        }
        assert!(!state.registry.contains(&peer).await);
        looking.abort();
        server.abort();
    }

    #[tokio::test]
    async fn the_ones_that_stay_are_paired_or_pairing_or_just_seen() {
        let (state, _dir) = with_identity();
        let ids = ["pairedaaaa", "askedaaaaa", "recentaaaa", "goneaaaaaa"]
            .map(|start| format!("{start:a<32}"));
        let [paired, asked, recent, gone] = &ids;
        for (id, ago) in [(paired, 60), (asked, 60), (recent, 2), (gone, 60)] {
            known(&state, id, None, ago).await;
        }
        pair(&state, paired).await;
        let handler = &state.pairing_handler;
        handler.initiate_pairing(asked).await.expect("asked");
        forget_the_gone(&state).await;
        let mut left: Vec<_> = state
            .registry
            .list()
            .await
            .into_iter()
            .map(|d| d.id)
            .collect();
        left.sort();
        let mut stay = [paired, asked, recent].map(String::clone);
        stay.sort();
        assert_eq!(left, stay);
        assert!(!state.registry.contains(gone).await);
    }
}
