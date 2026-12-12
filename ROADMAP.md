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

Compared with kdeconnect-kde `acca4bf` (2026-12-11). GSConnect's plugins are in
the ledger; its settings and menus have not been compared yet.

- [ ] Compare GSConnect's settings and menus, and add what is missing here.

**Settings** ([#110](https://github.com/georgeglarson/rust-connect/issues/110),
sources in
[`docs/audits/2026-12-09-plugin-settings-parity.md`](docs/audits/2026-12-09-plugin-settings-parity.md))

- [ ] Desktop notifications sent to the phone: their icon, which apps, the
      least urgency, with or without the text, skipping short-lived ones.
- [ ] Music during a call: pause, mute, only once answered, resume afterwards.
- [ ] The "find this device" sound; KDE Connect's own by default.
- [ ] The screen edge that hands over the mouse and keyboard.
- [ ] Commands the phone can run: per device, changed without a restart.

**Features**

- [ ] Copied files and images in the clipboard, with a size limit. Desktops
      only; the Android app takes text.
- [ ] The presenter's on-screen pointer.
- [ ] Being controlled by another device's mouse and keyboard across a screen
      edge (`shareinputdevicesremote`).
- [ ] Using a device as an extra monitor (`virtualmonitor`).
- [ ] Calls on the computer's own mobile modem (`mmtelephony`).

**Ways to reach it**

- [ ] Commands for what so far only the API or the web page does, at least all
      that `kdeconnect-cli` has: send an SMS, list and run the phone's commands,
      list notifications, mount, lock and unlock, send keys, share a text, ping
      with a message.
- [ ] A tray icon, with pairing from the desktop.
- [ ] "Send to device" in file managers, and opening `tel:` links on the phone.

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
