//! The desktop that starts after this program
//!
//! Single Responsibility: begin anew when the user logs in to a desktop and
//! the service is running already. systemd starts it with the first login of
//! any kind, before there is a desktop, and it may have seen an earlier one
//! end. Where the screen is, it was told only when it started.
//!
//! Desktops say through `graphical-session.target` that they are there, but
//! not all of them do, and it may still stand after the desktop has gone. So
//! what counts is the screen.

use std::collections::HashMap;
use std::io::{ErrorKind, Result};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use tracing::{debug, info, warn};
use zbus::wire::{OwnedObjectPath, OwnedVariant};

use crate::app::AppState;
use crate::utils::portal::PORTAL;
use crate::utils::x11::Server;

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const PATH: &str = "/org/freedesktop/systemd1";
/// `graphical-session.target`.
const SESSION: &str = "/org/freedesktop/systemd1/unit/graphical_2dsession_2etarget";

/// How often to look for a screen while there is none.
const LOOK: Duration = Duration::from_secs(3);
/// A screen comes before the rest of its desktop, which says when it is
/// ready. One that has said nothing for so long never does.
const QUIET: Duration = Duration::from_secs(20);
/// What systemd or the bus says when there is no unit of this program.
const NO_UNIT: [&str; 3] = [
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
    "org.freedesktop.systemd1.NoUnitForPID",
];
fn is_no_unit(error: &zbus::Error) -> bool {
    use zbus::DBusError;
    match error {
        zbus::Error::MethodError(name, ..) => NO_UNIT.contains(&name.as_str()),
        zbus::Error::FDO(error) => NO_UNIT.contains(&error.name().as_str()),
        _ => false,
    }
}

/// How often to see whether this program is part of the desktop.
const CHECK: Duration = Duration::from_secs(60);

/// How long to leave systemd or the bus alone after a failure. GNOME ends the
/// bus at logout, and the next login can be seconds away.
const PAUSE: Duration = Duration::from_secs(5);

const NO_DESKTOP: &str = "there is no desktop yet";

/// The bus, for what asks the desktop portal without the user having done
/// anything. Started before its desktop, the portal waits for parts that
/// cannot start yet, and with it every program that needs it. So it is left
/// alone until it runs, or there is a screen for it.
pub(crate) async fn portal_bus() -> zbus::Result<zbus::Connection> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let ours = Screen::of(&runtime.unwrap_or_default(), |name| {
        std::env::var(name).ok()
    });
    with_portal(zbus::Connection::session().await?, ours).await
}

/// [`portal_bus`], as soon as there is one. Not every desktop tells systemd of
/// its screen, and a program started by hand is not started anew.
pub(crate) async fn portal_bus_once_there() -> zbus::Connection {
    once_there(CHECK, portal_bus).await
}

async fn once_there<F>(again: Duration, bus: impl Fn() -> F) -> zbus::Connection
where
    F: std::future::Future<Output = zbus::Result<zbus::Connection>>,
{
    loop {
        match bus().await {
            Ok(bus) => return bus,
            Err(e) => {
                debug!(error = %e, event = "no_portal_yet", "Nothing to ask the desktop portal yet");
            }
        }
        tokio::time::sleep(again).await;
    }
}

async fn with_portal(
    bus: zbus::Connection,
    ours: Option<Screen>,
) -> zbus::Result<zbus::Connection> {
    let names = zbus::fdo::DBusProxy::new(&bus).await?;
    if names.name_has_owner(PORTAL.try_into()?).await? {
        return Ok(bus);
    }
    match ours {
        Some(screen) if screen.connect().await.is_ok() => Ok(bus),
        _ => Err(zbus::Error::Failure(NO_DESKTOP.to_string())),
    }
}

/// Called from the production entry point only: a test must not restart the
/// service of whoever runs it.
pub(crate) fn watch(state: &Arc<AppState>) {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return;
    };
    let ours = Screen::of(&runtime, |name| std::env::var(name).ok());
    let known = Arc::<Known>::default();
    let login = move || {
        let (ours, known, runtime) = (ours.clone(), known.clone(), runtime.clone());
        async move {
            Ok::<_, zbus::Error>(Login {
                bus: zbus::Connection::session().await?,
                ours,
                known,
                runtime,
                look: LOOK,
                quiet: QUIET,
            })
        }
    };
    let to_check = login.clone();
    tokio::spawn(until_done(PAUSE, move || {
        let login = login();
        async move { login.await?.follow().await }
    }));
    // Whether the above did what it is for. It asks for itself, so that it
    // does not take over a mistake.
    let state = state.clone();
    tokio::spawn(until_done(PAUSE, move || {
        let (login, state) = (to_check(), state.clone());
        let say = move |missed| {
            if state.finding.set_desktop_missed(missed) && missed {
                warn!(event = "desktop_missed", "There is a desktop, but this program is not connected to it: its clipboard and notifications may not work");
            }
        };
        async move { login.await?.keep_checking(CHECK, say).await }
    }));
}

async fn until_done<F>(pause: Duration, follow: impl Fn() -> F)
where
    F: std::future::Future<Output = zbus::Result<()>>,
{
    while let Err(e) = follow().await {
        debug!(error = %e, event = "login_not_watched", "Cannot tell when the user logs in to a desktop; trying again later");
        tokio::time::sleep(pause).await;
    }
}

/// Where a desktop is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Screen {
    Wayland(PathBuf),
    X11 {
        display: String,
        keys: Option<PathBuf>,
    },
}

impl Screen {
    fn of(runtime: &std::path::Path, set: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let set = |name| set(name).filter(|value| !value.is_empty());
        if let Some(socket) = set("WAYLAND_DISPLAY") {
            return Some(Self::Wayland(runtime.join(socket)));
        }
        Some(Self::X11 {
            display: set("DISPLAY")?,
            keys: set("XAUTHORITY").map(PathBuf::from),
        })
    }

    async fn connect(&self) -> Result<tokio::net::UnixStream> {
        let screen = self.clone();
        let connected = tokio::task::spawn_blocking(move || match screen {
            Self::Wayland(socket) => UnixStream::connect(socket),
            Self::X11 { display, keys } => {
                Server::with_keys(&display, keys).map(Server::into_socket)
            }
        });
        let socket = connected.await??;
        socket.set_nonblocking(true)?;
        tokio::net::UnixStream::from_std(socket)
    }
}

/// What stays true when the bus goes, kept for the next try.
#[derive(Default)]
struct Known {
    /// Whether the desktop this program was told of has ended. The screen of
    /// the next one can have the same name.
    ended: AtomicBool,
    /// The service this program is. systemd comes back to a new bus a moment
    /// after it, and until then it looks as if there were none.
    service: OnceLock<String>,
}

struct Login {
    bus: zbus::Connection,
    /// The screen this program was told of.
    ours: Option<Screen>,
    known: Arc<Known>,
    runtime: PathBuf,
    look: Duration,
    quiet: Duration,
}

impl Login {
    async fn follow(self) -> zbus::Result<()> {
        let Some(service) = self.service().await? else {
            return Ok(());
        };
        if self.was_of_no_use().await? {
            info!(
                event = "desktop_not_followed",
                "The service has a screen of its own set; not looking for another"
            );
            return Ok(());
        }
        if let Some(screen) = self.own_screen() {
            // One that is closing lets go of its programs first, and takes new
            // ones until its screen is gone as well. The second ends with that.
            for _ in 0..2 {
                let Ok(mut connection) = screen.connect().await else {
                    break;
                };
                // It may have something to say; only the end of it counts.
                let mut said = [0; 256];
                while connection.read(&mut said).await.is_ok_and(|n| n > 0) {}
                info!(event = "desktop_gone", "The desktop has ended");
            }
            self.known.ended.store(true, Ordering::Relaxed);
        }
        let screen = self.next_screen().await?;
        info!(
            unit = service,
            event = "restart_for_desktop",
            "The user has logged in to a desktop; starting anew to be part of it"
        );
        // Without this note there is no telling whether it helped.
        std::fs::create_dir_all(self.runtime.join("rust-connect"))
            .and_then(|()| std::fs::write(self.note(), format!("{screen:?}")))
            .map_err(|e| zbus::Error::Failure(e.to_string()))?;
        let asked = self.ask("RestartUnit", &(service, "replace")).await;
        if asked.is_err() {
            // It did not start anew, so the note is not true.
            self.forget_note();
        }
        asked.map(drop)
    }

    /// The screen this program was told of, until that desktop has ended.
    fn own_screen(&self) -> Option<&Screen> {
        let ended = self.known.ended.load(Ordering::Relaxed);
        self.ours.as_ref().filter(|_| !ended)
    }

    /// The service that this program is the main process of. Started by hand
    /// it is part of something else, the terminal or even the whole desktop.
    async fn service(&self) -> zbus::Result<Option<String>> {
        if let Some(known) = self.known.service.get() {
            return Ok(Some(known.clone()));
        }
        let pid = std::process::id();
        let unit = match self.ask("GetUnitByPID", &pid).await {
            Ok(unit) => unit,
            // Without systemd, or outside of it, nothing could start it
            // anew. Anything else may pass.
            Err(e) if is_no_unit(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let unit: OwnedObjectPath = unit.body().deserialize()?;
        let main = self.get(unit.as_str(), SERVICE, "ExecMainPID").await;
        if !main.is_ok_and(|main| u32::try_from(main).is_ok_and(|main| main == pid)) {
            return Ok(None);
        }
        let name = self.get(unit.as_str(), UNIT, "Id").await?;
        let name = String::try_from(name)?;
        Ok(Some(self.known.service.get_or_init(|| name).clone()))
    }

    fn note(&self) -> PathBuf {
        self.runtime.join("rust-connect/started-anew-for")
    }

    fn forget_note(&self) {
        if let Err(e) = std::fs::remove_file(self.note()) {
            warn!(error = %e, event = "login_note_stays", "Cannot remove a note about the last start");
        }
    }

    /// Whether it started anew for a screen and was not told of it all the
    /// same: something else says where the screen is. It would go on for
    /// ever. Where the others are not told of it any more either, that
    /// desktop has gone, and the next one counts.
    async fn was_of_no_use(&self) -> zbus::Result<bool> {
        let asked_for = match std::fs::read_to_string(self.note()) {
            Ok(asked_for) => asked_for,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(zbus::Error::Failure(e.to_string())),
        };
        let is_it = |screen: &Option<Screen>| {
            let screen = screen.as_ref().map(|screen| format!("{screen:?}"));
            screen.as_deref() == Some(&*asked_for)
        };
        let was = !is_it(&self.ours) && is_it(&self.told().await?);
        self.forget_note();
        Ok(was)
    }

    /// Once there is one that can be shown on, and its desktop is ready.
    async fn next_screen(&self) -> zbus::Result<Screen> {
        let mut seen: Option<(Screen, Instant)> = None;
        loop {
            let there = match self.told().await? {
                Some(screen) => screen.connect().await.is_ok().then_some(screen),
                None => None,
            };
            if let Some(screen) = there {
                // Each has its own time to get ready.
                let since = match &seen {
                    Some((known, since)) if *known == screen => *since,
                    _ => Instant::now(),
                };
                seen = Some((screen.clone(), since));
                let state = self.get(SESSION, UNIT, "ActiveState").await?;
                let is_ready = String::try_from(state).is_ok_and(|state| state == "active");
                if is_ready || since.elapsed() >= self.quiet {
                    return Ok(screen);
                }
            } else {
                seen = None;
            }
            tokio::time::sleep(self.look).await;
        }
    }

    /// The screen that programs started now are told of.
    async fn told(&self) -> zbus::Result<Option<Screen>> {
        let told = self.get(PATH, MANAGER, "Environment").await?;
        let told = Vec::<String>::try_from(told)?;
        let told: HashMap<_, _> = told.iter().filter_map(|set| set.split_once('=')).collect();
        let set = |name: &str| told.get(name).map(ToString::to_string);
        Ok(Screen::of(&self.runtime, set))
    }

    /// Whether there is a desktop that this program is no part of.
    async fn is_missed(&self) -> zbus::Result<bool> {
        let Some(there) = self.told().await? else {
            return Ok(false);
        };
        if let Some(ours) = self.own_screen() {
            if ours.connect().await.is_ok() {
                return Ok(false);
            }
        }
        Ok(there.connect().await.is_ok())
    }

    /// Until it cannot tell.
    async fn keep_checking(self, every: Duration, say: impl Fn(bool)) -> zbus::Result<()> {
        // It takes a moment to become part of a new one.
        let mut before = false;
        loop {
            tokio::time::sleep(every).await;
            let missed = self.is_missed().await?;
            if before || !missed {
                say(missed);
            }
            before = missed;
        }
    }

    async fn ask<B>(&self, method: &str, body: &B) -> zbus::Result<zbus::Message>
    where
        B: zbus::export::serde::Serialize + zbus::wire::DynamicType,
    {
        self.bus
            .call_method(Some(SYSTEMD), PATH, Some(MANAGER), method, body)
            .await
    }

    async fn get(&self, path: &str, interface: &str, name: &str) -> zbus::Result<OwnedVariant> {
        let properties = Some("org.freedesktop.DBus.Properties");
        let body = (interface, name);
        let reply = self
            .bus
            .call_method(Some(SYSTEMD), path, properties, "Get", &body)
            .await?;
        reply.body().deserialize()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;

    use super::*;
    use crate::plugins::desktop_popup::fake::{until, Desktop};

    const OURS: &str = "/org/freedesktop/systemd1/unit/ours";

    #[derive(Clone, Default)]
    struct Manager(Arc<Mutex<Seen>>);

    #[derive(Default)]
    struct Seen {
        environment: Vec<String>,
        looks: usize,
        restarted: Vec<(String, String)>,
        refuses: bool,
        lookup_fails: bool,
        says_nothing: bool,
    }

    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl Manager {
        #[zbus(name = "GetUnitByPID")]
        fn get_unit_by_pid(&self, pid: u32) -> zbus::fdo::Result<OwnedObjectPath> {
            assert_eq!(pid, std::process::id());
            if self.0.lock().unwrap().lookup_fails {
                return Err(zbus::fdo::Error::Failed("busy".to_string()));
            }
            Ok(OwnedObjectPath::try_from(OURS).unwrap())
        }

        fn restart_unit(&self, name: String, mode: String) -> zbus::fdo::Result<OwnedObjectPath> {
            let mut seen = self.0.lock().unwrap();
            if seen.refuses {
                return Err(zbus::fdo::Error::Failed("busy".to_string()));
            }
            seen.restarted.push((name, mode));
            Ok(OwnedObjectPath::try_from("/job").unwrap())
        }

        #[zbus(property)]
        fn environment(&self) -> zbus::fdo::Result<Vec<String>> {
            let mut seen = self.0.lock().unwrap();
            seen.looks += 1;
            if seen.says_nothing {
                return Err(zbus::fdo::Error::Failed("busy".to_string()));
            }
            Ok(seen.environment.clone())
        }
    }

    struct Unit(&'static str, &'static str);

    #[zbus::interface(name = "org.freedesktop.systemd1.Unit")]
    impl Unit {
        #[zbus(property)]
        fn id(&self) -> &str {
            self.0
        }

        #[zbus(property)]
        fn active_state(&self) -> &str {
            self.1
        }
    }

    struct Service(u32);

    #[zbus::interface(name = "org.freedesktop.systemd1.Service")]
    impl Service {
        #[zbus(property, name = "ExecMainPID")]
        fn exec_main_pid(&self) -> u32 {
            self.0
        }
    }

    struct Setup {
        desktop: Desktop,
        manager: Manager,
        runtime: tempfile::TempDir,
    }

    impl Setup {
        /// The service runs the program `pid`.
        async fn new(pid: u32) -> Self {
            let desktop = Desktop::start().await;
            let manager = Manager::default();
            let objects = desktop.server().object_server();
            objects.at(PATH, manager.clone()).await.unwrap();
            let ours = Unit("ours.service", "active");
            objects.at(OURS, ours).await.unwrap();
            objects.at(OURS, Service(pid)).await.unwrap();
            let session = Unit("graphical-session.target", "inactive");
            objects.at(SESSION, session).await.unwrap();
            desktop.server().request_name(SYSTEMD).await.unwrap();
            let runtime = tempfile::tempdir().unwrap();
            Self {
                desktop,
                manager,
                runtime,
            }
        }

        fn login(&self, ours: Option<&str>, bus: zbus::Connection, quiet: Duration) -> Login {
            let runtime = self.runtime.path().to_path_buf();
            Login {
                bus,
                ours: ours.map(|name| Screen::Wayland(runtime.join(name))),
                known: Arc::default(),
                runtime,
                look: Duration::from_millis(5),
                quiet,
            }
        }

        fn follow(
            &self,
            ours: Option<&str>,
            bus: zbus::Connection,
            quiet: Duration,
        ) -> tokio::task::JoinHandle<zbus::Result<()>> {
            tokio::spawn(self.login(ours, bus, quiet).follow())
        }

        fn compositor(&self, name: &str) -> UnixListener {
            UnixListener::bind(self.runtime.path().join(name)).unwrap()
        }

        fn says(&self, screen: &str) {
            let set = vec!["HOME=/".to_string(), format!("WAYLAND_DISPLAY={screen}")];
            self.manager.0.lock().unwrap().environment = set;
        }

        async fn session_becomes(&self, state: &'static str) {
            let objects = self.desktop.server().object_server();
            let session = objects.interface::<_, Unit>(SESSION).await.unwrap();
            session.get_mut().await.1 = state;
        }

        /// It has looked a few times more.
        async fn looks_on(&self) {
            let before = self.manager.0.lock().unwrap().looks;
            until(|| self.manager.0.lock().unwrap().looks > before + 3).await;
        }

        fn restarts(&self) -> usize {
            self.manager.0.lock().unwrap().restarted.len()
        }
    }

    const NEVER: Duration = Duration::from_secs(3600);

    async fn ended(follows: tokio::task::JoinHandle<zbus::Result<()>>) {
        until(|| follows.is_finished()).await;
        follows.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn it_starts_anew_once_the_desktop_is_there() {
        let s = Setup::new(std::process::id()).await;
        let follows = s.follow(None, s.desktop.connect().await, NEVER);
        s.looks_on().await;
        // Left from the last one.
        s.says("wayland-0");
        s.session_becomes("active").await;
        s.looks_on().await;
        assert_eq!(s.restarts(), 0, "there is no screen");
        s.session_becomes("activating").await;
        let _screen = s.compositor("wayland-0");
        s.looks_on().await;
        assert_eq!(s.restarts(), 0, "the rest of it is still to come");
        s.session_becomes("active").await;
        ended(follows).await;
        let expected = ("ours.service".to_string(), "replace".to_string());
        assert_eq!(s.manager.0.lock().unwrap().restarted, [expected]);

        // It is told of the screen now, and that of the next login has the
        // same name.
        let screen = s.compositor("wayland-1");
        s.says("wayland-1");
        std::fs::remove_file(s.runtime.path().join("rust-connect/started-anew-for")).unwrap();
        let follows = s.follow(Some("wayland-1"), s.desktop.connect().await, NEVER);
        let (connection, _) = tokio::task::spawn_blocking(move || screen.accept().unwrap())
            .await
            .unwrap();
        let looks = s.manager.0.lock().unwrap().looks;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let seen = s.manager.0.lock().unwrap().looks;
        assert_eq!((seen, s.restarts()), (looks, 1), "this is its desktop");
        std::fs::remove_file(s.runtime.path().join("wayland-1")).unwrap();
        drop(connection);
        s.looks_on().await;
        assert_eq!(s.restarts(), 1);
        let _screen = s.compositor("wayland-1");
        ended(follows).await;
        assert_eq!(s.restarts(), 2);
    }

    /// Sway lets go of its programs first and only then of its screen.
    #[tokio::test]
    async fn a_desktop_that_is_closing_is_not_the_next_one() {
        let s = Setup::new(std::process::id()).await;
        let screen = s.compositor("wayland-0");
        s.says("wayland-0");
        s.session_becomes("active").await;
        let follows = s.follow(Some("wayland-0"), s.desktop.connect().await, NEVER);
        let screen = tokio::task::spawn_blocking(move || {
            drop(screen.accept().unwrap());
            let again = screen.accept().unwrap();
            (screen, again)
        });
        let closing = screen.await.unwrap();
        std::fs::remove_file(s.runtime.path().join("wayland-0")).unwrap();
        drop(closing);
        s.looks_on().await;
        assert_eq!(s.restarts(), 0, "there is no screen");
        let _screen = s.compositor("wayland-0");
        ended(follows).await;
        assert_eq!(s.restarts(), 1);
    }

    #[tokio::test]
    async fn it_looks_on_where_the_desktop_went_while_it_started_anew() {
        let s = Setup::new(std::process::id()).await;
        let screen = s.compositor("wayland-0");
        s.says("wayland-0");
        s.session_becomes("active").await;
        ended(s.follow(None, s.desktop.connect().await, NEVER)).await;
        assert_eq!(s.restarts(), 1);

        drop(screen);
        std::fs::remove_file(s.runtime.path().join("wayland-0")).unwrap();
        s.manager.0.lock().unwrap().environment.clear();
        let follows = s.follow(None, s.desktop.connect().await, NEVER);
        s.looks_on().await;
        assert_eq!(s.restarts(), 1, "there is no screen");
        let _screen = s.compositor("wayland-0");
        s.says("wayland-0");
        ended(follows).await;
        assert_eq!(s.restarts(), 2);
    }

    #[tokio::test]
    async fn a_desktop_it_is_no_part_of_is_missed() {
        let s = Setup::new(std::process::id()).await;
        let bus = s.desktop.connect().await;
        let is_missed = |ours: Option<&str>| {
            let login = s.login(ours, bus.clone(), NEVER);
            async move { login.is_missed().await.unwrap() }
        };
        assert!(!is_missed(None).await, "there is none");
        s.says("wayland-1");
        assert!(!is_missed(None).await, "that one has gone");
        let _screen = s.compositor("wayland-1");
        assert!(is_missed(None).await);
        assert!(is_missed(Some("wayland-0")).await, "its own has gone");
        assert!(!is_missed(Some("wayland-1")).await);
        let _own = s.compositor("wayland-0");
        assert!(!is_missed(Some("wayland-0")).await, "it was given another");
    }

    /// GNOME ends the session bus with the desktop, also where the user's
    /// systemd goes on. The next desktop's screen has the same name.
    #[tokio::test]
    async fn the_next_desktop_is_not_taken_for_its_own_where_the_bus_went_as_well() {
        let s = Setup::new(std::process::id()).await;
        let screen = s.compositor("wayland-0");
        s.says("wayland-0");
        let bus = s.desktop.connect().await;
        let before = s.login(Some("wayland-0"), bus.clone(), NEVER);
        let known = before.known.clone();
        let follows = tokio::spawn(before.follow());
        let (connection, _) = tokio::task::spawn_blocking(move || screen.accept().unwrap())
            .await
            .unwrap();
        std::fs::remove_file(s.runtime.path().join("wayland-0")).unwrap();
        drop(connection);
        s.looks_on().await;
        bus.close().await.unwrap();
        until(|| follows.is_finished()).await;
        assert!(follows.await.unwrap().is_err(), "the bus has gone");

        let _screen = s.compositor("wayland-0");
        s.session_becomes("active").await;
        let again = |bus| Login {
            known: known.clone(),
            ..s.login(Some("wayland-0"), bus, NEVER)
        };
        let checks = again(s.desktop.connect().await);
        assert!(checks.is_missed().await.unwrap(), "its own has gone");
        ended(tokio::spawn(again(s.desktop.connect().await).follow())).await;
        assert_eq!(s.restarts(), 1);
    }

    #[tokio::test]
    async fn systemd_that_is_not_back_on_the_bus_yet_is_waited_for() {
        let s = Setup::new(std::process::id()).await;
        let bus = s.desktop.connect().await;
        let before = s.login(None, bus.clone(), NEVER);
        let known = before.known.clone();
        let follows = tokio::spawn(before.follow());
        s.looks_on().await;
        bus.close().await.unwrap();
        until(|| follows.is_finished()).await;
        assert!(follows.await.unwrap().is_err(), "the bus has gone");

        let again = |bus| Login {
            known: known.clone(),
            ..s.login(None, bus, NEVER)
        };
        let server = s.desktop.server();
        server.release_name(SYSTEMD).await.unwrap();
        let too_early = again(s.desktop.connect().await).follow().await;
        assert!(too_early.is_err(), "to be tried again");

        server.request_name(SYSTEMD).await.unwrap();
        let _screen = s.compositor("wayland-0");
        s.says("wayland-0");
        s.session_becomes("active").await;
        ended(tokio::spawn(again(s.desktop.connect().await).follow())).await;
        assert_eq!(s.restarts(), 1);
    }

    #[tokio::test]
    async fn the_portal_is_left_alone_until_there_is_a_desktop() {
        let s = Setup::new(std::process::id()).await;
        let may_ask = async |ours: Option<&str>| {
            let ours = ours.map(|name| Screen::Wayland(s.runtime.path().join(name)));
            let bus = with_portal(s.desktop.connect().await, ours).await;
            if let Err(e) = &bus {
                assert!(e.to_string().contains(NO_DESKTOP), "{e}");
            }
            bus.is_ok()
        };
        let _screen = s.compositor("wayland-1");
        assert!(!may_ask(None).await);
        assert!(!may_ask(Some("wayland-0")).await, "of a desktop that ended");
        assert!(may_ask(Some("wayland-1")).await);

        s.desktop.server().request_name(PORTAL).await.unwrap();
        assert!(may_ask(None).await, "it runs already");
        assert!(may_ask(Some("wayland-0")).await);
    }

    #[tokio::test]
    async fn a_portal_that_comes_later_is_found() {
        let s = Arc::new(Setup::new(std::process::id()).await);
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tried = || tries.load(std::sync::atomic::Ordering::Relaxed);
        let (setup, count) = (s.clone(), tries.clone());
        let found = tokio::spawn(once_there(Duration::from_millis(5), move || {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let setup = setup.clone();
            async move { with_portal(setup.desktop.connect().await, None).await }
        }));
        until(|| tried() > 3).await;
        assert!(!found.is_finished());
        s.desktop.server().request_name(PORTAL).await.unwrap();
        until(|| found.is_finished()).await;
        let _bus = found.await.unwrap();
    }

    /// It takes a moment to become part of one.
    #[tokio::test]
    async fn a_desktop_is_missed_the_second_time_only() {
        let s = Setup::new(std::process::id()).await;
        s.says("wayland-1");
        let screen = s.compositor("wayland-1");
        let login = s.login(None, s.desktop.connect().await, NEVER);
        let said = Arc::new(Mutex::new(Vec::new()));
        let heard = said.clone();
        let say = move |missed| heard.lock().unwrap().push(missed);
        let every = Duration::from_millis(200);
        let start = std::time::Instant::now();
        let checks = tokio::spawn(login.keep_checking(every, say));
        until(|| !said.lock().unwrap().is_empty()).await;
        // Not that there is none either: an earlier check may have found one.
        assert!(said.lock().unwrap()[0]);
        assert!(start.elapsed() >= every * 2);
        drop(screen);
        until(|| said.lock().unwrap().last() == Some(&false)).await;
        checks.abort();
    }

    /// It says nothing about the desktop. Whoever calls connects anew.
    #[tokio::test]
    async fn a_check_that_fails_changes_nothing() {
        let s = Setup::new(std::process::id()).await;
        s.says("wayland-1");
        let _screen = s.compositor("wayland-1");
        let bus = s.desktop.connect().await;
        let login = s.login(None, bus.clone(), NEVER);
        let said = Arc::new(Mutex::new(Vec::new()));
        let heard = said.clone();
        let say = move |missed| heard.lock().unwrap().push(missed);
        let checks = tokio::spawn(login.keep_checking(Duration::from_millis(20), say));
        until(|| said.lock().unwrap().last() == Some(&true)).await;
        bus.close().await.unwrap();
        until(|| checks.is_finished() || said.lock().unwrap().last() == Some(&false)).await;
        assert_eq!(said.lock().unwrap().last(), Some(&true));
    }

    /// As sway does where nothing starts the target.
    #[tokio::test]
    async fn a_desktop_need_not_say_that_it_is_ready() {
        let s = Setup::new(std::process::id()).await;
        let quiet = Duration::from_millis(50);
        let follows = s.follow(None, s.desktop.connect().await, quiet);
        let _screen = s.compositor("wayland-0");
        s.says("wayland-0");
        ended(follows).await;
        assert_eq!(s.restarts(), 1);
    }

    #[tokio::test]
    async fn it_does_not_go_on_where_that_does_not_help() {
        let s = Setup::new(std::process::id()).await;
        let _screen = s.compositor("wayland-0");
        s.says("wayland-0");
        s.session_becomes("active").await;
        for _ in 0..3 {
            let follows = s.follow(Some("elsewhere"), s.desktop.connect().await, NEVER);
            ended(follows).await;
        }
        // The first time, and once more when it is started again later.
        assert_eq!(s.restarts(), 2);

        // That it did not help is not forgotten where systemd fails.
        s.manager.0.lock().unwrap().says_nothing = true;
        let follows = s.follow(Some("elsewhere"), s.desktop.connect().await, NEVER);
        assert!(follows.await.unwrap().is_err());
        s.manager.0.lock().unwrap().says_nothing = false;
        let follows = s.follow(Some("elsewhere"), s.desktop.connect().await, NEVER);
        ended(follows).await;
        assert_eq!(s.restarts(), 2);
    }

    #[tokio::test]
    async fn it_tries_again_when_systemd_does_not_do_it() {
        let s = Setup::new(std::process::id()).await;
        let _screen = s.compositor("wayland-0");
        s.says("wayland-0");
        s.session_becomes("active").await;
        s.manager.0.lock().unwrap().refuses = true;
        let (bus, tried) = (s.desktop.connect().await, std::cell::Cell::new(0));
        let done = until_done(Duration::from_millis(5), || {
            tried.set(tried.get() + 1);
            s.manager.0.lock().unwrap().refuses = tried.get() < 3;
            let follows = s.follow(None, bus.clone(), NEVER);
            async { follows.await.unwrap() }
        });
        let done = tokio::time::timeout(Duration::from_secs(40), done).await;
        done.expect("it goes on");
        assert_eq!((tried.get(), s.restarts()), (3, 1));
    }

    #[tokio::test]
    async fn each_screen_has_its_own_time_to_get_ready() {
        let s = Setup::new(std::process::id()).await;
        let quiet = Duration::from_millis(1500);
        let _screens = ["wayland-0", "wayland-1"].map(|name| s.compositor(name));
        s.says("wayland-0");
        let follows = s.follow(None, s.desktop.connect().await, quiet);
        tokio::time::sleep(quiet / 2).await;
        let changed = Instant::now();
        s.says("wayland-1");
        ended(follows).await;
        assert!(changed.elapsed() >= quiet);
        assert_eq!(s.restarts(), 1);
    }

    #[tokio::test]
    async fn a_failed_lookup_is_tried_again_but_no_systemd_is_no_failure() {
        let s = Setup::new(std::process::id()).await;
        s.manager.0.lock().unwrap().lookup_fails = true;
        let follows = s.follow(None, s.desktop.connect().await, NEVER);
        assert!(follows.await.unwrap().is_err());
        let elsewhere = Desktop::start().await;
        let follows = s.follow(None, elsewhere.connect().await, NEVER);
        assert!(follows.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn nothing_else_is_restarted() {
        let s = Setup::new(1).await;
        let _screen = s.compositor("wayland-0");
        s.says("wayland-0");
        s.session_becomes("active").await;
        let follows = s.follow(None, s.desktop.connect().await, NEVER);
        ended(follows).await;
        assert_eq!(s.restarts(), 0);
    }

    #[test]
    fn a_screen_is_where_the_session_says() {
        let of = |set: &[(&str, &str)]| {
            let set: HashMap<_, _> = set.iter().copied().collect();
            Screen::of("/run/me".as_ref(), |name| {
                set.get(name).map(ToString::to_string)
            })
        };
        assert_eq!(of(&[("WAYLAND_DISPLAY", ""), ("DISPLAY", "")]), None);
        let wayland = Some(Screen::Wayland("/run/me/wayland-1".into()));
        let both = [("WAYLAND_DISPLAY", "wayland-1"), ("DISPLAY", ":0")];
        assert_eq!(of(&both), wayland);
        let x11 = Screen::X11 {
            display: ":0".to_string(),
            keys: Some("/k".into()),
        };
        assert_eq!(of(&[("DISPLAY", ":0"), ("XAUTHORITY", "/k")]), Some(x11));
    }
}
