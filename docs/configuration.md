# Configuration

Most of what there is to set belongs to a device, and is on the web page's
Settings tab or in `rust-connect settings`. What belongs to this computer, such
as its name, Bluetooth or what tells you of a call, is under "This computer" on
the web page or in `rust-connect computer`; so is the hourly check for a new
version (`--update-check on|off`, on). The config file is for how the
daemon runs, and for commands and plugins of every device at once.

## The config file

`~/.config/rust-connect/config.toml`. It need not exist: what is missing has its
default. It is read once, when the daemon starts. A relative `data_dir` or
`cert_dir` is in your home directory.

| Key | Default | |
|---|---|---|
| `device_name` | the host name | The name other devices show. A name given on the web page or with `rust-connect computer --name` is used instead. |
| `tcp_port`, `udp_port` | 1716 | Where devices connect, and where they are looked for |
| `data_dir` | `~/.local/share/rust-connect` | Identity, pairings, settings, the API key |
| `cert_dir` | `certs` in the data directory | This computer's certificate and those of paired devices. Up to 0.6.0 they were at `~/.local/share/rust-connect/certs` even with another `data_dir`. A data directory in use since then that has no `certs` stays with those, so that nothing has to be paired again. |
| `log_level` | `info` | `trace`, `debug`, `info`, `warn` or `error` |
| `log_max_files` | 24 | How many log files are kept; each is for one hour |
| `idle_timeout_secs` | 0 | End a connection that was silent this long; 0 never does |
| `api_enabled` | `true` | The REST API, which the web page and the command line need |
| `api_port` | 9090 | |
| `api_bind` | `127.0.0.1` | The address the API listens on. `0.0.0.0` opens it to your network. |
| `api_keys` | none | Keys of your own choosing, in place of the one made on first run |
| `allowed_origins` | none | Web origins that may call the API. `"*"` lets every web page try. |
| `ui_enabled` | `true` | The web page |

### `[runcommand]`: commands every device can run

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

- `key`: what the phone sends back to run it. It must be unique in the list.
- `name`: what the phone shows.
- `command`: run with `/bin/sh -c`.

An entry with an empty `key`, `name` or `command` is skipped with a warning when
the daemon starts. Of two with the same key the first is kept. A command of the
device's own with the same key is used instead.

### `[plugins]`: turn plugins on or off

```toml
[plugins]
enable = []    # names to turn on that are off by default
disable = []   # names to turn off
```

`rust-connect plugins <device-id>` lists the names. As in KDE Connect,
`screensaver-inhibit`, `sendnotifications` and `shareinputdevices` are off
unless you turn them on, and every other plugin is on.

What counts for a device, in this order:

1. what was set for the device, on the web page or with
   `rust-connect plugin <device-id> <name> on|off`
2. `disable` in the config file, which wins over `enable`
3. `enable` in the config file
4. the plugin's default

What was set for a device is kept in `plugin-settings.json` in the data directory
until the device is removed. As in KDE Connect, unpairing keeps it, so a device
paired again comes back with the plugins it had. There is no command yet to
return one plugin to its default.

## Settings per device

On the web page's Settings tab, or with `rust-connect settings <device-id>`. The
default is in brackets.

- `--receive-files on|off`: take files from the device (on).
- `--receive-folder <path>`: where the device's files go, `""` for
  Downloads again. `%1` in it stands for the device's name. If the folder cannot be written to later (a drive that is
  not plugged in), files go to Downloads. The packaged service may only write
  in the home directory, and it cannot write to `/tmp`. To allow a folder
  elsewhere, such as on a USB drive, create it, run
  `systemctl --user edit rust-connect`, add this and restart the service:

  ```ini
  [Service]
  ReadWritePaths="-/path/to/folder"
  ```
- `--open-links never|links|text`: which links from the device open by
  themselves: none, those shared as links, or also one at the end of a text
  (links).
- `--mount-files on|off`: mount the device's files whenever it connects (off).
- `--contacts-from phone|computer`: whose contacts name the people in the
  device's messages (phone).
- `--clipboard-send on|off`: whether what is copied here goes to the device (on).
  Sending a text from the web page or with `rust-connect clipboard` still does.
- `--clipboard-send-passwords on|off`: whether that includes copies a
  password manager marked as secret (`x-kde-passwordManagerHint`, which
  KeePassXC and `wl-copy --sensitive` set) (on). `pass` does not mark its copies, so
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
- `--show-players on|off`: what plays on the device is a player of this desktop,
  for media keys, the panel and the lock screen (on).
- `--share-players on|off`: the device sees and controls what plays here (on).
- `--unlock-computer on|off`: let the device unlock this computer, not only lock
  it (off).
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
  it: a full path, or one that starts with `~/`; `""` for the default. The
  default is KDE Connect's own ring if the Oxygen sound theme is installed
  (`oxygen-sounds` on Fedora), and an alarm that comes with rust-connect if
  not. A file that will not play is followed by the default.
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

### Notifications of some applications only

`rust-connect notify-apps <device-id>` lists the applications that have shown
a notification here. With a name from that list, `--send off` keeps that
application's notifications from the device, and `--except <regex>` holds back
those whose title or text matches (`""` for none).

### Commands a device can run

`rust-connect commands <device-id>` lists what the device can run here.
`add <name> <command>` adds one, `add <name> <command> --key <key>` changes it
and `remove <key>` removes it. Lock, restart, log out, power off and suspend
need only the name: `rust-connect commands <device-id> add lock`. A command
finds the device that started it in `RUST_CONNECT_DEVICE_ID`,
`RUST_CONNECT_DEVICE_NAME` and `RUST_CONNECT_DEVICE_TYPE` (`phone`, `tablet`,
…); the name is the device's own choice, so put it in quotes. Unpairing a device
ends what it started.

The list is made here, never on the phone; "Add a command" on the phone opens
the web page on this computer. A connected device has every change at once,
another when it connects. A device with no commands has every request refused.

Commands run with `/bin/sh -c` for as long as they need, at most 32 at once. The
packaged service has them run outside its own limits, so Flatpak and `/tmp` work,
and `sudo` where it needs no password: there is no terminal to ask for one. They
end when the service is stopped or restarted; what a finished command left in the
background goes on. The
phone's Run Command screen shows the output while it comes (the first 64 KB of
each stream). Its stop button ends the commands that phone started; pressing it
again forces them to.

### Where it is kept

All of this is kept in `device-settings.json` in the data directory until the
device is removed. The file is read at startup. If it is there and cannot be
read, nothing that is copied here is sent to any device and no device can run
a command until it is fixed or removed and the daemon is restarted.

## Why a user service

Three parts of the daemon only work inside your desktop session:

- Desktop notifications go through the session DBus, and the record of which
  phone notifications are already on screen lives in the session's runtime
  folder (`$XDG_RUNTIME_DIR/rust-connect/`).
- The identity and paired-device state live in `~/.local/share/rust-connect`
  (`certs/own.crt`, `certs/own.key`, `device_id`, `paired.json`, `plugin-settings.json`, `device-settings.json`).
- Received files land in `~/Downloads`, or in the folder set for the device.

A system service with `ProtectHome=yes` sees none of that. It would make a new
identity on every start and lose every pairing without a word.
