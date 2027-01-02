# Troubleshooting

First-run and common issues, observed during live validation. Symptom → cause
→ fix. Defaults: data dir `~/.local/share/rust-connect`, config
`~/.config/rust-connect/config.toml`, API on `127.0.0.1:9090`.

## Phone and computer never see each other

Almost always the firewall: discovery (UDP broadcast) and the link (TCP)
both need ports 1716–1764. The `.deb` brings an entry for ufw and firewalld;
firewalld knows KDE Connect, which uses the same ports, on its own as well:

```bash
# ufw
sudo ufw allow "Rust Connect"

# firewalld (after the .deb: rust-connect in place of kdeconnect)
sudo firewall-cmd --permanent --add-service=kdeconnect
sudo firewall-cmd --reload
```

Installed from source, with ufw: `sudo ufw allow 1714:1764/udp` and the same
with `/tcp`.

Both devices must be on the same network — see the last section.

## The phone does not come back over Bluetooth

After Bluetooth was turned off and on again on the phone, KDE Connect there may
not offer itself over Bluetooth any more: nothing here can reach it then. It
does so again when the phone's network changes, for example when Wi-Fi is turned
off and on.

`rust-connect computer` says after "bluetooth" if something is wrong on this
side. Version 0.7.0 and earlier said "UUID already registered" there with
BlueZ 5.64 or newer, and could not use Bluetooth: update.

## Pairing request "never arrives" on the phone

It did — as a **silent notification** in the Android notification shade, not a
pop-up. Pull down the shade and look for the KDE Connect notification with
Accept/Reject actions.

Pairing windows are short: 25 s incoming, 30 s outgoing. If one expires, just
request again — nothing is broken.

While a request is pending, the verification key (SAS) is shown in the
phone's pairing dialog and via the API; the two must match before you accept:

```bash
curl -H "X-API-Key: $(cat ~/.local/share/rust-connect/api_key)" \
    http://127.0.0.1:9090/api/v1/devices/DEVICE_ID
# -> "verification_key": "AB12CD34" (present only while pairing is pending)
```

## Phone→desktop clipboard doesn't sync (Android 10+)

Android 10 and later stop apps from reading the clipboard in the background.
Desktop→phone works at any time; for the other direction the KDE Connect app
needs either a tap or two extra permissions.

**With a tap, nothing to set up:** copy, then use "Send clipboard" in KDE
Connect's permanent notification or its quick settings tile.

**Automatic:** the app can watch the phone's log for a copy and read the
clipboard then. Android only lets you allow that over
[adb](https://developer.android.com/tools/adb), with the phone on USB and USB
debugging on:

```bash
adb shell pm grant org.kde.kdeconnect_tp android.permission.READ_LOGS
adb shell appops set org.kde.kdeconnect_tp SYSTEM_ALERT_WINDOW allow
adb shell am force-stop org.kde.kdeconnect_tp
```

Then open KDE Connect on the phone. When Android asks whether it may read the
device logs, allow it; that answer is for one time, so it can ask again later.
Both permissions are needed: without the second, Android blocks the window the
app opens for a moment to read the clipboard, and `adb logcat` shows
"Background activity launch blocked".

To undo it:

```bash
adb shell pm revoke org.kde.kdeconnect_tp android.permission.READ_LOGS
adb shell appops set org.kde.kdeconnect_tp SYSTEM_ALERT_WINDOW default
```

## The phone's mouse and keyboard do nothing

The daemon takes the first of these that the computer has:

1. The compositor's own way (sway, Hyprland and others built like them, also
   KDE Plasma where it allows it). Nothing to set up.
2. `/dev/uinput`, on X11 and where the first is missing. The `.deb` sets it up.
3. The desktop's permission prompt (GNOME, KDE Plasma). It comes up when the
   phone first moves the mouse or types. Say yes, and do it again on the phone.
   After a no it asks again at the earliest a minute later.

See which one it found, and what went wrong:

```bash
journalctl --user -u rust-connect EVENT=input_ready EVENT=input_unavailable EVENT=input_failed -n 5
```

Started by hand instead of as a service, it says so in its terminal.

To allow `/dev/uinput` without the `.deb`, also for a phone's drawing tablet:

```bash
sudo modprobe uinput
echo uinput | sudo tee /etc/modules-load.d/uinput.conf   # persist across boots
echo 'KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"' |
  sudo tee /etc/udev/rules.d/70-rust-connect.rules
sudo udevadm control --reload && sudo udevadm trigger --sysname-match=uinput
```

This lets every program of whoever is logged in type and move the mouse. The
daemon looks for it again every 3 s, so nothing has to be started again.

### Some characters are missing

The daemon types with the keyboard layout that is set. On X11 it gives a
character without a key one (needs `xmodmap` and `xkbcomp`). With `/dev/uinput`
on Wayland it asks the desktop's prompt for those: Plasma types all of them,
GNOME those of the current layout. Programs for X11 do not get them on Plasma;
use the clipboard there. `input_untypable` in
the log means that neither was there.

## Another computer does not become a monitor

- The computer whose desktop it shows needs KRDP (`krdpserver`), the other one a
  program for remote desktops, such as KRDC. Connect the two anew after
  installing one: they tell each other only then.
- KRDP waits for the other computer on TCP port 5901, or the next free one,
  which the firewall has to let in: `sudo ufw allow 5901:5910/tcp`.
- KRDC opens, but its picture is garbled: seen on computers without a graphics
  card, also with KDE Connect's own monitor. FreeRDP showed the picture there.
- KRDP needs a desktop that can make virtual monitors, as Plasma can. What it
  said when it ended:

```bash
journalctl --user -u rust-connect EVENT=krdp_ended EVENT=virtual_monitor_failed -n 5
```

Other users of the computer can read KRDP's password in the list of programs
while the monitor is in use. It is another one each time.

## Clipboard sync does nothing on the desktop

```bash
journalctl --user -u rust-connect EVENT=clipboard_backend_ready EVENT=clipboard_backend_unavailable EVENT=clipboard_watcher_unavailable -n 2
```

`rust-connect status` and the web page say when there is a desktop that the
service is not connected to. That takes a minute or two, and up to ten more on a
page that is already open. Restart it then:
`systemctl --user restart rust-connect`. If you started the program yourself and
not as a service, stop it and start it again from the desktop.

The log shows how the last start went. "No usable session clipboard" means the
daemon found none: it keeps what the phone sends and serves it over
`GET /api/v1/clipboard`, but does not touch the desktop's clipboard. Two
causes:

- **A missing tool.** Wayland needs `wl-copy` and `wl-paste` (the
  `wl-clipboard` package). X11 needs `xclip` or `xsel`. GNOME on Wayland
  needs one of these too: with `wl-clipboard` alone the clipboard only goes from
  the phone to the desktop, and the log has `clipboard_watcher_unavailable`.
  After installing one, start rust-connect again:
  `systemctl --user restart rust-connect`.
- **The window manager does not tell systemd where the screen is.** The service
  looks for `WAYLAND_DISPLAY` or `DISPLAY` in systemd's user environment
  (`systemctl --user show-environment`), and starts anew once there is a
  desktop. GNOME, Plasma and most others put them there. Where they are missing,
  do it in the desktop's own startup, for example in sway's config:

  ```
  exec systemctl --user import-environment WAYLAND_DISPLAY DISPLAY
  ```

A machine without a graphical session has no clipboard to sync.

## API returns 401 / how to authenticate

The API key is an auto-generated UUID, stored owner-only (0600) at
`~/.local/share/rust-connect/api_key`:

```bash
KEY=$(cat ~/.local/share/rust-connect/api_key)
curl -H "X-API-Key: $KEY" http://127.0.0.1:9090/api/v1/devices
```

For the SSE event stream (`GET /api/v1/events`) — where browser
`EventSource` can't set headers — `?api_key=$KEY` works too.

The API binds `127.0.0.1` by default. Setting `api_bind = "0.0.0.0"` in
config.toml exposes it on the LAN, which turns it into a remote control surface
for your desktop (clipboard, notifications, input injection, file transfer):
anyone who reaches port 9090 with the key has full control. Only do this on a
network you trust, and treat the key as a secret.

## A log for a report

```bash
rust-connect report start
# do what does not work
rust-connect report save
```

or "Help and about" on the web page. It is detailed whatever `log_level` is,
is kept in memory until then (the last 8 MB of it) and ends with a restart.
The names of this computer, its user and the devices are left out. Look
through it before you give it away: the names of files and of what is played
can be in it, and so can network addresses.

## Where are the logs?

```bash
journalctl --user -u rust-connect -f                 # systemd journal
ls ~/.local/share/rust-connect/daemon.*.log          # rotating daemon logs
```

File logs rotate hourly, 24 files kept (`log_max_files` in config.toml).

Under systemd the daemon logs straight to the journal as structured
records, so the `event` field every log line carries is a journal field
you can match on instead of grepping rendered text:

```bash
journalctl --user -u rust-connect EVENT=split_brain_suspected
journalctl --user -u rust-connect EVENT=send_failure_teardown --since today
journalctl --user -u rust-connect -o json | jq -r '[.EVENT, .DEVICE_ID, .MESSAGE] | @tsv'
```

The default level comes from `log_level` in config.toml. To raise one
crate for a while without editing the config, give the unit a drop-in and
remove it when you are done — a trace-level drop-in left in place wrote
three million journal lines a day:

```bash
systemctl --user edit rust-connect     # add: [Service] / Environment=RUST_LOG=info,mdns_sd=debug
systemctl --user restart rust-connect
```

## Service doesn't start on boot / dies at logout

The installer runs `systemctl --user enable --now rust-connect`, but a user
service only runs while you're logged in:

```bash
systemctl --user enable --now rust-connect   # not enabled at all
sudo loginctl enable-linger "$USER"          # headless: run without a session
```

Without linger, systemd stops the service when your last session ends.

## Certificate problems

Certificates live in `~/.local/share/rust-connect/certs/`: your identity is
`own.crt` + `own.key`, each paired device is `<device_id>_peer.crt`.

- **Expiry**: your own certificate is valid from 1 year before issuance to 10
  years after (matching Android). An expired one is regenerated automatically
  at startup — no action needed.
- **Fingerprint mismatch on connect**: the peer presented a different
  certificate than the pinned one (TOFU) — usually the device was reinstalled
  or reflashed and minted a new identity. If you expected that, reset the trust
  and pair again:

```bash
curl -X DELETE -H "X-API-Key: $(cat ~/.local/share/rust-connect/api_key)" \
    http://127.0.0.1:9090/api/v1/devices/DEVICE_ID/unpair
rm ~/.local/share/rust-connect/certs/DEVICE_ID_peer.crt
systemctl --user restart rust-connect
```

If you did **not** expect the identity to change, don't re-pair — an
unexplained mismatch is exactly what the pinning exists to catch.

## Discovery can't work on this network

Devices never appear even with the firewall open: the network blocks broadcast
or client-to-client traffic — client-isolated Wi-Fi (guest nets, campus APs),
VPNs that capture all traffic, or devices on different VLANs/subnets.

If plain host-to-host traffic is allowed, add the device's IP address (shown in
the KDE Connect app) under "This computer" on the web page, or with:

```bash
rust-connect computer --add-address 192.168.1.50
```

This computer then announces itself to that address every 30 seconds until the
device connects, also after a restart. The device has to listen, so the KDE
Connect app must be open or running in the background. The link is as secure as
one that was discovered. A paired device is also looked for at the address it
had last.

Devices that are not paired and no longer find this computer: check that "New
devices can find it" is on. It turns itself off, with a popup that offers to
turn it on again, when four devices that are not paired are connected at once.

If client isolation blocks direct connections too,
there is no workaround on that network; move both devices to the same
non-isolated network.

## SFTP browsing — `browse_sftp` is unavailable or the mount fails

The SFTP mount is the only feature that needs a **local** tool beyond the
daemon itself: it spawns `sshfs` (and unmounts via `fusermount3` /
`fusermount`). The daemon reports backend availability honestly — when
either is missing, `/api/v1/tools` lists `browse_sftp` with
`available: false` and the `POST /devices/{id}/sftp/mount` endpoint
returns HTTP 503.

Install the prerequisite packages:

```bash
# Debian / Ubuntu
sudo apt install sshfs fuse3

# Fedora
sudo dnf install fuse-sshfs fuse3

# Arch
sudo pacman -S sshfs fuse3
```

The `.deb` recommends `sshfs`, which needs `fuse3`, so `apt install` brings both
unless it was told to leave recommended packages out. Nothing has to be
restarted after installing these two. To check:

```bash
which sshfs fusermount3          # both must be found
curl -H "X-API-Key: $(cat ~/.local/share/rust-connect/api_key)" \
    http://127.0.0.1:9090/api/v1/tools | jq '.data.tools[] | select(.name=="browse_sftp")'
# -> "available": true
```

### `fusermount3: mount failed: Operation not permitted`

`fusermount3` needs to become root, and a sandboxed service prevents that.
The packaged unit sets `RUST_CONNECT_MOUNT_OUTSIDE_SANDBOX=1`, and the
daemon then has your systemd run the mount outside the sandbox with
`systemd-run --user`. If you see this error:

- use the packaged unit, or add that variable to your own;
- check that `systemd-run` is installed, from systemd 236 or newer (only
  262 has been tested). Without it `browse_sftp` is
  unavailable and the log says `sftp_launcher_missing` at startup;
- remove an old `rust-connect.service.d/sftp-fuse.conf` drop-in. Earlier
  versions documented it; it does not help and it weakens the sandbox.

### Where the mount appears and why it disappears

The phone's files are in a folder with its name:

```
$XDG_RUNTIME_DIR/rust-connect/devices/<name>/
```

Without `XDG_RUNTIME_DIR` that is `<data_dir>/devices/<name>/`; `<data_dir>` is
`~/.local/share/rust-connect` unless the config names another.

It holds a link for each storage the phone offers, or is that storage when
there is only one, and it is in the side panel of GTK's file managers (Files,
Nemo, Thunar) and KDE's (Dolphin). The links lead to the mount itself,
`<data_dir>/mounts/sftp-<device_id>/`, which shows the phone's file system
from the top: Android lets nobody list that, only the storages below it.
Neither place can be chosen. The mount is released, and the folder goes, on:

- device disconnect (`on_disconnected`)
- unpair (`DELETE /devices/{id}/unpair`)
- device deletion (`DELETE /devices/{id}`)
- daemon shutdown (after `stop_services` runs, so no new mount
  requests race in)
- daemon startup — any stale mount left by a previous crash is
  released by `startup_sweep` before the API server starts accepting
  requests

If a mount is left in place after a crash, the next boot will clean it
up; you don't need to do anything.

### Credentials are never persisted

`kdeconnect.sftp` packets carry the SFTP password in memory only.
After a daemon restart the desktop has no way to mount anything until
the phone re-sends the credentials — the **deliberate** behavior. The
phone's Android app sends a fresh `kdeconnect.sftp` packet every time
the SFTP browsing session is requested, so a re-request from the UI is
enough to restore access. The password never appears in:

- process argv (sshfs is invoked with `-o password_stdin` and the
  password travels on stdin; see the `mounter.rs` doc comment + the
  upstream citation)
- env vars (the runner never sets the password as an env var)
- the API response (the `get_sftp_info` handler omits the field; a
  regression test pins this)
- log lines (a custom `Debug` on `SftpConnectionInfo` redacts the
  password as `***redacted***`; the `sftp_connected` log line does not
  carry the field)
- the filesystem (no `password` file is written; mounts dir is
  created on demand and the password is dropped on every cleanup leg)

### Why a mount failed

A popup says so, as do `rust-connect browse` and the web page.
`POST /devices/{id}/sftp/browse`, which they use, answers 503 with the reason.
The older `POST /devices/{id}/sftp/mount` returns HTTP 200 with `mount_state: "failed"` and the
sshfs stderr in the `error` field of the response body, e.g.:

```json
{
  "status": "ok",
  "data": {
    "device_id": "...",
    "mounted": false,
    "mount_state": "failed",
    "mount_point": "/home/.../mounts/sftp-...",
    "error": "remote host has changed"
  }
}
```

This is a deliberate departure from "log and 500" — the caller (the
web UI, an MCP agent) needs the reason to surface a useful message
without parsing daemon logs.
