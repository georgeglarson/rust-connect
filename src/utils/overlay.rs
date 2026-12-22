//! A small picture over everything on the screen
//!
//! Single Responsibility: show pixels at a place on the screen, where
//! nothing can be clicked. By way of `zwlr_layer_shell_v1` where the
//! compositor has it (Plasma, sway, Hyprland), otherwise as a window of X11,
//! which GNOME has for such programs too.

use std::io::{ErrorKind, Result, Write};
use std::os::fd::AsFd;
use std::path::Path;

use super::screens::Screen;
use super::wayland::{self, Connection};
use super::x11;

/// It is gone once this is dropped.
pub(crate) trait Overlay {
    /// Of the screen it is on.
    fn screen_size(&self) -> (i32, i32);

    /// Show a square of `size` with its corner at `x` and `y`, which may be
    /// outside. Each pixel is alpha, red, green and blue, the colours no
    /// brighter than alpha.
    fn show(&mut self, pixels: &[u32], size: u16, x: i32, y: i32) -> Result<()>;

    /// Move what is shown.
    fn place(&mut self, x: i32, y: i32) -> Result<()>;
}

pub(crate) fn on_this_screen() -> Result<Box<dyn Overlay>> {
    if let Some(layer) = wayland::socket().and_then(|socket| Layer::on(&socket).ok()) {
        return Ok(Box::new(layer));
    }
    Ok(Box::new(Window::on(x11::Server::of_this_session()?)?))
}

/// An object of a compositor.
struct Layer {
    connection: Connection,
    shm: u32,
    surface: u32,
    layer: u32,
    screen: (i32, i32),
    /// How large it has been asked to be.
    size: u16,
    /// The picture that is shown.
    buffer: Option<u32>,
}

// Which sides it stays with.
const TOP_LEFT: u32 = 1 | 4;
const ALL_SIDES: u32 = 1 | 2 | 4 | 8;

impl Layer {
    fn on(socket: &Path) -> Result<Self> {
        let mut connection = Connection::to(socket)?;
        let compositor = connection.bind("wl_compositor")?;
        let shm = connection.bind("wl_shm")?;
        let shell = connection.bind("zwlr_layer_shell_v1")?;
        let [surface, region, layer] = [(); 3].map(|()| connection.new_object());
        connection.send(compositor, 0, &[surface])?;
        // An empty one: clicks go to what is below.
        connection.send(compositor, 1, &[region])?;
        connection.send(surface, 5, &[region])?;
        // On the screen that is in use, over everything.
        let mut asked = vec![layer, surface, 0, 3];
        asked.extend(wayland::string("rust-connect"));
        connection.send(shell, 0, &asked)?;
        // Over panels too.
        connection.send(layer, 2, &[(-1i32).cast_unsigned()])?;
        let mut this = Self {
            connection,
            shm,
            surface,
            layer,
            screen: (0, 0),
            size: 0,
            buffer: None,
        };
        // As large as the screen at first, to hear how large that is.
        let (width, height) = this.resize(0, ALL_SIDES)?;
        this.screen = (width.cast_signed(), height.cast_signed());
        if this.screen.0 <= 0 || this.screen.1 <= 0 {
            return Err(ErrorKind::Unsupported.into());
        }
        Ok(this)
    }

    /// Ask for another size, and wait until it may be used.
    fn resize(&mut self, size: u16, sides: u32) -> Result<(u32, u32)> {
        let Self {
            connection,
            surface,
            layer,
            ..
        } = self;
        connection.send(*layer, 0, &[size.into(), size.into()])?;
        connection.send(*layer, 1, &[sides])?;
        connection.send(*surface, 6, &[])?;
        loop {
            let event = connection.next()?;
            if event.object != *layer {
                continue;
            }
            let word = |at: usize| event.body.get(at..).and_then(|rest| rest.first_chunk());
            let (0, Some(serial), Some(width), Some(height)) =
                (event.opcode, word(0), word(4), word(8))
            else {
                return Err(ErrorKind::ConnectionAborted.into());
            };
            connection.send(*layer, 6, &[u32::from_ne_bytes(*serial)])?;
            return Ok((u32::from_ne_bytes(*width), u32::from_ne_bytes(*height)));
        }
    }

    fn margins(&mut self, x: i32, y: i32) -> Result<()> {
        let margins = [y, 0, 0, x].map(i32::cast_unsigned);
        self.connection.send(self.layer, 3, &margins)
    }
}

impl Overlay for Layer {
    fn screen_size(&self) -> (i32, i32) {
        self.screen
    }

    fn show(&mut self, pixels: &[u32], size: u16, x: i32, y: i32) -> Result<()> {
        use rustix::fs::{memfd_create, MemfdFlags};
        self.connection.catch_up()?;
        self.margins(x, y)?;
        if self.size != size {
            self.resize(size, TOP_LEFT)?;
            self.size = size;
        }
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
        let mut file = std::fs::File::from(memfd_create("pointer", MemfdFlags::CLOEXEC)?);
        file.write_all(&bytes)?;
        let length = u32::try_from(bytes.len()).map_err(|_| ErrorKind::InvalidInput)?;
        let side = u32::from(size);
        let [pool, buffer] = [(); 2].map(|()| self.connection.new_object());
        let to = &mut self.connection;
        to.send_with(self.shm, 0, &[pool, length], &[file.as_fd()])?;
        // Format 0: alpha, red, green and blue.
        to.send(pool, 0, &[buffer, 0, side, side, side * 4, 0])?;
        to.send(pool, 1, &[])?;
        to.send(self.surface, 1, &[buffer, 0, 0])?;
        to.send(self.surface, 2, &[0, 0, side, side])?;
        to.send(self.surface, 6, &[])?;
        // The compositor holds its pixels until it is told.
        match self.buffer.replace(buffer) {
            Some(before) => to.send(before, 0, &[]),
            None => Ok(()),
        }
    }

    fn place(&mut self, x: i32, y: i32) -> Result<()> {
        self.connection.catch_up()?;
        self.margins(x, y)?;
        self.connection.send(self.surface, 6, &[])
    }
}

struct Window {
    server: x11::Server,
    screen: Screen,
    window: Option<(u16, x11::Window)>,
}

impl Window {
    fn on(mut server: x11::Server) -> Result<Self> {
        let screen = server.monitors()?[0];
        Ok(Self {
            server,
            screen,
            window: None,
        })
    }
}

impl Overlay for Window {
    fn screen_size(&self) -> (i32, i32) {
        (self.screen.width, self.screen.height)
    }

    fn show(&mut self, pixels: &[u32], size: u16, x: i32, y: i32) -> Result<()> {
        let window = match self.window.take().filter(|(of, _)| *of == size) {
            Some((_, window)) => window,
            None => self.server.window(size)?,
        };
        let (x, y) = (self.screen.x + x, self.screen.y + y);
        self.server.show(&window, pixels, x, y)?;
        self.server.settle()?;
        self.window = Some((size, window));
        Ok(())
    }

    fn place(&mut self, x: i32, y: i32) -> Result<()> {
        let (_, window) = self.window.as_ref().ok_or(ErrorKind::NotFound)?;
        let (x, y) = (self.screen.x + x, self.screen.y + y);
        self.server.place(window, x, y)?;
        self.server.settle()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_compositor_keeps_one_picture() {
        const SERVES: [&str; 3] = ["wl_compositor", "wl_shm", "zwlr_layer_shell_v1"];
        let makes = |of: &str, opcode| match (of, opcode) {
            ("wl_compositor", 0) => Some((0, "surface")),
            ("wl_compositor", 1) => Some((0, "region")),
            ("zwlr_layer_shell_v1", 0) => Some((0, "layer")),
            ("wl_shm", 0) => Some((0, "pool")),
            ("pool", 0) => Some((0, "buffer")),
            _ => None,
        };
        let compositor = wayland::fake::compositor(&SERVES, makes, usize::MAX, "");
        let mut layer = Layer::on(&compositor.path).unwrap();
        assert_eq!(layer.screen_size(), (800, 600));
        for _ in 0..3 {
            layer.show(&[u32::MAX; 64], 8, 10, 10).unwrap();
        }
        layer.place(1, 1).unwrap();
        drop(layer);
        let wait = std::time::Duration::from_secs(10);
        let (mut shown, mut let_go) = (0, 0);
        while (shown, let_go) != (3, 2) {
            let asked = compositor.asked.recv_timeout(wait).unwrap();
            match (asked.of.as_str(), asked.opcode) {
                ("surface", 1) => shown += 1,
                ("buffer", 0) => let_go += 1,
                _ => {}
            }
            assert!(let_go < shown.max(1), "not the one that is shown");
        }
    }

    #[test]
    fn a_window_of_x11_is_placed_on_the_main_screen() {
        let Some(xvfb) = x11::tests::Xvfb::start("300x200x24") else {
            eprintln!("skipped: no Xvfb");
            return;
        };
        let mut window = Window::on(x11::Server::to(&xvfb.1, &[]).unwrap()).unwrap();
        assert_eq!(window.screen_size(), (300, 200));
        assert!(window.place(0, 0).is_err(), "nothing to place");
        window.show(&[u32::MAX; 64], 8, 10, 10).unwrap();
        window.place(290, 190).unwrap();
        window.show(&[u32::MAX; 256], 16, 10, 10).unwrap();
    }
}
