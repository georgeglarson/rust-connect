//! The screens of this computer
//!
//! Single Responsibility: where each screen is and how large, in the units
//! that windows and the pointer are placed in.

use std::io::{Error, ErrorKind, Result};
use std::path::Path;

use crate::utils::wayland::{self, Connection};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Screen {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Screen {
    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.height)
    }

    /// What holds all of `screens`.
    pub fn around(screens: &[Self]) -> Option<Self> {
        let x = screens.iter().map(|s| s.x).min()?;
        let y = screens.iter().map(|s| s.y).min()?;
        let right = screens.iter().map(Self::right).max()?;
        let bottom = screens.iter().map(Self::bottom).max()?;
        Some(Self {
            x,
            y,
            width: right.saturating_sub(x),
            height: bottom.saturating_sub(y),
        })
    }
}

/// Those of the desktop this program runs in. It may wait for the desktop.
pub(crate) fn of_this_computer() -> Result<Vec<Screen>> {
    match wayland::socket() {
        Some(socket) => of_wayland(&socket),
        None => Ok(vec![crate::utils::x11::screen()?]),
    }
}

fn of_wayland(socket: &Path) -> Result<Vec<Screen>> {
    let mut connection = Connection::to(socket)?;
    let outputs = connection.bind_all("wl_output")?;
    let manager = connection.bind("zxdg_output_manager_v1")?;
    let mut screens = Vec::new();
    for output in outputs {
        let described = connection.new_object();
        connection.send(manager, 1, &[described, output])?;
        screens.push((described, Screen::default()));
    }
    let done = connection.new_object();
    connection.send(wayland::DISPLAY, 0, &[done])?;
    loop {
        let event = connection.next()?;
        if event.object == done {
            break;
        }
        let Some((_, screen)) = screens.iter_mut().find(|(id, _)| *id == event.object) else {
            continue;
        };
        match event.opcode {
            0 => (screen.x, screen.y) = pair(&event.body)?,
            1 => (screen.width, screen.height) = pair(&event.body)?,
            _ => {}
        }
    }
    let screens = screens.into_iter().map(|(_, screen)| screen);
    // One that is turned off has no size.
    Ok(screens.filter(|s| s.width > 0 && s.height > 0).collect())
}

fn pair(body: &[u8]) -> Result<(i32, i32)> {
    let (first, rest) = body.split_first_chunk().ok_or_else(short)?;
    let (second, _) = rest.split_first_chunk().ok_or_else(short)?;
    Ok((i32::from_ne_bytes(*first), i32::from_ne_bytes(*second)))
}

fn short() -> Error {
    ErrorKind::InvalidData.into()
}
