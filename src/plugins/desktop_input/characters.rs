//! The keyboard layout of this desktop
//!
//! Single Responsibility: say which key types a character here. The desktop
//! reads what comes from the kernel through the layout the user has set.

use std::collections::VecDeque;
use std::io::{ErrorKind, Result};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use evdev::KeyCode;

use super::layout::{Key, Layout};
use crate::utils::wayland::{socket, Connection};
use crate::utils::x11;

/// Keys that desktops on X11 have no use for, which can get a character.
pub(super) const SPARE_KEYS: [KeyCode; 12] = [
    KeyCode(112),
    KeyCode(124),
    KeyCode(141),
    KeyCode(146),
    KeyCode(160),
    KeyCode(170),
    KeyCode(175),
    KeyCode(176),
    KeyCode(211),
    KeyCode(214),
    KeyCode(222),
    KeyCode(240),
];

/// After so long the user may have set another layout.
const READ_AGAIN_AFTER: Duration = Duration::from_secs(1);

/// Who knows the layout.
#[derive(Debug, Clone)]
pub(super) enum Place {
    /// The compositor at this socket.
    Wayland(PathBuf),
    /// This X11 display.
    X11(String),
    Unknown,
}

pub(crate) struct Characters {
    place: Place,
    layout: Option<Layout>,
    /// Which of several was in use then, where somebody knows.
    active: Option<u32>,
    read: Option<Instant>,
    /// The keys that got a character, the one that has waited longest first.
    given: VecDeque<KeyCode>,
    /// On GNOME, the layouts the user has chosen, as `gsettings` says it.
    chosen: Option<Chosen>,
}

type Chosen = Box<dyn Fn() -> Option<String> + Send>;

impl Characters {
    pub(super) fn of(place: Place) -> Self {
        Self {
            place,
            layout: None,
            active: None,
            read: None,
            given: VecDeque::new(),
            chosen: None,
        }
    }

    pub(super) fn on_gnome(mut self, says: impl Fn() -> Option<String> + Send + 'static) -> Self {
        self.chosen = Some(Box::new(says));
        self
    }

    /// Of the desktop this program runs on.
    pub fn here() -> Self {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let display = std::env::var("DISPLAY").ok().filter(|d| !d.is_empty());
        let here = Self::of(match (socket(), display) {
            (Some(socket), _) => Place::Wayland(socket),
            (None, Some(display)) => Place::X11(display),
            (None, None) => Place::Unknown,
        });
        if desktop.split(':').any(|name| name == "GNOME") {
            return here.on_gnome(chosen_on_gnome);
        }
        here
    }

    /// GNOME puts one of its own behind the layouts of the user, for the
    /// shortcuts of menus, and types with it never. With only one chosen,
    /// the first is the one in use. With none they are those of the system,
    /// which may be several.
    fn has_chosen_one(&self) -> bool {
        let says = self.chosen.as_ref().and_then(|chosen| chosen());
        says.is_some_and(|says| says.matches("('").count() == 1)
    }

    /// The key, and whether that is sure to be it. `active` says which of
    /// several layouts is in use, where somebody knows.
    pub(super) fn find(
        &mut self,
        ch: char,
        active: impl Fn() -> Option<u32>,
    ) -> (Option<Key>, bool) {
        // To switch between them takes the user no time at all.
        let has_switched = || self.active.is_some() && self.active != active();
        if self.read.is_none_or(|at| at.elapsed() > READ_AGAIN_AFTER) || has_switched() {
            self.active = active();
            let only = || self.has_chosen_one().then_some(0);
            self.layout = self.place.layout(self.active.or_else(only));
            self.read = Some(Instant::now());
        }
        // Without a word from the desktop the US one is as good a guess as
        // any.
        let Some(layout) = &self.layout else {
            return (Layout::us().key(ch), false);
        };
        let key = layout.key(ch);
        if key.is_some() || ch.is_control() {
            return (key, layout.is_sure_of(ch));
        }
        let key = self.give_a_key_to(ch);
        (key, key.is_some())
    }

    /// On X11 any program may change the layout.
    fn give_a_key_to(&mut self, ch: char) -> Option<Key> {
        let Place::X11(display) = &self.place else {
            return None;
        };
        let layout = self.layout.as_ref()?;
        let unused = SPARE_KEYS.into_iter().find(|key| layout.has_no(*key));
        let code = unused.or_else(|| self.given.pop_front())?;
        self.given.push_back(code);
        let change = format!("keycode {} = U{:04X}", code.0 + 8, u32::from(ch));
        let given = Command::new("xmodmap")
            .args(["-display", display, "-e", &change])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !given.is_ok_and(|status| status.success()) {
            return None;
        }
        self.layout = self.place.layout(None);
        self.layout.as_ref()?.key(ch)
    }
}

/// Such as `[('xkb', 'us'), ('xkb', 'de')]`.
fn chosen_on_gnome() -> Option<String> {
    let said = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.input-sources", "sources"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8(said.stdout).ok()
}

impl Place {
    fn layout(&self, active: Option<u32>) -> Option<Layout> {
        let (keymap, active) = match self {
            // The compositor tells only the program that is typed in which
            // one is active.
            Self::Wayland(socket) => {
                let keymap = Connection::to(socket).and_then(of_wayland).ok()?;
                (keymap, active)
            }
            Self::X11(display) => (of_x11(display)?, x11::active_layout(display).ok()),
            Self::Unknown => return None,
        };
        Layout::parse(&keymap, active)
    }
}

/// Every program gets it with the keyboard.
fn of_wayland(mut compositor: Connection) -> Result<String> {
    let seat = compositor.bind("wl_seat")?;
    let keyboard = compositor.new_object();
    compositor.send(seat, 1, &[keyboard])?;
    loop {
        let event = compositor.next()?;
        if (event.object, event.opcode) != (keyboard, 0) {
            continue;
        }
        let size = event.body.get(4..8).and_then(|size| size.first_chunk());
        let size = u32::from_ne_bytes(*size.ok_or(ErrorKind::InvalidData)?);
        let file = compositor.take_file().ok_or(ErrorKind::InvalidData)?;
        let mut keymap = vec![0; usize::try_from(size).unwrap_or_default()];
        // Others read the same file, wherever they are in it.
        std::fs::File::from(file).read_exact_at(&mut keymap, 0)?;
        keymap.retain(|byte| *byte != 0);
        return String::from_utf8(keymap).map_err(|_| ErrorKind::InvalidData.into());
    }
}

fn of_x11(display: &str) -> Option<String> {
    let keymap = Command::new("xkbcomp")
        .args(["-w", "0", display, "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8(keymap.stdout).ok()
}
