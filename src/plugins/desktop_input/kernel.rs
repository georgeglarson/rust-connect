//! Input through the kernel
//!
//! Single Responsibility: be a keyboard and a mouse plugged into this
//! computer, made with `/dev/uinput`.

use std::io::{Error, Result};
use std::sync::{Arc, OnceLock};

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode,
    UinputAbsSetup,
};

use super::characters::Characters;
use super::portal::{kind_of, KEYBOARD, POINTER};
use super::{press, Desktop, Modifiers, Portal, FULL_WIDTH};

pub(super) struct Kernel {
    device: VirtualDevice,
    /// For places on the screen. Most desktops never need it.
    tablet: Option<VirtualDevice>,
    characters: Characters,
    portal: Arc<OnceLock<Portal>>,
}

impl Kernel {
    /// The way that takes everything of this kind, while there is one.
    fn connection(&self, kind: u32) -> Option<Portal> {
        let portal = self.portal.get()?;
        portal.has_connection(kind).then(|| portal.clone())
    }

    /// `None` while `/dev/uinput` may not be opened.
    pub fn open(characters: Characters, portal: Arc<OnceLock<Portal>>) -> Option<Self> {
        Some(Self {
            device: keyboard_and_mouse().ok()?,
            tablet: None,
            characters,
            portal,
        })
    }

    #[cfg(test)]
    pub(super) fn device(&mut self) -> &mut VirtualDevice {
        &mut self.device
    }

    #[cfg(test)]
    pub(super) fn tablet(&mut self) -> &mut VirtualDevice {
        self.tablet.get_or_insert_with(|| tablet().expect("uinput"))
    }
}

/// Every key the device registers: the kernel silently drops an event for
/// one it did not (issue #199: punctuation keys were missing and `.` never
/// arrived). All of a keyboard, without those that turn the computer off,
/// and those that can get a character: see `characters`.
pub(super) fn registered_keys() -> impl Iterator<Item = KeyCode> {
    let keyboard = (1..=111).chain(117..=127).map(KeyCode);
    let buttons = [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE];
    keyboard
        .chain(super::characters::SPARE_KEYS)
        .chain(super::layout::MONEY)
        .chain(buttons)
}

fn keyboard_and_mouse() -> Result<VirtualDevice> {
    VirtualDevice::builder()?
        .name("rust-connect-mousepad")
        .with_keys(&registered_keys().collect::<AttributeSet<_>>())?
        // Without the wheels the kernel drops their events silently.
        .with_relative_axes(
            &[
                RelativeAxisCode::REL_X,
                RelativeAxisCode::REL_Y,
                RelativeAxisCode::REL_WHEEL,
                RelativeAxisCode::REL_HWHEEL,
            ]
            .into_iter()
            .collect::<AttributeSet<_>>(),
        )?
        .build()
}

/// A device of its own: one with both kinds of axes is taken for something
/// else, depending on the version of libinput. The desktop spreads its range
/// over the screen.
fn tablet() -> Result<VirtualDevice> {
    let axis = |axis| UinputAbsSetup::new(axis, AbsInfo::new(0, 0, FULL_WIDTH, 0, 0, 0));
    VirtualDevice::builder()?
        .name("rust-connect-mousepad-absolute")
        // Without a button it is no pointer to the kernel, and its movements
        // go nowhere.
        .with_keys(&[KeyCode::BTN_LEFT].into_iter().collect::<AttributeSet<_>>())?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_X))?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_Y))?
        .build()
}

impl Desktop for Kernel {
    /// The report at their end has the kernel deliver them together.
    fn keys(&mut self, keys: &[(KeyCode, bool)]) -> Result<()> {
        let event = |(key, pressed): &(KeyCode, bool)| {
            InputEvent::new(EventType::KEY.0, key.0, i32::from(*pressed))
        };
        // They come as they are pressed: keys, or a button.
        let kind = keys.first().map_or(KEYBOARD, |(key, _)| kind_of(*key));
        if let Some(mut connection) = self.connection(kind) {
            // One can have been pressed before there was a connection. The
            // kernel leaves out those that were not.
            let released = keys.iter().filter(|(_, pressed)| !pressed);
            let released = self.device.emit(&released.map(event).collect::<Vec<_>>());
            return connection.keys(keys).and(released);
        }
        self.device
            .emit(&keys.iter().map(event).collect::<Vec<_>>())
    }

    fn wheel(&mut self, horizontal: bool, clicks: i32) -> Result<()> {
        if let Some(mut connection) = self.connection(POINTER) {
            return connection.wheel(horizontal, clicks);
        }
        let axis = if horizontal {
            RelativeAxisCode::REL_HWHEEL
        } else {
            RelativeAxisCode::REL_WHEEL
        };
        self.device
            .emit(&[InputEvent::new(EventType::RELATIVE.0, axis.0, clicks)])
    }

    fn move_by(&mut self, dx: i32, dy: i32) -> Result<()> {
        if let Some(mut connection) = self.connection(POINTER) {
            return connection.move_by(dx, dy);
        }
        self.device.emit(&[
            InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_X.0, dx),
            InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_Y.0, dy),
        ])
    }

    fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        if let Some(mut connection) = self.connection(POINTER) {
            return connection.move_to(x, y);
        }
        if self.tablet.is_none() {
            self.tablet = Some(tablet()?);
        }
        let tablet = self.tablet.as_mut().ok_or(Error::other("no tablet"))?;
        tablet.emit(&[
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, x),
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, y),
        ])
    }

    fn character(&mut self, ch: char, held: Modifiers) -> Result<bool> {
        if let Some(mut connection) = self.connection(KEYBOARD) {
            return connection.character(ch, held);
        }
        let (key, is_sure) = self
            .characters
            .find(ch, || self.portal.get()?.active_layout());
        if let (Some(key), true) = (key, is_sure) {
            return self.keys(&press(key, held)).map(|()| true);
        }
        // The desktop knows better, if the user lets it.
        if let Some(portal) = self.portal.get() {
            if portal.type_it(ch, held)? {
                return Ok(true);
            }
        }
        match key {
            Some(key) => self.keys(&press(key, held)).map(|()| true),
            None => Ok(false),
        }
    }
}
