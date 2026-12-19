# Rust Connect

A modern, API-first reimplementation of KDE Connect in Rust, compatible with the existing KDE Connect Android app.

## What it does

Pair a phone or another computer on the same network, and:

- read and answer its messages here, with pictures and groups
- see its notifications, answer them, and send it the ones from here
- send files, links and texts both ways, and browse the phone's files in the
  file manager
- share the clipboard
- see who is calling, and have music and sound give way to the call
- control what plays, on either side, and use the phone as touchpad, keyboard
  or slide remote
- ring a lost phone, or this computer from the phone
- run commands here that you chose, from the phone

Built, and not tried on real desktops and devices yet: the phone as a drawing
tablet, one mouse and keyboard for several computers, another computer as an
extra monitor (it needs KRDP on one and a remote desktop program such as KRDC
on the other), Bluetooth, and the GSConnect browser extension. The last two are
off until you turn them on. Reports of how they do are welcome.

You can use it from its web page, the icon in the tray, the command line,
keyboard shortcuts, a Plasma widget, "Send to" in the file manager, or the
[REST API](#api). Programs made for KDE Connect's D-Bus interface work with it
too.

[docs/live-validation.md](docs/live-validation.md) says what was tried, with
real phones and with a virtual one, and
[docs/functional-coverage.md](docs/functional-coverage.md) where every feature stands.

## Quick Start

Download the `.deb` from the [latest release](https://github.com/georgeglarson/rust-connect/releases/latest) and install it:

```bash
sudo apt install ./rust-connect_0.6.0_amd64.deb
systemctl --user enable --now rust-connect.service
```

The package ships a systemd **user** unit (see below for why it must be a
user service, not a system one). The second command starts it for your user
right away; for other users it starts at their next login.

No Debian-based distro? Grab the `rust-connect` binary from the same release
(x86-64 Linux, glibc 2.35+: Debian 12, Ubuntu 22.04 or newer), or build from source. The binary also links
**libxkbcommon** at load time, which the `.deb` pulls in for you but a bare
binary does not — install it first if your system is minimal (Fedora:
`dnf install libxkbcommon`; Arch: `pacman -S libxkbcommon`). Without it the
binary exits with `error while loading shared libraries: libxkbcommon.so.0`.

```bash
cargo run
```

On first run an API key is auto-generated and written to
`~/.local/share/rust-connect/api_key` with owner-only permissions (0600).
It is deliberately never logged. CLI subcommands read that file
automatically; for direct REST API calls, read it yourself:

```bash
cat ~/.local/share/rust-connect/api_key
```

Then open KDE Connect on your Android device to pair.

## Install as a service (from source)

Installed the `.deb`? You already have the service — skip this section.
From a source checkout:

```bash
./packaging/install-user-service.sh
```

Builds a release binary into `~/.local/bin`, installs the unit to
`~/.config/systemd/user/`, and enables it. Re-run it to upgrade. Then:

```bash
systemctl --user status rust-connect
journalctl --user -u rust-connect -f
```

This is a **user** service, not a system one, and that is a requirement rather
than a preference. Three parts of the daemon only work inside the desktop
session:

- Desktop notifications go through the session DBus, and the record of which
  phone notifications are already on screen lives in the session's runtime
  folder (`$XDG_RUNTIME_DIR/rust-connect/`).
- The identity and paired-device state live in `~/.local/share/rust-connect`
  (`own.crt`, `own.key`, `device_id`, `paired.json`, `plugin-settings.json`, `device-settings.json`).
- Received files land in `~/Downloads`, or in the folder set for the device.

A system unit with `ProtectHome=yes` cannot see any of that, so it would mint a
fresh identity on every start and silently drop every pairing.

The phone's mouse and keyboard reach the desktop through the compositor where
it allows that (sway and its relatives), else through `/dev/uinput`, else after
the desktop's permission prompt (GNOME, KDE Plasma). The `.deb` sets up
`/dev/uinput`; from source, see
[troubleshooting](docs/troubleshooting.md#the-phones-mouse-and-keyboard-do-nothing).

The clipboard plugin syncs the desktop's clipboard in both directions, on
Wayland through `wl-copy`/`wl-paste` (the `wl-clipboard` package) and on X11
through `xclip` or `xsel`. Between computers it also carries one copied file or
a picture (not with `xsel`). It needs `WAYLAND_DISPLAY` or `DISPLAY` when it
starts, which most desktops hand to the user unit
([if yours does not](docs/troubleshooting.md#clipboard-sync-does-nothing-on-the-desktop)).
Without them it only stores what the phone sends, serves it over the REST API,
and logs that.

On Android 10 and later, text copied on the phone arrives on its own only after
two permissions are granted over adb; see
[the steps](docs/troubleshooting.md#phonedesktop-clipboard-doesnt-sync-android-10).

The mpris plugin controls real session media players over D-Bus via zbus:
it discovers `org.mpris.MediaPlayer2.*` players, publishes the player list
and now-playing state to paired devices, and relays the phone's
play/pause/next/previous/stop, seek, and volume commands to the bus. The other
way round, what plays on a device is a player here, with its picture, for media
keys, the panel and the lock screen. Each way has a setting per device. It needs
a session D-Bus (`DBUS_SESSION_BUS_ADDRESS`, inherited from the graphical
session). Without one it degrades to advertising an empty player list, and
logs the degradation.

The runcommand plugin runs shell commands the phone picks from a list. The
list is made on this computer, for each device on the web page's Settings tab
or with `rust-connect commands <device-id>`; a connected device has every
change at once, another when it connects. "Add a command" on the phone opens that page here. Commands for every
device go in the config file under `[[runcommand.commands]]`, which is read at
startup. A device with none has every request refused.
Commands run via `/bin/sh -c` for as long as they need, at most 32 at
once. The phone's Run Command screen shows the output while it comes (the
first 64 KB of each stream), and its stop button ends the commands that
phone started; pressing it again forces them to.

Something not working? See [docs/troubleshooting.md](docs/troubleshooting.md)
for firewall, pairing, clipboard, remote input, and certificate fixes.

Tested against real hardware — see [docs/live-validation.md](docs/live-validation.md)
for the feature matrix from live testing against the stock KDE Connect
Android app (pairing with SAS, share both ways, clipboard, notifications,
upgrade continuity).

## CLI Usage

```
rust-connect                    # Daemon with REST API (port 9090)
rust-connect --no-api           # Daemon without the REST API
rust-connect --version          # 0.6.0 (<git sha>[-dirty])
rust-connect --help             # Full options
```

Subcommands drive the running daemon's REST API instead of starting a
daemon. The API key is read from the data-dir `api_key` file
(`~/.local/share/rust-connect/api_key`) unless `--api-key` /
`RUST_CONNECT_API_KEY` is given; the base URL defaults to
`http://127.0.0.1:9090` unless `--api-url` / `RUST_CONNECT_API_URL` is set.
Short of those, the address, port and key come from `config.toml` (or the
`--config` file) when it sets them, as the daemon reads it.
`--json` prints the raw API envelope for scripting.

A key passed as `--api-key` lands in `/proc/<pid>/cmdline`, which any
local user can read, and in your shell history. The key file is the
default for that reason; `RUST_CONNECT_API_KEY` is the next best option.
Reserve the flag for throwaway keys and interactive debugging.

```
rust-connect status             # Daemon health and device count
rust-connect devices            # Table: ID, name, type, state, paired at
                                # for scripts: --available, --ids, --names
rust-connect id                 # This computer's own id
rust-connect search             # Announce this computer again
rust-connect computer           # Its name, type, id, and who can find it
                                # --name "Desk", --visible on|off,
                                # --add-address / --remove-address: also
                                # announce it there (VPN, no broadcasts)
rust-connect pair <device-id>   # Outgoing: shows the SAS, waits for the phone.
                                # Incoming request pending: shows the SAS and
                                # asks before accepting (--yes to skip the prompt).
                                # --cancel rejects it, or takes back your own.
rust-connect encryption <device-id>  # The key and both certificate fingerprints
rust-connect unpair <device-id>
rust-connect ping <device-id> ["message"]
rust-connect ring <device-id>   # Make the phone ring so it can be found
rust-connect plugins <device-id>  # NAME  ON/OFF  SOURCE rows
rust-connect plugin <device-id> <name> on|off
rust-connect settings <device-id> # show them; `--help` lists what can be changed
                                # prints the updated row
rust-connect share <device-id> <file or link>... [--open]
rust-connect share <device-id> --text "text"
rust-connect lock <device-id>   # Another computer; or: unlock
rust-connect monitor <device-id> # Another computer, as an extra monitor; --stop
rust-connect battery <device-id>
rust-connect signal <device-id> # Of each SIM
rust-connect calls <device-id>  # Those since it connected; --mute stops it ringing
rust-connect contacts <device-id> [part of a name or number]
rust-connect notifications <device-id>     # With what each can be answered with
rust-connect notifications <device-id> reply <id> "text"   # or: press <id> <button>, dismiss <id>
rust-connect notify <device-id> "title" ["text"] [--app name]
rust-connect run <device-id> [command]     # The commands it offers, or run one; --edit
rust-connect type <device-id> "text"       # "-" reads standard input; --key enter, --ctrl, ...
rust-connect media <device-id> [play-pause|next|...]  # What plays there;
                                # --player, --seek, --position, --volume, --repeat, --shuffle
rust-connect volume <device-id> [0-100]    # Another computer's outputs; --output, --mute, --use
rust-connect messages <device-id>          # A phone's conversations, each with its <conversation> number
rust-connect messages <device-id> show <conversation> [--last 20]
rust-connect messages <device-id> send (--to <number>... | --conversation <conversation>) ["text"] [--file <path>]... [--sim <id>]
rust-connect messages <device-id> save <file> <path>   # A picture or file, as `show` lists it
rust-connect transfers [--cancel <number>]
rust-connect browse <device-id> [folder]   # The device's files, in the file manager
rust-connect mount <device-id>             # The same, and say where they are
rust-connect unmount <device-id>
rust-connect clipboard          # Print clipboard (or: clipboard set "text")
rust-connect clipboard send <device-id> ["text"]   # What is copied here, or this text
rust-connect clipboard take <device-id>    # Put what it sent last on the clipboard
```

`rust-connect open [file or link...]` is for the desktop, which starts it
from the applications menu and the file managers: questions and outcomes are
popups. Without `--device <device-id>` it sends to the only device there is, or
asks which.

"Send to" in Nautilus, Nemo and Caja needs their Python extensions, a package
called `python3-nautilus` (or `-nemo`, `-caja`; `nautilus-python` on Fedora).
Restart the file manager after installing.

A `<device-id>` is the device's name, its id, or the start of its id. In a
name with a space, quote it.

Completion in bash, zsh and fish comes with the package and the install
script. Otherwise `rust-connect completion bash` (or `zsh`, `fish`) prints it.
In zsh after the install script, put `~/.local/share/zsh/site-functions` in
`fpath` before `compinit`.

Exit codes:

- `0` success
- `1` the daemon answered with an error, or a local problem: a missing
  API key, an unreadable file, or a device argument that is empty,
  matches no device, or matches more than one
- `2` the daemon could not be reached, or the command line did not parse
  (an unknown command, or `on|off` given anything else)

### The panel widget for Plasma

It shows your devices with their battery and signal, their notifications to
answer or dismiss, and their commands. It sends files dropped on a device, types
on it, rings it and opens its files and messages. Right-click the panel, choose
"Add Widgets" and look for Rust Connect; in the system tray it is under "Entries"
in the tray's settings. It needs Plasma 6.2 or newer.

### Programs made for KDE Connect

The daemon answers on the session bus as `org.kde.kdeconnect`, with the objects
and methods of KDE Connect's own daemon. Its Plasma widget, its messages app
and main app, `kdeconnect-cli` and your scripts work with it as they are.
Settings that KDE's programs write to its configuration files do not count
here: use the web page. One daemon at a time can have the name, so stop
`kdeconnectd` first; the two cannot share the network port either.

### Bluetooth

A device connects over Bluetooth where there is no network in common. Pair the
two in the Bluetooth settings of both, turn it on in KDE Connect on the device,
and here with:

```bash
rust-connect computer --bluetooth on
```

or under "This computer" on the web page. The network is used wherever there is
one: it is much faster, and the files of a phone can only be browsed over it.
It needs BlueZ, which Linux desktops have. `--lan off` turns the network off.

### Links from the browser

The GSConnect extension, for
[Firefox](https://addons.mozilla.org/firefox/addon/gsconnect/) and for
[Chrome and its relatives](https://chromewebstore.google.com/detail/gsconnect/jfnifeihccihocjbfcfhicmmgpjicaec),
sends the page, a link or a picture to a device, or starts a text message with
it. It works with this daemon after:

```bash
rust-connect computer --browser on
```

or "Send pages and links from the browser" under "This computer" on the web
page. Turn it off and on again after installing another browser. GSConnect
itself then no longer gets what these browsers send. A browser from Flatpak or
Snap may not be able to start programs outside its sandbox.

### REST API

```bash
curl -H "X-API-Key: YOUR_KEY" http://localhost:9090/api/v1/devices
```

The REST API is the single control surface. (An MCP server is planned for
v2.)

## API

```
GET    /api/v1/computer                         This computer's name, type, port, whether it can be found, extra addresses
PUT    /api/v1/computer                         Change name, visible, addresses (all, or add_addresses and remove_addresses), or the ways to connect (lan, bluetooth); announced at once
POST   /api/v1/computer/found                   Stop the ringing of this computer
GET    /api/v1/report                           Whether a detailed log is being kept
PUT    /api/v1/report                           {"recording": bool} starts a new one, or ends it
GET    /api/v1/report/log                       That log as text, without the names of the devices and this computer
POST   /api/v1/search                           Announce this computer again
POST   /api/v1/computer/choose-folder           Ask for a folder in a dialog on this computer's screen
GET    /api/v1/devices                          List known devices (discovered, connected, paired)
GET    /api/v1/devices/:device_id               Get device details
POST   /api/v1/devices/:device_id/pair           Pair a device
DELETE /api/v1/devices/:device_id/pair           Reject the device's request, or take back ours
GET    /api/v1/devices/:device_id/encryption     The key and certificate fingerprints of a paired device
DELETE /api/v1/devices/:device_id/unpair         Unpair a device
POST   /api/v1/ping                              Send ping, with a `message` if given
GET    /api/v1/plugins                           List loaded plugins
GET    /api/v1/devices/:device_id/plugins        one row per registered plugin, sorted by name
PUT    /api/v1/devices/:device_id/plugins/:name  {"enabled": bool} → the updated row
GET    /api/v1/devices/:device_id/settings       what is set for the device (Settings per device, below)
PUT    /api/v1/devices/:device_id/settings       the same fields; one left out stays as it is
POST   /api/v1/devices/:device_id/settings/ring-sound/play   play the sound the device rings this computer with
GET    /api/v1/events?api_key=YOUR_KEY           SSE event stream (text/event-stream)
GET    /api/v1/health                            Liveness, no auth required
GET    /docs                                     Swagger UI (spec: /api-docs/openapi.json)
```

`/api/v1/health` also reports the running build: a `build` object with
`version`, `git_sha`, and `dirty`, the same values `--version` prints, so an
installed daemon can be compared to `origin/main`.

All endpoints except `/api/v1/health` require the API key as an
`X-API-Key` header. The `api_key` query parameter is accepted only on
`/api/v1/events` (browser `EventSource` cannot set headers). Responses
follow `{ status, data, metadata }` format. Errors use structured codes
like `DEVICE_NOT_FOUND`.

The event stream is Server-Sent Events, not a WebSocket. The first frame on
every (re)connect is a named `event: snapshot` carrying the same JSON
`GET /api/v1/devices` returns in its `data` envelope; thereafter device
and plugin events ship as unnamed `data:` frames whose JSON object carries
a `kind` discriminator in `<enum>.<variant>` form (`device.state_changed`,
`plugin.notification`, …) alongside the legacy `event_type`/`type` field;
a named `event: lagged` frame reports a dropped-broadcast gap; a `: keepalive`
comment every 15s confirms liveness. Every event and lagged frame also
carries an `id: <n>` line, monotonic and process-global, for the day a
`Last-Event-ID` resume handler lands.

```bash
curl -N -H "X-API-Key: YOUR_KEY" http://localhost:9090/api/v1/events
```

`-N` disables curl's output buffering; without it the stream appears to
hang. Device events and plugin events are interleaved on the one stream.

## Web UI

The daemon serves its web page from the binary itself, with no separate build
step and no CDN: messages, files, notifications, players, the settings of each
device and of this computer, and help. Start "Rust Connect" from the applications
menu, or run `rust-connect open`: the page opens signed in. At
<http://localhost:9090/> (which redirects to `/ui`) it asks for the API key the
first time.

Turn it off with `ui_enabled = false` in the config file; it is on by default.

## Languages

Popups, the tray, the command line, the launcher and the Plasma widget are in the
language of your desktop, the web page in the one of your browser, where there is
a translation; the rest is in English. Most of the translations were made by a
machine and no person has checked them yet. The short ones come from people who
translated KDE Connect and GSConnect. Corrections are welcome, also of one entry:
[docs/translating.md](docs/translating.md).

## Configuration

Settings live in `~/.config/rust-connect/config.toml` (TOML; missing
fields fall back to defaults). The file is loaded once at boot — there
is no live reload.

### `[runcommand]` — commands every device can run

Each `[[runcommand.commands]]` table is one shell command for every paired
device, next to the ones of its own
([Settings per device](#settings-per-device)). They are read at startup.

```toml
[[runcommand.commands]]
key = "suspend"
name = "Suspend"
command = "systemctl suspend"

[[runcommand.commands]]
key = "lock"
name = "Lock screen"
command = "loginctl lock-session"
```

- `key` — the lookup the phone sends back (`{"key": "<key>"}`). Must
  be unique across the allowlist.
- `name` — human-readable label shown in the phone's UI.
- `command` — shell snippet executed via `/bin/sh -c`.

Entries with empty `key`, `name`, or `command` are skipped with a
warning at boot (a bad row never fails the daemon). For duplicate keys,
the first entry is kept and the rest are skipped with a warning. A command of
the device's own with the same key is used instead.

### `[plugins]` — turn plugins on or off

```toml
[plugins]
enable = []    # names to turn on that are off by default
disable = []   # names to turn off
```

Plugin names are the strings each plugin's `Plugin::name()` returns
(for example `screensaver-inhibit`, `sendnotifications`,
`shareinputdevices`, `battery`). As in KDE Connect,
screensaver-inhibit, sendnotifications and shareinputdevices are off by
default; turn one on with `[plugins] enable` or per device.

A plugin's state for a device resolves in a fixed order: the device's
own override if present; else `config.toml` (`[plugins] disable` wins
over `[plugins] enable` if a name is in both); else the default — every
other plugin defaults ON. A device's own override is set with
`PUT /api/v1/devices/:device_id/plugins/:name` or
`rust-connect plugin <device-id> <name> on|off`, lives in
`plugin-settings.json` in the data directory, and stays until the
device is removed (`DELETE /api/v1/devices/:device_id`). As in KDE
Connect, unpairing keeps it, so a device paired again comes back with
the plugins it had. There is no command yet to return one plugin to the
default. `GET /api/v1/devices/:device_id/plugins`
and `rust-connect plugins <device-id>` list every plugin with its state.

### Settings per device

Set on the web page's Settings tab, or with
`rust-connect settings <device-id>`:

- `--receive-folder <path>`: where the device's files go, `""` for
  Downloads again. If the folder cannot be written to later (a drive that is
  not plugged in), files go to Downloads. The packaged service may only write
  in the home directory, and its `/tmp` is its own. To allow a folder
  elsewhere, such as on a USB drive, create it, run
  `systemctl --user edit rust-connect`, add this and restart the service:

  ```ini
  [Service]
  ReadWritePaths="-/path/to/folder"
  ```
- `--clipboard-send on|off`: whether what is copied here goes to the device.
  Sending a text from the web page or with `rust-connect clipboard` still does.
- `--clipboard-send-passwords on|off`: whether that includes copies a
  password manager marked as secret (`x-kde-passwordManagerHint`, which
  KeePassXC and `wl-copy --sensitive` set). `pass` does not mark its copies, so
  they are sent like any other text. On X11 only `xclip` can see the mark;
  with `xsel`, `off` holds back every copy.
- `--clipboard-receive on|off`: whether what is copied on the device is put on
  the clipboard here (on). Turned off, `rust-connect clipboard take` still
  does, when you want it.
- `--clipboard-max-mb N`: the largest copied file or picture sent to the
  device or taken from it (50). Phones take only text.
- `--call-popup on|off`: show who is calling, with a button that silences the
  device, and tell you about a missed call (on).
- During a call on the device, with a choice for while it rings and another for
  once it is answered: `--call-ringing-pause on|off` and
  `--call-talking-pause on|off` pause what plays here (on), and
  `--call-ringing-volume keep|lower|mute` and
  `--call-talking-volume keep|lower|mute` keep this computer's volume, lower it
  or mute it (keep). `--call-talking-microphone on|off`
  mutes this computer's microphone (off). `--call-resume on|off` puts it all
  back afterwards (on). If the device disconnects during the call, the sound
  comes back under the same setting, and what was paused stays paused.
- Battery of the device: `--battery-low on|off` tells you when the device says
  it is low (on), `--battery-full on|off` when it is fully charged (off), and
  `--battery-at <percent>` when it has charged that far (0, do not). Each popup
  goes away once it is no longer true.
- `--ring-until-found on|off`: when the device looks for this computer, it
  rings until you press Stop in the popup or on the web page, press a key or
  move the mouse, look for it again on the device, or run `rust-connect found`
  (on). `off` plays the sound once. The outputs are turned up to 85% for it and
  back down after. A key or the mouse is noticed on GNOME and on Wayland
  desktops with `ext-idle-notify-v1` (KDE Plasma, sway, Hyprland). With version
  1 of that, they are not noticed while something keeps the screen on, such as
  a video.
- `--ring-sound <file>`: what this computer plays when the device looks for
  it, `""` for the default. A full path, or one that starts with `~/`. That is KDE Connect's own ring if the Oxygen
  sound theme is installed (`oxygen-sounds` on Fedora), and an alarm that
  comes with rust-connect if not. A file that will not play is followed by
  the default.
- For this computer's notifications, which the device gets once its
  `sendnotifications` plugin is on: `--notify-icon on|off` sends their picture
  (on), `--notify-text on|off` their text and not only the title (on),
  `--notify-min-urgency low|normal|critical` nothing less urgent (low), and
  `--notify-lasting-only on|off` none that go away after a time they set
  themselves (off). Most set none and leave it to the desktop: those are sent.
  `--notify-away-only on|off` sends them only while this computer is locked or
  has been left alone for 5 minutes (off). None is sent while "do not disturb"
  is on here. One that is dismissed here goes away on the devices that can do
  that (Android cannot), and one that a device dismisses goes away here. GNOME
  lets a program close only its own, so there it works for those of GTK
  programs, and it does not tell when you dismiss one of those yourself.
- `--screen-edge left|right|top|bottom`: the edge of the screen the pointer
  goes through to use the device with this computer's mouse and keyboard
  (left), once its `shareinputdevices` plugin is on. Give each device an edge
  of its own: two behind the same one both get what is typed.
- `--presenter-pointer red_dot|electric|mouse`: what the device moves here when
  it points at slides (a red dot).

`rust-connect notify-apps <device-id>` lists the applications that have shown
a notification here. With a name from that list, `--send off` keeps that
application's notifications from the device, and `--except <regex>` holds back
those whose title or text matches (`""` for none).

`rust-connect commands <device-id>` lists what the device can run here.
`add <name> <command>` adds one, `add <name> <command> --key <key>` changes it
and `remove <key>` removes it. Lock, restart, log out, power off and suspend
need only the name: `rust-connect commands <device-id> add lock`. A command
finds the device that started it in `RUST_CONNECT_DEVICE_ID`,
`RUST_CONNECT_DEVICE_NAME` and `RUST_CONNECT_DEVICE_TYPE` (`phone`, `tablet`,
…); the name is the device's own choice, so put it in quotes. Unpairing a device ends what it started.

All of this is kept in `device-settings.json` in the data directory until the
device is removed. The file is read at startup. If it is there and cannot be
read, nothing that is copied here is sent to any device and no device can run
a command until it is fixed or removed and the daemon is restarted.

## Security

- rustls TLS 1.2 with mutual authentication (server role requests the client
  certificate, mirroring Android's SslHelper)
- TOFU certificate pinning (SHA256 fingerprints), enforced during the TLS
  handshake in the custom certificate verifiers
- Short Authentication String (SAS) displayed at pairing, byte-for-byte
  compatible with Android's `PairingHandler.getVerificationKey`
- Payload (file) transfers over TLS, bounded to the declared `payloadSize`
- Auto-generated UUID API key on first run
- Input validation and pairing rate limiting (max 10 concurrent pending)

### Fuzzing

The wire parser (`PacketSerializer::deserialize`), the UDP identity
decode path, and the multipart share upload path are fuzzed with
cargo-fuzz (libFuzzer). The fuzz crate lives in
`fuzz/` (requires nightly, pinned there via `rust-toolchain.toml`):

```
cargo install cargo-fuzz
cd fuzz
cargo fuzz run packet_deserialize   # raw bytes -> deserialize (+ round-trip)
cargo fuzz run identity_packet      # discovery identity-packet decode path
cargo fuzz run share_multipart      # multipart share upload parsing
```

Seed inputs (valid identity/pair/ping/share packets plus boundary cases:
empty, 512 KiB limit, truncated JSON, deep nesting) live in
`fuzz/corpus/<target>/`; any crashes are written to `fuzz/artifacts/`.
CI runs a 60s smoke pass per target on PRs touching `src/protocol/` and a
weekly 10-minute run (`.github/workflows/fuzz.yml`).

## Project Structure

```
src/
  main.rs            Entry point
  lib.rs             Library root (the crate builds as both lib and bin)
  bootstrap.rs       Production wiring (AppState construction, desktop backends)
  daemon.rs          Service orchestration, reconnect, signal handling
  app.rs             Shared state (AppState)
  api/               REST API + SSE (router, handlers, auth, middleware, sse, openapi, ui)
  cli/               clap CLI and the client-mode subcommands
  device/            Device registry, lifecycle, event broadcasting
  protocol/          KDE Connect protocol (discovery, connection, pairing, packet, router, crypto, connection_loop, listener, payload_transfer)
  plugins/           Plugin system, 28 plugins (ping, battery, notification, sms, clipboard, share, mpris, telephony, pausemusic, connectivity, sftp, mousepad, lock, systemvolume, findmyphone, findthisdevice, presenter, contacts, runcommand, sendnotifications, remotekeyboard, digitizer, screensaver_inhibit, remotecommands, shareinputdevices, shareinputdevicesremote, virtualmonitor, mmtelephony)
  services/          Service manager and connection orchestration
  config/            Settings
  utils/             Errors, logging
tests/               Integration tests (API, protocol, CLI)
docs/reference/      Android upstream sources the implementation conforms to
docs/archive/        Historical planning documents
```

## Development

```bash
cargo test        # Run tests
cargo fmt         # Format
cargo clippy      # Lint
```

Live-device integration tests (require an Android device on adb):

```bash
RUST_CONNECT_TEST_USB=1 cargo test --test usb_integration -- --ignored --nocapture
```

## Thanks

- Han Ming ([@hanming5](https://github.com/hanming5)) fixed contact names with
  accents and other scripts
  ([#114](https://github.com/georgeglarson/rust-connect/pull/114)).
- Tom ([@TomSchimana](https://github.com/TomSchimana)) found that a connected
  phone kept the screen from locking, and tried the fix. Switching plugins on
  and off per device came out of that
  ([#102](https://github.com/georgeglarson/rust-connect/issues/102)).
- [@abdelkadouss](https://github.com/abdelkadouss) tried to build it on a Mac
  and reported what went wrong
  ([#37](https://github.com/georgeglarson/rust-connect/issues/37)).
- The people of [KDE Connect](https://invent.kde.org/network/kdeconnect-kde) and
  [GSConnect](https://github.com/GSConnect/gnome-shell-extension-gsconnect),
  whose protocol, ideas and translations this builds on. The translators are
  named in the files in [`po/`](po/).

Reports count as much as code. [CONTRIBUTING.md](CONTRIBUTING.md) says how to
take part.

## License

GPL-2.0-or-later (compatible with KDE Connect)
