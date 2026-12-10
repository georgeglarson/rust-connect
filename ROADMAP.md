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
  `docs/functional-coverage.md` (2026-09-06): 7 rows PASS, 52 UNVERIFIED,
  63 NOT-APPLICABLE, 4 INTENTIONAL-DIVERGENCE. UNVERIFIED is the honest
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

## How it differs from KDE Connect today

rust-connect aims to do everything KDE Connect's desktop app does. Where it
doesn't yet, the gap is listed here, so nobody finds it the hard way.

- **Plugin settings** ([#110](https://github.com/georgeglarson/rust-connect/issues/110)).
  KDE Connect has 17 settings across its plugins: where received files are
  saved, whether the clipboard syncs on its own, which screen edge hands
  over the mouse and keyboard, notification filters, and others.
  rust-connect does what KDE does by default for most of them but doesn't
  let you change most of them per device yet (a few, such as the
  run-command list, are set for every device in `config.toml`). Two behave differently: forwarded desktop
  notifications carry no icon, and "find this device" plays a different
  sound. The full list, with sources, is in
  [`docs/audits/2026-12-09-plugin-settings-parity.md`](docs/audits/2026-12-09-plugin-settings-parity.md).
- **Clipboard files and images.** Only text syncs.
- **Presenter.** The phone moves the real cursor; there is no on-screen
  laser pointer.
- **SMS history** ([#109](https://github.com/georgeglarson/rust-connect/issues/109)).
  Messages from the phone aren't kept in separate conversations, and the
  newest ones can be dropped.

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

- Sprint 3 of the functional-completeness plan is the last upstream
  feature union row: virtualmonitor is the remaining piece. The
  kdeconnectd independent-peer interop harness (`tests/interop/`) exists
  and is source-pinned.
- Then Sprint 4 (device/desktop/soak matrices) and Sprint 5 (evidence
  closure as a release gate). Sprints 0–2 are complete: the ledger exists
  and is lint-enforced, advertised features have their desktop effects,
  and the protocol/security fault cases are closed.

## Later

- Desktop shell integration: tray/indicator and native pairing UI.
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
