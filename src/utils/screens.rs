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
    /// How large it is in pixels.
    pub pixels: (i32, i32),
}

impl Screen {
    /// One where a unit is a pixel.
    pub fn plain(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            pixels: (width, height),
        }
    }

    /// How many pixels a unit is.
    pub fn scale(&self) -> f64 {
        // Of a screen on its side the two are the other way round.
        let (long, pixels) = (
            self.width.max(self.height),
            self.pixels.0.max(self.pixels.1),
        );
        if long > 0 && pixels > 0 {
            f64::from(pixels) / f64::from(long)
        } else {
            1.0
        }
    }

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
        let (width, height) = (right.saturating_sub(x), bottom.saturating_sub(y));
        Some(Self::plain(x, y, width, height))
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
        screens.push((output, described, Screen::default()));
    }
    let done = connection.new_object();
    connection.send(wayland::DISPLAY, 0, &[done])?;
    loop {
        let event = connection.next()?;
        if event.object == done {
            break;
        }
        let about = event.object;
        let of = |(output, described, _): &&mut _| [*output, *described].contains(&about);
        let Some((output, _, screen)) = screens.iter_mut().find(of) else {
            continue;
        };
        match (about == *output, event.opcode) {
            (false, 0) => (screen.x, screen.y) = pair(&event.body)?,
            (false, 1) => (screen.width, screen.height) = pair(&event.body)?,
            // A mode, after its flags. The one that is in use has the first.
            (true, 1) if event.body.first().is_some_and(|flags| flags & 1 == 1) => {
                screen.pixels = pair(event.body.get(4..).unwrap_or_default())?;
            }
            _ => {}
        }
    }
    let screens = screens.into_iter().map(|(.., screen)| screen);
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_compositor_is_asked_for_its_screens() {
        let serves = &["wl_output", "zxdg_output_manager_v1"];
        let compositor = wayland::fake::compositor(serves, |_, _| None, 9, "");
        let screens = of_wayland(&compositor.path).unwrap();
        let expected = Screen {
            x: -1280,
            y: 10,
            width: 1280,
            height: 720,
            pixels: (1080, 1920),
        };
        assert_eq!(screens, [expected]);
        assert_eq!(screens[0].scale(), 1.5);
        assert_eq!(Screen::plain(0, 0, 5, 4).scale(), 1.0);
        assert_eq!(Screen::default().scale(), 1.0);
    }

    #[test]
    fn what_holds_all_screens() {
        let screens = [Screen::plain(-10, 5, 10, 10), Screen::plain(0, 0, 20, 10)];
        let around = Screen::around(&screens);
        assert_eq!(around, Some(Screen::plain(-10, 0, 30, 15)));
        assert_eq!(Screen::around(&[]), None);
    }
}
