#![allow(clippy::unwrap_used)]
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::api::handlers::device_tests::{test_state, OUR_ID, PEER_ID};
use crate::plugins::desktop_popup::fake::{until, Desktop};
use crate::protocol::types::Packet;
use crate::protocol::ConnectionManager;
use crate::services::finding::{change, computer, ComputerChange};
use crate::utils::errors::Result;
use crate::utils::test_support::lone_end;

const PHONE: &str = "/org/bluez/hci0/dev_AA";
const HEADSET: &str = "/org/bluez/hci0/dev_BB";
const LAPTOP: &str = "/org/bluez/hci0/dev_CC";

/// Who registered: the bus name and the path.
type Registered = Arc<Mutex<Option<(String, OwnedObjectPath)>>>;

struct Manager(Registered);

#[zbus::interface(name = "org.bluez.ProfileManager1")]
impl Manager {
    fn register_profile(
        &self,
        profile: OwnedObjectPath,
        uuid: &str,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        assert_eq!(uuid, SERVICE);
        // BlueZ has no channel without this, and logs a wrong type only.
        assert_eq!(u16::try_from(&options["Channel"]).unwrap(), 0);
        // Without it a profile is for both directions.
        assert!(!options.contains_key("Role"));
        let who = header.sender().unwrap().to_string();
        let mut registered = self.0.lock().unwrap();
        // BlueZ since 5.64, whatever the role (src/profile.c, register_profile).
        if registered.is_some() {
            let why = "UUID already registered".to_string();
            return Err(zbus::fdo::Error::AccessDenied(why));
        }
        *registered = Some((who, profile));
        Ok(())
    }

    fn unregister_profile(&self, profile: OwnedObjectPath) {
        self.0.lock().unwrap().take_if(|(_, at)| *at == profile);
    }
}

/// What came of it each time the phone was called.
type MetUs = Arc<Mutex<Vec<Result<()>>>>;

/// A device that is paired in the Bluetooth settings.
struct Remote {
    cm: Arc<ConnectionManager>,
    path: &'static str,
    icon: &'static str,
    services: Vec<String>,
    called: Arc<AtomicUsize>,
    registered: Registered,
    met_us: MetUs,
}

/// Give `registered` its end of a new connection, and answer the other.
async fn connect(
    bus: &zbus::Connection,
    registered: &Registered,
    path: &str,
) -> tokio::net::UnixStream {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (who, at) = registered.lock().unwrap().clone().unwrap();
    let about: HashMap<String, OwnedVariant> = HashMap::new();
    let socket = OwnedFd::from(std::os::fd::OwnedFd::from(theirs));
    let said = (ObjectPath::try_from(path).unwrap(), socket, about);
    let profile = Some("org.bluez.Profile1");
    bus.call_method(Some(who.as_str()), &at, profile, "NewConnection", &said)
        .await
        .unwrap();
    ours.set_nonblocking(true).unwrap();
    tokio::net::UnixStream::from_std(ours).unwrap()
}

#[zbus::interface(name = "org.bluez.Device1")]
impl Remote {
    #[zbus(property)]
    fn paired(&self) -> bool {
        true
    }

    #[zbus(property, name = "UUIDs")]
    fn services(&self) -> Vec<String> {
        self.services.clone()
    }

    #[zbus(property)]
    fn icon(&self) -> &str {
        self.icon
    }

    /// Over once the program behind the profile has taken the connection.
    async fn connect_profile(&self, uuid: &str, #[zbus(connection)] bus: &zbus::Connection) {
        assert_eq!(uuid, SERVICE);
        self.called.fetch_add(1, Ordering::SeqCst);
        if self.path != PHONE {
            return;
        }
        let (cm, registered) = (self.cm.clone(), self.registered.clone());
        let met_us = self.met_us.clone();
        let socket = connect(bus, &registered, self.path).await;
        tokio::spawn(async move {
            let met = cm.greet_over_bluetooth(socket, Side::Called, |_| std::future::ready(true));
            let outcome = met.await.map(|_| ());
            met_us.lock().unwrap().push(outcome);
        });
    }
}

struct Bluez {
    bus: zbus::Connection,
    registered: Registered,
    met_us: MetUs,
    phone: Arc<ConnectionManager>,
    phone_called: Arc<AtomicUsize>,
    headset_called: Arc<AtomicUsize>,
    laptop_called: Arc<AtomicUsize>,
    _folder: tempfile::TempDir,
}

impl Bluez {
    /// Not running yet.
    async fn on(desktop: &Desktop) -> Self {
        let bus = desktop.connect().await;
        let registered = Registered::default();
        let met_us = MetUs::default();
        let (phone, folder) = lone_end(PEER_ID);
        let [phone_called, headset_called, laptop_called] = <[Arc<AtomicUsize>; 3]>::default();
        let sound = "0000110b-0000-1000-8000-00805f9b34fb";
        let server = bus.object_server();
        server.at("/", zbus::fdo::ObjectManager).await.unwrap();
        let manager = Manager(registered.clone());
        server.at("/org/bluez", manager).await.unwrap();
        for (path, icon, service, called) in [
            (PHONE, "phone", SERVICE, &phone_called),
            (HEADSET, "audio-headset", sound, &headset_called),
            // Had no KDE Connect when it was paired.
            (LAPTOP, "computer", sound, &laptop_called),
        ] {
            let remote = Remote {
                cm: phone.clone(),
                path,
                icon,
                services: vec![service.to_uppercase()],
                called: called.clone(),
                registered: registered.clone(),
                met_us: met_us.clone(),
            };
            server.at(path, remote).await.unwrap();
        }
        Self {
            bus,
            registered,
            met_us,
            phone,
            phone_called,
            headset_called,
            laptop_called,
            _folder: folder,
        }
    }

    async fn runs(&self) {
        self.bus.request_name(BLUEZ).await.unwrap();
    }
}

async fn turned(state: &Arc<AppState>, on: bool) {
    let bluetooth = ComputerChange {
        bluetooth: Some(on),
        ..ComputerChange::default()
    };
    assert_eq!(change(state, bluetooth).await.unwrap().bluetooth, on);
}

async fn wait_for(what: &str, is: impl AsyncFn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !is().await {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_device_is_called_and_connected_until_it_is_turned_off() {
    let (state, _dir) = test_state();
    state
        .connection_manager
        .set_device_identity(OUR_ID, "This computer");
    let desktop = Desktop::start().await;
    let bluez = Bluez::on(&desktop).await;
    turned(&state, true).await;
    let serving = tokio::spawn({
        let (state, bus) = (state.clone(), desktop.connect().await);
        async move { serve(&state, &bus).await }
    });

    let has_problem = || computer(&state).unwrap().bluetooth_problem.is_some();
    until(has_problem).await;
    bluez.runs().await;
    until(|| !has_problem()).await;

    let cm = &state.connection_manager;
    let (us, phone) = (OUR_ID.to_string(), PEER_ID.to_string());
    wait_for("a link", async || cm.is_connected(&phone).await).await;
    assert!(!cm.is_on_network(&phone).await);
    wait_for("its end of it", async || {
        bluez.phone.is_connected(&us).await
    })
    .await;
    // Both ways of the same one.
    let pair = Packet::pair_request_with_timestamp(jiff::Timestamp::now().as_second());
    bluez.phone.send_packet(&us, &pair).await.unwrap();
    let pairing = &state.pairing_handler;
    wait_for("its request", async || {
        pairing.has_pending_request(&phone).await
    })
    .await;

    // Connected, it is not called any more; gone, it is again.
    let called = || bluez.phone_called.load(Ordering::SeqCst);
    tokio::time::sleep(CALL_AGAIN * 3).await;
    assert_eq!(called(), 1);
    // Whether it has it by now is asked at first, and when the user looks.
    let asked = || bluez.laptop_called.load(Ordering::SeqCst);
    let at_first = asked();
    // Turning it on counts as looking, too.
    assert!((1..=2).contains(&at_first), "{at_first}");
    tokio::time::sleep(CALL_AGAIN * 3).await;
    assert_eq!(asked(), at_first, "asked without anyone looking");
    crate::services::finding::announce(&state).await;
    until(|| asked() == at_first + 1).await;
    let [(_, before)] = cm.over_bluetooth().await.try_into().unwrap();
    let its_end = bluez.phone.get_generation(&us).await.unwrap();
    bluez.phone.disconnect(&us, its_end).await.unwrap();
    wait_for("a second link", async || {
        let now = cm.over_bluetooth().await;
        now.iter().any(|(_, generation)| *generation != before)
    })
    .await;

    // BlueZ wants it closed.
    let (who, at) = bluez.registered.lock().unwrap().clone().unwrap();
    let [(_, before)] = cm.over_bluetooth().await.try_into().unwrap();
    let path = ObjectPath::try_from(PHONE).unwrap();
    let profile = Some("org.bluez.Profile1");
    let close = bluez.bus.call_method(
        Some(who.as_str()),
        &at,
        profile,
        "RequestDisconnection",
        &path,
    );
    close.await.unwrap();
    let its_end = bluez.phone.get_generation(&us).await.unwrap();
    bluez.phone.disconnect(&us, its_end).await.unwrap();
    wait_for("a third link", async || {
        let now = cm.over_bluetooth().await;
        now.iter().any(|(_, generation)| *generation != before)
    })
    .await;

    let off = ComputerChange {
        lan: Some(false),
        ..ComputerChange::default()
    };
    change(&state, off).await.unwrap();
    tokio::time::sleep(CALL_AGAIN).await;
    assert!(cm.is_connected(&phone).await, "only the network is off");

    turned(&state, false).await;
    serving.await.unwrap().unwrap();
    assert!(bluez.registered.lock().unwrap().is_none());
    assert!(!cm.is_connected(&phone).await, "still linked");
    assert_eq!(bluez.headset_called.load(Ordering::SeqCst), 0);
    state.shutdown.cancel();
}

#[tokio::test]
async fn a_device_that_calls_is_connected_and_one_on_the_network_left_alone() {
    let (state, _dir) = test_state();
    let cm = &state.connection_manager;
    cm.set_device_identity(OUR_ID, "This computer");
    let desktop = Desktop::start().await;
    let bluez = Bluez::on(&desktop).await;
    // On the network it is linked already.
    let (_peer, _server, _peer_dir) =
        crate::api::handlers::device_tests::connect_peer(&state).await;
    let phone = PEER_ID.to_string();
    assert!(cm.is_on_network(&phone).await);
    let link = cm.get_generation(&phone).await;

    bluez.runs().await;
    turned(&state, true).await;
    tokio::spawn({
        let (state, bus) = (state.clone(), desktop.connect().await);
        async move { serve(&state, &bus).await }
    });
    // Who it is turns out once, and never again.
    let called = || bluez.phone_called.load(Ordering::SeqCst);
    until(|| called() == 1).await;
    tokio::time::sleep(CALL_AGAIN * 3).await;
    assert_eq!(called(), 1);
    assert_eq!(cm.get_generation(&phone).await, link);

    // Another calls us.
    let third = "33333333333333333333333333333333";
    let (other, _folder) = lone_end(third);
    let path = "/org/bluez/hci0/dev_CC";
    let socket = connect(&bluez.bus, &bluez.registered, path).await;
    let second = connect(&bluez.bus, &bluez.registered, path).await;
    let met = other.greet_over_bluetooth(socket, Side::Calling, |_| std::future::ready(true));
    met.await.unwrap();
    wait_for("a link", async || cm.is_connected(&third.to_string()).await).await;
    // Only one connection for each.
    let met = other.greet_over_bluetooth(second, Side::Calling, |_| std::future::ready(true));
    met.await.unwrap_err();
    state.shutdown.cancel();
}

#[tokio::test]
async fn hidden_this_computer_meets_no_strangers_over_bluetooth() {
    let (state, _dir) = test_state();
    let cm = &state.connection_manager;
    cm.set_device_identity(OUR_ID, "This computer");
    let hidden = ComputerChange {
        visible: Some(false),
        ..ComputerChange::default()
    };
    change(&state, hidden).await.unwrap();
    let desktop = Desktop::start().await;
    let bluez = Bluez::on(&desktop).await;
    bluez.runs().await;
    turned(&state, true).await;
    tokio::spawn({
        let (state, bus) = (state.clone(), desktop.connect().await);
        async move { serve(&state, &bus).await }
    });
    let called = || bluez.phone_called.load(Ordering::SeqCst);
    until(|| called() == 1).await;
    tokio::time::sleep(CALL_AGAIN * 3).await;
    assert_eq!(called(), 1, "known to be a stranger by now");
    assert!(!cm.is_connected(&PEER_ID.to_string()).await);
    let met_us = bluez.met_us.lock().unwrap();
    assert!(
        matches!(met_us.as_slice(), [Err(_)]),
        "the stranger was told who we are: {met_us:?}"
    );
    state.shutdown.cancel();
}

#[tokio::test]
async fn one_that_connects_while_it_is_called_was_called() {
    let (news, mut told) = mpsc::channel(8);
    let here = Here::default();
    let profile = Profile {
        here: here.clone(),
        news,
    };
    let mut side = async |path: &str| {
        let path = OwnedObjectPath::try_from(path).unwrap();
        let (_ours, theirs) = UnixStream::pair().unwrap();
        let socket = OwnedFd::from(std::os::fd::OwnedFd::from(theirs));
        profile.new_connection(path, socket, HashMap::new()).await;
        match told.recv().await.unwrap() {
            News::Connected(side, ..) => side,
            News::Close(_) => unreachable!(),
        }
    };
    let phone = OwnedObjectPath::try_from(PHONE).unwrap();
    assert_eq!(side(PHONE).await, Side::Called);
    let call = here.call(&phone).unwrap();
    assert!(here.call(&phone).is_none(), "called twice at once");
    assert_eq!(side(PHONE).await, Side::Calling);
    assert_eq!(side(LAPTOP).await, Side::Called);
    drop(call);
    assert_eq!(side(PHONE).await, Side::Called);
}

#[tokio::test]
async fn one_that_has_not_said_who_it_is_goes_as_well_when_it_is_turned_off() {
    use tokio::io::AsyncReadExt;
    let (state, _dir) = test_state();
    let cm = &state.connection_manager;
    cm.set_device_identity(OUR_ID, "This computer");
    let desktop = Desktop::start().await;
    let bluez = Bluez::on(&desktop).await;
    turned(&state, true).await;
    let serving = tokio::spawn({
        let (state, bus) = (state.clone(), desktop.connect().await);
        async move { serve(&state, &bus).await }
    });
    bluez.runs().await;
    until(|| bluez.registered.lock().unwrap().is_some()).await;
    let stranger = "/org/bluez/hci0/dev_DD";
    let mut silent = connect(&bluez.bus, &bluez.registered, stranger).await;
    turned(&state, false).await;
    serving.await.unwrap().unwrap();
    let mut said = Vec::new();
    let end = tokio::time::timeout(Duration::from_secs(10), silent.read_to_end(&mut said));
    end.await.expect("still open").unwrap();
    state.shutdown.cancel();
}

/// Who a device is that says nothing may not be known.
#[tokio::test]
async fn hidden_this_computer_tells_a_silent_stranger_nothing() {
    for (visible, stays_so, paired, is_told) in [
        (true, true, false, true),
        (true, false, false, false),
        (false, true, false, false),
        (false, true, true, true),
    ] {
        let (state, _dir) = test_state();
        state.connection_manager.set_device_identity(OUR_ID, "desk");
        let set = |visible| ComputerChange {
            visible: Some(visible),
            ..ComputerChange::default()
        };
        change(&state, set(visible)).await.unwrap();
        let here = Here::default();
        let path = OwnedObjectPath::try_from(PHONE).unwrap();
        if paired {
            let handle = state.pairing_handler.paired_handle();
            let now = jiff::Timestamp::now();
            handle.write().await.insert(PEER_ID.to_string(), now);
            here.remember(&path, &PEER_ID.to_string());
        }
        let (ours, theirs) = UnixStream::pair().unwrap();
        let socket = OwnedFd::from(std::os::fd::OwnedFd::from(theirs));
        take(&state, &here, Side::Calling, path, socket);
        ours.set_nonblocking(true).unwrap();
        let ours = tokio::net::UnixStream::from_std(ours).unwrap();
        // It waits for us to speak, as one does that calls at the same time.
        let (silent, _folder) = lone_end(PEER_ID);
        let met = silent
            .greet_over_bluetooth(ours, Side::Calling, |who| std::future::ready(who.is_some()));
        // Four times as long as two that call each other wait.
        let met = tokio::time::timeout(Duration::from_secs(2), met);
        let hide = async {
            if !stays_so {
                // Once the call is under way, and with its wait standing still.
                tokio::task::yield_now().await;
                tokio::time::pause();
                change(&state, set(!visible)).await.unwrap();
                tokio::time::resume();
            }
        };
        let (met, ()) = tokio::join!(met, hide);
        let told = matches!(&met, Ok(Ok((device_id, ..))) if device_id == OUR_ID);
        assert_eq!(
            told, is_told,
            "visible: {visible}, stays so: {stays_so}, paired: {paired}"
        );
        state.shutdown.cancel();
    }
}

/// BlueZ is there, but refuses.
#[tokio::test]
async fn a_refusal_is_told_from_bluetooth_that_is_not_there() {
    struct Refuses;
    #[zbus::interface(name = "org.bluez.ProfileManager1")]
    impl Refuses {
        fn register_profile(
            &self,
            _profile: OwnedObjectPath,
            _uuid: &str,
            _options: HashMap<String, OwnedVariant>,
        ) -> zbus::fdo::Result<()> {
            Err(zbus::fdo::Error::AccessDenied("not today".to_string()))
        }
    }
    let (state, _data) = test_state();
    state.connection_manager.set_device_identity(OUR_ID, "desk");
    let desktop = Desktop::start().await;
    let ours = desktop.connect().await;
    assert!(!register(&state, &ours).await);
    let problem = || computer(&state).unwrap().bluetooth_problem.unwrap();
    assert_eq!(problem(), NOT_RUNNING);
    let bluez = desktop.connect().await;
    let server = bluez.object_server();
    server.at("/org/bluez", Refuses).await.unwrap();
    bluez.request_name(BLUEZ).await.unwrap();
    assert!(!register(&state, &ours).await);
    assert!(problem().contains("not today"), "{}", problem());
}
