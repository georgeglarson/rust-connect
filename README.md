# Rust Connect

KDE Connect for the Linux desktop, rewritten in Rust around a REST API. It works
with the KDE Connect app you already have on your Android phone.

![The web page with a conversation from a phone open](docs/images/web-page.png)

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
on the other). Reports of how they do are welcome. Bluetooth and the GSConnect
browser extension were tried with one phone, and are off until you turn them on.

You can use it from its web page, the icon in the tray, the command line,
keyboard shortcuts, a [Plasma widget](docs/desktop.md#the-panel-widget-for-plasma),
"Send to" in the file manager, or the [REST API](docs/api.md). Programs made for
KDE Connect's D-Bus interface [work with it too](docs/desktop.md#programs-made-for-kde-connect).

[docs/live-validation.md](docs/live-validation.md) says what was tried, with
real phones and with a virtual one, and
[docs/functional-coverage.md](docs/functional-coverage.md) where every feature
stands.

## Install

### Debian, Ubuntu and their relatives

Download the `.deb` from the
[latest release](https://github.com/georgeglarson/rust-connect/releases/latest),
then:

```bash
sudo apt install ./rust-connect_*_amd64.deb
systemctl --user enable --now rust-connect.service
```

It needs glibc 2.35 or newer: Debian 12, Ubuntu 22.04 or later. The second
command starts it now and at every login of yours. Anyone else who uses the
computer runs it once for themselves.

### Other distributions

The same release has the bare `rust-connect` binary (x86-64, glibc 2.35 or
newer). It needs libxkbcommon, which most desktops have (Fedora:
`dnf install libxkbcommon`; Arch: `pacman -S libxkbcommon`). Without it the
binary exits with
`error while loading shared libraries: libxkbcommon.so.0`.

Put it where your shell finds programs, and start it:

```bash
install -Dm755 rust-connect ~/.local/bin/rust-connect
rust-connect
```

If the shell does not find it, `~/.local/bin` is not in your `PATH`. Leave it
running and go on in a second terminal: the binary alone brings no service, menu
entry or shell completion. Building from source sets up all of it.

### From source

You need Rust 1.91 or newer, a C compiler, `pkg-config`, and the development
files of libxkbcommon (`libxkbcommon-dev` on Debian, `libxkbcommon-devel` on
Fedora). Then, in a checkout:

```bash
./packaging/install-user-service.sh
```

It builds a release binary into `~/.local/bin`, installs the service for your
user and starts it. Run it again to upgrade. For the phone's mouse and keyboard
you may need [one more step](docs/troubleshooting.md#the-phones-mouse-and-keyboard-do-nothing).

Run it as your own user, never as a system service: the notifications, the
clipboard, the pairings and the received files all belong to your desktop
session ([why](docs/configuration.md#why-a-user-service)).

## Pair a phone

1. Install KDE Connect on the phone and open it, on the same network as the
   computer.
2. Start "Rust Connect" from the applications menu, or run `rust-connect open`.
3. Choose the phone in the list and press Pair. Accept on the phone if both show
   the same code.

The phone is not in the list? It is almost always the
[firewall](docs/troubleshooting.md#phone-and-computer-never-see-each-other).
[docs/troubleshooting.md](docs/troubleshooting.md) has the rest: pairing, the
clipboard on Android 10 and later, remote input, certificates, logs.

## Use it

**On the web page.** The daemon serves it at <http://localhost:9090/>.
`rust-connect open` opens it signed in; opened any other way, it asks for the
[API key](docs/api.md#the-key) the first time. The settings of each device and of
this computer are there. The page is part of the program and loads nothing from
elsewhere.

**On the command line.** `<device>` is a device's name, its id, or the start of
its id.

```bash
rust-connect devices                        # what is there, and its state
rust-connect pair <device>                  # shows the code to compare
rust-connect ring <device>                  # find a lost phone
rust-connect share <device> photo.jpg       # or a link, or --text "some text"
rust-connect messages <device>              # its conversations
rust-connect notifications <device>         # what it shows, and how to answer
rust-connect clipboard send <device>        # what is copied here
rust-connect browse <device>                # its files, in the file manager
rust-connect commands <device> add lock     # let it lock this computer
rust-connect settings <device>              # show or change its settings
```

`rust-connect --help` lists the rest, and [docs/cli.md](docs/cli.md) explains
them.

**From your own programs.** Everything above goes through the REST API, with a
stream of events beside it:

```bash
printf 'X-API-Key: %s' "$(cat ~/.local/share/rust-connect/api_key)" |
  curl -H @- http://localhost:9090/api/v1/devices
```

[docs/api.md](docs/api.md) has more on the key, and how to get the full list of
calls.

## Documentation

- [Configuration](docs/configuration.md): the config file, the settings of each
  device, commands a phone may run
- [On the desktop](docs/desktop.md): clipboard, media players, file managers, the
  Plasma widget, Bluetooth, the browser extension, KDE Connect's own programs
- [Command line](docs/cli.md) and [REST API](docs/api.md)
- [Troubleshooting](docs/troubleshooting.md)
- [The protocol](KDECONNECT_PROTOCOL.md), as KDE Connect speaks it
- [Roadmap](ROADMAP.md) and [changelog](CHANGELOG.md)

## Languages

Popups, the tray, the command line, the launcher and the Plasma widget are in the
language of your desktop, the web page in the one of your browser, where there is
a translation; the rest is in English. Most of the translations were made by a
machine and no person has checked them yet. The short ones come from people who
translated KDE Connect and GSConnect. Corrections are welcome, also of one entry:
[docs/translating.md](docs/translating.md).

## Security

- Devices talk over TLS 1.2, each showing its certificate. The certificate of a
  paired device is pinned by its SHA-256 fingerprint and checked during the
  handshake.
- Pairing shows the same code on both sides, computed as KDE Connect does on
  Android.
- A device that is not paired can ask to pair, and nothing else.
- The API listens on this computer only unless you change that, and needs a key.
  The key is made on first run, kept in a file only you can read, and never
  logged.
- Once an hour it asks GitHub for the number of the latest version, and tells you
  if that is newer than yours. Nothing about your devices is sent, and
  nothing is downloaded or installed. To turn it off:
  `rust-connect computer --update-check off`, or "This computer" on the web page.

[SECURITY.md](SECURITY.md) has the known limits and how to report a problem, and
[docs/threat-model.md](docs/threat-model.md) the reasoning.

## Contributing

Reports count as much as code, above all from desktops and phones this has not
been tried with. [CONTRIBUTING.md](CONTRIBUTING.md) has how to build, test and
send a change.

Thanks to Han Ming, Tom Schimana and abdelkadouss for fixes and reports, and to
the people of [KDE Connect](https://invent.kde.org/network/kdeconnect-kde) and
[GSConnect](https://github.com/GSConnect/gnome-shell-extension-gsconnect), whose
protocol, ideas and translations this builds on. The translators are named in
the files in [`po/`](po/).

## License

GPL-2.0-or-later, compatible with KDE Connect.
