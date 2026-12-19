//! Devices that connect over Bluetooth
//!
//! Single Responsibility: have BlueZ, which runs the Bluetooth of this
//! computer, tell of connections for KDE Connect and make them, and make
//! links of them. Only devices paired in the Bluetooth settings take part:
//! BlueZ lets nobody else connect, and encrypts what is sent.

use std::collections::{HashMap, HashSet};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use zbus::fdo;
use zbus::wire::{ObjectPath, OwnedFd, OwnedObjectPath};
use zbus::{OwnedVariant, Variant};

use super::connection_orchestrator::{is_downgrade, run_connection_sequence};
use super::finding::may_meet;
use crate::app::AppState;
use crate::device::types::{DeviceEvent, DeviceId};
use crate::device::DeviceState;
use crate::protocol::connection::over_bluetooth::Side;

const BLUEZ: &str = "org.bluez";
const DEVICE: &str = "org.bluez.Device1";
/// KDE Connect's own (bluetoothlinkproviderimpl.cpp, BluetoothLinkProvider.kt).
const SERVICE: &str = "185f3df4-3268-4e3f-9fca-d4d5059915bd";

/// How often a device that is not connected is called.
const CALL_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 30_000 });
/// After a device is gone, it may come back over the network first.
const CALL_SOON: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 5000 });
/// A device that is connected and does not say who it is.
const INTRODUCTION: Duration = Duration::from_secs(30);
/// The system bus is looked for again after this long.
const AGAIN: Duration = Duration::from_secs(60);

#[zbus::proxy(
    interface = "org.bluez.ProfileManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez"
)]
trait ProfileManager {
    fn register_profile(
        &self,
        profile: &ObjectPath<'_>,
        uuid: &str,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;
    fn unregister_profile(&self, profile: &ObjectPath<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(interface = "org.bluez.Device1", default_service = "org.bluez")]
trait Device {
    fn connect_profile(&self, uuid: &str) -> zbus::Result<()>;
}

/// The only one, for both directions: BlueZ refuses a second with the same
/// service, whatever its role.
const PROFILE: &str = "/org/rustconnect/bluetooth";

enum News {
    Connected(Side, OwnedObjectPath, OwnedFd),
    /// BlueZ wants this one closed.
    Close(OwnedObjectPath),
}

struct Profile {
    here: Here,
    news: mpsc::Sender<News>,
}

#[zbus::interface(name = "org.bluez.Profile1")]
impl Profile {
    fn release(&self) {}

    async fn new_connection(
        &self,
        device: OwnedObjectPath,
        socket: OwnedFd,
        _about: HashMap<String, OwnedVariant>,
    ) {
        // BlueZ does not say who called. Asked here, as our call is over once
        // this is answered.
        let side = if self.here.known().calling.contains(&device) {
            Side::Calling
        } else {
            Side::Called
        };
        let news = News::Connected(side, device, socket);
        let _ = self.news.send(news).await;
    }

    async fn request_disconnection(&self, device: OwnedObjectPath) {
        let _ = self.news.send(News::Close(device)).await;
    }
}

/// Called from the production entry point only: the Bluetooth of whoever
/// runs the tests is none of theirs.
pub(crate) fn watch(state: &Arc<AppState>) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut wanted = state.finding.bluetooth();
        let following = async {
            loop {
                let is_wanted = wanted.wait_for(|wanted| *wanted).await.is_ok();
                if !is_wanted {
                    return;
                }
                let ended = match zbus::Connection::system().await {
                    Ok(bus) => serve(&state, &bus).await,
                    Err(error) => Err(error),
                };
                let Err(error) = ended else { continue };
                warn!(%error, event = "bluetooth_unknown", "Could not ask for Bluetooth");
                let problem = "The system bus does not answer.".to_string();
                state.finding.set_bluetooth_problem(Some(problem));
                // Turned off meanwhile, it is no problem any more.
                tokio::select! {
                    () = tokio::time::sleep(AGAIN) => {}
                    _ = wanted.wait_for(|wanted| !*wanted) => {
                        state.finding.set_bluetooth_problem(None);
                    }
                }
            }
        };
        tokio::select! {
            () = state.shutdown.cancelled() => {}
            () = following => {}
        }
    });
}

const NOT_RUNNING: &str = "Bluetooth is not running on this computer.";

/// What is connected or about to be, by its path at BlueZ.
#[derive(Clone, Default)]
struct Here(Arc<Mutex<Known>>);

#[derive(Default)]
struct Known {
    /// Cancelled, it is closed.
    open: HashMap<OwnedObjectPath, CancellationToken>,
    /// Those we call right now.
    calling: HashSet<OwnedObjectPath>,
    /// Who it was the last time.
    devices: HashMap<OwnedObjectPath, DeviceId>,
}

impl Here {
    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// None while there is another.
    fn call(&self, path: &OwnedObjectPath) -> Option<Call> {
        let is_new = self.known().calling.insert(path.clone());
        is_new.then(|| Call {
            here: self.clone(),
            path: path.clone(),
        })
    }

    /// None while there is another.
    fn open(&self, path: &OwnedObjectPath) -> Option<Open> {
        let mut known = self.known();
        if known.open.contains_key(path) {
            return None;
        }
        let close = CancellationToken::new();
        known.open.insert(path.clone(), close.clone());
        Some(Open {
            here: self.clone(),
            path: path.clone(),
            close,
        })
    }

    fn close(&self, path: &OwnedObjectPath) {
        if let Some(close) = self.known().open.get(path) {
            close.cancel();
        }
    }

    fn close_all(&self) {
        self.known()
            .open
            .values()
            .for_each(CancellationToken::cancel);
    }

    fn remember(&self, path: &OwnedObjectPath, device_id: &DeviceId) {
        let mut known = self.known();
        known.devices.insert(path.clone(), device_id.clone());
    }

    fn device_at(&self, path: &OwnedObjectPath) -> Option<DeviceId> {
        self.known().devices.get(path).cloned()
    }
}

/// Its place in [`Known::calling`], for as long as this is kept.
struct Call {
    here: Here,
    path: OwnedObjectPath,
}

impl Drop for Call {
    fn drop(&mut self) {
        self.here.known().calling.remove(&self.path);
    }
}

/// Its place in [`Known::open`], for as long as this is kept.
struct Open {
    here: Here,
    path: OwnedObjectPath,
    close: CancellationToken,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.here.known().open.remove(&self.path);
    }
}

/// Until Bluetooth is turned off or the bus is gone.
async fn serve(state: &Arc<AppState>, bus: &zbus::Connection) -> zbus::Result<()> {
    let (news_to, news) = mpsc::channel(8);
    let here = Here::default();
    let profile = Profile {
        here: here.clone(),
        news: news_to,
    };
    bus.object_server().at(PROFILE, profile).await?;
    let ended = follow(state, bus, news, &here).await;
    here.close_all();
    // Gone before this returns: turned on again, they are called again.
    let cm = &state.connection_manager;
    for (device_id, generation) in cm.over_bluetooth().await {
        if let Err(error) = cm.disconnect(&device_id, generation).await {
            debug!(device_id = %device_id, %error, event = "bluetooth_link_not_closed", "Could not close a link");
        }
    }
    state.finding.set_bluetooth_problem(None);
    let manager = ProfileManagerProxy::new(bus).await?;
    let path = ObjectPath::try_from(PROFILE)?;
    if let Err(error) = manager.unregister_profile(&path).await {
        debug!(%error, event = "bluetooth_not_left", "BlueZ had no profile to take back");
    }
    bus.object_server().remove::<Profile, _>(path).await?;
    ended
}

async fn follow(
    state: &Arc<AppState>,
    bus: &zbus::Connection,
    mut news: mpsc::Receiver<News>,
    here: &Here,
) -> zbus::Result<()> {
    let mut wanted = state.finding.bluetooth();
    let mut events = state.broadcaster.subscribe();
    let daemon = fdo::DBusProxy::new(bus).await?;
    let mut owners = daemon
        .receive_name_owner_changed_with_args(&[(0, BLUEZ)])
        .await?;
    let mut is_registered = register(state, bus).await;
    // Once for all that may have it, then for those known to.
    let mut look = true;
    let mut call = tokio::time::interval(CALL_AGAIN);
    call.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = async { drop(wanted.wait_for(|wanted| !*wanted).await) } => return Ok(()),
            one = news.recv() => match one {
                Some(News::Connected(side, path, socket)) => {
                    take(state, here, side, path, socket);
                }
                Some(News::Close(path)) => here.close(&path),
                None => return Ok(()),
            },
            change = owners.next() => {
                let Some(change) = change else {
                    return Err(zbus::Error::InvalidReply);
                };
                is_registered = match change.args()?.new_owner().is_some() {
                    true => register(state, bus).await,
                    false => problem(state, NOT_RUNNING),
                };
                look = true;
                call.reset_immediately();
            }
            event = events.recv() => {
                let is_gone = matches!(
                    event,
                    Ok(DeviceEvent::StateChanged { new_state: DeviceState::Disconnected, .. })
                );
                if is_gone {
                    call.reset_after(CALL_SOON);
                }
            }
            () = state.finding.looking.notified() => {
                look = true;
                call.reset_immediately();
            }
            _ = call.tick() => {
                if !is_registered {
                    is_registered = register(state, bus).await;
                }
                if is_registered {
                    call_all(state, bus, here, std::mem::take(&mut look)).await;
                }
            }
        }
    }
}

fn problem(state: &AppState, problem: &str) -> bool {
    state
        .finding
        .set_bluetooth_problem(Some(problem.to_string()));
    false
}

/// Whether BlueZ tells of connections now.
async fn register(state: &AppState, bus: &zbus::Connection) -> bool {
    let asked = async {
        let manager = ProfileManagerProxy::new(bus).await?;
        // With no "Role" it is for both directions.
        let options = HashMap::from([
            ("Name", Variant::from("KDE Connect")),
            // Any that is free.
            ("Channel", Variant::from(0u16)),
            // Which device may do what is asked when it is paired here.
            ("RequireAuthentication", Variant::from(true)),
            ("RequireAuthorization", Variant::from(false)),
        ]);
        let path = ObjectPath::try_from(PROFILE)?;
        match manager.register_profile(&path, SERVICE, options).await {
            // From before.
            Err(zbus::Error::MethodError(name, _, _))
                if name.as_str() == "org.bluez.Error.AlreadyExists" =>
            {
                Ok(())
            }
            registered => registered,
        }
    };
    match asked.await {
        Ok(()) => {
            info!(
                event = "bluetooth_ready",
                "Devices can connect over Bluetooth"
            );
            state.finding.set_bluetooth_problem(None);
            true
        }
        Err(error) => {
            debug!(%error, event = "bluetooth_refused", "BlueZ takes no profile");
            problem(state, &why_refused(&error))
        }
    }
}

/// For the user: BlueZ is not there, or it says why it will not.
fn why_refused(error: &zbus::Error) -> String {
    let why = match error {
        // BlueZ's own errors.
        zbus::Error::MethodError(name, why, _) => why.clone().unwrap_or_else(|| name.to_string()),
        zbus::Error::FDO(error) => match &**error {
            fdo::Error::ServiceUnknown(_) | fdo::Error::NameHasNoOwner(_) => {
                return NOT_RUNNING.to_string()
            }
            error => error.to_string(),
        },
        error => error.to_string(),
    };
    format!("Bluetooth does not let this program in: {why}")
}

/// Call every device that has KDE Connect and is not here. With `look`, also
/// those that had none when BlueZ last asked: it asks again for this.
async fn call_all(state: &Arc<AppState>, bus: &zbus::Connection, here: &Here, look: bool) {
    let asked = async {
        let all = fdo::ObjectManagerProxy::new(bus, BLUEZ, "/").await?;
        zbus::Result::Ok(all.get_managed_objects().await?)
    };
    let objects = match asked.await {
        Ok(objects) => objects,
        Err(error) => {
            debug!(%error, event = "bluetooth_devices_unknown", "BlueZ names no devices");
            return;
        }
    };
    for (path, object) in objects {
        let has_it = object
            .iter()
            .find(|(name, _)| **name == DEVICE)
            .is_some_and(|(_, device)| has_kde_connect(device, look));
        if !has_it {
            continue;
        }
        // On a network it is reached there.
        if let Some(device_id) = here.device_at(&path) {
            if state.connection_manager.is_connected(&device_id).await
                || !may_meet(state, &device_id).await
            {
                continue;
            }
        }
        if here.known().open.contains_key(&path) {
            continue;
        }
        let Some(call) = here.call(&path) else {
            continue;
        };
        let bus = bus.clone();
        tokio::spawn(async move {
            let _call = call;
            let called = async {
                let device = DeviceProxy::builder(&bus).path(path.clone()).build();
                device.await?.connect_profile(SERVICE).await
            };
            // Out of reach, most of the time.
            if let Err(error) = called.await {
                debug!(device = %path, %error, event = "bluetooth_call_failed", "A device does not answer over Bluetooth");
            }
        });
    }
}

/// With `maybe`, also if it is something that can.
fn has_kde_connect(device: &HashMap<String, OwnedVariant>, maybe: bool) -> bool {
    let is_paired = device
        .get("Paired")
        .is_some_and(|paired| bool::try_from(paired).unwrap_or(false));
    let services = device
        .get("UUIDs")
        .and_then(|services| services.try_clone().ok())
        .and_then(|services| Vec::<String>::try_from(services).ok())
        .unwrap_or_default();
    let has_it = services.iter().any(|s| s.eq_ignore_ascii_case(SERVICE));
    let may_have_it = || {
        let icon = device
            .get("Icon")
            .and_then(|icon| <&str>::try_from(icon).ok());
        matches!(icon, Some("phone" | "computer"))
    };
    is_paired && (has_it || maybe && may_have_it())
}

/// Make a link of a connection, and keep to it until it ends.
fn take(state: &Arc<AppState>, here: &Here, side: Side, path: OwnedObjectPath, socket: OwnedFd) {
    let Some(open) = here.open(&path) else {
        debug!(device = %path, event = "bluetooth_second_connection", "A device is connected already");
        return;
    };
    let socket = UnixStream::from(std::os::fd::OwnedFd::from(socket));
    let socket = socket
        .set_nonblocking(true)
        .and_then(|()| tokio::net::UnixStream::from_std(socket));
    let socket = match socket {
        Ok(socket) => socket,
        Err(error) => {
            warn!(device = %path, %error, event = "bluetooth_socket_unusable", "Could not use a Bluetooth connection");
            return;
        }
    };
    let state = state.clone();
    tokio::spawn(async move {
        let cm = &state.connection_manager;
        let side = match side {
            Side::Calling if !may_know_us(&state, &open).await => Side::CallingHidden,
            side => side,
        };
        let greeting = cm.greet_over_bluetooth(socket, side, |identity| {
            let (state, open) = (state.clone(), &open);
            open.here.remember(&open.path, &identity.device_id);
            async move {
                let id = &identity.device_id;
                may_meet(&state, id).await && !is_downgrade(&state, &identity).await
            }
        });
        let greeted = tokio::select! {
            () = open.close.cancelled() => return,
            () = state.shutdown.cancelled() => return,
            greeted = tokio::time::timeout(INTRODUCTION, greeting) => greeted,
        };
        let (device_id, identity, generation) = match greeted {
            Ok(Ok(link)) => link,
            Ok(Err(error)) => {
                info!(device = %open.path, %error, event = "bluetooth_not_linked", "Not connecting over Bluetooth");
                return;
            }
            Err(_) => {
                info!(device = %open.path, event = "bluetooth_silent", "A device connected over Bluetooth does not say who it is");
                return;
            }
        };
        let closing = async {
            open.close.cancelled().await;
            let _ = cm.disconnect(&device_id, generation).await;
            // The link ends by that.
            std::future::pending::<()>().await;
        };
        let link = run_connection_sequence(state.clone(), device_id.clone(), identity, generation);
        tokio::select! {
            _ = link => {}
            () = closing => {}
        }
    });
}

/// Whether this one may learn who we are before it says who it is. Hidden,
/// only one known from before that may connect.
async fn may_know_us(state: &AppState, open: &Open) -> bool {
    match open.here.device_at(&open.path) {
        Some(device_id) => may_meet(state, &device_id).await,
        None => state.finding.visible(),
    }
}

#[cfg(test)]
#[path = "bluetooth_tests.rs"]
mod tests;
