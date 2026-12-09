# Code quality audit, 2026-12-09 (OpenProject #172)

Base: main `e61076e` (2026-12-08). Read-only: nothing below has been fixed.
Each item ends with a **Decide** line: fix now, ticket it, or leave it.

## What ran

- **Panics on network input, swallowed errors, numeric casts:** three read-only
  M3 audits (protocol / plugins / rest of `src`), each checked line by line by a
  GLM grader. 249 production sites from clippy, plus grep hits for `.ok()`,
  `unwrap_or_default` and five panic patterns clippy cannot see. The graders
  ran probes on the real code (release and debug builds, the real handlers).
  The two HIGH items below I also checked against the code myself.
- **Test strength:** cargo-mutants over `src/protocol` (763 mutants, 4 h):
  558 caught, 77 missed, 8 timed out (a test hung, so caught), 120 did not
  compile. 88% of buildable mutants caught.
- **unsafe:** done. `#![deny(unsafe_code)]` merged as #89 (`f7ee747`).
- **clippy pedantic:** about 1,800 warnings on lib+bins, about 1,500 of them
  style (doc markdown, closures, format args). The classes that matter
  (casts, discarded results) went through the audits above. Not worth a gate.

Starting point was good: 0 `unwrap` in production code (the crate already
warns and CI fails on warnings), 11 `expect`, 26 index/slice sites, all
guarded. No peer can panic the daemon through any of them.

## HIGH

### H1. Three pair packets at once can freeze pairing for good (protocol-g1)

`cleanup_expired` holds the `incoming` write lock while it waits for an
`outgoing` read lock (`src/protocol/pairing/mod.rs:899`, `:912`).
`initiate_pairing` and `receive_pair_request` hold an `outgoing` read lock
while they wait for `incoming` (`:256`, `:384`: both locks sit in one
statement, so the first is held until the statement ends). tokio's RwLock
makes a new reader wait behind a queued writer, so a third task wanting
`outgoing.write()` closes the loop. From then on: the device list and
device endpoints hang, the pair endpoint hangs, every phone that sends a
pair packet has its packet loop parked. Nothing is logged. A restart is the
only way out.

Who can trigger it: any device on the LAN, **no pairing needed** (pair
packets are handled before the paired check, `connection_loop.rs:194` vs
`:316`). The grader reproduced it over real TLS links through the real
packet loop: 19-23 unpaired links sending pair requests wedged it within
about half a second, 3 of 3 runs. The same code also underflows at `:912`
in a debug build (protocol-g2).

Fix: count the removals inside the two `retain` closures instead of
re-reading `outgoing` at `:912`, and split `:256` and `:384` into two
statements. The grader ran the first change in a scratch copy: 8 runs, no
stall; the untouched copy stalled within 2 s.

**Decide:** fix now (recommended) / ticket / leave.

### H2. One mpris packet can make the daemon build millions of replies (plugins-g1)

A `kdeconnect.mpris` packet with a `playerList` of N unknown names makes
the daemon queue N `kdeconnect.mpris.request` packets, with no cap and no
dedupe (`src/plugins/mpris/mod.rs:864-878`). A packet can be 32 MiB. The
grader drove the real handler with one: 11,184,778 replies, 9.75 GiB peak
memory. Repeating the packet does it again.

Who can trigger it: a **paired** phone only (unpaired senders are dropped
at `connection_loop.rs:316`). Not run over a live link.

Fix: stop requesting after `MAX_PLAYERS_PER_DEVICE` unknown names per
packet (the constant already guards the per-player path at `:889`) and
warn with the device id and how many names were skipped.

**Decide:** fix now (recommended) / ticket / leave.

## MEDIUM

### M1. Clipboard: a phone's timestamp can silently block the desktop's clipboard (rest-5)

A paired phone that sends `kdeconnect.clipboard.connect` with a far-future
timestamp (e.g. `i64::MAX`) makes every later clipboard write from the API
a no-op, while the API reports success (`src/plugins/clipboard.rs:691-704`
stores the phone's timestamp, `:910-914` compares to it). It clears on the
next local clipboard change or a plain clipboard packet. Grader reproduced.

Fix options: (a) warn when a write is refused (removes the silence only);
(b) clamp the phone's timestamp to now when it arrives (removes the cause).

**Decide:** (a) / (b) / ticket / leave.

### M2. Warnings during config load go nowhere (rest-g1)

Logging starts in `create_state` (`src/bootstrap.rs:125`), after
`load_config` has run. Every warning raised while loading the config and
the API key is lost. A mistyped `--config` path boots the daemon on default
port, name and a fresh API key, with nothing in any log. An unreadable
config or an API key that could not be saved is just as silent. Grader
checked dev and release builds: zero lines.

Fix: `load_config` hands its warnings back; `create_state` logs them once
logging is up. (The log level comes from the config, so logging cannot
simply start earlier.)

**Decide:** fix now / ticket / leave.

### M3. A failed unpair cleanup leaves the old pin in force (protocol-2)

If the certificate files cannot be deleted (read-only dir, disk error),
`unpair` still returns Ok (`src/protocol/pairing/mod.rs:692-693` drop the
errors). The old fingerprint stays. A phone that later regenerates its key
under the same id is refused at every handshake, and no later unpair
reaches the delete again (`:720-721` answers "not paired"). Grader
reproduced with a read-only cert dir.

Fix: return the delete error from `unpair` so the API says it failed, and
warn.

**Decide:** fix now / ticket / leave.

### M4. sftp: a failed unmount is reported as unmounted (plugins-2)

`let _ = outcome;` then the state is set to `Unmounted`
(`src/plugins/sftp/mod.rs:486-507`). The phone's filesystem can still be
mounted while the API says it is not. On unpair a second attempt warns;
on device delete and at shutdown nothing does.

Fix: warn with the error. Open question for you: on failure, keep the
state as `Mounted` instead of forcing `Unmounted`?

**Decide:** warn only / warn + keep state / ticket / leave.

### M5. Find-my-device: mute/unmute failures are silent (plugins-5, plugins-6)

The ring unmutes the default sink with `pactl`, plays, then re-mutes. Both
`pactl` results are dropped (`src/plugins/findthisdevice.rs:261-271`,
`:282`). If the unmute fails, the phone is told the desktop rang (the
player exited 0) and the user hears nothing.

Fix: warn on each failed `pactl` call.

**Decide:** fix now / ticket / leave.

### M6. Screensaver: "inhibition lifted" logged even when the call failed (plugins-g2)

After the phone disconnects, `SimulateUserActivity` errors are dropped
(`src/plugins/screensaver_inhibit.rs:452`) while `bounded_uninhibit` logs
"lifting screensaver inhibition" at INFO (`:226-233`). A failed proxy build
returns silently (`:444-446`), and an `UnInhibit` failure logs at DEBUG
only. Not checked: whether any real screensaver service rejects the call.

Fix: the backend method returns its error; `bounded_uninhibit` warns with
the device id.

**Decide:** fix now / ticket / leave.

## Test gaps from mutation testing (`src/protocol`)

Of the 77 survivors, most are low-stakes (boundary off-by-ones, Display
impls, test-only helpers, log counts). These five are worth a test each:

- **T1. The 32 MiB packet cap is not pinned.** Changing
  `MAX_STEADY_PACKET_SIZE` from `32 * 1024 * 1024` to `32 + 1024 + 1024`
  (2 KB) passes every test (`connection/mod.rs:115`), and so do the
  cap-boundary and length mutations in `read_steady_line`. A test that
  reads a 1 MiB line, one exactly at the cap, and skips one byte over.
- **T2. The queued pair request on connect.** Making
  `pending_outgoing_timestamp` always return `Some(0)` passes
  (`pairing/mod.rs:844`, used at `connection_orchestrator.rs:72`). That
  would send a pair request on every unpaired connect, with the wrong
  timestamp. A test: nothing queued means nothing sent; something queued
  is sent with its own timestamp.
- **T3. The post-handshake pin check is never tested alone.**
  `verify_peer_certificate` replaced with `Ok(())` passes
  (`crypto.rs:880`). The in-handshake pin (`tls.rs:100`) covers it today,
  so this backup check is not exercised on its own.
- **T4. Reconnect after an inbound link drops.** Flipping the conditions
  at `listener.rs:279-280` (paired, not shutting down) passes. Related:
  the TCP listener's `run` and the UDP discovery listener turned into
  no-ops also pass, but their tests (`tests/netns_discovery.rs`) need root
  and skipped in this run, so those two may be covered under root.
- **T5. File receive treats any error as a name collision.** Replacing the
  `AlreadyExists` guard with `true` passes (`payload_transfer.rs:163`).

Full list: `2026-12-09-audit-172-mutants-protocol.txt`.

**Decide:** one PR with T1-T5 / ticket / pick some.

## LOW (one decision for the batch)

Real, but reachable only from local disk or the user's own processes, or
diagnostics only. Details and fixes in the grade files.

- protocol-1: `idle_timeout_secs` above about 9.2e15 in the config or CLI
  panics the packet loop 30 s in. Validate at load.
- protocol-3: keepalive `setsockopt` results dropped (`keepalive.rs:29-38`);
  no failure seen on any shipped kernel.
- protocol-4: an unreadable peer address skips the LAN-only check
  (`inbound.rs:32`); no live socket produces it.
- protocol-c2: the payload leg dials the IP and port the phone sends, with
  no private-address check (`payload_transfer.rs:210-224`). With a pinned
  peer the other host gets a TCP connect and a ClientHello, nothing more.
  Also: the API's connect endpoint dials any address (key-protected,
  loopback).
- protocol-c3: storing the peer cert and inserting into `paired` are not
  atomic (`pairing/mod.rs:545-560`); a leftover pin only restricts.
- rest-1, rest-2: `(page - 1) * limit` on the local API's paging; release
  wraps (wrong page), debug panics the handler. Needs the API key.
- rest-3: `devices.json` save failures not logged (a cache, rewritten on
  the next discovery).
- rest-6, rest-8: an unreadable API key file is silently replaced; an
  unreadable `--config` boots defaults. Same root as M2.
- rest-7, rest-10, rest-11: CLI shows a malformed daemon reply as empty;
  unknown device's state reads "none recorded".
- rest-g2: a malformed `RUST_LOG` is ignored without a word.
- rest-g3: CLI says "no API key ... start the daemon once" when the key
  file exists but cannot be read.
- plugins-1: sftp `port` from the phone truncated to u16 (logged, fails
  the mount).
- plugins-3, plugins-4, plugins-10: digitizer and connectivity values
  truncated to i32.
- plugins-9: input sharing allocates `size` bytes from the compositor's EI
  socket before reading (`ei.rs:982`); only aborts under a memory limit.
- plugins-11 to 15, plugins-g3: assorted `.ok()`/defaults (contacts
  timestamp, share batch totals, notification payload info, remotecommands
  lock, mpris metadata, portal activation id).
- Housekeeping: 8 stale `#[allow(clippy::expect_used)]` in plugins
  (plugins-c6); `validate_device_id` accepts Unicode letters
  (`is_alphanumeric`) where Android's spec is ASCII; the router's panic
  guard wraps only `handle_packet`, not the registry's connect/disconnect
  hooks (plugins-c7).

**Decide:** one cleanup PR / ticket / leave.

## Dropped (claims the graders showed were wrong)

plugins-7 (pausemusic mute: dead code, `ACTION_MUTE = false`), plugins-8
(systemvolume: `send_packet` already logs), rest-4 (disconnect already logs
the stale generation), rest-9 (task panics do reach stderr/journal),
plugins-c3 (same dead pausemusic code).

## Records

Each area has the auditor's record and the grader's record, both as
written by the lanes:
`2026-12-09-audit-172-{protocol,plugins,rest}-{auditor,grade}.md`.
Mutants: `2026-12-09-audit-172-mutants-protocol.txt`.
