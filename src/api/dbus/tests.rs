#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use std::collections::HashMap;

use zbus::wire::{DynamicType, OwnedVariant, Variant};

use super::object::{each, Member};
use super::*;
use crate::api::handlers::device_tests::{connect_paired_peer, test_state, OUR_ID, PEER_ID};
use crate::device::types::Device;
use crate::device::{DeviceState, DeviceType};
use crate::plugins::desktop_popup::fake::Desktop;
use crate::services::finding;

const WAIT: Duration = Duration::from_secs(10);

/// A program that talks to the service.
pub(super) struct Client {
    bus: zbus::Connection,
    signals: zbus::MessageStream,
    _served: tokio::task::JoinHandle<()>,
    _desktop: Desktop,
}

pub(super) fn phone(id: &str, name: &str) -> Device {
    let mut phone = Device::new(id.to_string(), name.to_string(), DeviceType::Phone, 8);
    phone.state = DeviceState::Connected;
    phone
}

impl Client {
    pub(super) async fn of(state: &Arc<AppState>) -> Self {
        let desktop = Desktop::start().await;
        let bus = desktop.connect().await;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .path_namespace(ROOT)
            .build()
            .unwrap();
        let signals = zbus::MessageStream::for_match_rule(rule, &bus, None).await;
        let signals = signals.unwrap();
        let names = fdo::DBusProxy::new(&bus).await.unwrap();
        let served = {
            let state = state.clone();
            let bus = desktop.connect().await;
            tokio::spawn(async move { serve(&state, &bus).await.unwrap() })
        };
        let name = zbus::names::BusName::try_from(NAME).unwrap();
        while !names.name_has_owner(name.clone()).await.unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Self {
            bus,
            signals,
            _served: served,
            _desktop: desktop,
        }
    }

    pub(super) async fn try_ask<T>(
        &self,
        path: &str,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + DynamicType),
    ) -> zbus::Result<T>
    where
        T: serde::de::DeserializeOwned + zbus::wire::Type,
    {
        let answer = self
            .bus
            .call_method(Some(NAME), path, Some(interface), method, body)
            .await?;
        answer.body().deserialize()
    }

    pub(super) async fn ask<T>(
        &self,
        path: &str,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + DynamicType),
    ) -> T
    where
        T: serde::de::DeserializeOwned + zbus::wire::Type,
    {
        let answer = self.try_ask(path, interface, method, body).await;
        answer.unwrap_or_else(|e| panic!("{method}: {e}"))
    }

    pub(super) async fn all(&self, path: &str, interface: &str) -> HashMap<String, OwnedVariant> {
        let properties = "org.freedesktop.DBus.Properties";
        self.ask(path, properties, "GetAll", &(interface,)).await
    }

    /// The next signal: its path, name and what it says.
    pub(super) async fn hears(&mut self) -> (String, String, String) {
        let heard = tokio::time::timeout(WAIT, self.signals.next()).await;
        let heard = heard.expect("a signal").unwrap().unwrap();
        let header = heard.header();
        let body = heard.body();
        let says = if body.is_empty() {
            String::new()
        } else {
            let says: zbus::wire::Structure<'_> = body.deserialize().unwrap();
            let says: Vec<_> = says.fields().iter().map(Variant::to_string).collect();
            says.join(", ")
        };
        let path = header.path().unwrap().to_string();
        (path, header.member().unwrap().to_string(), says)
    }
}

pub(super) fn signatures(members: &[Member]) -> HashMap<&'static str, &'static str> {
    let properties = members.iter().filter_map(|member| match member {
        Member::Property(name, is) | Member::Setting(name, is) => Some((*name, *is)),
        Member::Method(..) | Member::Signal(..) => None,
    });
    properties.collect()
}

#[test]
fn types_are_split_one_by_one() {
    assert_eq!(each("sa{sv}i"), ["s", "a{sv}", "i"]);
    assert_eq!(each("a(xsss)aay"), ["a(xsss)", "aay"]);
    assert!(each("").is_empty());
}

/// What an object has, as `kde-interfaces.txt` writes it.
fn written<T: Object>() -> Vec<String> {
    let members = T::MEMBERS.iter().map(|member| match member {
        Member::Method(name, takes, gives) => format!("method {name}({takes}) -> ({gives})"),
        Member::Property(name, is) => format!("property {name} {is} read"),
        Member::Setting(name, is) => format!("property {name} {is} readwrite"),
        Member::Signal(name, says) => format!("signal {name}({says})"),
    });
    let mut members: Vec<String> = members.collect();
    members.sort();
    members
}

/// The file was read from a running kdeconnectd with two devices.
#[test]
fn every_object_has_what_kdeconnect_has() {
    let mut theirs: HashMap<&str, Vec<String>> = HashMap::new();
    let mut interface = "";
    for line in include_str!("kde-interfaces.txt").lines() {
        match line.strip_prefix("  ") {
            Some(member) => theirs.get_mut(interface).unwrap().push(member.into()),
            None => {
                interface = line;
                theirs.insert(line, Vec::new());
            }
        }
    }
    let mut same = |name: &str, ours: Vec<String>| {
        let mut theirs = theirs.remove(name).unwrap_or_else(|| panic!("no {name}"));
        theirs.sort();
        assert_eq!(ours, theirs, "{name}");
    };
    macro_rules! same {
        ($($object:ty),+ $(,)?) => { $(same(<$object>::NAME, written::<$object>());)+ };
    }
    same!(
        Daemon,
        KnownDevice,
        Battery,
        Clipboard,
        Connectivity,
        Contacts
    );
    same!(
        Conversations,
        FindMyPhone,
        Lock,
        Notification,
        Notifications
    );
    same!(Ping, Players, RemoteCommands, RemoteControl, RemoteKeyboard);
    same!(RemoteVolume, Sftp, Share, Sms, Telephony, VirtualMonitor);
    let missing: Vec<_> = theirs.into_keys().collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[tokio::test]
async fn the_computer_and_its_devices_are_there() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let (_peer, _link, _dir) = connect_paired_peer(&state).await;
    state.registry.add(phone(PEER_ID, "Phone")).await.unwrap();
    let client = Client::of(&state).await;
    let daemon = Daemon::NAME;

    assert_eq!(
        client.ask::<String>(ROOT, daemon, "selfId", &()).await,
        OUR_ID
    );
    assert_eq!(
        client
            .ask::<String>(ROOT, daemon, "announcedName", &())
            .await,
        "Us"
    );
    for body in [(true, true), (false, false)] {
        let devices: Vec<String> = client.ask(ROOT, daemon, "devices", &body).await;
        assert_eq!(devices, [PEER_ID]);
    }
    let devices: Vec<String> = client.ask(ROOT, daemon, "devices", &()).await;
    assert_eq!(devices, [PEER_ID]);
    let names: HashMap<String, String> = client.ask(ROOT, daemon, "deviceNames", &(true,)).await;
    assert_eq!(names, HashMap::from([(PEER_ID.into(), "Phone".into())]));
    let id: String = client
        .ask(ROOT, daemon, "deviceIdByName", &("Phone",))
        .await;
    assert_eq!(id, PEER_ID);

    let path = device::path(PEER_ID);
    let all = client.all(&path, device::NAME).await;
    let is = signatures(KnownDevice::MEMBERS);
    assert_eq!(all.len(), is.len());
    for (name, value) in &all {
        assert_eq!(value.value_signature(), is[name.as_str()], "{name}");
    }
    let all = client.all(ROOT, daemon).await;
    let is = signatures(Daemon::MEMBERS);
    assert_eq!(all.len(), is.len());
    for (name, value) in &all {
        assert_eq!(value.value_signature(), is[name.as_str()], "{name}");
    }
}

#[tokio::test]
async fn a_device_on_bluetooth_is_not_said_to_be_on_the_network() {
    use crate::protocol::connection::over_bluetooth::Side;
    use std::future::ready;
    let (state, _data) = test_state();
    let cm = &state.connection_manager;
    cm.set_device_identity(OUR_ID, "desk");
    let (far, _far_dir) = crate::utils::test_support::lone_end(PEER_ID);
    let (one, two) = tokio::io::duplex(1024);
    let (called, calling) = tokio::join!(
        cm.greet_over_bluetooth(one, Side::Called, |_| ready(true)),
        far.greet_over_bluetooth(two, Side::Calling, |_| ready(true)),
    );
    called.unwrap();
    calling.unwrap();
    let mut device = phone(PEER_ID, "Phone");
    // Where it was the last time.
    device.address = Some("192.0.2.7:1716".parse().unwrap());
    state.registry.add(device).await.unwrap();
    let client = Client::of(&state).await;
    let all = client.all(&device::path(PEER_ID), device::NAME).await;
    let of = |name: &str| all[name].try_clone().unwrap();
    let names = Vec::<String>::try_from(of("activeProviderNames")).unwrap();
    assert_eq!(names, ["Bluetooth"]);
    let described = String::try_from(of("connectionDescription")).unwrap();
    assert_eq!(described, "Bluetooth");
    let addresses = Vec::<String>::try_from(of("reachableAddresses")).unwrap();
    assert!(addresses.is_empty(), "{addresses:?}");
}

#[tokio::test]
async fn what_changes_is_said() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let mut client = Client::of(&state).await;
    let path = device::path(PEER_ID);

    state.registry.add(phone(PEER_ID, "Phone")).await.unwrap();
    let here = || DeviceEvent::Connected {
        device_id: PEER_ID.to_string(),
        address: "10.0.0.2:1716".parse().unwrap(),
    };
    state.broadcaster.broadcast(here());
    let says = |path: &str, name: &str, body: String| (path.to_string(), name.to_string(), body);
    let id = Variant::from(PEER_ID).to_string();
    assert_eq!(client.hears().await, says(ROOT, "deviceAdded", id.clone()));
    assert_eq!(
        client.hears().await,
        says(ROOT, "deviceListChanged", String::new())
    );

    state
        .registry
        .modify(&PEER_ID.to_string(), |d| {
            d.name = "New".into();
            Ok(())
        })
        .await
        .unwrap();
    state.broadcaster.broadcast(here());
    let name = Variant::from("New").to_string();
    assert_eq!(client.hears().await, says(&path, "nameChanged", name));

    let reason = crate::device::types::PairingFailure::TimedOut;
    let device_id = PEER_ID.to_string();
    state
        .broadcaster
        .broadcast(DeviceEvent::PairingFailed { device_id, reason });
    let why = Variant::from("Timed out").to_string();
    assert_eq!(client.hears().await, says(&path, "pairingFailed", why));

    state.registry.remove(&PEER_ID.to_string()).await.unwrap();
    state.broadcaster.broadcast(here());
    assert_eq!(client.hears().await, says(ROOT, "deviceRemoved", id));
    assert_eq!(
        client.hears().await,
        says(ROOT, "deviceListChanged", String::new())
    );
    let asked = client
        .try_ask::<bool>(&path, device::NAME, "isPaired", &())
        .await;
    assert!(asked.is_err());
}

/// A widget that shows the paired ones has nothing else to go by: as KDE
/// Connect has it (core/daemon.cpp, onDeviceStatusChanged).
#[tokio::test]
async fn a_device_that_is_unpaired_changes_the_list() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let (_peer, _link, _dir) = connect_paired_peer(&state).await;
    state.registry.add(phone(PEER_ID, "Phone")).await.unwrap();
    let mut client = Client::of(&state).await;
    let path = device::path(PEER_ID);
    let _: () = client.ask(&path, device::NAME, "unpair", &()).await;
    let mut missing = vec![
        "deviceVisibilityChanged",
        "deviceListChanged",
        "pairStateChanged",
    ];
    // `hears` fails when nothing more comes.
    while !missing.is_empty() {
        let name = client.hears().await.1;
        missing.retain(|one| *one != name);
    }
}

/// Nothing happens to a device or a plugin then.
#[tokio::test]
async fn another_name_for_this_computer_is_said_at_once() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let mut client = Client::of(&state).await;
    let daemon = Daemon::NAME;
    let _: () = client
        .ask(ROOT, daemon, "setAnnouncedName", &("Table",))
        .await;
    let name = Variant::from("Table").to_string();
    let expected = (ROOT.to_string(), "announcedNameChanged".to_string(), name);
    assert_eq!(client.hears().await, expected);
}

#[tokio::test]
async fn each_way_to_connect_is_listed_and_can_be_turned() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let mut client = Client::of(&state).await;
    let daemon = Daemon::NAME;
    let ways: Vec<String> = client.ask(ROOT, daemon, "linkProviders", &()).await;
    assert_eq!(
        ways,
        ["Bluetooth (beta)|bluetooth|disabled", "LAN|lan|enabled"]
    );

    // By its id or its name, however it is written, as with KDE Connect.
    let change = "setLinkProviderState";
    let _: () = client.ask(ROOT, daemon, change, &("Lan", false)).await;
    assert!(!finding::computer(&state).unwrap().lan);
    let now = vec!["Bluetooth (beta)|bluetooth|disabled", "LAN|lan|disabled"];
    let expected = (
        ROOT.to_string(),
        "linkProvidersChanged".to_string(),
        Variant::from(now).to_string(),
    );
    assert_eq!(client.hears().await, expected);
    let _: () = client.ask(ROOT, daemon, change, &("bluetooth", true)).await;
    assert!(finding::computer(&state).unwrap().bluetooth);
    let unknown = client.try_ask::<()>(ROOT, daemon, change, &("loopback", true));
    assert!(unknown.await.is_err());
}

/// Another computer with this daemon has hyphens in its id, and a path takes
/// none.
#[tokio::test]
async fn a_device_with_hyphens_in_its_id_is_there() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let id = "b07052cf-ce40-487e-bc68-40eb1c4c7526";
    state.registry.add(phone(id, "Desk")).await.unwrap();
    let client = Client::of(&state).await;
    let devices: Vec<String> = client.ask(ROOT, Daemon::NAME, "devices", &()).await;
    assert_eq!(devices, ["b07052cf_ce40_487e_bc68_40eb1c4c7526"]);
    let path = format!("{ROOT}/devices/{}", devices[0]);
    let all = client.all(&path, device::NAME).await;
    assert_eq!(String::try_from(all["name"].clone()).unwrap(), "Desk");
}

/// Anyone on the network can say it has the id of a paired device, with
/// something else for its hyphens.
#[tokio::test]
async fn a_stranger_does_not_take_the_place_of_a_paired_device() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let (ours, stranger) = ("b07052cf_ce40", "b07052cf-ce40");
    let paired = state.pairing_handler.paired_handle();
    let now = jiff::Timestamp::now();
    paired.write().await.insert(ours.to_string(), now);
    state.registry.add(phone(ours, "Phone")).await.unwrap();
    let stranger = phone(stranger, "Stranger");
    state.registry.add(stranger).await.unwrap();
    let client = Client::of(&state).await;
    let devices: Vec<String> = client.ask(ROOT, Daemon::NAME, "devices", &()).await;
    assert_eq!(devices, [ours]);
    let all = client.all(&device::path(ours), device::NAME).await;
    assert_eq!(String::try_from(all["name"].clone()).unwrap(), "Phone");
}

/// It is said of an object that is not there yet.
#[tokio::test]
async fn what_a_device_says_as_it_comes_is_not_lost() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let mut client = Client::of(&state).await;
    state.registry.add(phone(PEER_ID, "Phone")).await.unwrap();
    let reason = crate::device::types::PairingFailure::ClocksDiffer;
    let device_id = PEER_ID.to_string();
    state
        .broadcaster
        .broadcast(DeviceEvent::PairingFailed { device_id, reason });
    let mut heard = Vec::new();
    while heard.last().is_none_or(|last| last != "pairingFailed") {
        heard.push(client.hears().await.1);
    }
    assert_eq!(heard, ["deviceAdded", "deviceListChanged", "pairingFailed"]);
}

#[tokio::test]
async fn asking_to_pair_is_said() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    state.registry.add(phone(PEER_ID, "Phone")).await.unwrap();
    let mut client = Client::of(&state).await;
    let device = PEER_ID.to_string();
    state
        .pairing_handler
        .initiate_pairing(&device)
        .await
        .unwrap();
    let mut heard = Vec::new();
    for _ in 0..3 {
        heard.push(client.hears().await.1);
    }
    let expected = [
        "deviceVisibilityChanged",
        "deviceListChanged",
        "pairStateChanged",
    ];
    assert_eq!(heard, expected);
    let state = client
        .ask::<i32>(&device::path(PEER_ID), device::NAME, "pairStateAsInt", &())
        .await;
    assert_eq!(state, 1);
}

/// KDE's settings page writes to the file it is told of, and says nothing.
#[tokio::test]
async fn plugins_are_switched_in_the_file_kdes_settings_write() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    state.registry.add(phone(PEER_ID, "Phone")).await.unwrap();
    let plugins = &state.plugin_registry;
    plugins.register(state.plugins.battery.clone()).await;
    plugins.register(state.plugins.ping.clone()).await;
    let client = Client::of(&state).await;
    let path = device::path(PEER_ID);
    let ask = async || {
        let file = client.ask(&path, device::NAME, "pluginsConfigFile", &());
        let file: String = file.await;
        (std::fs::read_to_string(&file).unwrap(), file)
    };
    let (text, file) = ask().await;
    assert!(!file.ends_with(".json"), "{file}");
    assert!(text.starts_with("[Plugins]\n"));
    let is_on = || {
        let on = |plugin| state.plugin_switches.is_enabled(plugin, PEER_ID);
        (on("battery"), on("ping"))
    };
    assert_eq!(is_on(), (true, true));
    assert!(text.contains("\nkdeconnect_batteryEnabled=true\n"));
    // Switched elsewhere after it was told: that stays.
    let ping = (("kdeconnect_ping", false),);
    let _: () = client
        .ask(&path, device::NAME, "setPluginEnabled", &ping.0)
        .await;
    let off = text.replace("batteryEnabled=true", "batteryEnabled=false");
    std::fs::write(&file, off).unwrap();
    let _: () = client.ask(&path, device::NAME, "reloadPlugins", &()).await;
    assert_eq!(is_on(), (false, false));
    let (text, _) = ask().await;
    for plugin in ["battery", "ping"] {
        assert!(text.contains(&format!("\nkdeconnect_{plugin}Enabled=false\n")));
    }
    // Also when nobody says so, with the next thing that happens.
    std::fs::write(&file, text.replace("=false", "=true")).unwrap();
    let device_id = PEER_ID.to_string();
    let address = "10.0.0.2:1716".parse().unwrap();
    state
        .broadcaster
        .broadcast(DeviceEvent::Connected { device_id, address });
    let on = async {
        while is_on() != (true, true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(WAIT, on).await.unwrap();
}

#[tokio::test]
async fn wrong_calls_are_refused() {
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let client = Client::of(&state).await;
    let refused = async |method: &str, body: (i32,)| {
        let asked = client.try_ask::<String>(ROOT, Daemon::NAME, method, &body);
        asked.await.unwrap_err().to_string()
    };
    assert!(refused("deviceIdByName", (1,))
        .await
        .contains("does not take i"));
    assert!(refused("nothing", (1,)).await.contains("UnknownMethod"));
}
