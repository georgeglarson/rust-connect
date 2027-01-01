# On the desktop

How rust-connect fits into the programs you already use. The settings named here
are explained in [configuration.md](configuration.md#settings-per-device).

## The clipboard

The clipboard is shared in both directions, on Wayland through `wl-copy`/`wl-paste` (the `wl-clipboard` package) and on X11
through `xclip` or `xsel`. Between computers it also carries one copied file or
a picture (not with `xsel`). GNOME tells only X11 programs what is copied, so
there it needs `xclip` or `xsel` on Wayland too. The service starts anew when you log
in to a desktop, to be part of it; that needs `WAYLAND_DISPLAY` or `DISPLAY` in
systemd's user environment, where most desktops put them
([if yours does not](troubleshooting.md#clipboard-sync-does-nothing-on-the-desktop)).
Without a desktop it keeps what the phone sends for the REST API, and logs that.

On Android 10 and later, text copied on the phone arrives on its own only after
two permissions are granted over adb; see
[the steps](troubleshooting.md#phonedesktop-clipboard-doesnt-sync-android-10).

## Media players

The phone sees the players of your desktop that speak MPRIS, with
what is playing, and can play, pause, skip, seek and set the volume.
The other way round, what plays on a device is a player here, with its picture,
for media keys, the panel and the lock screen. `--share-players` and
`--show-players` turn each way off.

It needs a session D-Bus. Without one the phone sees an empty list of players,
and the log says so.

## Volume and sound

The phone can change the volume of this computer, and a call can pause, lower or
mute what plays here. Volume and muting need `pactl`, which comes in the package
`pulseaudio-utils` and works with PipeWire as well. A fresh Ubuntu has it only
with the `.deb`. After installing it yourself, start the service again:
`systemctl --user restart rust-connect`.

## The phone as mouse and keyboard

They reach the desktop through the compositor where it allows that (sway and its
relatives), else through `/dev/uinput`, else after the desktop's permission
prompt (GNOME, KDE Plasma). The `.deb` sets up `/dev/uinput`; from source, see
[troubleshooting](troubleshooting.md#the-phones-mouse-and-keyboard-do-nothing).

Plasma takes characters that no key has as text, for which it asks for permission
once, also with `/dev/uinput`. Programs for X11 do not get those.

Where the permission prompt is the way in, GNOME types only characters that are on
the current keyboard layout: an `é` from the phone is lost on a US layout. Switch to
a layout that has it, or send the text with the clipboard.

With `shareinputdevices` on for another computer, the pointer goes over to it at
the edge of the screen. The desktop asks first whether the input may be captured;
GNOME remembers the answer. After a no, turn the plugin off and on to be asked again.

## The applications menu and file managers

"Rust Connect" in the menu opens the web page signed in.

"Send to" in Nautilus, Nemo and Caja needs their Python extensions, a package
called `python3-nautilus` (or `-nemo`, `-caja`; `nautilus-python` on Fedora).
Restart the file manager after installing.

Both start `rust-connect open [file or link...]`, whose questions and outcomes
are popups. Without `--device <device-id>` it sends to the only device there is,
or asks which.

## The panel widget for Plasma

It shows your devices with their battery and signal, their notifications to
answer or dismiss, and their commands. It sends files dropped on a device, types
on it, rings it and opens its files and messages. Right-click the panel, choose
"Add Widgets" and look for Rust Connect; in the system tray it is under "Entries"
in the tray's settings. It needs Plasma 6.2 or newer. With the widget you may not
want the tray icon as well: turn that off in the settings on the web page.

## Programs made for KDE Connect

The daemon answers on the session bus as `org.kde.kdeconnect`, with the objects
and methods of KDE Connect's own daemon. Its Plasma widget, its messages app
and main app, `kdeconnect-cli` and your scripts work with it as they are.
Settings that KDE's programs write to its configuration files do not count
here: use the web page. One daemon at a time can have the name: while
`kdeconnectd` runs, they reach that one, and this one takes over when it ends.
Both can run; this one then uses another network port. To keep `kdeconnectd`
from starting at login:

```bash
systemctl --user mask --now app-org.kde.kdeconnect.daemon@autostart.service
```

## Bluetooth

A device connects over Bluetooth where there is no network in common. Pair the
two in the Bluetooth settings of both, turn it on in KDE Connect on the device,
and here with:

```bash
rust-connect computer --bluetooth on
```

or under "This computer" on the web page. The network is used wherever there is
one: it is much faster, and the files of a phone can only be browsed over it.
When the network goes away it can take half a minute until the device is
connected over Bluetooth. It needs the BlueZ service (the package `bluez`),
which most desktops bring. `--lan off` turns the network off.

## Links from the browser

The GSConnect extension, for
[Firefox](https://addons.mozilla.org/firefox/addon/gsconnect/) and for
[Chrome and its relatives](https://chromewebstore.google.com/detail/gsconnect/jfnifeihccihocjbfcfhicmmgpjicaec),
has a button in the toolbar that sends the page to a device, or starts a text
message with the address of the page. In Firefox a right click does the same with a link or a
picture; the extension for Chrome has no such menu. It works with this daemon
after:

```bash
rust-connect computer --browser on
```

or "Send pages and links from the browser" under "This computer" on the web
page. Turn it off and on again after installing another browser. GSConnect
itself then no longer gets what these browsers send. A browser from Flatpak or
Snap may not be able to start programs outside its sandbox.
