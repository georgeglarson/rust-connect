//! Whether anybody is at this computer.
//!
//! Single Responsibility: say whether the desktop session is locked, or has
//! been left alone for a while, and lock it. GSConnect asks logind alone
//! (src/service/components/session.js:55-72), which is enough for GNOME:
//! there the desktop tells logind. Others tell the screen saver interface,
//! or nobody but the compositor, and the lockers of wlroots desktops are
//! just programs.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::OnceCell;
use zbus::Connection;

/// After so long without a key or a movement nobody is there. GNOME's own
/// default.
const IDLE_AFTER: Duration = Duration::from_secs(5 * 60);

/// A program on the bus that does not answer is not waited for longer.
const UNANSWERED: Duration = Duration::from_secs(5);

/// Programs that lock the screen while they run.
const LOCKERS: [&str; 8] = [
    "swaylock",
    "waylock",
    "gtklock",
    "hyprlock",
    "i3lock",
    "xsecurelock",
    "slock",
    "physlock",
];

/// Who answers `GetActive` on which desktop, and where.
const SCREEN_SAVERS: [(&str, &str); 5] = [
    (
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
    ),
    ("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"),
    ("org.cinnamon.ScreenSaver", "/org/cinnamon/ScreenSaver"),
    ("org.mate.ScreenSaver", "/org/mate/ScreenSaver"),
    ("org.xfce.ScreenSaver", "/org/xfce/ScreenSaver"),
];

/// What carries out a wish to lock or unlock has this long for it.
const CARRIED_OUT: Duration = Duration::from_secs(3);

/// The screen of this computer, for who may lock it.
#[async_trait::async_trait]
pub(crate) trait Screen: Send + Sync {
    async fn locked(&self) -> bool;
    /// Whether it is, then.
    async fn lock(&self) -> bool;
    /// Whether it is open, then.
    async fn unlock(&self) -> bool;
}

#[async_trait::async_trait]
pub(crate) trait Presence: Send + Sync {
    /// Nobody is at the computer: it is locked, or was left alone.
    async fn away(&self) -> bool;
}

/// Keyboard and mouse of this computer, as the compositor or GNOME tells of
/// them.
pub(crate) struct Touched;

/// So long without a key or a movement, and the next one counts: whoever
/// types while it begins has not come to stop it.
const HANDS_OFF: Duration = Duration::from_secs(1);

#[async_trait::async_trait]
impl super::findthisdevice::Finder for Touched {
    async fn touched(&self) {
        let gnome = async {
            let told = match zbus::Connection::session().await {
                Ok(bus) => gnome_is_touched(&bus).await,
                Err(error) => Err(error),
            };
            if told.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = super::wayland_idle::touched(HANDS_OFF) => {}
            () = gnome => {}
        }
    }
}

#[zbus::proxy(
    interface = "org.gnome.Mutter.IdleMonitor",
    default_service = "org.gnome.Mutter.IdleMonitor",
    default_path = "/org/gnome/Mutter/IdleMonitor/Core"
)]
trait IdleMonitor {
    fn add_idle_watch(&self, interval: u64) -> zbus::Result<u32>;
    fn add_user_active_watch(&self) -> zbus::Result<u32>;
    #[zbus(signal)]
    fn watch_fired(&self, id: u32) -> zbus::Result<()>;
}

/// Resolves with the first key or movement after a while without any.
async fn gnome_is_touched(bus: &Connection) -> zbus::Result<()> {
    let monitor = IdleMonitorProxy::new(bus).await?;
    let mut fired = monitor.receive_watch_fired().await?;
    let gone = || zbus::Error::InputOutput(Arc::new(std::io::ErrorKind::UnexpectedEof.into()));
    let after = u64::try_from(HANDS_OFF.as_millis()).unwrap_or(u64::MAX);
    let mut watch = monitor.add_idle_watch(after).await?;
    for next_is_the_last in [false, true] {
        while fired.next().await.ok_or_else(gone)?.args()?.id != watch {}
        if !next_is_the_last {
            watch = monitor.add_user_active_watch().await?;
        }
    }
    Ok(())
}

/// The session this daemon runs in.
pub(crate) struct DesktopSession {
    proc: PathBuf,
    idle: Arc<AtomicBool>,
    session_bus: OnceCell<Connection>,
    system_bus: OnceCell<Connection>,
}

impl Default for DesktopSession {
    fn default() -> Self {
        Self {
            proc: "/proc".into(),
            idle: Arc::default(),
            session_bus: OnceCell::default(),
            system_bus: OnceCell::default(),
        }
    }
}

impl DesktopSession {
    /// From now on it is known how long nothing was touched.
    pub(crate) fn start(&self) {
        super::wayland_idle::start(IDLE_AFTER, self.idle.clone());
    }
}

impl DesktopSession {
    async fn system(&self) -> Option<&Connection> {
        connected(&self.system_bus, zbus::connection::Builder::system).await
    }

    async fn session(&self) -> Option<&Connection> {
        connected(&self.session_bus, zbus::connection::Builder::session).await
    }

    /// Without asking the screen savers. One may only show something, and
    /// leave the desktop open to the next key.
    async fn surely_locked(&self) -> bool {
        let proc = self.proc.clone();
        let look = move || runs_one_of(&proc, &LOCKERS, &our_display());
        if tokio::task::spawn_blocking(look).await.unwrap_or(false) {
            return true;
        }
        match self.system().await {
            Some(bus) => logind_says(bus, "LockedHint").await,
            None => false,
        }
    }
}

#[async_trait::async_trait]
impl Presence for DesktopSession {
    async fn away(&self) -> bool {
        if self.idle.load(Ordering::SeqCst) || self.locked().await {
            return true;
        }
        match self.system().await {
            Some(bus) => logind_says(bus, "IdleHint").await,
            None => false,
        }
    }
}

#[async_trait::async_trait]
impl Screen for DesktopSession {
    async fn locked(&self) -> bool {
        if self.surely_locked().await {
            return true;
        }
        match self.session().await {
            Some(bus) => a_screen_saver_is_on(bus).await,
            None => false,
        }
    }

    /// Through logind, which GNOME, Plasma and whoever runs `swayidle` or
    /// `xss-lock` listen to; then through the screen saver.
    async fn lock(&self) -> bool {
        if self.surely_locked().await {
            return true;
        }
        if let Some(bus) = self.system().await {
            if ask_logind(bus, "Lock").await && soon(|| self.surely_locked()).await {
                return true;
            }
        }
        let Some(bus) = self.session().await else {
            return false;
        };
        for (name, path) in screen_savers(bus).await {
            // One that was asked and is on has locked.
            if ask_to_lock(bus, name, path).await.is_ok() && soon(|| self.locked()).await {
                return true;
            }
        }
        false
    }

    async fn unlock(&self) -> bool {
        match self.system().await {
            Some(bus) => {
                ask_logind(bus, "Unlock").await && soon(|| async { !self.locked().await }).await
            }
            None => false,
        }
    }
}

async fn soon<F: Future<Output = bool>>(is: impl Fn() -> F) -> bool {
    let becomes = async {
        while !is().await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(CARRIED_OUT, becomes).await.is_ok()
}

async fn connected(
    bus: &OnceCell<Connection>,
    which: fn() -> zbus::connection::Builder<'static>,
) -> Option<&Connection> {
    let connect = || async { which().method_timeout(UNANSWERED).build().await };
    bus.get_or_try_init(connect).await.ok()
}

/// The desktop's own session, also from a service outside of it.
async fn logind(system: &Connection) -> zbus::Result<zbus::Proxy<'_>> {
    zbus::Proxy::new(
        system,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/session/auto",
        "org.freedesktop.login1.Session",
    )
    .await
}

async fn logind_says(system: &Connection, hint: &str) -> bool {
    let Ok(logind) = logind(system).await else {
        return false;
    };
    logind.get_property(hint).await.unwrap_or(false)
}

/// It tells the desktop, and does not know what comes of it.
async fn ask_logind(system: &Connection, method: &str) -> bool {
    let Ok(logind) = logind(system).await else {
        return false;
    };
    logind.call_method(method, &()).await.is_ok()
}

/// The screen savers that run. A call to another would start it.
async fn screen_savers(session: &Connection) -> Vec<(&'static str, &'static str)> {
    let mut running = Vec::new();
    let Ok(bus) = zbus::fdo::DBusProxy::new(session).await else {
        return running;
    };
    for (name, path) in SCREEN_SAVERS {
        let Ok(bus_name) = name.try_into() else {
            continue;
        };
        if bus.name_has_owner(bus_name).await.unwrap_or(false) {
            running.push((name, path));
        }
    }
    running
}

/// A screen saver that is on has locked the screen, or will.
async fn a_screen_saver_is_on(session: &Connection) -> bool {
    for (name, path) in screen_savers(session).await {
        let on = session.call_method(Some(name), path, Some(name), "GetActive", &());
        let on = on.await.ok().and_then(|on| on.body().deserialize().ok());
        if on == Some(true) {
            return true;
        }
    }
    false
}

/// MATE's does not answer (gs-listener-dbus.c, `Lock`), so nobody is waited
/// for: whether it is locked is seen after.
async fn ask_to_lock(session: &Connection, name: &str, path: &str) -> zbus::Result<()> {
    let saver = zbus::Proxy::new(session, name, path, name).await?;
    // Cinnamon's takes a message to show, the others nothing.
    if name == "org.cinnamon.ScreenSaver" {
        saver.call_noreply("Lock", &"").await
    } else {
        saver.call_noreply("Lock", &()).await
    }
}

/// `WAYLAND_DISPLAY=…`, or `DISPLAY=…` on X11.
fn our_display() -> Option<String> {
    ["WAYLAND_DISPLAY", "DISPLAY"].iter().find_map(|name| {
        let display = std::env::var(name).ok().filter(|d| !d.is_empty())?;
        Some(format!("{name}={display}"))
    })
}

/// Whether the process is on display `ours`. One that does not say so may
/// lock another: better to lock twice than to believe it.
fn is_here(process: &Path, ours: &Option<String>) -> bool {
    let Some(ours) = ours else { return true };
    let environ = std::fs::read(process.join("environ")).unwrap_or_default();
    let environ = String::from_utf8_lossy(&environ);
    environ.split('\0').any(|var| var == ours)
}

/// Whether this user runs one on this display. Another's desktop is not
/// this one.
fn runs_one_of(proc: &Path, programs: &[&str], display: &Option<String>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let user = |dir: &Path| std::fs::metadata(dir).map(|dir| dir.uid()).ok();
    let own = user(&proc.join("self"));
    let processes = std::fs::read_dir(proc).into_iter().flatten().flatten();
    processes
        .filter(|process| own.is_some() && user(&process.path()) == own)
        .filter(|process| {
            let name = std::fs::read_to_string(process.path().join("comm"));
            name.is_ok_and(|name| programs.contains(&name.trim_end()))
        })
        .any(|process| is_here(&process.path(), display))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::plugins::desktop_popup::fake::Desktop;

    /// As MATE's: `Lock` is done, and not answered.
    struct Saver(Arc<AtomicBool>);

    #[zbus::interface(name = "org.mate.ScreenSaver")]
    impl Saver {
        fn get_active(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
        async fn lock(&self) {
            self.0.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
    }

    /// Idle, locked, and whether the desktop listens.
    struct Logind([Arc<AtomicBool>; 3]);

    #[zbus::interface(name = "org.freedesktop.login1.Session")]
    impl Logind {
        #[zbus(property)]
        fn idle_hint(&self) -> bool {
            self.0[0].load(Ordering::SeqCst)
        }
        #[zbus(property)]
        fn locked_hint(&self) -> bool {
            self.0[1].load(Ordering::SeqCst)
        }
        fn lock(&self) {
            if self.0[2].load(Ordering::SeqCst) {
                self.0[1].store(true, Ordering::SeqCst);
            }
        }
        fn unlock(&self) {
            if self.0[2].load(Ordering::SeqCst) {
                self.0[1].store(false, Ordering::SeqCst);
            }
        }
    }

    /// A desktop with both, and this daemon's session on it.
    async fn session(
        on: &Arc<AtomicBool>,
        says: [Arc<AtomicBool>; 3],
    ) -> (Desktop, zbus::Connection, DesktopSession) {
        let desktop = Desktop::start().await;
        let bus = desktop.connect().await;
        let serve = bus.object_server();
        let saver = Saver(on.clone());
        serve.at("/org/mate/ScreenSaver", saver).await.unwrap();
        let path = "/org/freedesktop/login1/session/auto";
        serve.at(path, Logind(says)).await.unwrap();
        for name in ["org.mate.ScreenSaver", "org.freedesktop.login1"] {
            bus.request_name(name).await.unwrap();
        }
        let ours = desktop.connect().await;
        let session = DesktopSession {
            session_bus: OnceCell::new_with(Some(ours.clone())),
            system_bus: OnceCell::new_with(Some(ours)),
            proc: "/nowhere".into(),
            idle: Arc::default(),
        };
        (desktop, bus, session)
    }

    #[tokio::test]
    async fn what_the_desktop_says_counts() {
        let says = [(); 4].map(|()| Arc::new(AtomicBool::new(false)));
        let [idle, locked, _, on] = &says;
        let logind = [idle.clone(), locked.clone(), says[2].clone()];
        let (_desktop, _serves, session) = session(on, logind).await;
        for (which, expected) in [
            (None, (false, false)),
            (Some(idle), (true, false)),
            (Some(locked), (true, true)),
            (Some(on), (true, true)),
            (Some(&session.idle), (true, false)),
        ] {
            if let Some(which) = which {
                which.store(true, Ordering::SeqCst);
            }
            assert_eq!((session.away().await, session.locked().await), expected);
            if let Some(which) = which {
                which.store(false, Ordering::SeqCst);
            }
        }
    }

    #[tokio::test]
    async fn it_is_locked_by_who_listens_and_the_truth_is_told() {
        let says = [(); 4].map(|()| Arc::new(AtomicBool::new(false)));
        let [idle, locked, listens, on] = &says;
        let logind = [idle.clone(), locked.clone(), listens.clone()];
        let (_desktop, serves, session) = session(on, logind).await;
        let is = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
        listens.store(true, Ordering::SeqCst);
        assert!(session.lock().await);
        assert!(is(locked) && !is(on), "one is enough");
        assert!(session.unlock().await && !is(locked));

        listens.store(false, Ordering::SeqCst);
        assert!(session.lock().await);
        assert!(is(on) && !is(locked), "the screen saver did");
        assert!(!session.unlock().await, "it stays, and that is said");

        // One that is on but has not locked is asked to.
        listens.store(true, Ordering::SeqCst);
        assert!(session.lock().await && is(locked));

        listens.store(false, Ordering::SeqCst);
        locked.store(false, Ordering::SeqCst);
        serves.release_name("org.mate.ScreenSaver").await.unwrap();
        assert!(!session.lock().await, "nobody locks");
    }

    #[tokio::test]
    async fn without_any_bus_nothing_is_locked() {
        let desktop = Desktop::start().await;
        let bus = desktop.connect().await;
        let session = DesktopSession {
            session_bus: OnceCell::new_with(Some(bus.clone())),
            system_bus: OnceCell::new_with(Some(bus)),
            proc: "/nowhere".into(),
            idle: Arc::default(),
        };
        assert!(!session.locked().await && !session.lock().await && !session.unlock().await);
    }

    #[test]
    fn a_program_that_locks_is_found() {
        use std::os::unix::fs::MetadataExt;
        let proc = tempfile::tempdir().unwrap();
        // This process is root's, and what is below another user's, unless
        // root runs this.
        let this = proc.path().join("self");
        std::os::unix::fs::symlink("/proc/1", &this).unwrap();
        for (pid, name) in [("7", "swayidle\n"), ("8", "swaylock\n")] {
            assert!(!runs_one_of(proc.path(), &LOCKERS, &None));
            std::fs::create_dir(proc.path().join(pid)).unwrap();
            std::fs::write(proc.path().join(pid).join("comm"), name).unwrap();
        }
        let is_root = std::fs::metadata("/proc/self").unwrap().uid() == 0;
        assert_eq!(runs_one_of(proc.path(), &LOCKERS, &None), is_root);
        std::fs::remove_file(&this).unwrap();
        std::os::unix::fs::symlink(proc.path(), &this).unwrap();
        assert!(runs_one_of(proc.path(), &LOCKERS, &None));

        let environ = "A=1\0WAYLAND_DISPLAY=wayland-1\0B=2\0";
        std::fs::write(proc.path().join("8/environ"), environ).unwrap();
        for (display, here) in [
            ("WAYLAND_DISPLAY=wayland-1", true),
            ("WAYLAND_DISPLAY=wayland-2", false),
            ("DISPLAY=:0", false),
        ] {
            let display = Some(display.to_string());
            assert_eq!(runs_one_of(proc.path(), &LOCKERS, &display), here);
        }
    }
}
