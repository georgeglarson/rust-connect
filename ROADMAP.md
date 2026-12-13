# Roadmap

This is the current state of rust-connect and where it is going. It is a
planning document, not a promise: order and scope change as reality
demands. To influence prioritization, open an issue describing what you
need and why; concrete use cases carry more weight than votes.

## Where we are

rust-connect is a working daemon with a REST API, compatible with
the existing KDE Connect Android app.

- KDE Connect protocol on the LAN: UDP and mDNS discovery, TCP transport,
  TLS 1.2 with TOFU pinning, SAS pairing, byte-compatible with the Android
  app.
- 25 plugins wired end-to-end: ping, battery, notification, sms,
  clipboard, share, mpris, telephony, pausemusic, connectivity, sftp,
  mousepad, lock, systemvolume, findmyphone, findthisdevice, presenter,
  contacts, runcommand, sendnotifications, remotekeyboard, digitizer,
  screensaver-inhibit, remotecommands, shareinputdevices (InputCapture
  portal producer + libei transport). The remotecontrol pointer producer
  (desktop to phone) shipped 2026-08-26.
- REST API (`/api/v1/`) as the single control surface, with an SSE event
  stream at `/api/v1/events`; the primary consumers are automated agents.
- Verified-against-a-real-peer coverage, per the ledger in
  `docs/functional-coverage.md` (2026-12-12): 6 rows PASS, 50 UNVERIFIED,
  63 NOT-APPLICABLE, 4 FAIL (not built), 2 INTENTIONAL-DIVERGENCE. UNVERIFIED is the honest
  state of a plugin that works on this desk and has not been proven
  against the reference implementations yet.
- Plugins can be switched on or off per device through the API or the
  CLI, and for every device at once in `config.toml` (read at start; a
  device's own setting wins). KDE Connect's defaults apply:
  screensaver-inhibit, sendnotifications and shareinputdevices start off
  (#102).
- A CLI client on top of that API (`status`, `devices`, `pair`, `unpair`,
  `ping`, `share`, `clipboard`, `plugins`, `plugin`), so the API is not
  curl-only.
- An embedded troubleshooting web UI served from the binary at `/ui`.
- cargo-fuzz targets over the packet deserializer and the UDP identity
  decode path, with a seeded corpus and a CI smoke pass on every PR that
  touches `src/protocol/`.
- Linux desktop only. systemd user unit, session D-Bus, Wayland/X11
  integration where the plugins need it.

Interop focus is Android; kdeconnect-kde and GSConnect peers work but get
less validation.

## What finished means

rust-connect is a reimplementation of all of KDE Connect, for any Linux
desktop. It is finished when everything KDE Connect's desktop app or GSConnect
does, rust-connect does too, and has been seen doing it.

- A feature that is missing stays on the list below until it is built. "Nice to
  have", "deferred", "Android does not use it" and "nobody asked yet" are not
  reasons to take it off. Only the maintainer takes something off.
- Passing tests, a clean audit or an empty issue list do not make it finished.

## What is missing today

From reading all of kdeconnect-kde `acca4bf` and GSConnect v74 (`61cc76b`)
against this repository on 2026-12-12. Parts of their messages app, panel widget
and Bluetooth code were only skimmed, so more may turn up there. KDE Connect and
GSConnect sometimes do the same thing in two ways; where the list names one, a
way that fits any desktop will do. A tick means built; what still has to be seen
working is the last group.

**Being built now: settings**
([#110](https://github.com/georgeglarson/rust-connect/issues/110))

- [x] Desktop notifications sent to the phone: their icon, which apps and which
      texts, the least urgency, with or without the text, skipping short-lived
      ones.
- [x] Music during a call: pause, mute, resume afterwards.
- [x] The "find this device" sound; KDE Connect's own by default.
- [x] The screen edge that hands over the mouse and keyboard.
- [x] Commands the phone can run: per device, changed without a restart.

**Pairing and finding devices**

- [x] A desktop popup for a pairing request, with the key, accept and reject.
- [x] Rejecting a request, and cancelling one sent from here.
- [x] Saying why pairing failed: timed out, refused, clocks that differ.
- [x] The key and both certificate fingerprints of a paired device.
- [x] Devices added by IP address, and remembered (VPNs, networks that block
      broadcast).
- [x] "Search again now".
- [x] Renaming this computer while it runs, with the characters the protocol
      forbids refused.
- [x] The plain host name by default, and laptop or tablet as its type where it
      is one.
- [x] Not being discoverable; turning discovery off on a network full of
      strangers.
- [x] Working when port 1716 is taken.
- [x] Announcing on every network interface.
- [x] Trying a paired device again for as long as it is away.
- [x] Unpaired devices leave the list once they are out of reach.
- [ ] Bluetooth.
- [ ] Addresses of the newer kind (IPv6).
- [ ] Turning each way to connect on and off.

**Calls**

- [x] A popup for an incoming, ongoing and missed call, with the caller, their
      photo and a mute button.
- [x] Lowering the volume instead of muting; muting the microphone once
      answered; separate choices for ringing and talking.
- [ ] Calls on the computer's own mobile modem (`mmtelephony`).

**Battery and signal**

- [x] Popups: battery low, full, or at a chosen level, gone when no longer true.
- [x] Time left, and time to full.
- [x] This computer's battery sent to the other device.
- [x] Both SIMs of a phone that has two; signal and network type on screen.

**Notifications from the phone**

- [x] The app's own buttons and a reply field on the popup.
- [x] Copying a one-time code.
- [x] Silent ones stay silent.
- [x] Chats shown message by message; the ticker when there is no text; which
      phone it came from.
- [x] Reply, buttons and dismiss in the web page's list.
- [x] Clicking an SMS notification opens the conversation.

**Notifications to the phone**

- [x] Only while the computer is idle or locked.
- [x] None while "do not disturb" is on.
- [x] Those of GTK programs that do not use the freedesktop interface.
- [x] Dismissed on one side, gone on the other.

**Files, links and text**

- [x] Files over 100 MB, both ways, and uploads that take more than 5 minutes.
- [x] Empty files, both ways.
- [x] Progress and cancel, both ways; a popup when a file arrived or failed, with
      open and show in folder.
- [x] Several files at once, also by drag and drop.
- [x] File dates kept, both ways.
- [x] "Open when done", sent and obeyed.
- [x] Received files under "recent files".
- [x] Refusing files from a device while still sending to it.
- [x] Choosing whether links open by themselves; shared text that can be
      selected, edited and followed.
- [x] The device's name in its folder's path (`%1`); a folder picker.
- [x] Sending a text or link from the web page.

**The phone's files**

- [x] One step from asking to browsing, opened in the file manager; mounted on
      connect if wanted.
- [x] Every storage and folder the phone offers, under its own name, with the
      device's name on the mount.
- [x] A popup when the phone refuses or the mount fails.
- [x] Devices in the file manager's side panel.
- [ ] Devices as `kdeconnect:/`.

**Clipboard**

- [x] Copied files and images, with a size limit. Desktops only; the Android app
      takes text.
- [x] Sending to one chosen device; a setting not to receive from a device.

**Messages and contacts**

- [x] Sending pictures and files; opening and saving received ones in full.
- [x] Group messages, and replying to a group.
- [x] Replying inside the conversation, on the SIM it uses.
- [x] Messages older than the newest 500.
- [x] Conversations and contacts kept while the phone is away.
- [x] Contacts as vCard files other programs read, with photos; the desktop's own
      address book as a source.
- [x] A messages window: search, new chats from contacts, unread in bold,
      "sending", links, copying, character count.
- [ ] `sms:` links.

**Locking**

- [x] Locking this computer from another device.
- [x] Asking for the device's lock state on connect; an unlock button; a popup
      with the outcome.

**Finding this computer**

- [ ] Ringing until it is found, with a window to stop it and the volume raised.

**Media and volume**

- [ ] The phone's players as players of this desktop: media keys, panel, lock
      screen, `playerctl`.
- [ ] Album art of the phone's song; seek, position, volume, loop and shuffle.
- [ ] The playback speed of this computer's players.
- [ ] Hiding this computer's players while controlling the phone's.
- [ ] Another computer's outputs, listed and changed. The web page's volume
      slider does nothing today.
- [ ] Unplugged outputs left out.

**Commands**

- [x] Lock, restart, log out, power off and suspend to choose from.
- [ ] The other device's commands: a list to run, kept while it is away, and
      opening its editor.
- [x] A command can tell which device started it, and stops when that device is
      unpaired.

**Keyboard, mouse and screen**

- [ ] Typing any character, on any keyboard layout, from the phone.
- [ ] Input through the desktop's own permission prompt, so nothing has to be set
      up by hand; the `uinput` rule in the package.
- [ ] A touchpad, keyboard and slide remote on screen for controlling the phone,
      which says whether the phone's keyboard is ready.
- [ ] Confirming keys to a device that asks for it.
- [ ] The presenter's on-screen pointer.
- [ ] Being controlled by another device's mouse and keyboard across a screen
      edge (`shareinputdevicesremote`).
- [ ] Using a device as an extra monitor (`virtualmonitor`).
- [ ] A popup when the drawing tablet cannot be used.

**Ways to reach it**

- [ ] A desktop app with a launcher entry, in place of a troubleshooting page
      that wants a key typed in; plugin switches in it.
- [ ] A tray icon: pairing, battery, signal, the device's actions, on and off.
- [ ] Keyboard shortcuts for a device's actions.
- [ ] Sound, popup or nothing, per kind of event.
- [ ] Commands for what so far only the API or the web page does, at least all
      that `kdeconnect-cli` and GSConnect's have: send an SMS, list and run the
      phone's commands, send and list notifications, mount, lock and unlock, send
      keys, share texts and links, ping with a message, search again, own id. A
      device by its name; shell completion.
- [ ] "Send to device" in file managers; `tel:` links and any other link.
- [ ] A browser extension that sends pages and links.
- [ ] A panel widget for Plasma.
- [ ] The D-Bus interface existing scripts and widgets use.
- [ ] Other languages.
- [ ] Firewall profiles for firewalld and ufw; an entry in software centres.
- [ ] Help and about; a log to attach to a report, switched on while it runs.

**Seen working**

- [ ] The rows still UNVERIFIED in `docs/functional-coverage.md`.

## Functional completeness

The canonical implementation plan is
[`docs/functional-completeness-plan.md`](docs/functional-completeness-plan.md).
It replaces the earlier assumption that the nine behavioral gaps in
`docs/parity-checklist.md` were the whole remaining surface. That checklist
explicitly excluded plugin-level parity, and live validation covers only a
subset of advertised features and environments.

The immediate order is:

1. build an exhaustive capability/evidence ledger from current Android, KDE,
   GSConnect, and production Rust wiring;
2. close advertised-but-incomplete desktop effects (system volume,
   run-command configuration, SFTP browsing, notification actions/icons,
   MPRIS album art, and smaller backend gaps);
3. close the nine known protocol gaps and recovery/security fault cases;
4. classify and implement the remaining upstream feature union;
5. validate A15 and S21 plus Sway, GNOME, KDE, Wayland, and X11; and
6. make inventory/evidence closure a release gate.

Completeness is now a bounded claim. `UNVERIFIED` remains visible until a real
peer, upstream-derived fixture, or applicable environment proves the behavior.

## Next

- The list above, settings first. The
  kdeconnectd independent-peer interop harness (`tests/interop/`) exists
  and is source-pinned.
- Then Sprint 4 (device/desktop/soak matrices) and Sprint 5 (evidence
  closure as a release gate). Sprints 0–2 are complete: the ledger exists
  and is lint-enforced, advertised features have their desktop effects,
  and the protocol/security fault cases are closed.

## Later

- Packaging beyond the deb script: rpm, then Flatpak.
- Broader distro matrix (non-systemd, musl, immutable distros).
- macOS exploration. The protocol is portable; the desktop integration
  is the open question.

## Not planned

- Windows support. The session integration model (D-Bus, systemd user
  units, Wayland) does not translate, and kdeconnect-kde already serves
  that platform.
- Telemetry of any kind. No crash reporting, no usage metrics, no
  phone-home. Bugs get reported by users, in issues.
