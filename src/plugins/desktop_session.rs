//! Whether anybody is at this computer.
//!
//! Single Responsibility: say whether the desktop session is locked, or has
//! been left alone for a while. GSConnect asks logind alone
//! (src/service/components/session.js:55-72), which is enough for GNOME:
//! there the desktop tells logind. Others tell the screen saver interface,
//! or nobody but the compositor, and the lockers of wlroots desktops are
//! just programs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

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

#[async_trait::async_trait]
pub(crate) trait Presence: Send + Sync {
    /// Nobody is at the computer: it is locked, or was left alone.
    async fn away(&self) -> bool;
}

/// The session this daemon runs in.
#[derive(Default)]
pub(crate) struct DesktopSession {
    idle: Arc<AtomicBool>,
    session_bus: OnceCell<Connection>,
    system_bus: OnceCell<Connection>,
}

impl DesktopSession {
    /// From now on it is known how long nothing was touched.
    pub(crate) fn start(&self) {
        super::wayland_idle::start(IDLE_AFTER, self.idle.clone());
    }
}

#[async_trait::async_trait]
impl Presence for DesktopSession {
    async fn away(&self) -> bool {
        if self.idle.load(Ordering::SeqCst) || a_locker_runs().await {
            return true;
        }
        let system = connected(&self.system_bus, zbus::connection::Builder::system);
        if let Some(bus) = system.await {
            if logind_says_away(bus).await {
                return true;
            }
        }
        let session = connected(&self.session_bus, zbus::connection::Builder::session);
        match session.await {
            Some(bus) => a_screen_saver_is_on(bus).await,
            None => false,
        }
    }
}

async fn connected(
    bus: &OnceCell<Connection>,
    which: fn() -> zbus::connection::Builder<'static>,
) -> Option<&Connection> {
    let connect = || async { which().method_timeout(UNANSWERED).build().await };
    bus.get_or_try_init(connect).await.ok()
}

/// The desktop's own session, also from a service outside of it.
async fn logind_says_away(system: &Connection) -> bool {
    let logind = zbus::Proxy::new(
        system,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/session/auto",
        "org.freedesktop.login1.Session",
    );
    let Ok(logind) = logind.await else {
        return false;
    };
    for hint in ["LockedHint", "IdleHint"] {
        if property(&logind, hint).await {
            return true;
        }
    }
    false
}

async fn property(proxy: &zbus::Proxy<'_>, name: &str) -> bool {
    proxy.get_property(name).await.unwrap_or(false)
}

/// A screen saver that is on has locked the screen, or will.
async fn a_screen_saver_is_on(session: &Connection) -> bool {
    let Ok(bus) = zbus::fdo::DBusProxy::new(session).await else {
        return false;
    };
    for (name, path) in SCREEN_SAVERS {
        // Asked first: a call would start the program.
        let Ok(bus_name) = name.try_into() else {
            continue;
        };
        if !bus.name_has_owner(bus_name).await.unwrap_or(false) {
            continue;
        }
        let on = session.call_method(Some(name), path, Some(name), "GetActive", &());
        let on = on.await.ok().and_then(|on| on.body().deserialize().ok());
        if on == Some(true) {
            return true;
        }
    }
    false
}

async fn a_locker_runs() -> bool {
    let look = || runs_one_of(std::path::Path::new("/proc"), &LOCKERS);
    tokio::task::spawn_blocking(look).await.unwrap_or(false)
}

/// Whether this user runs one. Another's desktop is not this one.
fn runs_one_of(proc: &std::path::Path, programs: &[&str]) -> bool {
    use std::os::unix::fs::MetadataExt;
    let user = |dir: &std::path::Path| std::fs::metadata(dir).map(|dir| dir.uid()).ok();
    let own = user(&proc.join("self"));
    let processes = std::fs::read_dir(proc).into_iter().flatten().flatten();
    processes
        .filter(|process| own.is_some() && user(&process.path()) == own)
        .filter_map(|process| std::fs::read_to_string(process.path().join("comm")).ok())
        .any(|name| programs.contains(&name.trim_end()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::plugins::desktop_popup::fake::Desktop;

    struct Saver(Arc<AtomicBool>);

    #[zbus::interface(name = "org.mate.ScreenSaver")]
    impl Saver {
        fn get_active(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct Logind([Arc<AtomicBool>; 2]);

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
    }

    #[tokio::test]
    async fn what_the_desktop_says_counts() {
        let desktop = Desktop::start().await;
        let bus = desktop.connect().await;
        assert!(!a_screen_saver_is_on(&bus).await && !logind_says_away(&bus).await);

        let says = [(); 3].map(|()| Arc::new(AtomicBool::new(false)));
        let [idle, locked, on] = &says;
        let system = desktop.connect().await;
        let serve = system.object_server();
        serve
            .at("/org/mate/ScreenSaver", Saver(on.clone()))
            .await
            .unwrap();
        let logind = Logind([idle.clone(), locked.clone()]);
        let path = "/org/freedesktop/login1/session/auto";
        serve.at(path, logind).await.unwrap();
        for name in ["org.mate.ScreenSaver", "org.freedesktop.login1"] {
            system.request_name(name).await.unwrap();
        }
        for (which, expected) in [
            (None, (false, false)),
            (Some(idle), (true, false)),
            (Some(locked), (true, false)),
            (Some(on), (false, true)),
        ] {
            if let Some(which) = which {
                which.store(true, Ordering::SeqCst);
            }
            let said = (
                logind_says_away(&bus).await,
                a_screen_saver_is_on(&bus).await,
            );
            assert_eq!(said, expected);
            says.iter()
                .for_each(|says| says.store(false, Ordering::SeqCst));
        }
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
            assert!(!runs_one_of(proc.path(), &LOCKERS));
            std::fs::create_dir(proc.path().join(pid)).unwrap();
            std::fs::write(proc.path().join(pid).join("comm"), name).unwrap();
        }
        let is_root = std::fs::metadata("/proc/self").unwrap().uid() == 0;
        assert_eq!(runs_one_of(proc.path(), &LOCKERS), is_root);
        std::fs::remove_file(&this).unwrap();
        std::os::unix::fs::symlink(proc.path(), &this).unwrap();
        assert!(runs_one_of(proc.path(), &LOCKERS));
    }
}
