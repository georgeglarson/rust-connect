//! The D-Bus interface of kdeconnect-kde
//!
//! Single Responsibility: have its objects on the session bus, and say what
//! changes in them.
//!
//! Programs that work with KDE Connect (its Plasma widget, its command line
//! tool, file manager extensions, scripts) ask the service
//! `org.kde.kdeconnect` for everything. With the same service here they work
//! with this daemon. When kdeconnect-kde runs too, the name is its own.

mod actions;
mod daemon;
mod device;
mod media;
mod messages;
mod notifications;
mod object;
mod plugins_file;
mod remote;
mod status;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use futures::StreamExt;
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time::Instant;
use tracing::info;
use zbus::fdo::{self, RequestNameFlags, RequestNameReply};
use zbus::names::InterfaceName;

use crate::api::types::{ApiError, ApiResponse};
use crate::app::AppState;
use crate::device::types::{DeviceEvent, DeviceId};
use crate::plugins::events::PluginEvent;
use crate::protocol::types::Packet;
use actions::{Clipboard, Contacts, FindMyPhone, Ping, Sftp, Share};
use daemon::Daemon;
use device::KnownDevice;
use media::Players;
use messages::{Conversations, Sms};
use notifications::Numbers;
use notifications::{Notification, Notifications};
use object::{say, AnyObject, Object, Properties, Said, Value};
use remote::{RemoteCommands, RemoteControl, RemoteKeyboard, RemoteVolume};
use status::{Battery, Connectivity, Lock, Telephony, VirtualMonitor};

const NAME: &str = "org.kde.kdeconnect";
const ROOT: &str = "/modules/kdeconnect";

/// The session bus is looked for again after this long.
const AGAIN: Duration = Duration::from_secs(60);
/// A device that connects says several things at once.
const SETTLE: Duration = Duration::from_millis(50);

/// Called from the production entry point only: a test that took this name
/// would be what the programs of whoever runs it talk to.
pub(crate) fn watch(state: &Arc<AppState>) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = state.shutdown.cancelled() => {}
            () = keep_serving(&state, zbus::Connection::session, AGAIN) => {}
        }
    });
}

async fn keep_serving<Bus>(state: &Arc<AppState>, connect: impl Fn() -> Bus, again: Duration)
where
    Bus: Future<Output = zbus::Result<zbus::Connection>>,
{
    let mut said = false;
    loop {
        let ended = match connect().await {
            Ok(bus) => {
                let ended = serve(state, &bus).await;
                let _ = bus.close().await;
                ended
            }
            Err(error) => Err(error),
        };
        if !std::mem::replace(&mut said, true) {
            info!(error = ?ended.err(), event = "no_session_bus", "Programs made for KDE Connect cannot reach this daemon over D-Bus");
        }
        tokio::time::sleep(again).await;
    }
}

/// Until the bus is gone.
async fn serve(state: &Arc<AppState>, bus: &zbus::Connection) -> zbus::Result<()> {
    let mut plugins = state.plugin_events.subscribe();
    let mut devices = state.broadcaster.subscribe();
    let mut computer = state.finding.changed.subscribe();
    let mut pairing = state.pairing_handler.asked.subscribe();
    let mut gone = std::pin::pin!(zbus::MessageStream::from(bus));
    let (says, mut said) = mpsc::unbounded_channel();
    let mut tree = Tree::new(says);
    tree.follow(state, bus).await?;
    // Behind kdeconnect-kde, if that has it.
    let queued = RequestNameFlags::empty();
    let got = bus.request_name_with_flags(NAME, queued).await?;
    if got == RequestNameReply::InQueue {
        info!(
            event = "kde_service_waits",
            "Programs made for KDE Connect reach KDE Connect's own daemon until that ends"
        );
    } else {
        info!(
            event = "kde_service",
            "Programs made for KDE Connect reach this daemon over D-Bus"
        );
    }
    let mut due = None;
    loop {
        let news = tokio::select! {
            () = at(due) => {
                due = None;
                tree.follow(state, bus).await?;
                continue;
            }
            message = gone.next() => match message {
                Some(_) => continue,
                None => return Ok(()),
            },
            // `tree` has the sender too, so there is always one.
            Some(news) = said.recv() => {
                tree.tell(state, bus, news).await?;
                continue;
            }
            // `state` has the sender.
            Ok(()) = computer.changed() => Vec::new(),
            Ok(()) = pairing.changed() => Vec::new(),
            event = plugins.recv() => match event {
                Ok(event) => plugin_news(state, event).await,
                Err(RecvError::Lagged(_)) => Vec::new(),
                Err(RecvError::Closed) => return Ok(()),
            },
            event = devices.recv() => match event {
                Ok(event) => device_news(event),
                Err(RecvError::Lagged(_)) => Vec::new(),
                Err(RecvError::Closed) => return Ok(()),
            },
        };
        for news in news {
            tree.tell(state, bus, news).await?;
        }
        due.get_or_insert_with(|| Instant::now() + SETTLE);
    }
}

async fn at(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

/// A signal of the object there.
type News = (String, &'static str, Said);

fn device_news(event: DeviceEvent) -> Vec<News> {
    let DeviceEvent::PairingFailed { device_id, reason } = event else {
        return Vec::new();
    };
    let said = ("pairingFailed", vec![Value::from(device::why(reason))]);
    vec![(device::path(&device_id), device::NAME, said)]
}

/// What is said of something that happened, and is not a change of what an
/// object has.
async fn plugin_news(state: &AppState, event: PluginEvent) -> Vec<News> {
    let (device_id, (interface, said)) = match event {
        PluginEvent::TelephonyUpdate { device_id, info } => {
            let event = match info.event.as_str() {
                _ if info.is_cancel => return Vec::new(),
                "ringing" => "callReceived",
                "missedCall" => "missedCall",
                _ => return Vec::new(),
            };
            let who = [info.phone_number, info.contact_name].map(Option::unwrap_or_default);
            let says = [event.to_string()].into_iter().chain(who);
            let says = says.map(Value::from).collect();
            (device_id, (Telephony::NAME, (Telephony::CALL, says)))
        }
        PluginEvent::ContactsUpdate { device_id } => {
            let contacts = state.plugins.contacts.get_contacts(&device_id);
            let uids = texts(contacts.into_iter().map(|contact| contact.uid));
            let said = (Contacts::SYNCHRONIZED, vec![uids]);
            (device_id, (Contacts::NAME, said))
        }
        PluginEvent::ShareUrl { device_id, url, .. } => (
            device_id,
            (Share::NAME, (Share::CAME, vec![Value::from(url)])),
        ),
        PluginEvent::MprisUpdate { device_id, .. } => {
            (device_id, (Players::NAME, (Players::CHANGED, Vec::new())))
        }
        PluginEvent::RemoteKeyboardEcho {
            device_id,
            key: Some(key),
            special_key,
            shift,
            ctrl,
            alt,
            super_key,
            is_ack: _,
        } => {
            let held = [shift, ctrl, alt, super_key].map(Value::from);
            let key = [Value::from(key), Value::from(special_key)];
            let says = key.into_iter().chain(held).collect();
            let said = (RemoteKeyboard::ECHO, says);
            (device_id, (RemoteKeyboard::NAME, said))
        }
        _ => return Vec::new(),
    };
    vec![(place(&device_id, interface), interface, said)]
}

/// A path, and the interface there.
type Place = (String, &'static str);

/// What is on the bus, and what was last said of it.
struct Tree {
    all: BTreeMap<Place, (Box<dyn AnyObject>, Properties)>,
    shared: Arc<Shared>,
}

impl Tree {
    fn new(says: UnboundedSender<News>) -> Self {
        let shared = Shared {
            says,
            numbers: Mutex::default(),
            files: tokio::sync::Mutex::default(),
        };
        Self {
            all: BTreeMap::new(),
            shared: Arc::new(shared),
        }
    }

    /// Say it, unless the object is not there.
    async fn tell(
        &mut self,
        state: &Arc<AppState>,
        bus: &zbus::Connection,
        news: News,
    ) -> zbus::Result<()> {
        let (path, interface, said) = news;
        let place = (path, interface);
        if !self.all.contains_key(&place) {
            // Its device may have come just now.
            self.follow(state, bus).await?;
        }
        if !self.all.contains_key(&place) {
            return Ok(());
        }
        say(bus, &place.0, interface, said).await
    }

    /// Have the objects there that there are now, and say what changed.
    async fn follow(&mut self, state: &Arc<AppState>, bus: &zbus::Connection) -> zbus::Result<()> {
        let mut wanted = BTreeMap::new();
        for (path, object) in objects(state, &self.shared).await {
            wanted.insert((path, object.interface()), object);
        }
        // First those that went and came, then what is said of them: who
        // hears of a device asks it at once.
        let went = |place: &&Place| !wanted.contains_key(*place);
        let went: Vec<_> = self.all.keys().filter(went).cloned().collect();
        for place in went {
            let name = InterfaceName::from_static_str_unchecked(place.1);
            bus.object_server()
                .remove_named(place.0.as_str(), name)
                .await?;
            self.all.remove(&place);
        }
        let mut came = Vec::new();
        for (place, object) in wanted {
            if self.all.contains_key(&place) {
                continue;
            }
            object.serve(bus, &place.0).await?;
            let now = object.now().await;
            self.all.insert(place.clone(), (object, now));
            came.push(place);
        }
        for (place, (object, before)) in &mut self.all {
            if came.contains(place) {
                continue;
            }
            let now = object.now().await;
            if now == *before {
                continue;
            }
            for said in object.says(before, &now) {
                say(bus, &place.0, place.1, said).await?;
            }
            *before = now;
        }
        Ok(())
    }
}

type Objects = Vec<(String, Box<dyn AnyObject>)>;

async fn objects(state: &Arc<AppState>, shared: &Arc<Shared>) -> Objects {
    let mut all = vec![served(ROOT.to_string(), Daemon(state.clone()))];
    let mut notify = Vec::new();
    for device in device::listed(state).await {
        let of = Of {
            state: state.clone(),
            id: device.id.clone(),
            shared: shared.clone(),
        };
        plugins_file::take(&of).await;
        let plugins = device::loaded(state, &device).await;
        if plugins.contains(&"notifications") {
            notify.push(of.id.to_string());
        }
        for plugin in plugins {
            plugin_objects(plugin, &of, &mut all);
        }
        all.push(served(device::path(&of.id), KnownDevice(of)));
    }
    shared.numbers().keep(&notify);
    all
}

/// What kdeconnect-kde has for `plugin` of a device.
fn plugin_objects(plugin: &str, of: &Of, all: &mut Objects) {
    fn at<T: Object>(of: &Of, object: T) -> (String, Box<dyn AnyObject>) {
        served(place(&of.id, T::NAME), object)
    }
    let here = || of.clone();
    let object = match plugin {
        "battery" => at(of, Battery(here())),
        "clipboard" => at(of, Clipboard(here())),
        "connectivity_report" => at(of, Connectivity(here())),
        "contacts" => at(of, Contacts(here())),
        "findmyphone" => at(of, FindMyPhone(here())),
        "lockdevice" => at(of, Lock(here())),
        "mprisremote" => at(of, Players::new(here())),
        "notifications" => {
            let known = notifications::of(&of.state, &of.id);
            let numbers = of.shared.numbers().give(&of.id, known.keys());
            let path = place(&of.id, Notifications::NAME);
            for (id, number) in numbers {
                let one = Notification { of: here(), id };
                all.push(served(format!("{path}/{number}"), one));
            }
            served(path, Notifications(here()))
        }
        "ping" => at(of, Ping(here())),
        "remotecommands" => at(of, RemoteCommands(here())),
        "remotecontrol" => at(of, RemoteControl(here())),
        "remotekeyboard" => at(of, RemoteKeyboard(here())),
        "remotesystemvolume" => at(of, RemoteVolume(here())),
        "sftp" => at(of, Sftp(here())),
        "share" => at(of, Share(here())),
        "sms" => {
            all.push(at(of, Conversations::new(here())));
            at(of, Sms::new(here()))
        }
        "telephony" => at(of, Telephony),
        "virtualmonitor" => at(of, VirtualMonitor(here())),
        // It has nothing to ask.
        _ => return,
    };
    all.push(object);
}

/// Where the object of a device with that interface is: at the last word of
/// it, or the conversations, which the device has itself.
fn place(device: &str, interface: &str) -> String {
    if interface == Conversations::NAME {
        return device::path(device);
    }
    let word = interface.rsplit('.').next().unwrap_or_default();
    format!("{}/{word}", device::path(device))
}

/// What the objects of all devices have together.
struct Shared {
    /// For a signal that is not the change of a property.
    says: UnboundedSender<News>,
    numbers: Mutex<Numbers>,
    files: tokio::sync::Mutex<plugins_file::Given>,
}

impl Shared {
    fn numbers(&self) -> MutexGuard<'_, Numbers> {
        self.numbers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn say(&self, device: &str, interface: &'static str, said: Said) {
        // The bus is gone, and with it who would hear.
        let _ = self.says.send((place(device, interface), interface, said));
    }
}

/// A device, for the objects that are about it.
#[derive(Clone)]
struct Of {
    state: Arc<AppState>,
    id: DeviceId,
    shared: Arc<Shared>,
}

impl Of {
    /// What the API handlers take.
    fn at(&self) -> (State<Arc<AppState>>, Path<String>) {
        (State(self.state.clone()), Path(self.id.to_string()))
    }

    async fn sends(&self, plugin: &str, packet: &Packet) -> fdo::Result<Option<Value>> {
        let connections = &self.state.connection_manager;
        let sent = connections.send_packet_from(plugin, &self.id, packet).await;
        sent.map(|()| None).map_err(failed)
    }
}

fn failed(error: crate::Error) -> fdo::Error {
    fdo::Error::Failed(error.to_string())
}

fn served(path: String, object: impl Object) -> (String, Box<dyn AnyObject>) {
    (path, Box::new(Arc::new(object)))
}

/// What an API handler answered, as a method's answer: its data, or why it
/// was refused.
fn answered<T: Serialize>(
    answer: Result<Json<ApiResponse<T>>, (StatusCode, Json<ApiError>)>,
) -> fdo::Result<T> {
    match answer {
        Ok(Json(answer)) => Ok(answer.data),
        Err((_, Json(refused))) => Err(fdo::Error::Failed(refused.error.message)),
    }
}

/// A method that gives nothing back.
fn done<T: Serialize>(
    answer: Result<Json<ApiResponse<T>>, (StatusCode, Json<ApiError>)>,
) -> fdo::Result<Option<Value>> {
    answered(answer).map(|_| None)
}

fn texts(all: impl IntoIterator<Item = impl Into<String>>) -> Value {
    let all: Vec<String> = all.into_iter().map(Into::into).collect();
    Value::from(all)
}

#[cfg(test)]
mod plugin_tests;
#[cfg(test)]
mod tests;
