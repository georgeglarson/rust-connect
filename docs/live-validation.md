# Live device validation

Results from hands-on testing against real hardware, newest first. The
point of this file: protocol-conformance claims in this repo are backed by
observed behavior against real devices, not only by loopback tests.

## 2026-12-21 — two Plasma computers

Two virtual machines with the Fedora 45 KDE live image (Plasma 6.8.1, Wayland,
PipeWire, no graphics card) and a cable between them: a release build of this
branch on one, KDE Connect 26.08.2 on the other, and then this program on both.
A window that writes down what it is sent stood in for a program. The rare cases
came from a pretend phone, a script that speaks the protocol.

With KDE Connect on the other computer:

| Checked | Observed |
|---|---|
| Locking | Both ways, the screen really locked, and each knew the state of the other. Unlocking from there was refused until allowed |
| Commands | Both ways. Those of this computer now run as in the user's own session |
| Volume | Both ways, read on the computer it was set on |
| Clipboard | Both ways, with letters outside ASCII |
| Holding off the screen lock | Listed by Plasma while a device is connected, and not once it was turned off |
| Over the screen edge to KDE Connect, and back | Movement, left, right and middle button, wheel, keys; the local window got none of it, and the pointer came back |
| Over the edge from KDE Connect, and back | The same. A middle click arrives twice, as KDE Connect sends it twice |
| Extra monitor | A second output of 1280x800 appeared on either side and went away again. FreeRDP showed its picture; KRDC garbled it, that of KDE Connect too |

With this program on both: pairing, clipboard, 50 MB (SHA-256 equal), a command,
volume, locking, the screen edge and the extra monitor.

| Checked | Observed |
|---|---|
| Pen | Position, pressure, the eraser and lifting it, in a window |
| Another address | Back in 1 to 2 seconds |
| Deep sleep | The clipboard went over again 8 seconds after waking |
| Many announcements at once | 60: all read. 3000: the queue kept a third, and the service went on |
| A file of unknown size | 3 MB, SHA-256 equal; cut off without the end of TLS it was refused |
| A file nobody collects | Given up after 30 seconds, with a message |
| A device that announces nothing | Keeps what it could do |

Found and fixed: the pointer could not come back from KDE Connect; a lock was
reported as failed; commands could not use `sudo`, Flatpak or `/tmp`; a middle
click made here was sent twice (KDE Connect still sends its own twice); the first
crossing after a start came in at the wrong height.

Not checked: a real mouse, a modem, a graphics card, a network that refuses long
announcements.

## 2026-12-20 — GNOME 51.2 and Plasma 6.8.1

GNOME ran without a screen in a sandbox, Plasma in a virtual machine. The other
device was a second copy of this program and, on Plasma, KDE Connect too. No
phone took part.

| Checked | Observed |
|---|---|
| GNOME | Pairing with the popup, ping, files, notifications to devices, do not disturb, typing and pointing with GNOME's question (remembered after a restart), shortcuts, the pointer over the screen edge and back, media, the tray menu with the AppIndicator extension |
| Plasma | Pairing, ping, files, clipboard, typing with two layouts, volume, the tray menu |

What broke was fixed in #205, #207 and #208. Letters that are not on the keyboard
layout are dropped by GNOME itself (`docs/desktop.md`). Not checked: the lock
screen of GNOME, a phone on either.

## 2026-12-19 — Bluetooth and the browser extension, with a Galaxy A15

KDE Connect 1.37.6 on Android 16, and a Fedora 45 laptop with sway and BlueZ
5.88. The browsers ran with a profile of their own. What the phone showed was
read from the phone.

**Bluetooth**, with a build of `f0277f3f` and the phone's Wi-Fi off, no other
network on it:

| Checked | Observed |
|---|---|
| Turning it on | 0.7.0 could not: BlueZ has refused a second profile for a service since 5.64. Fixed here; on, off and on again |
| Wi-Fi goes away | Connected over Bluetooth 31 and 41 seconds later, most of it until the old link was known to be dead |
| Wi-Fi comes back | On the network 5 seconds later |
| Ping, battery | Its text, with an umlaut, on the phone; the level the phone gives itself |
| Clipboard | Both ways, with an umlaut |
| Notification from the phone | In the list here |
| Files | 1 MB to the phone in 8 seconds, 700 KB from it in 5, SHA-256 equal |
| Bluetooth off and on at the phone | Not back within 45 seconds: the app did not offer its service again ("No SDP records found"), also not when it was opened. The next change of network had it back |

Not checked: a device that calls this computer, as the phone was always called
first; another computer.

**The GSConnect extension**, version 8, in Firefox with 0.7.0 and in Chromium with
the build above:

| Checked | Observed |
|---|---|
| Firefox 162, right click | The page, a link (with an encoded umlaut and a fragment) and a picture's address arrived as they were |
| Firefox, "Send SMS" | A new message to write from the phone chosen, with the link in it; none was sent |
| Firefox, the button in the toolbar | Both phones listed, the page sent |
| A phone that loses its connection | Gone from the menu, and back with it |
| Chromium 159 | Both phones listed, the page sent, a text message begun. Its popup was opened as a page, since the screen without a seat had no active window; there is no menu for a right click in this version |
| The browser closed | Its helper program ends |

## 2026-12-14 — Galaxy A15 and Galaxy S21 Ultra 5G, the released app

The two phones on the same Wi-Fi as a Fedora 45 laptop with sway, which ran a
release build of `5bc768e` in place of 0.4.0. KDE Connect 1.37.6 on Android 16
(A15) and Android 15 (S21). Both phones came back by themselves after the
change of program, still paired. What a phone showed was read from the phone:
its notifications, its screen, and the checksums of its files.

| Checked on both phones | Observed |
|---|---|
| Ping | Its text in a notification on the phone |
| Battery | The level the phone gives itself, and charging |
| Clipboard to the phone | Pasted into a text field there, with an umlaut |
| Clipboard from the phone | A15: with "Send clipboard" in the app. S21: by itself after copying, as the app may read the phone's log there |
| A file to the phone | 5 MB, an umlaut and a space in its name, SHA-256 equal |
| A file from the phone | 3 MB with "Send files" in the app, SHA-256 equal |
| Notification to the phone | Shown, with "Receive notifications" on in the app and "sendnotifications" on here; both are off at first |
| Notification from the phone | In the list and as a popup on the desktop; cleared on the phone from here |
| Unpairing | A15: from here. S21: from the app. Both sides unpaired, a ping refused, still connected |
| Pairing again | A15: asked from here, `DE63CAB3` on both. S21: asked on the phone, `B6B90E64` on both. The settings of the device here and the plugin switches in the app were as before |

A ping sent 5 seconds after pairing with the A15 took 4.7 seconds to show. The
phone was putting together all its contacts, which it is asked for after
pairing, and takes the next packet when it is done. Other pings showed within a
second.

## 2026-12-14 — a virtual Android phone with the stock app, over Wi-Fi

**What this is, and is not.** An Android 14 emulator (`sdk_gphone64_x86_64`)
with KDE Connect 1.37.6, the released application, copied from a phone. It
joined a network of its own as a separate device (phone `192.168.77.95`,
computer `192.168.77.1`, IPv6 beside it), so finding, pairing, TLS and files
took the same way as with a phone. The computer was a private desktop: sway
without a screen, D-Bus, PipeWire with a pretend loudspeaker, and a notification
server that writes down what it is asked to show. It is neither a Galaxy phone
nor a Plasma or GNOME desktop: the cells of those devices stay open. The daemon
was a release build of `077cebc` and, for what that run found, of the fixes.

### Finding and pairing

| Checked | Observed |
|---|---|
| Finding each other | By themselves in seconds; with broadcasts and mDNS blocked, at the last known address, IPv4 or IPv6; with IPv4 blocked, over IPv6, and a file was sent over it |
| A phone that cannot be dialed | TCP to the phone was refused by a firewall. It announced itself, our dial failed, its address was sent our identity (2352 bytes, captured), and it dialed here 2 ms later |
| Asked on the phone | Popup with the key the phone shows (`88E45FCE` refused: the phone says "Canceled by other peer"; the next one accepted) |
| Asked here | The phone shows the key; refused: "the device refused"; accepted: paired; not answered: both give up |
| Unpairing on either side | Both unpaired, a mounted file system gone, still connected, paired again at once |
| Packets of an unpaired phone | Dropped, and the phone is told `pair: false` once |
| Connection | Wi-Fi off is noticed within 34 s; on again, or the app restarted: back in 1 to 4 s. "Network off" here ends it and closes the ports. Hidden, the paired phone still connects |
| What the phone does not take | `POST /lock` answers `CAPABILITY_NOT_SUPPORTED`; nothing is sent and the connection stays |

### What the phone offers

| Feature | Observed |
|---|---|
| Battery, signal | Level, charging, network type; popup at 11%, and its "Make it ring" rings the phone |
| Contacts | Names from the phone's book on messages and calls |
| Notifications | Shown with picture, closed on either side, an action pressed, answered with umlauts, a code copied |
| Messages | SMS received, listed and answered; a group conversation with a picture, the saved picture equal byte for byte; a picture to two people handed to Android's MMS service (no MMS in the emulated network) |
| Calls | Popups for an incoming, an ongoing and a missed call; "Mute" silences the phone and it is restored; music pauses and goes on |
| Files | Three to the phone, one of 300 MB and an empty one, and several back: SHA-256 equal; refused and cancelled from both sides; links and text both ways |
| Browsing | Mounted; read, written (3 x 300 MB, equal), renamed and deleted |
| Clipboard | Both ways, also from the phone's menu |
| Ring the phone | Rings until "FOUND IT" |
| Its player here | Title, art, play, pause and next over MPRIS |
| Typing and pointing on the phone | Text with emoji in its text field; the pointer drawn on its screen, and a click opened the application under it |

### What this computer offers

| Feature | Observed |
|---|---|
| Touchpad and keyboard | A window on the desktop got movement, left, right and middle clicks, letters, umlauts and emoji |
| Slides | Next and previous as keys in that window; the red pointer drawn, and gone afterwards |
| Player | Title, art, play, pause, next, previous, seek, loop, shuffle, stop, position and volume from the phone |
| Volume | Set to 50%, muted and not, another output chosen; an output added here appears there |
| Commands | Listed and run, with what they print; "Add a command" opens the page here |
| Ring this computer | Played until `rust-connect found` |
| Notifications | Arrive on the phone with picture, once its "Receive notifications" plugin is on (it is off at first) |
| Drawing tablet | Pen strokes with position, pressure and tool, recorded by a stand-in for `/dev/uinput`; the tablet goes away with the page or the phone |

### Found and fixed in this run

- The player's state on the phone was one step behind.
- After an unpairing on this side the two did not see each other any more.
- Files of the mounted phone belonged to nobody here, and the user's ssh settings
  could keep it from mounting.
- `rust-connect messages <device-id> show` showed only the newest message.
- A loudspeaker called "Kopfhörer" was "(null)" on the phone.

## 2026-08-06 — SFTP second-device leg (Galaxy S21 Ultra 5G)

Lane-4 follow-up open item closed: same lifecycle on the second handset,
run against the installed production daemon at main `13b2771`. Device:
paired Galaxy S21 Ultra 5G (`c341ee1e…`), stock KDE Connect app, Wi-Fi LAN.

- `POST /sftp/request` → credentials arrived (port 1739, user `kdeconnect`,
  path `/storage/emulated/0`); **no password field in any API response**.
  First request after a fresh link can be dropped by the phone (~12s to
  answer on retry) — the link was mid-handshake; second request answered.
- `POST /sftp/mount` → `mounted`; browse returned real S21 storage
  (Alarms, Android, Audiobooks, Capture+, DCIM, Documents, Download, …).
- Copy: 36-byte `Music/.thumbnails/.database_uuid` copied to the desktop;
  **md5 match** `348604dec8f33e7cd5a6d0d776febb87` source vs copy.
- `DELETE /sftp/mount` → `unmounted`.

Run conditions were hostile, and that is worth recording: the S21 had been
offline ~2.5h (phone asleep) before this leg, and since its return both
phones are in the #1020 reconnect-churn cluster — phone-side link closes
every ~22–60s, plus the API-state desync after outbound reconnect (state
says `disconnected` while packets flow). The leg succeeded on the fifth
connected window of a wait-connect→request→creds(0.5s poll)→mount→copy→
unmount sprint, after two daemon restarts to resync state. The SFTP plugin
itself behaved correctly throughout; the churn is connectivity-layer and
owned by vk #1020. Same host facts as the A15 entry (Fedora 43, sshfs
3.7.6, hardened user unit).

## 2026-08-06 — SFTP desktop browsing lifecycle (Galaxy A15)

Lane 4 (Task 1.3) live validation, run under the production systemd user
unit on the laptop (Fedora 43, systemd 258, sshfs 3.7.6, fusermount3
3.16.2). Device: paired Galaxy A15 5G, stock KDE Connect app, Wi-Fi LAN.
Raw API transcripts stayed in `/tmp` (ephemeral, per the SMS-body rule);
the sanitized facts below are the evidence.

### Observed, in order

- `POST /sftp/request` → phone answers within ~0.1–4s; credentials stored.
  Fresh requests rotate port + password (1739 → 1741 observed).
- `GET /sftp` while unmounted and mounted: **no password field in any
  response** (checked by serialization grep, not eyeball).
- `POST /sftp/mount` → `mount_state: mounted`; `/proc/mounts` shows
  `kdeconnect@<ip>:/storage/emulated/0 <data_dir>/mounts/sftp-<id>
  fuse.sshfs rw,nosuid,nodev,relatime,user_id=1000`.
- Browse: 12 top-level storage dirs visible through the mount.
- Copy: 301-byte file from `Download/` copied to the desktop, content
  intact.
- `DELETE /sftp/mount` → `unmounted`; `/proc/mounts` clean.
- Reconnect: fresh request + mount again → mounted (credential rotation
  path).
- Disconnect while mounted (`POST /devices/<id>/disconnect`) → mount
  released AND credentials dropped (`GET /sftp` → 404 `sftp_connection`).
  Since 2026-12-18 (#184) a known device answers 200 with
  `"available": false` here instead, and the `sftp_connection` error is
  gone from this handler; an unknown device still gets 404.
- Daemon shutdown while creds held → journal shows `sftp_cleaned_up`;
  next boot's startup sweep released the leftover mount dir
  (`sftp_startup_sweep count=1`).

### Integration defects the green suite hid (all fixed, regression-tested)

1. **Loader wiring:** `load_default_plugins` built the sftp plugin with
   `with_events()` — the fallback data dir is
   `/tmp/rust-connect-sftp-fallback`, inside the unit's `PrivateTmp` and
   outside `ReadWritePaths`. Every mount point landed there. Fixed: the
   loader takes `data_dir` and uses `with_events_and_data_dir`
   (`test_sftp_mount_point_uses_app_data_dir`).
2. **Host-fact test:** `/tools` availability test asserted sshfs ABSENT;
   installing sshfs broke it. Replaced with a probe-consistency assertion.
3. **ETXTBSY flake** in the fake-binary test harness under parallel
   execution (~2/31 runs) — bounded retry on errno 26.

### The sandbox carve-out (2026-08-06, since removed)

**Superseded 2026-12-11.** On systemd 262 this carve-out does not work:
each remaining hardening option brings a private user namespace or
no-new-privileges, and either one alone makes `fusermount3` fail with
"Operation not permitted". The daemon now mounts outside the sandbox
(`src/plugins/sftp/mounter.rs`), and the exceptions below are gone from the
unit. Why the same configuration mounted on systemd 258 was not found.

What it was: the hardened user unit killed/blocked sshfs three different
ways, and the carve-out lived in a documented drop-in
(`~/.config/systemd/user/rust-connect.service.d/sftp-fuse.conf`, mirrored
in `packaging/rust-connect.service`):

1. `mount()`/`umount2()` are not in `@system-service` — seccomp killed
   sshfs with SIGSYS ("exited with status -1"). Re-allowed explicitly.
2. Unprivileged users cannot `mount()` directly (needs CAP_SYS_ADMIN);
   the only working path is the setuid `fusermount3` helper, which
   core-dumped in `drop_privs` under `NoNewPrivileges=yes` +
   `RestrictSUIDSGID=yes`. Both flags lifted for this unit.
3. `fusermount3`'s privilege drop needs the uid/gid-management syscalls
   (`@privileged` members) — the blanket `~@privileged` deny became a
   surgical deny list (verified against `systemd-analyze syscall-filter`
   on systemd 258; drift risk documented in the drop-in comment).

One transient `fusermount3: mount failed: Operation not permitted` was
observed once under the final config and never reproduced across three
subsequent mounts with the identical effective config (bisect steps 1–3
all mounted, including full base hardening restored). Recorded honestly;
not attributed to a directive.

### Gaps

- Second device (S21) was connected during the session but the SFTP leg
  ran on the A15 only.
- Unpair-while-mounted leg was covered by the integration tests, not live
  (unpairing a daily-driver phone mid-validation was not worth it).
- Hostile input and non-Fedora environments remain UNVERIFIED.

## 2026-08-05 — second Android device, v0.1.0 release build

First run against a *different* handset than every session below, so this is
device-diversity coverage rather than a repeat: a Samsung SM-G998U1 on the
stock KDE Connect Android app, host on Wi-Fi LAN (no USB tethering; adb used
only to read the phone's `wlan0` address).

Build under test: the released v0.1.0 tree.

### Packaged install, from the published artifacts

- `.deb` and binary downloaded from the release and checksum-verified against
  the published `SHA256SUMS`.
- Installed to `/usr/bin` with the systemd **user** unit from
  `/usr/lib/systemd/user/`, started with
  `systemctl --user enable --now rust-connect.service`.
- First start on a machine with no data dir exposed a packaging bug: with
  `ProtectSystem=strict`, a `ReadWritePaths` target that does not exist yet
  fails namespace setup (`status=226/NAMESPACE`) before the daemon can run to
  create it. Fixed with an `ExecStartPre=+` mkdir; the release was re-cut and
  the shipped unit re-verified.
- Fresh identity minted on first start; `api_key` written `0600` as documented.

### Inbound connection path (`usb_android_connects_to_us`)

Automated, unattended:

- Discovery broadcast sent; the phone dialed the host back from its LAN address.
- Inbound accept succeeded, phone identified as a Galaxy S21 Ultra 5G.
- Mutual TLS completed with the phone as TLS client, encrypted identity
  exchange completed, link still alive at the end of the exchange.

Prerequisite worth repeating: the installed daemon holds port 1716, so it must
be stopped before running this suite.

### Desktop-initiated pairing and post-pairing traffic (`usb_full_protocol_handshake`)

- Direct dial to the phone, pair request sent, phone accepted.
- **SAS matched on both sides** (compared by hand against the phone's dialog).
- The encrypted link then carried real plugin traffic both ways: ping and a
  battery request out, a `kdeconnect.battery` packet back.

Note on running this by hand: the accept window is ~30 s from the request, and
on Android the request arrives as a *silent* notification, so it is easy to
miss. Have the KDE Connect app open before starting the test.

### File transfer (`usb_send_file_to_android`)

- Phone dialed the host, inbound handshake and encrypted identity exchange
  completed, pairing confirmed.
- 1 MiB payload sent over TLS on port 1739 and accepted by the phone.
- Receipt confirmed on the device: the file was present in the phone's
  Downloads afterwards. Worth stating separately, because the test itself only
  proves the payload was sent, not that the phone wrote it.

### Phone-initiated pairing: SAS verified identical on both devices

Run against the fixed build after the accept-side SAS work landed.

- Phone sent a pair request; the daemon surfaced it as `requested_by_peer`
  with a verification key, and reading the device over the REST API did **not**
  consume or accept the request.
- **The desktop and the phone displayed the same key**: `65D58104` on the API
  and CLI, and `65D58104` in the Android app's "Pair requested" screen,
  captured from the device screen rather than transcribed by hand.
- The daemon journal carried the same value under `pair_request_sas`.
- An earlier accept in the same session completed the pairing with its key
  (`589FCFC9`) shown before the accept, so the display is on the path that
  actually pairs, not a side channel.

This is the assertion the SAS exists for: not that a key is displayed, but
that it is the *same* key both sides derived. Before the fix, the accepting
side displayed nothing at all on this path.

Also observed: the incoming request's ~25 s window is genuinely short. Letting
it lapse made the CLI fall through to a fresh outgoing request and report a
timeout — correctly, rather than reporting a success that did not happen.

### Pairing

- Phone-initiated pairing completed against the packaged daemon.
- **Finding: the desktop side displayed no SAS on this path.** Accepting an
  incoming request through the CLI completed the pairing without ever showing
  the verification key, so there was nothing to compare against the phone's
  dialog. The SAS was only surfaced for desktop-initiated pairing. Being fixed
  separately; the parity claim in `SECURITY.md` was accurate only in the
  outgoing direction when this session ran.

## 2026-08-02 — Android phone (stock KDE Connect app `org.kde.kdeconnect_tp`)

Build under test: post-hardening `main` (rcgen certificate stack, SHA-512
signing, no SANs; API on 127.0.0.1; full hardening pass). Host: Linux,
daemon as systemd user service. Networks exercised: Wi-Fi LAN and USB
tether (rndis) — the phone used both during the session.

### Upgrade continuity

- The phone was paired to the pre-hardening daemon (openssl stack). After
  swapping in the new binary and restarting, the phone reconnected on its
  own: the existing TOFU pairing survived the certificate-stack migration.
- On first init the daemon tightened the pre-existing certificate
  directory from 0755 to 0700 and verified `own.key` at 0600 — upgrade
  path for loose installs works as designed.
- After an unplanned host power-cycle, the daemon came back via systemd
  linger and the phone reconnected without intervention.

### Feature matrix

| Flow | Result | Evidence |
|---|---|---|
| Discovery + connect | PASS | phone discovered over UDP broadcast on both LAN and USB-tether |
| Ping | PASS | API `POST /devices/:id/ping` |
| Battery | PASS | live values: 90%, charging |
| Connectivity | PASS | signal strength reported |
| Clipboard desktop→phone | PASS | text pasted on phone |
| Clipboard phone→desktop | PASS (with platform caveat) | Android 10+ only syncs clipboard while the KDE Connect app is foreground or via its send-clipboard tile — see docs/troubleshooting.md |
| Share desktop→phone | PASS | received intact with correct filename |
| Share phone→desktop | PASS | 81,127-byte PNG received over payload TLS to `~/Downloads`, basename preserved |
| Notification desktop→phone | PASS | appeared on phone |
| Notification mirror phone→desktop | PASS | Digital Wellbeing notification mirrored |
| Unpair | PASS | both sides severed, `pair=false` processed |
| Fresh pair with SAS | PASS | SAS displayed by API matched the phone's pairing dialog; accept completed pairing; peer cert re-stored and fingerprint-verified on next handshake |

### Pairing UX findings (now documented in docs/troubleshooting.md)

- Android surfaces an incoming pair request as a *silent* notification
  (Accept/Reject actions) in the notification shade, not a pop-up.
- Pairing windows are short: 25 s incoming, 30 s outgoing. An expired
  request just needs a fresh one.
- `POST /devices/:id/unpair` is a `DELETE`, not a `POST`.

### Evidence artifacts

Raw command output and a phone screenshot from this session are archived
outside the repo (session transcripts, `adb exec-out screencap`).

## 2026-08-06 — systemvolume provider live validation (A15, dev daemon)

Session against the Task 1.1 dev build with wire transcript recording
(`RUST_CONNECT_TRANSCRIPT_DIR`, per-device jsonl with direction + timestamps).

| Flow | Result | Evidence |
|---|---|---|
| Fresh pair, phone-initiated | PASS | phone dialog SAS `E8FC00CB` == daemon `verification_key`; accept inside the 25 s window completed pairing |
| Provider caps advertised | PASS | identity outgoing includes `kdeconnect.systemvolume`, incoming `kdeconnect.systemvolume.request` (backend: pactl, 2 sinks) |
| Phone lists desktop sinks | PASS | Multimedia control → Devices tab rendered both sinks with correct default radio and volumes (45% / 50%, matched pactl) |
| Phone → desktop volume | PASS | slider tap → `kdeconnect.systemvolume.request {name, volume}` → `pactl get-sink-volume` 49280 / 75% |
| Phone → desktop mute | PASS | speaker icon → `request {muted: true}` → `pactl get-sink-mute` yes |
| Desktop → wire deltas | PASS | pactl volume/mute changes pushed as sparse deltas; full sinkList pushed on connect and on sink-set change (transcript dir=out) |
| REST ↔ pactl parity | PASS | `GET /api/v1/systemvolume/sinks` tracked live pactl; `POST .../control` moved pactl |

### Findings

- **The stock Android app never sends `requestSinks`** (kdeconnect-android
  @ a88f6fa0 has no sender; the Devices tab renders whatever sinkList the
  desktop pushes). Upstream kdeconnect-kde pushes on connect; rust-connect
  now does the same via the capability-gated peer sync (`sync_peers`), which
  also ended the controller role's blind `requestSinks` spam at non-provider
  peers.
- **pipewire-pulse subscribe dialect** differs from PulseAudio: sink events
  carry no quoted name (`Event 'change' on sink #68`), suspended-sink
  volume/mute changes can surface only as `card` events, and default-sink
  moves arrive as `server` events. The parser classifies all three; test
  fixtures are live captures, not hand-typed.
- **Phone-app caveat (observed, not a rust-connect defect):** after the
  initial sinkList render, the stock app's Devices tab did not visibly apply
  subsequent sparse deltas (slider kept its optimistic position; logcat
  silent). Our deltas match upstream's shape exactly
  (systemvolumeplugin-pulse.cpp:69-88). Phone→desktop control is PASS;
  desktop→phone UI re-render stays UNVERIFIED in the ledger.
