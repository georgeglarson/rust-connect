//! Keys and pointer movements for the desktop
//!
//! Single Responsibility: carry out input in the order it came, at a pace
//! the desktop can follow. How it gets there depends on the desktop: sway,
//! Hyprland and the like take it from any program (`compositor`), the kernel
//! takes it from whoever may open `/dev/uinput` (`kernel`), and GNOME and
//! Plasma take it once the user has agreed (`portal`).

mod characters;
mod compositor;
mod kernel;
mod layout;
mod portal;
mod sender;

use std::io::Result;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::Duration;

use evdev::KeyCode;
use tracing::{info, warn};

pub(crate) use characters::Characters;
use layout::Key;
pub(crate) use portal::Portal;

/// Modifier keys held around a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

impl Modifiers {
    /// Modifier keys in the order kdeconnect-kde presses (and releases)
    /// them: ctrl, alt, shift, super (x11remoteinput.cpp:151-158 and
    /// :181-188, mirrored in waylandremoteinput.cpp:486-493 and :511-518).
    /// The LEFT-hand variant is used for each, as upstream does.
    fn keys(self) -> impl Iterator<Item = KeyCode> {
        let all = [
            (self.ctrl, KeyCode::KEY_LEFTCTRL),
            (self.alt, KeyCode::KEY_LEFTALT),
            (self.shift, KeyCode::KEY_LEFTSHIFT),
            (self.super_key, KeyCode::KEY_LEFTMETA),
        ];
        all.into_iter()
            .filter_map(|(held, key)| held.then_some(key))
    }

    /// What to hold for a character besides what its key needs. A phone
    /// sends the character that Shift made, and says that Shift was held:
    /// that means something only in a shortcut.
    fn around_a_character(self) -> Self {
        Self {
            shift: self.shift && (self.ctrl || self.alt || self.super_key),
            ..self
        }
    }
}

/// One thing to do, decided from the packet alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InputAction {
    /// Press then release once.
    Click(KeyCode),
    /// Press then release twice.
    DoubleClick(KeyCode),
    /// Press and hold (drag start).
    ButtonDown(KeyCode),
    /// Release a held button (drag end).
    ButtonUp(KeyCode),
    /// One wheel notch. `clicks` is signed: +1 is up (or right).
    Wheel { horizontal: bool, clicks: i32 },
    /// A key press with modifiers held around it.
    KeyPress { key: KeyCode, mods: Modifiers },
    /// A character, whichever key has it.
    Type { ch: char, mods: Modifiers },
    /// Relative pointer motion in whole pixels.
    Move { dx: i32, dy: i32 },
    /// To a place on the screen, from 0 to [`FULL_WIDTH`] both ways.
    MoveTo { x: i32, y: i32 },
}

/// The right and the lower edge of the screen in a [`InputAction::MoveTo`].
/// The convention of QEMU's tablet, VNC and RDP.
pub(super) const FULL_WIDTH: i32 = 65535;

/// A way to the desktop.
trait Desktop: Send {
    /// Keys or buttons, each pressed (true) or released, in this order.
    fn keys(&mut self, keys: &[(KeyCode, bool)]) -> Result<()>;
    fn wheel(&mut self, horizontal: bool, clicks: i32) -> Result<()>;
    fn move_by(&mut self, dx: i32, dy: i32) -> Result<()>;
    fn move_to(&mut self, x: i32, y: i32) -> Result<()>;
    /// Type `ch` with `held` around it. False when nothing types it.
    fn character(&mut self, ch: char, held: Modifiers) -> Result<bool>;
}

/// A key press, and what is held around it.
fn press(key: Key, held: Modifiers) -> Vec<(KeyCode, bool)> {
    let held = Modifiers {
        shift: held.shift || key.shift,
        ..held
    };
    let mut held: Vec<KeyCode> = held.keys().collect();
    held.extend(key.alt_gr.then_some(KeyCode::KEY_RIGHTALT));
    let down = held.iter().map(|key| (*key, true));
    let up = held.iter().map(|key| (*key, false));
    let press = [(key.code, true), (key.code, false)];
    down.chain(press).chain(up).collect()
}

/// What releases and presses a button again faster than a hand can is taken
/// for a worn switch, and both clicks at one moment for one.
const BETWEEN_CLICKS: Duration = Duration::from_millis(30);

/// False when it was a character that nothing types.
fn carry_out(desktop: &mut dyn Desktop, action: InputAction) -> Result<bool> {
    let click = |desktop: &mut dyn Desktop, button| {
        desktop.keys(&[(button, true)])?;
        desktop.keys(&[(button, false)])
    };
    match action {
        InputAction::Click(button) => click(desktop, button)?,
        InputAction::DoubleClick(button) => {
            click(desktop, button)?;
            std::thread::sleep(BETWEEN_CLICKS);
            click(desktop, button)?;
        }
        InputAction::ButtonDown(button) => desktop.keys(&[(button, true)])?,
        InputAction::ButtonUp(button) => desktop.keys(&[(button, false)])?,
        InputAction::Wheel { horizontal, clicks } => desktop.wheel(horizontal, clicks)?,
        InputAction::KeyPress { key, mods } => {
            let key = Key {
                code: key,
                shift: false,
                alt_gr: false,
            };
            desktop.keys(&press(key, mods))?;
        }
        InputAction::Type { ch, mods } => {
            return desktop.character(ch, mods.around_a_character());
        }
        InputAction::Move { dx, dy } => desktop.move_by(dx, dy)?,
        InputAction::MoveTo { x, y } => desktop.move_to(x, y)?,
    }
    Ok(true)
}

/// Carries out what comes, and says so when that begins to fail.
struct Carrier {
    desktop: Box<dyn Desktop>,
    fails: bool,
    /// The last character was left out.
    left_out: bool,
}

impl Carrier {
    fn carry_out(&mut self, action: InputAction) {
        match carry_out(&mut *self.desktop, action) {
            Ok(typed) => {
                self.fails = false;
                // Never which: this can be a password.
                if !typed && !self.left_out {
                    warn!(
                        event = "input_untypable",
                        "Left out a character that no key of this keyboard layout types"
                    );
                }
                if matches!(action, InputAction::Type { .. }) {
                    self.left_out = !typed;
                }
            }
            Err(e) => {
                if !self.fails {
                    warn!(error = %e, event = "input_failed", "The desktop does not take the input");
                }
                self.fails = true;
            }
        }
    }
}

/// Pause after each key press. The kernel keeps 128 unread events per
/// reader of this device and throws the backlog away when they overflow; a
/// shifted character is five events, so a sentence sent in one burst lost
/// its start (#199 review). At this pace the desktop can stall for 125 ms
/// before anything is lost.
pub(super) const KEY_GAP: Duration = Duration::from_millis(5);

/// Pause after each pointer action, at most four events each. Moves that
/// waited behind typed text would otherwise leave as one burst and
/// overflow the same buffer. Short enough not to slow a live touchpad.
pub(super) const POINTER_GAP: Duration = Duration::from_millis(2);

/// Anything but text is refused past this, so a flood cannot grow the queue
/// without end. Well over the text limit: input made while a long text is
/// being typed still gets through.
pub(super) const MAX_WAIT: Duration = Duration::from_secs(20);

/// How long the writer pauses after `action`.
fn gap_after(action: &InputAction) -> Duration {
    match action {
        InputAction::KeyPress { .. } | InputAction::Type { .. } => KEY_GAP,
        _ => POINTER_GAP,
    }
}

/// What became of one packet's actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Queued {
    Yes,
    /// Refused: this much was already waiting.
    Full(Duration),
    /// The input thread has stopped.
    Stopped,
    /// There is no way to the desktop.
    Nowhere,
}

/// Owns the way to the desktop on its own thread, so paced typing never
/// holds up the async workers. One queue keeps keys, clicks and moves in the
/// order the devices sent them.
struct InputWriter {
    queue: mpsc::Sender<Vec<InputAction>>,
    /// The pauses still ahead of the last queued action, in microseconds.
    waiting_us: Arc<AtomicU64>,
}

impl InputWriter {
    /// `None` if the thread cannot be started.
    fn spawn(desktop: Box<dyn Desktop>) -> Option<Self> {
        let mut carrier = Carrier {
            desktop,
            fails: false,
            left_out: false,
        };
        Self::start(move |action| carrier.carry_out(action), std::thread::sleep)
    }

    /// The queue and its thread over anything, so tests need no desktop.
    fn start(
        mut apply: impl FnMut(InputAction) + Send + 'static,
        mut pause: impl FnMut(Duration) + Send + 'static,
    ) -> Option<Self> {
        let (queue, jobs) = mpsc::channel::<Vec<InputAction>>();
        let waiting_us = Arc::new(AtomicU64::new(0));
        let waiting = waiting_us.clone();
        std::thread::Builder::new()
            .name("desktop-input".to_string())
            .spawn(move || {
                for action in jobs.into_iter().flatten() {
                    let gap = gap_after(&action);
                    apply(action);
                    waiting.fetch_sub(gap.as_micros() as u64, Ordering::SeqCst);
                    pause(gap);
                }
            })
            .map_err(|e| {
                warn!(error = %e, event = "input_writer_failed", "Could not start the input thread");
            })
            .ok()?;
        Some(Self { queue, waiting_us })
    }

    /// Queues one packet's actions, all or none. `limit` is the longest
    /// the queue may be with them in it. A button release is always taken:
    /// refusing one would leave the desktop dragging.
    fn send(&self, actions: Vec<InputAction>, limit: Duration) -> Queued {
        let cost = actions.iter().map(gap_after).sum::<Duration>().as_micros() as u64;
        let must_take = matches!(actions[..], [InputAction::ButtonUp(_)]);
        // Checked and reserved in one step: two phones may type at once.
        // `fetch_update` would do this, but it is renamed in newer Rust and
        // the new name is missing from the oldest version we build with.
        let mut waiting = self.waiting_us.load(Ordering::SeqCst);
        loop {
            let total = waiting + cost;
            if !must_take && u128::from(total) > limit.as_micros() {
                return Queued::Full(Duration::from_micros(waiting));
            }
            match self.waiting_us.compare_exchange_weak(
                waiting,
                total,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(now) => waiting = now,
            }
        }
        if self.queue.send(actions).is_err() {
            self.waiting_us.fetch_sub(cost, Ordering::SeqCst);
            return Queued::Stopped;
        }
        Queued::Yes
    }
}

fn of_compositor() -> Result<compositor::Compositor> {
    let socket = crate::utils::wayland::socket();
    compositor::Compositor::open(socket.ok_or(std::io::ErrorKind::NotFound)?)
}

type Open = Box<dyn Fn() -> Option<InputWriter> + Send + Sync>;

/// The way to this computer's desktop, for all plugins that need one.
#[derive(Default)]
pub struct DesktopInput {
    /// Empty until there is a way: see [`Self::open`].
    writer: OnceLock<InputWriter>,
    /// How to find one. `None` in tests, whose input must never become keys
    /// pressed on the desktop of whoever runs them.
    find: Option<Open>,
    /// What can ask the user, once it is known that there is such a thing.
    portal: Arc<OnceLock<Portal>>,
}

impl DesktopInput {
    pub fn of_this_computer() -> Self {
        // Never the desktop of whoever runs the tests.
        if cfg!(any(test, feature = "test-helpers")) {
            return Self::default();
        }
        let portal: Arc<OnceLock<Portal>> = Arc::default();
        let shared = portal.clone();
        let mut input = Self::found_by(Box::new(move || {
            let desktop: Box<dyn Desktop> = if let Ok(way) = of_compositor() {
                info!(
                    event = "input_ready",
                    way = "compositor",
                    "Input goes to the compositor"
                );
                Box::new(way)
            } else if let Some(way) = kernel::Kernel::open(Characters::here(), shared.clone()) {
                info!(
                    event = "input_ready",
                    way = "uinput",
                    "Input goes over /dev/uinput"
                );
                Box::new(way)
            } else {
                let way = shared.get()?.clone();
                info!(
                    event = "input_ready",
                    way = "portal",
                    "Input goes to the desktop portal"
                );
                Box::new(way)
            };
            InputWriter::spawn(desktop)
        }));
        input.portal = portal;
        if !input.open() {
            warn!(
                event = "input_unavailable",
                "Devices cannot type or move the pointer here until /dev/uinput may be opened; \
                 trying again. Before login that is normal; if it lasts, see \
                 docs/troubleshooting.md."
            );
        }
        input
    }

    fn found_by(find: Open) -> Self {
        Self {
            find: Some(find),
            ..Self::default()
        }
    }

    /// One that finds a way, which leads nowhere, on the `nth` try.
    #[cfg(test)]
    pub(crate) fn opening_on_try(nth: usize) -> Self {
        let tries = std::sync::atomic::AtomicUsize::new(1);
        Self::found_by(Box::new(move || {
            (tries.fetch_add(1, Ordering::SeqCst) == nth)
                .then(|| InputWriter::start(drop, drop))
                .flatten()
        }))
    }

    /// One that reports what it would do. It waits at every pause until `go`
    /// gets a message or is dropped.
    #[cfg(test)]
    pub(super) fn recording() -> (Self, mpsc::Receiver<Step>, mpsc::Sender<()>) {
        let (steps, seen) = mpsc::channel();
        let (go, wait) = mpsc::channel::<()>();
        let pauses = steps.clone();
        let input = Self::default();
        let writer = InputWriter::start(
            move |a| drop(steps.send(Step::Did(a))),
            move |gap| {
                let _ = pauses.send(Step::Paused(gap));
                let _ = wait.recv();
            },
        );
        assert!(writer.is_some_and(|writer| input.writer.set(writer).is_ok()));
        (input, seen, go)
    }

    pub fn is_ready(&self) -> bool {
        self.writer.get().is_some()
    }

    /// Whether it is still looking for a way to the desktop.
    pub fn is_missing(&self) -> bool {
        self.find.is_some() && !self.is_ready()
    }

    /// Look again. True when this found one: phones that were told there is
    /// no keyboard can then be told otherwise.
    pub fn open(&self) -> bool {
        if !self.is_missing() {
            return false;
        }
        let writer = self.find.as_ref().and_then(|find| find());
        writer.is_some_and(|writer| self.writer.set(writer).is_ok())
    }

    /// The user can be asked, then.
    pub(crate) fn has_portal(&self) -> bool {
        self.portal.get().is_some()
    }

    pub(crate) fn set_portal(&self, portal: Portal) {
        let _ = self.portal.set(portal);
    }

    pub(super) fn send(&self, actions: Vec<InputAction>, limit: Duration) -> Queued {
        match self.writer.get() {
            Some(writer) => writer.send(actions, limit),
            None => Queued::Nowhere,
        }
    }
}

/// Whether the kernel takes this key from us.
#[cfg(test)]
pub(super) fn registers(key: KeyCode) -> bool {
    kernel::registered_keys().any(|registered| registered == key)
}

/// The key an action presses on a US keyboard, and what is held with it.
#[cfg(test)]
pub(super) fn on_us_keys(action: InputAction) -> Option<(KeyCode, Modifiers)> {
    match action {
        InputAction::KeyPress { key, mods } => Some((key, mods)),
        InputAction::Type { ch, mods } => {
            let key = layout::Layout::us().key(ch)?;
            let mut mods = mods.around_a_character();
            mods.shift |= key.shift;
            Some((key.code, mods))
        }
        _ => None,
    }
}

/// What a recording one saw: an action carried out, or a pause.
#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Did(InputAction),
    Paused(Duration),
}

#[cfg(test)]
#[path = "desktop_input/tests.rs"]
mod tests;
