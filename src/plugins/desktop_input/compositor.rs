//! Input for compositors that take it from any program
//!
//! Single Responsibility: be a keyboard and a pointer of sway, Hyprland,
//! niri and others with `zwp_virtual_keyboard_v1` and
//! `zwlr_virtual_pointer_v1`. The keyboard brings its own layout, so every
//! character has a key on it.

use std::io::{Result, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::time::Instant;

use evdev::KeyCode;

use super::layout::OwnKeyboard;
use super::{press, Desktop, Modifiers, FULL_WIDTH};
use crate::utils::wayland::Connection;

pub(super) struct Compositor {
    socket: PathBuf,
    devices: Option<Devices>,
    keyboard: OwnKeyboard,
}

impl Compositor {
    /// An error when there is no compositor, or it has no such devices.
    pub fn open(socket: PathBuf) -> Result<Self> {
        let keyboard = OwnKeyboard::default();
        let devices = Some(Devices::new(Connection::to(&socket)?, &keyboard)?);
        Ok(Self {
            socket,
            devices,
            keyboard,
        })
    }

    /// A compositor that was started again has other devices.
    fn on_devices(&mut self, what: impl Fn(&mut Devices) -> Result<()>) -> Result<()> {
        if let Some(devices) = &mut self.devices {
            let heard = devices.connection.catch_up();
            if heard.and_then(|()| what(devices)).is_ok() {
                return Ok(());
            }
        }
        self.devices = None;
        let mut devices = Devices::new(Connection::to(&self.socket)?, &self.keyboard)?;
        what(&mut devices)?;
        self.devices = Some(devices);
        Ok(())
    }
}

impl Desktop for Compositor {
    fn keys(&mut self, keys: &[(KeyCode, bool)]) -> Result<()> {
        self.on_devices(|devices| {
            let mut keys = keys.iter();
            keys.try_for_each(|(key, pressed)| devices.key(*key, *pressed))
        })
    }

    fn wheel(&mut self, horizontal: bool, clicks: i32) -> Result<()> {
        self.on_devices(|devices| devices.wheel(horizontal, clicks))
    }

    fn move_by(&mut self, dx: i32, dy: i32) -> Result<()> {
        self.on_devices(|devices| {
            let time = devices.time();
            devices.pointer(0, &[time, fixed(dx), fixed(dy)])
        })
    }

    fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        let inside = |at: i32| at.clamp(0, FULL_WIDTH).cast_unsigned();
        let size = FULL_WIDTH.cast_unsigned();
        self.on_devices(|devices| {
            let time = devices.time();
            devices.pointer(1, &[time, inside(x), inside(y), size, size])
        })
    }

    fn character(&mut self, ch: char, held: Modifiers) -> Result<bool> {
        let Some((key, is_new)) = self.keyboard.key(ch) else {
            return Ok(false);
        };
        if is_new {
            let keymap = self.keyboard.keymap();
            self.on_devices(|devices| devices.set_keymap(&keymap))?;
        }
        self.keys(&press(key, held)).map(|()| true)
    }
}

/// A number with 8 bits behind the point.
fn fixed(value: i32) -> u32 {
    value.saturating_mul(256).cast_unsigned()
}

struct Devices {
    connection: Connection,
    keyboard: u32,
    pointer: u32,
    started: Instant,
    /// The modifiers that are held, as the keymap counts them.
    held: u32,
}

impl Devices {
    fn new(mut connection: Connection, layout: &OwnKeyboard) -> Result<Self> {
        let seat = connection.bind("wl_seat")?;
        let keyboards = connection.bind("zwp_virtual_keyboard_manager_v1")?;
        let pointers = connection.bind("zwlr_virtual_pointer_manager_v1")?;
        let (keyboard, pointer) = (connection.new_object(), connection.new_object());
        connection.send(keyboards, 0, &[seat, keyboard])?;
        connection.send(pointers, 0, &[seat, pointer])?;
        let mut this = Self {
            connection,
            keyboard,
            pointer,
            started: Instant::now(),
            held: 0,
        };
        this.set_keymap(&layout.keymap())?;
        // It may refuse a program any of this.
        this.connection.settle()?;
        Ok(this)
    }

    fn time(&self) -> u32 {
        // It starts again from 0 after 49 days, as it does for all.
        self.started.elapsed().as_millis() as u32
    }

    fn set_keymap(&mut self, keymap: &str) -> Result<()> {
        use rustix::fs::{memfd_create, MemfdFlags};
        let mut file = std::fs::File::from(memfd_create("keymap", MemfdFlags::CLOEXEC)?);
        file.write_all(keymap.as_bytes())?;
        file.write_all(b"\0")?;
        let size = u32::try_from(keymap.len() + 1).unwrap_or(u32::MAX);
        // 1: in the text format.
        self.connection
            .send_with(self.keyboard, 0, &[1, size], &[file.as_fd()])
    }

    /// A key of the keyboard or a button of the mouse.
    fn key(&mut self, key: KeyCode, pressed: bool) -> Result<()> {
        let event = [self.time(), key.0.into(), pressed.into()];
        if is_button(key) {
            return self.pointer(2, &event);
        }
        self.connection.send(self.keyboard, 1, &event)?;
        let modifier = modifier(key);
        if modifier == 0 {
            return Ok(());
        }
        // It does not count them itself.
        if pressed {
            self.held |= modifier;
        } else {
            self.held &= !modifier;
        }
        self.connection
            .send(self.keyboard, 2, &[self.held, 0, 0, 0])
    }

    fn wheel(&mut self, horizontal: bool, clicks: i32) -> Result<()> {
        /// How far a notch goes in all of them.
        const NOTCH: i32 = 15;
        // Down is the positive direction here.
        let clicks = if horizontal { clicks } else { -clicks };
        let distance = fixed(clicks.saturating_mul(NOTCH));
        let axis = horizontal.into();
        let time = self.time();
        // From a wheel.
        self.connection.send(self.pointer, 5, &[0])?;
        self.pointer(7, &[time, axis, distance, clicks.cast_unsigned()])
    }

    fn pointer(&mut self, opcode: u16, event: &[u32]) -> Result<()> {
        self.connection.send(self.pointer, opcode, event)?;
        self.connection.send(self.pointer, 4, &[])
    }
}

pub(super) fn is_button(key: KeyCode) -> bool {
    (KeyCode::BTN_LEFT.0..=KeyCode::BTN_TASK.0).contains(&key.0)
}

/// Its bit in the modifiers of the US keymap.
fn modifier(key: KeyCode) -> u32 {
    match key {
        KeyCode::KEY_LEFTSHIFT => 1,
        KeyCode::KEY_LEFTCTRL => 1 << 2,
        KeyCode::KEY_LEFTALT => 1 << 3,
        KeyCode::KEY_LEFTMETA => 1 << 6,
        _ => 0,
    }
}
