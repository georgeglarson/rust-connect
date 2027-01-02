#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use super::*;
use std::collections::HashMap;
use std::time::Instant;

use evdev::raw_stream::RawDevice;
use evdev::{uinput::VirtualDevice, EventType};
use xkbcommon::xkb;
use zbus::wire::{OwnedObjectPath, OwnedVariant, Variant};

use super::characters::{Characters, Place};
use super::compositor::Compositor;
use super::kernel::Kernel;
use super::layout::Layout;
use crate::plugins::desktop_popup::fake as fake_bus;
use crate::utils::wayland::fake;

fn typed(text: &str) -> Vec<InputAction> {
    let mods = Modifiers::default();
    text.chars()
        .map(|ch| InputAction::Type { ch, mods })
        .collect()
}

/// The only reader of a device, so that what it does never reaches the
/// desktop of whoever runs the tests.
fn grabbed(device: &mut VirtualDevice) -> RawDevice {
    use std::os::unix::fs::OpenOptionsExt;
    let mut nodes = device.enumerate_dev_nodes_blocking().unwrap();
    let node = nodes.next().expect("a device node").unwrap();
    // udev grants access to the new node a moment after it appears.
    let start = Instant::now();
    let mut reader = loop {
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&node)
            .and_then(RawDevice::try_from);
        match opened {
            Ok(r) => break r,
            Err(e) => assert!(start.elapsed() < Duration::from_secs(5), "{node:?}: {e}"),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    reader.grab().expect("grab, or the keys reach the desktop");
    reader
}

/// A stopped input thread is always reported as that; input it will
/// never play out does not add up to a full queue.
#[test]
fn test_a_stopped_thread_is_never_reported_as_a_full_queue() {
    let (queue, jobs) = std::sync::mpsc::channel();
    drop(jobs);
    let writer = InputWriter {
        queue,
        waiting_us: Arc::new(AtomicU64::new(0)),
    };
    let step = InputAction::Move { dx: 1, dy: 0 };
    for _ in 0..3 {
        let half = vec![step; 6000];
        assert_eq!(writer.send(half, MAX_WAIT), Queued::Stopped);
    }
}

/// Pointer input has a limit too, so a flood cannot grow the queue
/// without end; a button release is taken even then.
#[test]
fn test_a_pointer_flood_is_refused_but_a_release_is_not() {
    let (input, seen, _go) = DesktopInput::recording();
    let writer = input.writer.get().unwrap();
    let step = InputAction::Move { dx: 1, dy: 0 };
    let most = (MAX_WAIT.as_micros() / POINTER_GAP.as_micros()) as usize;
    assert_eq!(writer.send(vec![step; most], MAX_WAIT), Queued::Yes);
    assert_eq!(seen.recv().unwrap(), Step::Did(step));
    assert_eq!(seen.recv().unwrap(), Step::Paused(POINTER_GAP));
    assert_eq!(writer.send(vec![step], MAX_WAIT), Queued::Yes);
    assert_eq!(writer.send(vec![step], MAX_WAIT), Queued::Full(MAX_WAIT));
    let release = InputAction::ButtonUp(KeyCode::BTN_LEFT);
    assert_eq!(writer.send(vec![release], MAX_WAIT), Queued::Yes);
}

/// A sentence sent in one packet arrives whole on a real uinput device
/// whose reader stalls for 60 ms at a time, longer than a slow frame.
/// The device is grabbed before anything is typed, so no key reaches
/// the desktop.
#[test]
#[ignore = "Requires read access to /dev/uinput and /dev/input"]
fn test_a_long_sentence_survives_a_slow_reader() {
    let mut kernel = Kernel::open(Characters::of(Place::Unknown), Arc::default()).expect("uinput");
    let mut reader = grabbed(kernel.device());

    let on_device = reader.supported_keys().expect("keys");
    for key in kernel::registered_keys() {
        assert!(on_device.contains(key), "{key:?} is not on the device");
    }

    let text = "Can You Send Me The Link Before 5:00 PM? ".repeat(4);
    let keys = text.chars().map(|ch| Layout::us().key(ch).unwrap().code);
    let want: Vec<KeyCode> = keys.collect();
    // Held to the end: dropping it removes the device, unread keys and all.
    let writer = InputWriter::spawn(Box::new(kernel)).unwrap();
    assert_eq!(writer.send(typed(&text), MAX_WAIT), Queued::Yes);

    let mut got = Vec::new();
    let mut dropped = 0;
    let mut last = Instant::now();
    while got.len() < want.len() && last.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(60));
        // Everything waiting, as a desktop does; one read is 32 events.
        while let Ok(events) = reader.fetch_events() {
            for e in events {
                last = Instant::now();
                if e.event_type() == EventType::SYNCHRONIZATION && e.code() == 3 {
                    dropped += 1;
                }
                if e.event_type() == EventType::KEY
                    && e.value() == 1
                    && e.code() != KeyCode::KEY_LEFTSHIFT.0
                {
                    got.push(KeyCode(e.code()));
                }
            }
        }
    }
    assert_eq!(
        (got.len(), dropped),
        (want.len(), 0),
        "keys arrived, overflows"
    );
    assert_eq!(got, want);
}

/// Where a place on the screen goes to: a device of its own.
#[test]
#[ignore = "Requires read access to /dev/uinput and /dev/input"]
fn test_a_place_on_the_screen_reaches_the_kernel() {
    let mut kernel = Kernel::open(Characters::of(Place::Unknown), Arc::default()).expect("uinput");
    // Games would list it.
    let device = kernel.tablet().get_syspath().expect("its folder");
    let parts = std::fs::read_dir(device).unwrap().flatten();
    let is_joystick =
        |part: std::fs::DirEntry| part.file_name().to_string_lossy().starts_with("js");
    assert!(!parts.into_iter().any(is_joystick), "is a joystick");
    let mut reader = grabbed(kernel.tablet());
    carry_out(&mut kernel, InputAction::MoveTo { x: 1000, y: 70 }).unwrap();
    let start = Instant::now();
    let mut seen = Vec::new();
    while seen.len() < 2 && start.elapsed() < Duration::from_secs(2) {
        let events = reader.fetch_events().into_iter().flatten();
        let places = events.filter(|e| e.event_type() == EventType::ABSOLUTE);
        seen.extend(places.map(|e| (e.code(), e.value())));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(seen, [(0, 1000), (1, 70)]);
}

const VIRTUAL: [&str; 3] = [
    "wl_seat",
    "zwp_virtual_keyboard_manager_v1",
    "zwlr_virtual_pointer_manager_v1",
];

fn makes(of: &str, opcode: u16) -> Option<(usize, &'static str)> {
    match (of, opcode) {
        ("zwp_virtual_keyboard_manager_v1", 0) => Some((1, "keyboard")),
        ("zwlr_virtual_pointer_manager_v1", 0) => Some((1, "pointer")),
        _ => None,
    }
}

/// What a program there reads, and what the mouse did.
fn read_by_a_program(compositor: fake::Compositor) -> (String, Vec<(u16, Vec<i32>)>) {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let mut state: Option<xkb::State> = None;
    let (mut text, mut mouse) = (String::new(), Vec::new());
    while let Ok(asked) = compositor.asked.recv_timeout(Duration::from_millis(200)) {
        let arguments = asked.arguments;
        match (asked.of.as_str(), asked.opcode) {
            ("keyboard", 0) => {
                use std::os::unix::fs::FileExt;
                let mut keymap = vec![0; arguments[1] as usize];
                let file = std::fs::File::from(asked.file.unwrap());
                file.read_exact_at(&mut keymap, 0).unwrap();
                assert_eq!(keymap.pop(), Some(0));
                let keymap = xkb::Keymap::new_from_string(
                    &context,
                    String::from_utf8(keymap).unwrap(),
                    xkb::KEYMAP_FORMAT_TEXT_V1,
                    xkb::KEYMAP_COMPILE_NO_FLAGS,
                );
                state = Some(xkb::State::new(&keymap.unwrap()));
            }
            ("keyboard", 1) if arguments[2] == 1 => {
                let state = state.as_ref().expect("a keymap before the keys");
                let key = (arguments[1] + 8).into();
                let held = |what: &str, name| {
                    let held = state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
                    if held {
                        what.to_string()
                    } else {
                        String::new()
                    }
                };
                let sym = state.key_get_one_sym(key);
                if !xkb::keysym_get_name(sym).ends_with("_L") {
                    text.push_str(&held("ctrl+", xkb::MOD_NAME_CTRL));
                    text.push_str(&held("alt+", xkb::MOD_NAME_ALT));
                    text.push_str(&held("super+", xkb::MOD_NAME_LOGO));
                    text.extend(char::from_u32(xkb::keysym_to_utf32(sym)));
                }
            }
            ("keyboard", 2) => {
                let state = state.as_mut().unwrap();
                state.update_mask(arguments[0], arguments[1], arguments[2], 0, 0, arguments[3]);
            }
            ("pointer", opcode) => {
                // Without the time, which the first three and the wheel have.
                let from = usize::from([0, 1, 2, 7].contains(&opcode));
                let rest = arguments[from..].iter().map(|word| word.cast_signed());
                mouse.push((opcode, rest.collect()));
            }
            _ => {}
        }
    }
    (text, mouse)
}

#[test]
fn a_compositor_gets_every_character_and_shortcut() {
    let compositor = fake::compositor(&VIRTUAL, makes, usize::MAX, "");
    let mut way = Compositor::open(compositor.path.clone()).unwrap();
    let text = "Hi, \u{e9}t\u{e9}! \u{43f}\u{440}\u{438}\u{432}\u{435}\u{442} \u{1f389}\tOkay?";
    for action in typed(text) {
        assert!(carry_out(&mut way, action).unwrap());
    }
    let mods = Modifiers {
        ctrl: true,
        super_key: true,
        shift: true,
        alt: false,
    };
    carry_out(&mut way, InputAction::Type { ch: 'c', mods }).unwrap();
    // Not a shortcut: the phone says only how it made the character.
    let mods = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    carry_out(&mut way, InputAction::Type { ch: '1', mods }).unwrap();
    assert!(!carry_out(&mut way, typed("\u{7}")[0]).unwrap());
    let (read, mouse) = read_by_a_program(compositor);
    assert_eq!(read, format!("{text}ctrl+super+C1"));
    assert_eq!(mouse, []);
}

#[test]
fn a_compositor_gets_the_mouse() {
    let compositor = fake::compositor(&VIRTUAL, makes, usize::MAX, "");
    let mut way = Compositor::open(compositor.path.clone()).unwrap();
    let (left, right) = (KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT);
    let start = Instant::now();
    for action in [
        InputAction::Move { dx: 3, dy: -2 },
        InputAction::MoveTo { x: 70000, y: 5 },
        InputAction::ButtonDown(right),
        InputAction::ButtonUp(right),
        InputAction::DoubleClick(left),
        InputAction::Wheel {
            horizontal: false,
            clicks: 1,
        },
        InputAction::Wheel {
            horizontal: true,
            clicks: 1,
        },
    ] {
        carry_out(&mut way, action).unwrap();
    }
    assert!(start.elapsed() >= BETWEEN_CLICKS);
    let button = |key: KeyCode, pressed| (2, vec![i32::from(key.0), pressed]);
    let frame = (4, vec![]);
    let mut want = vec![(0, vec![3 * 256, -2 * 256]), frame.clone()];
    want.extend([(1, vec![65535, 5, 65535, 65535]), frame.clone()]);
    for (key, pressed) in [
        (right, 1),
        (right, 0),
        (left, 1),
        (left, 0),
        (left, 1),
        (left, 0),
    ] {
        want.extend([button(key, pressed), frame.clone()]);
    }
    // Up is less, right is more.
    want.extend([(5, vec![0]), (7, vec![0, -15 * 256, -1]), frame.clone()]);
    want.extend([(5, vec![0]), (7, vec![1, 15 * 256, 1]), frame]);
    assert_eq!(read_by_a_program(compositor).1, want);
}

/// It was started again: the next key is on its new keyboard.
#[test]
fn a_compositor_that_comes_back_gets_the_input() {
    // Two devices, the keymap, and one key down and up.
    let compositor = fake::compositor(&VIRTUAL, makes, 5, "");
    let mut way = Compositor::open(compositor.path.clone()).unwrap();
    for action in typed("ab") {
        carry_out(&mut way, action).unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(read_by_a_program(compositor).0, "ab");
}

#[test]
fn a_compositor_without_such_devices_is_left_alone() {
    let compositor = fake::compositor(&VIRTUAL[..2], makes, usize::MAX, "");
    assert!(Compositor::open(compositor.path.clone()).is_err());
}

/// What was left out, and what failed, is said once and not again for each.
#[test]
fn what_cannot_be_done_is_said_once() {
    struct Broken(Arc<std::sync::atomic::AtomicBool>);
    impl Desktop for Broken {
        fn keys(&mut self, _: &[(KeyCode, bool)]) -> Result<()> {
            if self.0.load(Ordering::SeqCst) {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            Ok(())
        }
        fn wheel(&mut self, _: bool, _: i32) -> Result<()> {
            Ok(())
        }
        fn move_by(&mut self, _: i32, _: i32) -> Result<()> {
            Ok(())
        }
        fn move_to(&mut self, _: i32, _: i32) -> Result<()> {
            Ok(())
        }
        fn character(&mut self, ch: char, _: Modifiers) -> Result<bool> {
            Ok(ch.is_ascii())
        }
    }
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut carrier = Carrier {
        desktop: Box::new(Broken(broken.clone())),
        fails: false,
        left_out: false,
    };
    let click = InputAction::Click(KeyCode::BTN_LEFT);
    carrier.carry_out(click);
    assert!(carrier.fails);
    broken.store(false, Ordering::SeqCst);
    carrier.carry_out(click);
    assert!(!carrier.fails);
    for (ch, left_out) in [('\u{e9}', true), ('a', false)] {
        carrier.carry_out(typed(&ch.to_string())[0]);
        assert_eq!(carrier.left_out, left_out);
    }
}

fn german() -> &'static str {
    layouts("de")
}

fn layouts(names: &str) -> &'static str {
    let keymap = xkb::Keymap::new_from_names(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        "evdev",
        "pc105",
        names,
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    );
    let keymap = keymap.unwrap().get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    format!("{keymap}\0").leak()
}

/// What comes from the kernel goes through the layout that is set.
#[test]
fn the_keys_of_a_wayland_desktop_are_known() {
    let compositor = fake::compositor(&VIRTUAL[..1], |_, _| None, usize::MAX, german());
    let mut characters = Characters::of(Place::Wayland(compositor.path.clone()));
    for _ in 0..2 {
        let (key, is_sure) = characters.find('z', || None);
        assert_eq!((key.unwrap().code, is_sure), (KeyCode::KEY_Y, true));
    }
    assert_eq!(characters.find('\u{436}', || None), (None, false));
    // Asked once for all that is typed in one go.
    assert_eq!(compositor.asked.try_iter().count(), 1);
    let mut unknown = Characters::of(Place::Unknown);
    // A guess: the desktop itself is asked first, where it can be.
    let (key, is_sure) = unknown.find('z', || None);
    assert_eq!((key.unwrap().code, is_sure), (KeyCode::KEY_Z, false));
    assert_eq!(unknown.find('\u{fc}', || None), (None, false));
}

/// GNOME puts a layout for its menus behind those of the user, so there are
/// always two. Not being sure means a question on the screen.
#[test]
fn what_several_layouts_agree_on_is_sure() {
    let find = |names: &str, gnome: Option<&str>, ch: char| {
        let compositor = fake::compositor(&VIRTUAL[..1], |_, _| None, usize::MAX, layouts(names));
        let mut characters = Characters::of(Place::Wayland(compositor.path.clone()));
        if let Some(sources) = gnome {
            let sources = sources.to_string();
            characters = characters.on_gnome(move || Some(sources.clone()));
        }
        let (key, is_sure) = characters.find(ch, || None);
        (key.unwrap().code, is_sure)
    };
    // An American.
    assert_eq!(find("us,us", None, 'z'), (KeyCode::KEY_Z, true));
    // Both have it there.
    assert_eq!(find("de,us", None, 'a'), (KeyCode::KEY_A, true));
    assert_eq!(find("de,us", None, 'z'), (KeyCode::KEY_Y, false));
    // A German, with GNOME's own behind it.
    let one = "[('xkb', 'de')]";
    assert_eq!(find("de,us", Some(one), 'z'), (KeyCode::KEY_Y, true));
    let two = "[('xkb', 'de'), ('xkb', 'us')]";
    assert_eq!(find("de,us,us", Some(two), 'z'), (KeyCode::KEY_Y, false));
    // None chosen: those of the system, which may be several.
    for unknown in ["", "@a(ss) []"] {
        assert_eq!(find("de,us", Some(unknown), 'z'), (KeyCode::KEY_Y, false));
    }
}

fn nobody() -> Characters {
    Characters::of(Place::Unknown)
}

struct Xvfb(std::process::Child);

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// On X11 a character without a key gets one. Passes without these programs.
#[test]
fn every_character_gets_a_key_on_x11() {
    use std::process::{Command, Stdio};
    let path = std::env::var_os("PATH").unwrap_or_default();
    let is_there = |name: &str| std::env::split_paths(&path).any(|dir| dir.join(name).is_file());
    if !["Xvfb", "xkbcomp", "xmodmap", "setxkbmap"]
        .into_iter()
        .all(is_there)
    {
        eprintln!("skipped: no Xvfb, xkbcomp, xmodmap or setxkbmap");
        return;
    }
    let mut server = Command::new("Xvfb")
        .args(["-displayfd", "1", "-nolisten", "tcp", "-noreset"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut number = String::new();
    let said = server.stdout.take().unwrap();
    let _server = Xvfb(server);
    std::io::BufRead::read_line(&mut std::io::BufReader::new(said), &mut number).unwrap();
    let display = format!(":{}", number.trim());
    let german = ["-display", &display, "de"];
    assert!(Command::new("setxkbmap")
        .args(german)
        .status()
        .unwrap()
        .success());

    let mut characters = Characters::of(Place::X11(display.clone()));
    assert_eq!(
        characters.find('z', || None).0.unwrap().code,
        KeyCode::KEY_Y
    );
    let mut taken = Vec::new();
    for ch in "\u{436}\u{6f22}\u{1f389}".chars() {
        let (key, is_sure) = characters.find(ch, || None);
        let key = key.expect("a key of its own");
        assert!(is_sure && !key.shift && !key.alt_gr);
        assert!(characters::SPARE_KEYS.contains(&key.code));
        assert!(!taken.contains(&key.code));
        taken.push(key.code);
        // It keeps it, also for the next time the layout is read.
        assert_eq!(characters.find(ch, || None).0, Some(key));
    }
    // More than there are: the first gives way.
    for ch in ('\u{4e00}'..).take(characters::SPARE_KEYS.len()) {
        assert!(characters.find(ch, || None).0.is_some());
    }
    assert!(characters.find('\u{436}', || None).0.is_some());

    // Of two layouts the one in use counts.
    let both = ["-display", &display, "us,ru"];
    let set = Command::new("setxkbmap").args(both).status();
    assert!(set.unwrap().success());
    let path = format!("/tmp/.X11-unix/X{}", number.trim());
    let mut server = crate::utils::x11::Server::to(path.as_ref(), &[]).unwrap();
    for (active, ch) in [(0, 'a'), (1, '\u{444}')] {
        server.set_active_layout(active);
        let mut characters = Characters::of(Place::X11(display.clone()));
        let (key, is_sure) = characters.find(ch, || None);
        assert_eq!((key.unwrap().code, is_sure), (KeyCode::KEY_A, true), "{ch}");
    }
    // What only the other one has gets a key of its own.
    let mut characters = Characters::of(Place::X11(display.clone()));
    let (key, is_sure) = characters.find('a', || None);
    assert!(is_sure);
    assert_ne!(key.unwrap().code, KeyCode::KEY_A);
}

/// Asks nobody, and says what was allowed and done.
#[derive(Clone, Default)]
struct RemoteDesktop {
    seen: Arc<std::sync::Mutex<Vec<String>>>,
    refuses: Arc<std::sync::atomic::AtomicBool>,
    /// What the user leaves out: 1 keys, 2 the pointer.
    without: Arc<std::sync::atomic::AtomicU32>,
    /// The connection ends before anything is said.
    is_broken: Arc<std::sync::atomic::AtomicBool>,
    /// The connection ends as soon as its devices are ready.
    ends_at_once: Arc<std::sync::atomic::AtomicBool>,
    /// The other end of the last connection.
    connected: Arc<std::sync::Mutex<Option<std::os::unix::net::UnixStream>>>,
}

const SESSION: &str = "/org/freedesktop/portal/desktop/session/1_1/s";

impl RemoteDesktop {
    fn say(&self, what: String) {
        self.seen.lock().unwrap().push(what);
    }

    fn said(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }

    async fn answer(
        &self,
        bus: &zbus::Connection,
        code: u32,
        results: HashMap<&'static str, Variant<'static>>,
    ) -> OwnedObjectPath {
        let path = "/org/freedesktop/portal/desktop/request/1_1/t";
        let request = "org.freedesktop.portal.Request";
        let answer = (code, results);
        bus.emit_signal(None::<&str>, path, request, "Response", &answer)
            .await
            .unwrap();
        path.try_into().unwrap()
    }
}

impl RemoteDesktop {
    /// What comes over a connection.
    fn listen(&self, socket: std::os::unix::net::UnixStream) {
        use reis::request::{DeviceCapability as Can, EisRequest, EisRequestConverter};
        use reis::{eis, handshake::EisHandshaker, PendingRequestResult};
        let wait = socket.try_clone().unwrap();
        let context = eis::Context::new(socket).unwrap();
        let mut handshake = EisHandshaker::new(&context, 1);
        let mut requests: Option<EisRequestConverter> = None;
        let mut told = Vec::new();
        let (mut added, mut ready) = (0, Vec::new());
        loop {
            let mut wait = [rustix::event::PollFd::new(
                &wait,
                rustix::event::PollFlags::IN,
            )];
            rustix::event::poll(&mut wait, None).unwrap();
            if context.read().is_err() {
                return;
            }
            while let Some(request) = context.pending_request() {
                let PendingRequestResult::Request(request) = request else {
                    panic!("{request:?}");
                };
                let Some(requests) = &mut requests else {
                    if let Some(agreed) = handshake.handle_request(request).unwrap() {
                        assert_eq!(agreed.context_type, eis::handshake::ContextType::Sender);
                        let new = EisRequestConverter::new(&context, agreed, 1);
                        let all = Can::Pointer | Can::Button | Can::Scroll | Can::Keyboard;
                        let _ = new
                            .handle()
                            .add_seat(Some("seat"), all | Can::Text | Can::Touch);
                        requests = Some(new);
                    }
                    continue;
                };
                requests.handle_request(request).unwrap();
                while let Some(request) = requests.next_request() {
                    if let EisRequest::DeviceStartEmulating(it) = &request {
                        // Another desktop would not listen to it before.
                        assert!(ready.contains(&it.device), "{request:?}");
                        told.push(it.device.clone());
                    } else if matches!(request, EisRequest::Ready(_)) {
                        // Nothing is sent with it.
                    } else if let Some(device) = request.device() {
                        // A desktop takes nothing it was not told of.
                        assert!(told.contains(device), "{request:?}");
                    }
                    self.say(match request {
                        EisRequest::Bind(bind) => {
                            assert!(!bind.capabilities.contains(Can::Touch));
                            let kind = eis::device::DeviceType::Virtual;
                            // Like Plasma, which listens to each as soon as
                            // it is there, before it says that was all.
                            let mut add = |can| {
                                bind.seat.add_device(None, kind, can, |_| {}).resumed();
                                added += 1;
                            };
                            if self.ends_at_once.load(Ordering::SeqCst) {
                                // One that can do all of it, and is ready
                                // first and last.
                                add(bind.capabilities);
                            } else {
                                for can in bind.capabilities {
                                    add(can.into());
                                }
                            }
                            continue;
                        }
                        EisRequest::Ready(it) => {
                            ready.push(it.device);
                            if ready.len() == added && self.ends_at_once.load(Ordering::SeqCst) {
                                let _ = context.flush();
                                self.connected.lock().unwrap().take();
                                return;
                            }
                            continue;
                        }
                        EisRequest::PointerMotion(by) => format!("move {} {}", by.dx, by.dy),
                        EisRequest::Button(it) => {
                            format!("button {} {}", it.button, it.state as u32)
                        }
                        EisRequest::ScrollDiscrete(by) => {
                            format!("wheel {} {}", by.discrete_dx, by.discrete_dy)
                        }
                        EisRequest::KeyboardKey(it) => {
                            format!("key {} {}", it.key, it.state as u32)
                        }
                        EisRequest::TextUtf8(it) => format!("text {}", it.text),
                        EisRequest::DeviceStartEmulating(_) | EisRequest::Frame(_) => continue,
                        other => format!("{other:?}"),
                    });
                }
            }
            let _ = context.flush();
        }
    }
}

struct Layouts(Arc<std::sync::atomic::AtomicU32>);

#[zbus::interface(name = "org.kde.KeyboardLayouts")]
impl Layouts {
    #[zbus(name = "getLayout")]
    fn get_layout(&self) -> u32 {
        self.0.load(Ordering::SeqCst)
    }
}

/// The portal's session, which says when it is closed.
struct PortalSession(RemoteDesktop);

#[zbus::interface(name = "org.freedesktop.portal.Session")]
impl PortalSession {
    fn close(&self) {
        self.0.say("session closed".to_string());
    }
}

type Given = HashMap<String, OwnedVariant>;

#[zbus::interface(name = "org.freedesktop.portal.RemoteDesktop")]
impl RemoteDesktop {
    #[zbus(property)]
    fn available_device_types(&self) -> u32 {
        7
    }

    async fn create_session(
        &self,
        _options: Given,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> OwnedObjectPath {
        let session = PortalSession(self.clone());
        let _ = bus.object_server().at(SESSION, session).await;
        let session = HashMap::from([("session_handle", SESSION.into())]);
        self.answer(bus, 0, session).await
    }

    async fn select_devices(
        &self,
        session: OwnedObjectPath,
        options: Given,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> OwnedObjectPath {
        assert_eq!(session.as_str(), SESSION);
        let number = |key: &str| u32::try_from(options[key].try_clone().unwrap()).unwrap();
        let token = options
            .get("restore_token")
            .map(|token| token.try_clone().unwrap());
        let token = token.map(|token| String::try_from(token).unwrap());
        self.say(format!(
            "{} {} {token:?}",
            number("types"),
            number("persist_mode")
        ));
        self.answer(bus, 0, HashMap::new()).await
    }

    async fn start(
        &self,
        _session: OwnedObjectPath,
        _parent: String,
        _options: Given,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> OwnedObjectPath {
        if self.refuses.load(Ordering::SeqCst) {
            self.say("refused".to_string());
            return self.answer(bus, 1, HashMap::new()).await;
        }
        let kinds = 3 & !self.without.load(Ordering::SeqCst);
        let allowed = [("devices", kinds.into()), ("restore_token", "next".into())];
        self.answer(bus, 0, HashMap::from(allowed)).await
    }

    #[zbus(name = "ConnectToEIS")]
    fn connect_to_eis(&self, _s: OwnedObjectPath, _o: Given) -> zbus::wire::OwnedFd {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        if self.is_broken.load(Ordering::SeqCst) {
            return std::os::fd::OwnedFd::from(theirs).into();
        }
        *self.connected.lock().unwrap() = Some(ours.try_clone().unwrap());
        let this = self.clone();
        std::thread::spawn(move || this.listen(ours));
        std::os::fd::OwnedFd::from(theirs).into()
    }

    fn notify_pointer_motion(&self, _s: OwnedObjectPath, _o: Given, dx: f64, dy: f64) {
        self.say(format!("move {dx} {dy}"));
    }

    fn notify_pointer_button(
        &self,
        _s: OwnedObjectPath,
        _o: Given,
        button: i32,
        pressed: u32,
    ) -> zbus::fdo::Result<()> {
        if self.refuses.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("Invalid session".to_string()));
        }
        self.say(format!("button {button} {pressed}"));
        Ok(())
    }

    fn notify_pointer_axis_discrete(&self, _s: OwnedObjectPath, _o: Given, axis: u32, steps: i32) {
        self.say(format!("wheel {axis} {steps}"));
    }

    fn notify_keyboard_keycode(&self, _s: OwnedObjectPath, _o: Given, key: i32, pressed: u32) {
        self.say(format!("key {key} {pressed}"));
    }

    fn notify_keyboard_keysym(
        &self,
        _s: OwnedObjectPath,
        _o: Given,
        sym: i32,
        pressed: u32,
    ) -> zbus::fdo::Result<()> {
        if self.refuses.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("Invalid session".to_string()));
        }
        self.say(format!("sym {sym:#x} {pressed}"));
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_is_asked_once_and_what_comes_then_is_done() {
    let desktop = fake_bus::Desktop::start().await;
    let folder = tempfile::tempdir().unwrap();
    let token = folder.path().join("token");
    let bus = desktop.connect().await;
    assert!(Portal::find(bus.clone(), token.clone(), nobody())
        .await
        .is_none());
    let portal = RemoteDesktop::default();
    let objects = desktop.server().object_server();
    objects
        .at(crate::utils::portal::PATH, portal.clone())
        .await
        .unwrap();
    desktop
        .server()
        .request_name(crate::utils::portal::PORTAL)
        .await
        .unwrap();
    let found = Portal::find(bus, token.clone(), nobody())
        .await
        .expect("a portal");

    let act = |actions: Vec<InputAction>| {
        let mut way = found.clone();
        tokio::task::spawn_blocking(move || {
            let acted = actions
                .into_iter()
                .map(|action| carry_out(&mut way, action));
            acted.collect::<Result<Vec<bool>>>().is_ok()
        })
    };
    // Dropped: it was not meant for later.
    assert!(act(vec![InputAction::Move { dx: 9, dy: 9 }]).await.unwrap());
    fake_bus::until(|| token.exists()).await;
    fake_bus::until(|| found.is_open()).await;
    assert_eq!(portal.said(), ["3 2 None"]);
    assert_eq!(std::fs::read_to_string(&token).unwrap(), "next");

    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    let done = act(vec![
        InputAction::Move { dx: 3, dy: -2 },
        InputAction::Click(KeyCode::BTN_LEFT),
        InputAction::Wheel {
            horizontal: false,
            clicks: 1,
        },
        InputAction::KeyPress {
            key: KeyCode::KEY_F5,
            mods: ctrl,
        },
        InputAction::Type {
            ch: '\u{436}',
            mods: Modifiers::default(),
        },
        InputAction::Type {
            ch: '\n',
            mods: Modifiers::default(),
        },
    ]);
    assert!(done.await.unwrap());
    let want = [
        "move 3 -2",
        "button 272 1",
        "button 272 0",
        "wheel 0 -1",
        "key 29 1",
        "key 63 1",
        "key 63 0",
        "key 29 0",
        "sym 0x6d6 1",
        "sym 0x6d6 0",
        "sym 0xff0d 1",
        "sym 0xff0d 0",
    ];
    assert_eq!(portal.said(), want);

    // The user takes it back, and is not asked at once again.
    portal.refuses.store(true, Ordering::SeqCst);
    let refused = InputAction::Type {
        ch: 'a',
        mods: ctrl,
    };
    assert!(!act(vec![refused]).await.unwrap());
    // No key stays down, and the session is closed.
    let closed = || {
        portal
            .seen
            .lock()
            .unwrap()
            .contains(&"session closed".to_string())
    };
    fake_bus::until(closed).await;
    let said = portal.said();
    let keys = said.iter().filter(|said| *said != "session closed");
    assert_eq!(keys.collect::<Vec<_>>(), ["key 29 1", "key 29 0"]);
    assert!(act(vec![InputAction::Move { dx: 1, dy: 1 }]).await.unwrap());
    assert!(!found.is_asking());
    found.a_minute_later();
    act(vec![InputAction::Move { dx: 1, dy: 1 }]).await.unwrap();
    fake_bus::until(|| portal.seen.lock().unwrap().len() == 2).await;
    assert_eq!(portal.said(), ["3 2 Some(\"next\")", "refused"]);
    fake_bus::until(|| !found.is_asking()).await;
    act(vec![InputAction::Move { dx: 1, dy: 1 }]).await.unwrap();
    assert!(!found.is_asking() && !found.is_open());

    // Only part of it is allowed: the rest does not end that.
    portal.refuses.store(false, Ordering::SeqCst);
    let typed = || InputAction::Type {
        ch: 'a',
        mods: Modifiers::default(),
    };
    let click = || InputAction::Click(KeyCode::BTN_LEFT);
    let key = || InputAction::KeyPress {
        key: KeyCode::KEY_F5,
        mods: Modifiers::default(),
    };
    for (without, want) in [
        (1, &["button 272 1", "button 272 0"][..]),
        (2, &["key 63 1", "key 63 0", "sym 0x61 1", "sym 0x61 0"][..]),
    ] {
        portal.without.store(without, Ordering::SeqCst);
        found.a_minute_later();
        act(vec![click()]).await.unwrap();
        fake_bus::until(|| found.is_open()).await;
        portal.said();
        assert!(act(vec![key(), typed(), click()]).await.unwrap());
        assert_eq!(portal.said(), want);
        assert!(found.is_open());
    }
}

/// Plasma would look for a character among the keys of its first layout.
#[tokio::test(flavor = "multi_thread")]
async fn plasma_gets_the_keys_of_the_layout_in_use_and_the_rest_as_text() {
    let desktop = fake_bus::Desktop::start().await;
    let folder = tempfile::tempdir().unwrap();
    let portal = RemoteDesktop::default();
    let server = desktop.server();
    let objects = server.object_server();
    let path = crate::utils::portal::PATH;
    objects.at(path, portal.clone()).await.unwrap();
    let layout = Arc::new(std::sync::atomic::AtomicU32::new(1));
    let layouts_known = Layouts(layout.clone());
    objects.at("/Layouts", layouts_known).await.unwrap();
    let name = crate::utils::portal::PORTAL;
    server.request_name(name).await.unwrap();
    server.request_name("org.kde.KWin").await.unwrap();

    let typed = |ch, mods| InputAction::Type { ch, mods };
    let none = Modifiers::default();
    let ctrl = Modifiers { ctrl: true, ..none };
    let key = |key, want: &mut Vec<String>| {
        want.extend([format!("key {key} 1"), format!("key {key} 0")]);
    };
    let compositor = fake::compositor(&VIRTUAL[..1], |_, _| None, usize::MAX, layouts("us,de"));
    for is_known in [false, true] {
        if is_known {
            server.request_name("org.kde.keyboard").await.unwrap();
        }
        let characters = Characters::of(Place::Wayland(compositor.path.clone()));
        let token = folder.path().join(format!("token-{is_known}"));
        let found = Portal::find(desktop.connect().await, token, characters);
        let found = found.await.unwrap();
        let act = |actions: Vec<InputAction>| {
            let mut way = found.clone();
            tokio::task::spawn_blocking(move || {
                let acted = actions
                    .into_iter()
                    .map(|action| carry_out(&mut way, action));
                acted.collect::<Result<Vec<bool>>>()
            })
        };
        let first = act(vec![InputAction::Move { dx: 9, dy: 9 }]);
        first.await.unwrap().unwrap();
        fake_bus::until(|| found.is_open()).await;
        portal.said();

        let done = act(vec![
            typed('z', none),
            typed('\u{436}', none),
            typed('\n', none),
            typed('c', ctrl),
            InputAction::Move { dx: 3, dy: -2 },
            InputAction::Click(KeyCode::BTN_LEFT),
            InputAction::Wheel {
                horizontal: false,
                clicks: 1,
            },
            InputAction::Wheel {
                horizontal: true,
                clicks: 1,
            },
            typed('\u{1}', none),
        ]);
        let mut all_typed = vec![true; 8];
        all_typed.push(false);
        assert_eq!(done.await.unwrap().unwrap(), all_typed);
        let mut want = Vec::new();
        if is_known {
            // Where a German keyboard has it.
            key(KeyCode::KEY_Y.0, &mut want);
        } else {
            want.push("text z".to_string());
        }
        want.push("text \u{436}".to_string());
        key(KeyCode::KEY_ENTER.0, &mut want);
        want.push("key 29 1".to_string());
        key(KeyCode::KEY_C.0, &mut want);
        want.push("key 29 0".to_string());
        let rest = [
            "move 3 -2",
            "button 272 1",
            "button 272 0",
            "wheel 0 -120",
            "wheel 120 0",
        ];
        want.extend(rest.map(String::from));
        fake_bus::until(|| portal.seen.lock().unwrap().len() >= want.len()).await;
        assert_eq!(portal.said(), want);

        if is_known {
            // The user switches to the other one, and goes on at once.
            for (active, code) in [(0, KeyCode::KEY_Z), (1, KeyCode::KEY_Y)] {
                layout.store(active, Ordering::SeqCst);
                let typed = act(vec![typed('z', none)]).await.unwrap();
                assert_eq!(typed.unwrap(), [true]);
                let mut want = Vec::new();
                key(code.0, &mut want);
                fake_bus::until(|| portal.seen.lock().unwrap().len() >= 2).await;
                assert_eq!(portal.said(), want, "layout {active}");
            }
        }

        // The user takes it back. That is heard without sending anything.
        let connection = portal.connected.lock().unwrap().take().unwrap();
        connection.shutdown(std::net::Shutdown::Both).unwrap();
        fake_bus::until(|| !found.is_open()).await;
        let closed = || {
            portal
                .seen
                .lock()
                .unwrap()
                .contains(&"session closed".to_string())
        };
        fake_bus::until(closed).await;
        portal.said();

        // Somebody who has agreed is not asked: nothing is left out then.
        found.a_minute_later();
        let typed = act(vec![typed('\u{436}', none)]);
        assert!(typed.await.unwrap().is_ok());
        fake_bus::until(|| portal.seen.lock().unwrap().len() > 1).await;
        assert_eq!(portal.said(), ["3 2 Some(\"next\")", "text \u{436}"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_plasma_lets_through_goes_its_way() {
    use super::portal::{KEYBOARD, POINTER};
    let desktop = fake_bus::Desktop::start().await;
    let folder = tempfile::tempdir().unwrap();
    let portal = RemoteDesktop::default();
    let server = desktop.server();
    let path = crate::utils::portal::PATH;
    server
        .object_server()
        .at(path, portal.clone())
        .await
        .unwrap();
    let name = crate::utils::portal::PORTAL;
    server.request_name(name).await.unwrap();
    server.request_name("org.kde.KWin").await.unwrap();
    let open = || async {
        let token = folder.path().join("token");
        let found = Portal::find(desktop.connect().await, token, nobody()).await;
        let found = found.unwrap();
        let mut way = found.clone();
        let first = tokio::task::spawn_blocking(move || way.character('a', Modifiers::default()));
        first.await.unwrap().unwrap();
        fake_bus::until(|| found.is_open()).await;
        found
    };

    // Of a connection that is for keys only, the pointer is no part.
    portal.without.store(2, Ordering::SeqCst);
    let found = open().await;
    let goes = [KEYBOARD, POINTER].map(|kind| found.has_connection(kind));
    assert_eq!(goes, [true, false]);

    // One that does not work leaves the calls.
    portal.is_broken.store(true, Ordering::SeqCst);
    portal.said();
    let mut found = open().await;
    assert!(!found.has_connection(KEYBOARD));
    portal.said();
    let typed = tokio::task::spawn_blocking(move || found.character('b', Modifiers::default()));
    assert!(typed.await.unwrap().unwrap());
    assert_eq!(portal.said(), ["sym 0x62 1", "sym 0x62 0"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_that_ends_at_once_is_not_kept() {
    let desktop = fake_bus::Desktop::start().await;
    let folder = tempfile::tempdir().unwrap();
    let portal = RemoteDesktop::default();
    portal.ends_at_once.store(true, Ordering::SeqCst);
    let server = desktop.server();
    let path = crate::utils::portal::PATH;
    let objects = server.object_server();
    objects.at(path, portal.clone()).await.unwrap();
    server
        .request_name(crate::utils::portal::PORTAL)
        .await
        .unwrap();
    server.request_name("org.kde.KWin").await.unwrap();
    let token = folder.path().join("token");
    let found = Portal::find(desktop.connect().await, token, nobody()).await;
    let found = found.unwrap();
    let mut way = found.clone();
    let first = tokio::task::spawn_blocking(move || way.character('a', Modifiers::default()));
    first.await.unwrap().unwrap();
    fake_bus::until(|| {
        portal
            .seen
            .lock()
            .unwrap()
            .contains(&"session closed".to_string())
    })
    .await;
    assert!(!found.is_open());
}
