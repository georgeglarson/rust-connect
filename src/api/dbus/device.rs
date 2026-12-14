//! A device, at `/modules/kdeconnect/devices/<id>`
//!
//! Single Responsibility: kdeconnect-kde's `Device` (core/device.h).

use std::collections::HashSet;

use async_trait::async_trait;
use axum::extract::Path;
use zbus::fdo;

use super::object::{differing, Asked, Member, Object, Properties, Said, Value};
use super::{answered, done, failed, plugins_file, texts, Of, ROOT};
use crate::api::extractors::ApiJson;
use crate::api::handlers::{self, DevicePluginSwitchRequest};
use crate::app::AppState;
use crate::device::types::{Device, DeviceId, PairingFailure};
use crate::device::{DeviceState, DeviceType};
use crate::protocol::pairing::PairState;
use Member::{Method, Property, Signal};

pub(super) const NAME: &str = "org.kde.kdeconnect.device";

/// What kdeconnect-kde calls a plugin.
pub(super) struct Kind {
    name: &'static str,
    icon: &'static str,
    /// The plugin that does the same here.
    pub(super) ours: &'static str,
    /// What the device sends it.
    hears: &'static [&'static str],
    /// What the device gets from it.
    sends: &'static [&'static str],
}

const fn kind(
    name: &'static str,
    icon: &'static str,
    ours: &'static str,
    hears: &'static [&'static str],
    sends: &'static [&'static str],
) -> Kind {
    Kind {
        name,
        icon,
        ours,
        hears,
        sends,
    }
}

/// From the kdeconnect_*.json of each plugin there.
#[rustfmt::skip]
pub(super) const KINDS: &[Kind] = &[
    kind("battery", "preferences-system-power-management", "battery", &["battery"], &["battery"]),
    kind("clipboard", "klipper", "clipboard", &["clipboard", "clipboard.connect", "clipboard.file"], &["clipboard", "clipboard.connect", "clipboard.file"]),
    kind("connectivity_report", "network-wireless", "connectivity", &["connectivity_report"], &[]),
    kind("contacts", "tag-people", "contacts", &["contacts.response_uids_timestamps", "contacts.response_vcards"], &["contacts.request_all_uids_timestamps", "contacts.request_vcards_by_uid"]),
    kind("digitizer", "input-tablet", "digitizer", &["digitizer.session", "digitizer"], &[]),
    kind("findmyphone", "edit-find", "findmyphone", &[], &["findmyphone.request"]),
    kind("findthisdevice", "edit-find", "findthisdevice", &["findmyphone.request"], &[]),
    kind("lockdevice", "lock", "lock", &["lock.request", "lock"], &["lock.request", "lock"]),
    kind("mmtelephony", "call-start", "mmtelephony", &["telephony", "telephony.request_mute"], &["telephony"]),
    kind("mousepad", "edit-select", "mousepad", &["mousepad.request"], &["mousepad.keyboardstate"]),
    kind("mpriscontrol", "media-playback-start", "mpris", &["mpris.request"], &["mpris"]),
    kind("mprisremote", "applications-multimedia", "mpris", &["mpris"], &["mpris.request"]),
    kind("notifications", "preferences-desktop-notification", "notification", &["notification"], &["notification.request", "notification.reply", "notification.action"]),
    kind("pausemusic", "media-playback-pause", "pausemusic", &["telephony"], &[]),
    kind("ping", "dialog-ok", "ping", &["ping"], &["ping"]),
    kind("presenter", "view-presentation", "presenter", &["presenter"], &[]),
    kind("remotecommands", "system-run", "remotecommands", &["runcommand"], &["runcommand.request"]),
    kind("remotecontrol", "edit-select", "remotekeyboard", &[], &["mousepad.request"]),
    kind("remotekeyboard", "edit-select", "remotekeyboard", &["mousepad.echo", "mousepad.keyboardstate"], &["mousepad.request"]),
    kind("remotesystemvolume", "player-volume", "systemvolume", &["systemvolume"], &["systemvolume.request"]),
    kind("runcommand", "system-run", "runcommand", &["runcommand.request"], &["runcommand", "runcommand.output"]),
    kind("screensaver_inhibit", "preferences-desktop-screensaver", "screensaver-inhibit", &[], &[]),
    kind("sendnotifications", "preferences-desktop-notification", "sendnotifications", &["notification.request"], &["notification"]),
    kind("sftp", "folder-documents", "sftp", &["sftp"], &["sftp.request"]),
    kind("share", "folder-network", "share", &["share.request"], &["share.request", "share.request.update"]),
    kind("shareinputdevices", "dialog-input-devices", "shareinputdevices", &["shareinputdevices"], &["mousepad.request", "shareinputdevices.request"]),
    kind("shareinputdevicesremote", "dialog-input-devices", "shareinputdevicesremote", &["mousepad.request", "shareinputdevices.request"], &["shareinputdevices"]),
    kind("sms", "mail-message-new-list", "sms", &["sms.messages", "sms.attachment_file"], &["sms.request", "sms.request_conversations", "sms.request_conversation", "sms.request_attachment"]),
    kind("systemvolume", "audio-volume-high", "systemvolume", &["systemvolume.request"], &["systemvolume"]),
    kind("telephony", "call-start", "telephony", &["telephony"], &["telephony.request_mute"]),
    kind("virtualmonitor", "krdc", "virtualmonitor", &["virtualmonitor", "virtualmonitor.request"], &["virtualmonitor", "virtualmonitor.request"]),
];

impl Kind {
    pub(super) fn id(&self) -> String {
        format!("kdeconnect_{}", self.name)
    }

    /// As `pluginsForCapabilities` (core/pluginloader.cpp) has it.
    fn works_with(&self, device: &Device) -> bool {
        let among = |theirs: &[String], ours: &[&str]| {
            let named = |their: &String| {
                let name = their.strip_prefix("kdeconnect.");
                name.is_some_and(|name| ours.contains(&name))
            };
            theirs.iter().any(named)
        };
        let neither = self.hears.is_empty() && self.sends.is_empty();
        neither
            || among(&device.outgoing_capabilities, self.hears)
            || among(&device.incoming_capabilities, self.sends)
    }

    pub(super) fn is_on(&self, state: &AppState, device: &DeviceId) -> bool {
        state.plugin_switches.is_enabled(self.ours, device)
    }
}

/// By its whole name, `kdeconnect_sms`.
fn named(plugin: &str) -> Option<&'static Kind> {
    let name = plugin.strip_prefix("kdeconnect_")?;
    KINDS.iter().find(|kind| kind.name == name)
}

/// The names of the plugins at work for the device.
pub(super) async fn loaded(state: &AppState, device: &Device) -> Vec<&'static str> {
    if !reachable(device) || !state.pairing_handler.is_paired(&device.id).await {
        return Vec::new();
    }
    let works = |kind: &&Kind| kind.works_with(device) && kind.is_on(state, &device.id);
    KINDS.iter().filter(works).map(|kind| kind.name).collect()
}

/// Of a device that works with all of them.
#[cfg(test)]
pub(super) fn all_capabilities() -> Vec<String> {
    let all = KINDS
        .iter()
        .flat_map(|kind| kind.hears.iter().chain(kind.sends));
    all.map(|name| format!("kdeconnect.{name}")).collect()
}

pub(super) fn path(device: &str) -> String {
    format!("{ROOT}/devices/{}", known_as(device))
}

/// What a device is called on the bus, where a path takes only letters,
/// digits and underscores: as kdeconnect-kde has it (core/dbushelper.cpp,
/// filterNonExportableCharacters).
pub(super) fn known_as(device: &str) -> String {
    device.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
}

pub(super) fn reachable(device: &Device) -> bool {
    device.state == DeviceState::Connected
}

/// The devices kdeconnect-kde would have: one that is not paired is gone
/// once it cannot be reached.
pub(super) async fn listed(state: &AppState) -> Vec<Device> {
    let mut listed = Vec::new();
    let mut paired = HashSet::new();
    for device in state.registry.list().await {
        let pairing = state.pairing_handler.pair_state(&device.id).await;
        if reachable(&device) || pairing != PairState::NotPaired {
            if pairing == PairState::Paired {
                paired.insert(device.id.clone());
            }
            listed.push(device);
        }
    }
    // Two ids can come to the same path. A stranger does not get that of a
    // paired device.
    listed.sort_by_key(|device| !paired.contains(&device.id));
    let mut places = HashSet::new();
    listed.retain(|device| places.insert(known_as(&device.id)));
    listed.sort_by(|a, b| a.id.cmp(&b.id));
    listed
}

pub(super) fn why(failure: PairingFailure) -> &'static str {
    match failure {
        PairingFailure::TimedOut => "Timed out",
        PairingFailure::CancelledThere => "Canceled by other peer",
        PairingFailure::CancelledHere => "Cancelled by user",
        PairingFailure::ClocksDiffer => "Device clocks are out of sync",
        PairingFailure::NotReachable => "Device not reachable",
    }
}

/// `ab:cd:ef`, to read it out.
fn in_pairs(fingerprint: &str) -> String {
    let letters: Vec<char> = fingerprint.chars().filter(|c| *c != ':').collect();
    let pairs = letters.chunks(2).map(|pair| pair.iter().collect());
    pairs.collect::<Vec<String>>().join(":")
}

pub(super) struct KnownDevice(pub(super) Of);

impl KnownDevice {
    async fn pairing(&self) -> PairState {
        self.0.state.pairing_handler.pair_state(&self.0.id).await
    }

    async fn device(&self) -> fdo::Result<Device> {
        let device = self.0.state.registry.get(&self.0.id).await;
        device.map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    /// The key to compare while pairing, and then the one that was compared.
    async fn key(&self) -> String {
        let pairing = &self.0.state.pairing_handler;
        let key = pairing.get_verification_key(&self.0.id).await;
        let key = key.ok().flatten();
        key.or_else(|| self.0.state.cert_manager.pairing_key(&self.0.id))
            .unwrap_or_else(|| "Pairing is not in progress".to_string())
    }
}

pub(super) const fn number(pairing: PairState) -> i32 {
    match pairing {
        PairState::NotPaired => 0,
        PairState::Requested => 1,
        PairState::RequestedByPeer => 2,
        PairState::Paired => 3,
    }
}

const fn type_of(device: DeviceType) -> (&'static str, &'static str) {
    match device {
        DeviceType::Desktop => ("desktop", "computer-symbolic"),
        DeviceType::Laptop => ("laptop", "computer-laptop-symbolic"),
        DeviceType::Phone => ("phone", "smartphone-symbolic"),
        DeviceType::Tablet => ("tablet", "tablet-symbolic"),
        DeviceType::Tv => ("tv", "video-television-symbolic"),
        DeviceType::Unknown => ("unknown", "computer-symbolic"),
    }
}

/// The plugins at work: for [`Object::changed`].
const LOADED: &str = "loadedPlugins";

#[async_trait]
impl Object for KnownDevice {
    const NAME: &'static str = NAME;
    const MEMBERS: &'static [Member] = &[
        Property("type", "s"),
        Property("name", "s"),
        Property("iconName", "s"),
        Property("verificationKey", "s"),
        Property("statusIconName", "s"),
        Property("isReachable", "b"),
        Property("reachableAddresses", "as"),
        Property("activeProviderNames", "as"),
        Property("connectionDescription", "s"),
        Property("isPaired", "b"),
        Property("isPairRequested", "b"),
        Property("isPairRequestedByPeer", "b"),
        Property("pairState", "i"),
        Property("supportedPlugins", "as"),
        Method("verificationKey", "", "s"),
        Method("encryptionInfo", "", "s"),
        Method("pairStateAsInt", "", "i"),
        Method("isPaired", "", "b"),
        Method("isPairRequested", "", "b"),
        Method("isPairRequestedByPeer", "", "b"),
        Method("loadedPlugins", "", "as"),
        Method("hasPlugin", "s", "b"),
        Method("pluginsConfigFile", "", "s"),
        Method("setPluginEnabled", "sb", ""),
        Method("isPluginEnabled", "s", "b"),
        Method("requestPairing", "", ""),
        Method("unpair", "", ""),
        Method("reloadPlugins", "", ""),
        Method("acceptPairing", "", ""),
        Method("cancelPairing", "", ""),
        Method("pluginIconName", "s", "s"),
        Signal("pluginsChanged", ""),
        Signal("linksChanged", ""),
        Signal("reachableChanged", "b"),
        Signal("pairStateChanged", "i"),
        Signal("pairingFailed", "s"),
        Signal("nameChanged", "s"),
        Signal("typeChanged", "s"),
        Signal("statusIconNameChanged", ""),
    ];

    async fn properties(&self) -> Properties {
        let Ok(device) = self.device().await else {
            return Properties::new();
        };
        let pairing = self.pairing().await;
        let (kind, icon) = type_of(device.device_type);
        let is_reachable = reachable(&device);
        let on_bluetooth = self.0.state.connection_manager.over_bluetooth().await;
        let on_bluetooth = on_bluetooth.iter().any(|(id, _)| *id == device.id);
        let way = if on_bluetooth { "Bluetooth" } else { "LAN" };
        // Over Bluetooth, it is the one it had on a network before.
        let address = device.address.filter(|_| is_reachable && !on_bluetooth);
        let address = address.map(|address| address.ip().to_string());
        let described = match &address {
            Some(address) => Some(format!("{address} ({way})")),
            None => on_bluetooth.then(|| way.to_string()),
        };
        let works = KINDS.iter().filter(|kind| kind.works_with(&device));
        vec![
            ("type", Value::from(kind)),
            ("name", Value::from(device.name.clone())),
            ("iconName", Value::from(icon)),
            ("verificationKey", Value::from(self.key().await)),
            ("statusIconName", Value::from(icon)),
            ("isReachable", Value::from(is_reachable)),
            ("reachableAddresses", texts(address)),
            ("activeProviderNames", texts(is_reachable.then_some(way))),
            (
                "connectionDescription",
                Value::from(described.unwrap_or_default()),
            ),
            ("isPaired", Value::from(pairing == PairState::Paired)),
            (
                "isPairRequested",
                Value::from(pairing == PairState::Requested),
            ),
            (
                "isPairRequestedByPeer",
                Value::from(pairing == PairState::RequestedByPeer),
            ),
            ("pairState", Value::from(number(pairing))),
            ("supportedPlugins", texts(works.map(Kind::id))),
            (LOADED, texts(loaded(&self.0.state, &device).await)),
        ]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let (state, device) = self.0.at();
        let pairing = self.pairing().await;
        let named = named(&asked.text(0));
        let is_loaded = |loaded: &[&str]| named.is_some_and(|kind| loaded.contains(&kind.name));
        Ok(Some(match method {
            "verificationKey" => Value::from(self.key().await),
            "encryptionInfo" => {
                let known = handlers::get_device_encryption(state, device).await;
                let known = answered(known)?;
                Value::from(format!(
                    "SHA256 fingerprint of your device certificate is: {}\nSHA256 fingerprint of remote device certificate is: {}\nProtocol version: {}\n",
                    in_pairs(&known.own_fingerprint),
                    in_pairs(&known.device_fingerprint), known.protocol_version
                ))
            }
            "pairStateAsInt" => Value::from(number(pairing)),
            "isPaired" => Value::from(pairing == PairState::Paired),
            "isPairRequested" => Value::from(pairing == PairState::Requested),
            "isPairRequestedByPeer" => Value::from(pairing == PairState::RequestedByPeer),
            "loadedPlugins" => {
                let loaded = loaded(&self.0.state, &self.device().await?).await;
                texts(loaded.iter().map(|name| format!("kdeconnect_{name}")))
            }
            "hasPlugin" => Value::from(is_loaded(
                &loaded(&self.0.state, &self.device().await?).await,
            )),
            "pluginsConfigFile" => {
                let file = plugins_file::give(&self.0).await.map_err(failed)?;
                Value::from(file.to_string_lossy().into_owned())
            }
            "setPluginEnabled" => {
                let Some(kind) = named else {
                    let why = format!("There is no plugin {}", asked.text(0));
                    return Err(fdo::Error::InvalidArgs(why));
                };
                let Path(id) = device;
                let at = Path((id, kind.ours.to_string()));
                let enabled = asked.flag(1);
                let wanted = ApiJson(DevicePluginSwitchRequest { enabled });
                return done(handlers::set_device_plugin_switch(state, at, wanted).await);
            }
            "isPluginEnabled" => {
                Value::from(named.is_some_and(|kind| kind.is_on(&self.0.state, &self.0.id)))
            }
            "requestPairing" => return done(handlers::pair_device(state, device).await),
            "acceptPairing" if pairing == PairState::RequestedByPeer => {
                return done(handlers::pair_device(state, device).await)
            }
            "acceptPairing" => {
                let why = "The device does not ask to be paired";
                return Err(fdo::Error::Failed(why.into()));
            }
            "cancelPairing" => return done(handlers::cancel_pairing(state, device).await),
            "unpair" => return done(handlers::unpair_device(state, device).await),
            "reloadPlugins" => {
                plugins_file::take(&self.0).await;
                return Ok(None);
            }
            "pluginIconName" => Value::from(named.map_or("", |kind| kind.icon)),
            _ => return Err(fdo::Error::UnknownMethod(method.into())),
        }))
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let told = [
            ("isReachable", "reachableChanged"),
            ("pairState", "pairStateChanged"),
            ("name", "nameChanged"),
            ("type", "typeChanged"),
        ];
        let told = differing(before, now, &told).into_iter();
        let mut said: Vec<Said> = told.map(|(signal, value)| (signal, vec![value])).collect();
        let hinted = [
            (LOADED, "pluginsChanged"),
            ("supportedPlugins", "pluginsChanged"),
            ("connectionDescription", "linksChanged"),
            ("statusIconName", "statusIconNameChanged"),
        ];
        for (signal, _) in differing(before, now, &hinted) {
            if !said.iter().any(|(known, _)| *known == signal) {
                said.push((signal, Vec::new()));
            }
        }
        said
    }
}
