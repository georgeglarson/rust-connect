//! The pointer on the slides
//!
//! Single Responsibility: where the pointer of a presenter is on the screen,
//! what it looks like, and when it goes.

use std::io::Result;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use tracing::info;

use crate::utils::overlay::Overlay;

/// The phone says nothing when it stops pointing without saying so. KDE
/// waits as long.
const GONE_AFTER: Duration = Duration::from_millis(500);

/// More than this many are not waited for.
const WAITING: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    RedDot,
    Electric,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Told {
    /// By parts of the width and the height of the phone's screen.
    Move {
        device_id: String,
        look: Look,
        dx: f64,
        dy: f64,
    },
    Stop {
        device_id: String,
    },
}

pub(super) type Open = dyn Fn() -> Result<Box<dyn Overlay>> + Send;

/// What moves where there is no way to draw over the screen.
type Instead = dyn Fn(f64, f64) + Send;

pub(super) struct Pointer(mpsc::SyncSender<Told>);

impl Pointer {
    pub fn new(open: Box<Open>, instead: Box<Instead>) -> Result<Self> {
        let (tell, told) = mpsc::sync_channel(WAITING);
        std::thread::Builder::new()
            .name("presenter".to_string())
            .spawn(move || run(&told, &*open, &*instead))?;
        Ok(Self(tell))
    }

    pub fn tell(&self, told: Told) {
        // One movement more or less, when there are that many.
        let _ = self.0.try_send(told);
    }
}

/// One that is on the screen.
struct Shown {
    device_id: String,
    look: Look,
    /// Without one the mouse moves in its place.
    overlay: Option<Box<dyn Overlay>>,
    x: f64,
    y: f64,
}

fn run(told: &mpsc::Receiver<Told>, open: &Open, instead: &Instead) {
    let mut shown: Option<Shown> = None;
    loop {
        let next = match &shown {
            Some(_) => told.recv_timeout(GONE_AFTER),
            None => told.recv().map_err(RecvTimeoutError::from),
        };
        match next {
            Ok(Told::Move {
                device_id,
                look,
                dx,
                dy,
            }) => {
                let same = shown
                    .take()
                    .filter(|s| s.device_id == device_id && s.look == look);
                let mut now = same.unwrap_or_else(|| Shown::new(device_id, look, open));
                now.moves(dx, dy, instead);
                shown = Some(now);
            }
            Ok(Told::Stop { device_id }) => {
                shown = shown.filter(|s| s.device_id != device_id);
            }
            Err(RecvTimeoutError::Timeout) => shown = None,
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

impl Shown {
    /// In the middle.
    fn new(device_id: String, look: Look, open: &Open) -> Self {
        let mut this = Self {
            device_id,
            look,
            overlay: None,
            x: 0.5,
            y: 0.5,
        };
        this.overlay = open()
            .and_then(|mut overlay| {
                this.draw(&mut *overlay)?;
                Ok(overlay)
            })
            .inspect_err(|e| {
                info!(
                    error = %e,
                    event = "presenter_pointer_unavailable",
                    "Cannot draw over the screen here; the mouse moves instead"
                );
            })
            .ok();
        this
    }

    fn size(&self, screen: (i32, i32)) -> u16 {
        let part = match self.look {
            Look::RedDot => 150,
            Look::Electric => 20,
        };
        u16::try_from(screen.0 / part)
            .unwrap_or(u16::MAX)
            .clamp(12, 400)
    }

    /// Where its corner is.
    fn corner(&self, screen: (i32, i32)) -> (i32, i32) {
        let half = f64::from(self.size(screen)) / 2.0;
        let at = |part: f64, size: i32| (part * f64::from(size) - half).round() as i32;
        (at(self.x, screen.0), at(self.y, screen.1))
    }

    fn draw(&self, overlay: &mut dyn Overlay) -> Result<()> {
        let screen = overlay.screen_size();
        let size = self.size(screen);
        let (x, y) = self.corner(screen);
        let pixels = match self.look {
            Look::RedDot => red_dot(size),
            Look::Electric => electric(size),
        };
        overlay.show(&pixels, size, x, y)
    }

    fn moves(&mut self, dx: f64, dy: f64, instead: &Instead) {
        let Some(mut overlay) = self.overlay.take() else {
            instead(dx, dy);
            return;
        };
        let screen = overlay.screen_size();
        // The phone counts both by the same length.
        let ratio = f64::from(screen.0) / f64::from(screen.1);
        self.x = (self.x + dx).clamp(0.0, 1.0);
        self.y = (self.y + dy * ratio).clamp(0.0, 1.0);
        let (x, y) = self.corner(screen);
        let done = match self.look {
            Look::RedDot => overlay.place(x, y),
            // It flickers as it moves.
            Look::Electric => self.draw(&mut *overlay),
        };
        // A screen that was unplugged: the next gesture looks again.
        if done.is_ok() {
            self.overlay = Some(overlay);
        }
    }
}

/// How far each pixel is from the middle: 0 there and 1 at the edge.
fn distances(size: u16) -> impl Iterator<Item = (f64, f64, f64)> {
    let half = f64::from(size) / 2.0;
    let at = move |i: u16| (f64::from(i) + 0.5 - half) / half;
    (0..size).flat_map(move |y| (0..size).map(move |x| (at(x), at(y), at(x).hypot(at(y)))))
}

fn colour(alpha: f64, rgb: [f64; 3]) -> u32 {
    let alpha = alpha.clamp(0.0, 1.0);
    let part = |part: f64| (part.clamp(0.0, 1.0) * alpha * 255.0).round() as u32;
    let [red, green, blue] = rgb.map(part);
    part(1.0) << 24 | red << 16 | green << 8 | blue
}

/// With a white border.
fn red_dot(size: u16) -> Vec<u32> {
    let half = f64::from(size) / 2.0;
    let border = 1.0 / half;
    let pixels = distances(size).map(|(_, _, distance)| {
        // The last pixel only partly, for a round edge.
        let alpha = 0.8 * ((1.0 - distance) * half).clamp(0.0, 1.0);
        let white = ((distance - (1.0 - 2.0 * border)) * half).clamp(0.0, 1.0);
        colour(alpha, [1.0, white, white])
    });
    pixels.collect()
}

/// A blue glow with sparks, others each time.
fn electric(size: u16) -> Vec<u32> {
    use std::f64::consts::TAU;
    let sparks: [f64; 5] = std::array::from_fn(|_| rand::random::<f64>() * TAU);
    let pixels = distances(size).map(|(x, y, distance)| {
        if distance >= 1.0 {
            return 0;
        }
        let glow = (1.0 - distance).powi(2);
        let angle = y.atan2(x).rem_euclid(TAU);
        // They bend on the way out.
        let bend = (distance * 9.0).sin() * 0.25;
        let spark = sparks.iter().map(|spark| {
            let off = (angle - spark - bend).rem_euclid(TAU);
            let off = off.min(TAU - off) * distance;
            (1.0 - off * 25.0).max(0.0) * (1.0 - distance)
        });
        let spark = spark.fold(0.0, f64::max);
        let light = 0.6 * glow + spark;
        colour(glow + spark, [light, light, 1.0])
    });
    pixels.collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone, PartialEq)]
    enum Seen {
        Shown(u16, i32, i32),
        Placed(i32, i32),
        Gone,
        Mouse(f64, f64),
    }

    struct Screen(mpsc::Sender<Seen>);

    impl Overlay for Screen {
        fn screen_size(&self) -> (i32, i32) {
            (1500, 750)
        }

        fn show(&mut self, pixels: &[u32], size: u16, x: i32, y: i32) -> Result<()> {
            assert_eq!(pixels.len(), usize::from(size) * usize::from(size));
            self.0.send(Seen::Shown(size, x, y)).unwrap();
            Ok(())
        }

        fn place(&mut self, x: i32, y: i32) -> Result<()> {
            self.0.send(Seen::Placed(x, y)).unwrap();
            Ok(())
        }
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            let _ = self.0.send(Seen::Gone);
        }
    }

    fn pointer(has_screen: bool) -> (Pointer, mpsc::Receiver<Seen>) {
        let (tell, seen) = mpsc::channel();
        let mouse = Arc::new(Mutex::new(tell.clone()));
        let open = move || {
            let screen = Screen(tell.clone());
            if !has_screen {
                std::mem::forget(screen);
                return Err(std::io::ErrorKind::Unsupported.into());
            }
            Ok(Box::new(screen) as Box<dyn Overlay>)
        };
        let instead = move |dx, dy| mouse.lock().unwrap().send(Seen::Mouse(dx, dy)).unwrap();
        let pointer = Pointer::new(Box::new(open), Box::new(instead));
        (pointer.unwrap(), seen)
    }

    fn moves(device_id: &str, look: Look, dx: f64, dy: f64) -> Told {
        Told::Move {
            device_id: device_id.to_string(),
            look,
            dx,
            dy,
        }
    }

    #[test]
    fn it_starts_in_the_middle_and_stays_on_the_screen() {
        let (pointer, seen) = pointer(true);
        let next = || seen.recv_timeout(Duration::from_secs(5)).unwrap();
        pointer.tell(moves("a", Look::RedDot, 0.1, 0.1));
        assert_eq!(next(), Seen::Shown(12, 744, 369));
        // As far down as to the side.
        assert_eq!(next(), Seen::Placed(894, 519));
        pointer.tell(moves("a", Look::RedDot, 9.0, -9.0));
        assert_eq!(next(), Seen::Placed(1494, -6));
        pointer.tell(Told::Stop {
            device_id: "b".to_string(),
        });
        pointer.tell(Told::Stop {
            device_id: "a".to_string(),
        });
        assert_eq!(next(), Seen::Gone);

        // Another device, or another look, is another pointer.
        pointer.tell(moves("a", Look::RedDot, 0.0, 0.0));
        pointer.tell(moves("b", Look::RedDot, 0.0, 0.0));
        pointer.tell(moves("b", Look::Electric, 0.0, 0.0));
        let all: Vec<_> = std::iter::repeat_with(next).take(8).collect();
        let (dot, still) = (Seen::Shown(12, 744, 369), Seen::Placed(744, 369));
        let glow = Seen::Shown(75, 713, 338);
        let gone = Seen::Gone;
        let one = [dot, still, gone.clone()];
        assert_eq!(all, [&one[..], &one, &[glow.clone(), glow]].concat());
        // Nobody says anything any more.
        assert_eq!(next(), gone);
    }

    #[test]
    fn the_mouse_moves_where_nothing_can_be_drawn() {
        let (pointer, seen) = pointer(false);
        pointer.tell(moves("a", Look::RedDot, 0.1, 0.2));
        let next = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next, Seen::Mouse(0.1, 0.2));
    }

    #[test]
    fn they_are_round_and_no_colour_is_brighter_than_it_may_be() {
        for pixels in [red_dot(21), electric(21)] {
            assert_eq!(pixels[0], 0, "a corner");
            assert!(pixels[10 * 21 + 10] >> 24 > 200, "the middle");
            for pixel in pixels {
                let [alpha, colours @ ..] = pixel.to_be_bytes();
                assert!(colours.iter().all(|c| *c <= alpha), "{pixel:x}");
            }
        }
        let dot = red_dot(21);
        assert_eq!(dot[10 * 21 + 10] & 0xffff, 0, "red");
        let edge = dot[10 * 21].to_be_bytes();
        assert_eq!(edge[1], edge[3], "white");
    }
}
