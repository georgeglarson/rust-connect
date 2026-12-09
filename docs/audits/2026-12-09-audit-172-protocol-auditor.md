# Protocol area audit (OpenProject #172)

## What changed

Nothing. This is a read-only audit of `src/protocol/` at base `e61076e`. No source, test,
config or dependency file was touched; the only file written is this one. The four findings
below are reports, not fixes — nothing was built to "fix" them, so the standing build-test-first
requirement does not apply (there is no code to build), and "How it was verified" below lists
the read-only commands (clippy, grep, call-chain reading, source reading of the pinned `chrono`
release) that settled each one.

Scope note: production code in `src/protocol/` only. `#[cfg(test)] mod tests` blocks,
`src/protocol/connection/tests.rs`, `src/protocol/pairing/tests.rs` and `tests/` are excluded.
Functions gated on `#[cfg(any(test, feature = "test-helpers"))]` live in production files and
compile into the crate's own test builds, so they are listed and classed (they are not in a
production release build, and each line says so).

## Findings

| id | file:line | part | class | severity | what fails and what the user or phone sees | call chain / evidence (file:line each step) | smallest fix |
|---|---|---|---|---|---|---|---|
| protocol-1 | src/protocol/connection_loop.rs:458 | A/C | PANIC-REACHABLE | MEDIUM | `chrono::Duration::seconds(idle_timeout_secs as i64)` panics with "TimeDelta::seconds out of bounds" when the configured idle timeout is above `i64::MAX / 1000` seconds (9 223 372 036 854 775 — e.g. a duration written in nanoseconds for one year), or when the `u64` wraps to a value below `-i64::MAX / 1000`. The panic unwinds the per-connection packet-loop task 30 s after the link comes up: `cm.disconnect` (listener.rs:274) never runs, the cancel token is never removed, and the connection stays registered as "connected". The user sees the phone and the daemon both showing "connected" while clipboard/share/ping do nothing, and a task panic in the journal for every link. | src/config/settings.rs:36 (the `idle_timeout_secs` field, deserialized from the TOML config file) → src/bootstrap.rs:116-117 (the `--idle-timeout` CLI override, src/cli/mod.rs:69, parsed as a raw `u64`) → src/protocol/listener.rs:263 (inbound path) and src/services/connection_orchestrator.rs:135 / :419 (outbound path) → src/protocol/connection_loop.rs:35 (the parameter) → :43-47 (`idle_check_interval` is `Some` whenever the value is > 0) → :456-458 (the cast, then the panic) → the panic path: `chrono-0.4.45/src/time_delta.rs:215-217` (`seconds` = `expect(try_seconds(..))`), :227-229 (`try_seconds` → `TimeDelta::new`), :86-95 (`new` returns `None` outside `[MIN.secs, MAX.secs]`), :75-78 (`MAX.secs = i64::MAX / 1000 = 9_223_372_036_854_775`; `MIN.secs = -9_223_372_036_854_776`). No layer validates the value: src/config/settings.rs:280-292 (`validate` checks `api_port`, `tcp_port`, `udp_port` only). The `as i64` cast at the same line is the clippy `cast_possible_wrap` site. | keep the default but log — build the threshold with `chrono::Duration::try_seconds(...)`; on `None` log at warn (with the offending seconds) and fall back to the default (no idle timeout) instead of panicking. Equivalently: clamp the seconds to `i64::MAX / 1000` before the cast. |
| protocol-2 | src/protocol/pairing/mod.rs:692, :693 | B | SWALLOWED | MEDIUM | `unpair` removes the device from the paired map and writes the map to disk, but the peer's certificate (`<id>_peer.crt`) and its TOFU fingerprint (`<id>_fingerprint.txt`) are deleted with the error thrown away. If the delete fails (unwritable/read-only cert dir, an I/O error) the revoked device stays pinned in the trust store and nothing says so. The unpair (the user's, or the phone's `pair:false`) silently half-completes: both ends show "unpaired" and the API answers `200 {"status": "unpaired"}`, but the fingerprint survives, so the identity-anchor gate still passes and a later accept/force-accept of that device id completes with **no fresh certificate at all**, and the old certificate file is still on disk. | the phone sends `kdeconnect.pair {pair:false}` → src/protocol/connection_loop.rs:266-273 (`PairState::Paired` → `pairing.unpair`) → src/protocol/pairing/mod.rs:684-693 → :692 `delete_certificate` and :693 `delete_peer_certificate` (the failures are dropped; both are `Result` returns, crypto.rs:730-764 and crypto.rs:956-984) → the anchor gate that stays satisfied: src/protocol/pairing/mod.rs:532 (`has_peer_fingerprint`) → src/protocol/crypto.rs:790-792 (`fingerprint_path` → the file is still there). Also reachable from the API's unpair (src/api/handlers/device.rs:358-362, which reports success because `unpair` returns `Ok`) and from the pair-accept rollback (src/protocol/connection_loop.rs:209). | log at warn with the error and the device id — the two deletes must be visible; the pairing-state change itself stays as it is (the map write is already persisted at pairing/mod.rs:699-701). |
| protocol-3 | src/protocol/keepalive.rs:29, :32, :38 | B | SWALLOWED | MEDIUM | The three kernel liveness options are set with the error thrown away: `SO_KEEPALIVE`, `TCP_KEEPIDLE`/`TCP_KEEPINTVL`/`TCP_KEEPCNT`, and `TCP_USER_TIMEOUT`. The daemon's dead-peer detection rests entirely on them — the packet loop has deliberately **no** application-level probe — so if the kernel rejects one of them the daemon never notices a half-dead link. The user sees both ends showing "connected" while the phone's clipboard/share/ping actions silently produce nothing, and no journal line says the liveness mechanism was never armed. The identical class of failure (a socket-option setsockopt) *is* logged at warn one file away, which makes this an inconsistency rather than a policy. | src/protocol/connection/inbound.rs:39 (inbound link) and src/protocol/connection/outbound.rs:174 (outbound link) → src/protocol/keepalive.rs:27-44 → the error is dropped at :29, :32, :38 → the model that depends on it: src/protocol/connection_loop.rs:372-392 (a read timeout is only a `debug!`; the loop keeps running) and the comment at :373-378 ("Liveness is owned by the kernel: TCP keepalive (30s idle / 10s interval / 3 probes) plus TCP_USER_TIMEOUT (30s) are configured on every link"). The contrasting handled case: src/protocol/discovery.rs:151-157 logs the `SO_RCVBUF` failure at warn. | keep the default but log — log at warn with the error when an option cannot be set. The link must still work without keepalive; it must not fail silently. |
| protocol-4 | src/protocol/connection/inbound.rs:32 | B | DEFAULT-MASKS | LOW | `tcp_stream.peer_addr()` failing becomes `None`, and the LAN-only check is written `if let Some(addr) = peer_addr` — so a connection whose peer address is unknown skips the "not a private address → refuse" rule that Android applies. A connection from a public address would be accepted and the daemon would complete a TLS handshake with it. `getpeername` on an accepted TCP socket does not fail in practice, so the path is theoretical; but the failure is silent and the guard fails **open** on a security boundary. | src/protocol/connection/inbound.rs:32 (`.ok()`) → :43-50 (the `if let Some(addr) = peer_addr` guard that is skipped) — the reference rule is LanLinkProvider.java:138-141, cited in the comment at :41-42. The sibling `local_addr().ok()` at :33 has no such hole: its `None` is turned into a clear error by the consumer (src/api/handlers/share.rs:172-176, "No live link to {device} to send the file over"). | propagate with `?` — turn the failure into `Error::ConnectionError` and refuse the connection. An unknown peer address is not a licence to skip the LAN-only rule. |

## Appendix: every site

Part A — panic sites (the 10 clippy reports)

- src/protocol/connection/mod.rs:156  GUARDED  `take` is `newline_at + 1` or `available.len()`, and `newline_at` is the index of a byte inside `available`, so `&available[..take]` is in bounds (the establishing checks: mod.rs:148-149 and the cap check at :150).
- src/protocol/connection/mod.rs:223  GUARDED  same `take` bound as mod.rs:156, established at mod.rs:203-204 (the cap check is at :212).
- src/protocol/connection/tls.rs:261  GUARDED  `TLS_SERVER_NAME` is the const literal `"kdeconnect"` (tls.rs:43) — a valid DNS name, so `ServerName::try_from` cannot fail.
- src/protocol/crypto.rs:876  GUARDED  `digest` is a SHA-256 output (crypto.rs:875), always 32 bytes, so `&digest[..4]` is in bounds.
- src/protocol/discovery.rs:316  GUARDED  `len` is the byte count `recv_from` returned into `buf` (discovery.rs:291-297); the kernel never reports more bytes than the buffer holds.
- src/protocol/listener.rs:43  GUARDED  `start` comes from `l.find("users:(")` (listener.rs:42); `find` returns a char-boundary byte index of an ASCII substring, so `l[start..]` cannot split a character.
- src/protocol/packet.rs:89  GUARDED  `bytes.last() == Some(&b'\n')` (packet.rs:88) proves the slice is non-empty, so `bytes.len() - 1` cannot underflow.
- src/protocol/payload_transfer.rs:102  GUARDED  `read` is the count `reader.read(&mut buffer)` returned (payload_transfer.rs:81) into the 32 KiB buffer declared at payload_transfer.rs:70; `Read` never reports more than it was given.
- src/protocol/replay.rs:100  GUARDED  `i > start` (replay.rs:99) and `i < entries.len()` (the `enumerate` bound) keep `start..i` inside the slice.
- src/protocol/replay.rs:105  GUARDED  `start < entries.len()` (replay.rs:104) keeps the tail slice in bounds.

Part A — extra sites found by the manual pattern search (not in the clippy list)

`connection_loop.rs:458` is also the clippy cast site; it is listed once, in the Part C block below.

- src/protocol/payload_transfer.rs:72  GUARDED  `Instant + Duration`: `total_deadline_for` divides by 64 KiB first (payload_transfer.rs:55), so the added duration is at most 2.8e14 s, which fits std's i64 `tv_sec` — no overflow even for `payload_size == u64::MAX`.
- src/protocol/pairing/mod.rs:912  GUARDED  `before_out - outgoing.len()` cannot underflow: the only writer that grows `outgoing` is `initiate_pairing` (pairing/mod.rs:274), and it must take `incoming.read()` (pairing/mod.rs:256) first, while this sweeper holds the `incoming` write guard across the subtraction (pairing/mod.rs:899-912); the paths that remove from `outgoing` only shrink it.
- src/protocol/connection/mod.rs:146  GUARDED  `buf.len() - start`: `start` is `buf.len()` at entry (mod.rs:142) and the buffer only grows afterwards.
- src/protocol/connection/mod.rs:159  GUARDED  same invariant as mod.rs:146.
- src/protocol/connection/mod.rs:200  GUARDED  same invariant as mod.rs:146.
- src/protocol/connection/mod.rs:226  GUARDED  same invariant as mod.rs:146.
- src/protocol/types.rs:545  GUARDED  `created_at + timeout` — the timeout is a local constant (`Duration::minutes(30)`, types.rs:534), not peer input, and 30 minutes cannot overflow a `DateTime`.

Part B — discard sites (the 24 clippy reports)

- src/protocol/connection/inbound.rs:262  INTENDED  best-effort shutdown of the evicted old socket; the replacement link is already installed (inbound.rs:250-252).
- src/protocol/connection/mod.rs:657  INTENDED  teardown of a link whose write already failed; the failure is logged at mod.rs:651-656 and the original error is returned to the caller at mod.rs:658 (`disconnect` itself never returns `Err`).
- src/protocol/connection/mod.rs:923  INTENDED  best-effort socket shutdown during disconnect; the connection is already out of the map (mod.rs:901).
- src/protocol/connection/outbound.rs:370  INTENDED  best-effort shutdown of the replaced socket; the new link is installed right after (outbound.rs:374-377).
- src/protocol/connection_loop.rs:125  INTENDED  best-effort `pair:false` after a failed accept; the site's comment says why ("Best-effort: the link may already be gone", connection_loop.rs:118-123) and the accept failure itself is logged at connection_loop.rs:116.
- src/protocol/connection_loop.rs:209  INTENDED  rollback of a pairing the peer never confirmed; the only error `unpair` can return here is "not paired" (pairing/mod.rs:721), which is the state the caller wanted, and the state-save error inside `unpair` is logged at pairing/mod.rs:699-701.
- src/protocol/keepalive.rs:29  SWALLOWED  the `SO_KEEPALIVE` failure is dropped and the daemon's dead-peer detection depends on it (finding protocol-3).
- src/protocol/keepalive.rs:32  SWALLOWED  the `TCP_KEEPIDLE`/`TCP_KEEPINTVL`/`TCP_KEEPCNT` failure is dropped (finding protocol-3).
- src/protocol/keepalive.rs:38  SWALLOWED  the `TCP_USER_TIMEOUT` failure is dropped (finding protocol-3).
- src/protocol/mdns_discovery.rs:558  INTENDED  shutdown of the mDNS daemon when the browse loop ends; the daemon thread's exit status is not interesting at shutdown.
- src/protocol/pairing/mod.rs:343  INTENDED  the "already paired → unpair and start over" step (Android semantics); the only error `unpair` can return is "not paired", which is the state the caller wanted.
- src/protocol/pairing/mod.rs:597  INTENDED  force-accept does not require a pending request; the discarded error is only "the request had expired" (pairing/mod.rs:461 / :477), which is not force-accept's outcome.
- src/protocol/pairing/mod.rs:692  SWALLOWED  the peer-certificate delete failure is dropped; the revoked device stays pinned on disk and nothing logs it (finding protocol-2).
- src/protocol/pairing/mod.rs:693  SWALLOWED  the peer-fingerprint delete failure is dropped; the trust anchor for an unpaired device survives (finding protocol-2).
- src/protocol/payload_transfer.rs:267  INTENDED  best-effort removal of the partial file after a failed copy (the file was created with `create_new`, so it is ours).
- src/protocol/payload_transfer.rs:274  INTENDED  best-effort removal of the truncated file; same reasoning as :267.
- src/protocol/payload_transfer.rs:283  INTENDED  best-effort removal after a flush failure; same reasoning as :267.
- src/protocol/payload_transfer.rs:312  INTENDED  best-effort removal of the empty file when the receiver never connected; same reasoning as :267.
- src/protocol/payload_transfer.rs:333  INTENDED  best-effort removal of the empty unique-destination file; same reasoning as :267.
- src/protocol/payload_transfer.rs:377  INTENDED  best-effort removal of the partial streaming file after a failed copy; same reasoning as :267.
- src/protocol/payload_transfer.rs:384  INTENDED  best-effort removal of the over-cap streaming file; same reasoning as :267.
- src/protocol/payload_transfer.rs:393  INTENDED  best-effort removal after a flush failure on the streaming path; same reasoning as :267.
- src/protocol/payload_transfer.rs:423  INTENDED  best-effort removal of the empty file when the streaming receiver never connected; same reasoning as :267.
- src/protocol/payload_transfer.rs:443  INTENDED  best-effort removal of the empty unique-destination file on the streaming path; same reasoning as :267.

Part B — grep hits (`.ok()` / `unwrap_or_default()` / `unwrap_or_else(|_|`) in production code

- src/protocol/types.rs:136  INTENDED  a `targetProtocolVersion` that does not fit in `u32` becomes `None` and is turned into a deserialization error three lines later (types.rs:138); nothing is masked.
- src/protocol/own_identity.rs:44  INTENDED  an unreadable `device_id` file reads as "absent", and both fallbacks are the documented recovery paths: recover the id from the own certificate's CN (own_identity.rs:71-76, "Cert is the stronger artifact") or mint a fresh identity when there is no certificate either (own_identity.rs:77). The one lossy case — an unreadable id file with no own certificate — is already an identity loss.
- src/protocol/connection_loop.rs:258  INTENDED  a registry miss yields the device id as the display name in the `PairRequested` event; the event carries no key and clients re-read the device over the authenticated API (connection_loop.rs:249-252).
- src/protocol/crypto.rs:114  INTENDED  a non-UTF-8 CN becomes "no CN" and the caller gets a clear error (crypto.rs:117).
- src/protocol/crypto.rs:690  INTENDED  a legacy certificate that will not parse is treated as "CN does not match" — the documented outcome for that arm is "left untouched, the caller regenerates" (crypto.rs:670-673).
- src/protocol/crypto.rs:691  INTENDED  same adoption test: a CN that will not parse cannot equal `device_id`, so the legacy file is left alone as documented.
- src/protocol/connection/outbound.rs:40  INTENDED  our own socket's local address; `None` is handled by the consumer with a clear error (src/api/handlers/share.rs:172-176).
- src/protocol/connection/outbound.rs:175  INTENDED  same as outbound.rs:40.
- src/protocol/mdns_discovery.rs:259  INTENDED  our own hostname for our own mDNS record; the fallback `"rust-connect"` is a valid host name.
- src/protocol/mdns_discovery.rs:260  INTENDED  a non-UTF-8 hostname takes the same fallback.
- src/protocol/listener.rs:29  INTENDED  "no permit" means the inbound cap is reached; the caller logs and drops the connection (listener.rs:112-115).
- src/protocol/listener.rs:39  INTENDED  `ss` missing or failing yields "holder not visible"; this is a diagnostic string only (listener.rs:79-84).
- src/protocol/connection/inbound.rs:32  DEFAULT-MASKS  a peer address that cannot be read becomes `None` and the LAN-only guard is skipped (finding protocol-4).
- src/protocol/connection/inbound.rs:33  INTENDED  our own local address; `None` is handled by the consumer with a clear error (src/api/handlers/share.rs:172-176).
- src/protocol/connection/inbound.rs:279  INTENDED  `accept_as_client` is `#[cfg(any(test, feature = "test-helpers"))]`-gated (not in a production build); a peer address that cannot be read is unused there.
- src/protocol/connection/inbound.rs:280  INTENDED  same gate; our own local address, unused there.
- src/protocol/connection/inbound.rs:331  INTENDED  same gate as inbound.rs:279.
- src/protocol/connection/inbound.rs:332  INTENDED  same gate as inbound.rs:280.
- src/protocol/connection/inbound.rs:376  INTENDED  same gate as inbound.rs:279.
- src/protocol/connection/inbound.rs:377  INTENDED  same gate as inbound.rs:280.
- src/protocol/connection/inbound.rs:490  INTENDED  same gate as inbound.rs:279.
- src/protocol/connection/inbound.rs:491  INTENDED  same gate as inbound.rs:280.

Part B — extra discard sites in production code (not reported by clippy)

- src/protocol/keepalive.rs:42  SWALLOWED  the non-Linux twin of keepalive.rs:29 — the same dropped socket-option error (finding protocol-3).
- src/protocol/connection/mod.rs:494  INTENDED  not an error discard: a `&mut` binding that silences an `unused_mut` warning in production builds (the comment at mod.rs:488-492).

Part C — cast sites (the 6 clippy reports)

- src/protocol/connection_loop.rs:458  PANIC-REACHABLE  the clippy `cast_possible_wrap` site, and also the one Part A panic site in this area: `idle_timeout_secs as i64` wraps above `i64::MAX`, and the wrapped or oversized value then panics inside `chrono::Duration::seconds` (finding protocol-1).
- src/protocol/crypto.rs:295  CAST-OK  `nb.month()` comes from `chrono::Utc::now()` (crypto.rs:292-293) — the local clock, not peer or disk input; a month is 1-12, so the truncation cannot bite.
- src/protocol/crypto.rs:296  CAST-OK  same source as crypto.rs:295 (`na`, crypto.rs:294).
- src/protocol/transcript.rs:104  CAST-OK  `SystemTime::now()` (transcript.rs:102) — the local clock; `u64` milliseconds cover 584 million years, so the `u128`→`u64` truncation is unreachable.
- src/protocol/types.rs:314  CAST-OK  `uuid.as_bytes()` from a locally generated v4 UUID (types.rs:310-311); `u8`→`i64` is lossless.
- src/protocol/types.rs:393  CAST-OK  peer-supplied `payloadSize`, but the `i >= 0` check at types.rs:392 rejects every negative value before the cast, so the sign flip cannot happen; values above `i64::MAX` take the `u64` branch at types.rs:399-401.

## How it was verified

Read-only commands; the crate was built (offline, from the pinned lockfile) but not modified.

1. The site list was reproduced with clippy on this checkout (base `e61076e`), because the crate
   root sets `#![allow(clippy::expect_used)]` (src/lib.rs:2) — a command-line `-W` does not
   override an in-source `allow`, so the `expect_used` site at tls.rs:261 only appears with
   `--force-warn`:

   ```
   cargo clippy --offline --all-targets -- \
     --force-warn clippy::indexing_slicing --force-warn clippy::expect_used \
     --force-warn clippy::string_slice --force-warn clippy::cast_possible_wrap \
     --force-warn clippy::cast_possible_truncation --force-warn clippy::cast_lossless \
     --force-warn clippy::cast_sign_loss --force-warn clippy::let_underscore_must_use \
     --force-warn clippy::let_underscore_untyped
   ```

   The production `src/protocol/` hits of that run are exactly the 10 panic sites, 24 discard
   sites and 6 cast sites in the brief (plus the test-module hits, which are out of scope). The
   first run without `--force-warn` produced the same list minus `tls.rs:261`, which is how the
   crate-level `allow` was found.

2. The Part A pattern search (the four classes clippy does not list) was done with:

   ```
   grep -rn 'Duration::from_secs_f64\|Duration::from_secs_f32\|from_secs_f' src/protocol
   grep -rn 'Instant::now() +\|SystemTime::now() +\|now() +\|Duration \*\|checked_add' src/protocol
   grep -rn 'with_capacity\|vec!\[.*; \|reserve' src/protocol
   grep -rn 'allow(clippy::unwrap_used)\|allow(clippy::expect_used)' src/protocol
   ```

   - No `Duration::from_secs_f*` exists anywhere in `src/protocol`.
   - `Instant + Duration` exists once in production code: `payload_transfer.rs:72` (classed in
     the appendix).
   - The only peer-agnostic allocation is `Vec::with_capacity(ids.len())` at connection/mod.rs:496,
     where `ids` is the set of live connections — not sized by a peer value.
   - Every `#![allow(clippy::unwrap_used)]` / `#![allow(clippy::expect_used)]` in `src/protocol`
     is inside a `#[cfg(test)] mod …` block (checked with `grep -n -B4` per file: own_identity.rs:111,
     payload_transfer.rs:580 and :976, connection/tls.rs:373, connection/outbound.rs:460,
     udp_unicast.rs:74, replay.rs:276, types.rs:601, mdns_discovery.rs:702, transcript.rs:128,
     router.rs:252, connection_loop.rs:487, discovery.rs:458, keepalive.rs:46, packet.rs:130,
     mod.rs:129 and :179, listener.rs:365, :462 and :657, crypto.rs:1012). So there is no
     production `.unwrap()`/`.expect()` hidden behind an allow; the only production one in the
     whole area is `tls.rs:262` (the clippy site tls.rs:261).
   - Subtraction on peer-derived lengths: `packet.rs:89` (guarded), `connection/mod.rs:146/159/
     200/226` (guarded), `pairing/mod.rs:912` (guarded, see the appendix for the lock-order
     argument). Peer numerics in the area are limited to `targetProtocolVersion`
     (types.rs:135, range-checked), the packet `id` (types.rs:161, never read by either
     reference) and `payloadSize` (types.rs:388/399); the pair timestamp
     (connection_loop.rs:91) is compared with `abs_diff`, which is overflow-safe (and pinned by
     `test_pair_timestamp_distance_is_overflow_safe`, connection_loop.rs:515).

3. **protocol-1 (the chrono panic).** The bound is read out of the pinned dependency source, not
   assumed:

   ```
   $CARGO_HOME/registry/src/index.crates.io-*/chrono-0.4.45/src/time_delta.rs
   ```

   - line 215-217: `pub const fn seconds(seconds: i64) -> TimeDelta { expect(TimeDelta::try_seconds(seconds), "TimeDelta::seconds out of bounds") }`
   - line 227-229: `try_seconds(seconds) = TimeDelta::new(seconds, 0)`
   - line 86-95: `new` returns `None` when `secs < MIN.secs || secs > MAX.secs`
   - line 75-78: `MAX.secs = i64::MAX / MILLIS_PER_SEC` (= 9 223 372 036 854 775) and
     `MIN.secs = -i64::MAX / MILLIS_PER_SEC - 1` (= -9 223 372 036 854 776); `MILLIS_PER_SEC = 1000`
     (line 35).

   `chrono::Duration` in this crate is that `TimeDelta` (`use chrono::{DateTime, Duration, Utc}`,
   pairing/mod.rs:10). So `chrono::Duration::seconds(9_223_372_036_854_776)` panics, and
   `chrono::Duration::seconds(i64::MIN)` (what `9_223_372_036_854_775_808_u64 as i64` produces)
   panics. Both values are accepted by the config layer: the `toml` crate hands a non-negative
   `i64` to serde's `u64` visitor
   (`toml-1.2.3+spec-1.1.0/src/de/deserializer/value.rs:95-99`, with `deserialize_u64`
   forwarded to `deserialize_any` at :247), so `idle_timeout_secs = 9223372036854776` in the
   config file parses into the `u64` field; and the CLI flag is a raw `u64`
   (src/cli/mod.rs:69), which carries the wrapping case as well. No code between the config file
   and the call site clamps or validates the value (src/config/settings.rs:280-292 validates
   only the three ports; src/bootstrap.rs:116-117 assigns it verbatim). The panic lands inside
   the `select!` arm of `run_packet_loop` (connection_loop.rs:453-482), so it unwinds
   `handle_connection` before `cm.disconnect(...)` at listener.rs:274 and before the cancel token
   is removed (listener.rs:224-235) — the link stays in the `connections` map and the device
   keeps showing as connected. The outbound path is the same shape
   (src/services/connection_orchestrator.rs:130-138 and :414-424).

   The idle-timeout branch is never exercised with a non-zero value anywhere in the suite — the
   only mention of the setting in `tests/` is the dead-knob lint (tests/dead_knob_lint.rs:72),
   which asserts the field is *read* somewhere, not that its value is sane.

4. **protocol-2 (the unpair trust store).** Read in full: src/protocol/pairing/mod.rs:684-723
   (`unpair`), src/protocol/crypto.rs:730-764 (`delete_certificate`), src/protocol/crypto.rs:
   956-984 (`delete_peer_certificate` — it removes both `<id>_peer.crt` and
   `<id>_fingerprint.txt`), and the anchor gate that stays satisfied at src/protocol/pairing/
   mod.rs:532. Callers of `unpair`: src/protocol/connection_loop.rs:273 (the phone's `pair:false`),
   src/protocol/connection_loop.rs:209 (the pair-accept rollback), src/protocol/pairing/mod.rs:343
   (re-pair over an existing pairing), src/api/handlers/device.rs:358-362 (the API, which
   answers `200` because `unpair` returns `Ok`). The sibling
   failure in the same function — the `save_to_disk` failure — *is* logged
   (src/protocol/pairing/mod.rs:699-701), which is what makes the two deletes look like an
   oversight rather than a policy.

5. **protocol-3 (keepalive).** Read in full: src/protocol/keepalive.rs:27-44, its two callers
   (src/protocol/connection/inbound.rs:39, src/protocol/connection/outbound.rs:174), and the
   liveness model that depends on it (src/protocol/connection_loop.rs:372-392 plus the comment
   at :373-385 explaining why there is no application-level probe: Android renders an incoming
   `kdeconnect.ping` as a user-visible "Ping!" notification). The contrasting handled case is
   src/protocol/discovery.rs:151-157, where the same class of setsockopt failure is logged at
   warn with an explanation. The existing test (src/protocol/keepalive.rs:56-104) asserts the
   options are *set* on this host's kernel; it cannot exercise a kernel that rejects them.

6. **protocol-4 (the peer-address guard).** Read in full: src/protocol/connection/inbound.rs:32-50.
   The sibling `local_addr` read at :33 and the consumer that turns its `None` into a user-visible
   error (src/api/handlers/share.rs:172-176) were checked to confirm the two `.ok()` calls are
   not equivalent.

7. The crate's own lib test suite was run to confirm the area is green as audited (no test was
   added, removed or changed):

   ```
   cargo test --offline --lib
   ```

   ```
   running 1296 tests
   test result: ok. 1296 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 31.02s
   ```

   This is a green baseline, not a proof of any finding: none of the four findings is reachable
   from the suite's inputs (see the Critique for why).

## Critique — blunt

**The brief's tooling points at the wrong thing.** Part A says "the sites below are every expect,
index and slice clippy reports" and asks for the invariant behind each. In this area the honest
answer is that all ten of those sites are unreachable, and the one site that really panics is
not in the list — clippy flagged the *cast* at connection_loop.rs:458, and the panic is two
tokens later inside a dependency constructor. A linter that enumerates `indexing_slicing` and
`expect_used` sites is a site list, not a bug list; a panic in `Duration::seconds` fed a wrapped
integer is invisible to it, and so is the class of bug the area is most exposed to (values that
cross three unchecked conversions: u64 → i64 → chrono::TimeDelta). If this audit is going to be
repeated, the productive form is "find every u64→Duration conversion in the tree", not "read
every index clippy printed".

**The classification scheme has no slot for the two worst sites.** Both MEDIUM findings are
local, best-effort-looking steps whose failure silently disables a documented guarantee: three
setsockopt calls, and two file deletions. Read in isolation each looks like textbook
"harmless by its nature" cleanup, which is what the INTENDED class is for. But the daemon's
liveness model is stated in the code as resting on exactly those three calls
(connection_loop.rs:373-378), and the trust anchor for an unpaired device is exactly the file
whose deletion is dropped (pairing/mod.rs:532). The scheme's SWALLOWED definition — "state in
memory or on disk is now wrong, and nothing logs it" — catches them, but only if you read the
call chain first; the site itself looks harmless. A classification that cannot be applied at the
site without reading the whole subsystem will be applied at the site, and these two will be
missed.

**The liveness design traded a noisy mechanism for a silent one.** The 2026-08-06 attempt sent
a real `kdeconnect.ping` per idle tick and was reverted because Android renders incoming pings
as user-visible "Ping!" notifications (connection_loop.rs:380-386). That reasoning is sound and
the conclusion drawn from it was too strong: the fix was "delete the application-level probe",
leaving TCP keepalive as the *only* liveness detector, and its arming is best-effort and
unlogged. The right shape is a probe the phone does not surface — a periodic re-exchange of the
identity on the existing link, or a TCP-level zero-byte write, or a keepalive whose failure is
at minimum a warn line. As it stands, a kernel that refuses `TCP_KEEPIDLE` (anything older than
2.6.37) gives the daemon a link it can never declare dead, and the phone a paired device that
silently does nothing. "No liveness at all, silently" is worse than "a notification every 30
seconds".

**The payload leg is the one peer-supplied address the daemon connects to without checking it.**
`PayloadTransfer::connect_receiver` (payload_transfer.rs:206-244) parses the `ip` out of the
peer's `payloadTransferInfo` and connects there, with no check that the address is private, that
it equals the link peer, or that it is on-link. The share plugin keeps the peer's `ip` verbatim
when it is present (src/plugins/share.rs:351-357) and only falls back to the link peer address
when it is absent. Every other peer-supplied address in this area IS checked — the UDP
discovery path rejects non-private sources (discovery.rs:301-306) and the inbound TCP path
rejects non-private sources (inbound.rs:43-50) — so the payload leg is the one place the rule
is missing. The blast radius is bounded (the TOFU pin means the handshake fails against a host
that is not the real peer, so this is a connection attempt and a leaked client certificate
rather than a data leak), but a paired phone can make the daemon open TLS connections to
arbitrary hosts the daemon can reach, including hosts on the LAN the phone itself cannot see.
That is a real design hole and it is in none of the three parts of this brief.

**"Paired" is a boolean in one map and a fingerprint file on disk, and nothing makes them
atomic.** The unpair path writes the map (paired.json) and deletes two files, with the map
write's failure logged and the file deletions' failures not (protocol-2). The accept path has
the same shape in reverse: `accept_pairing` stores the peer certificate and the fingerprint
before it records the pairing (pairing/mod.rs:545-551), so a crash between the two leaves a
fingerprint with no pairing, and the anchor gate treats that fingerprint as sufficient
(pairing/mod.rs:532). The module's own doc comments call this out ("the mid-store crash
window in `store_peer_certificate`", src/protocol/pairing/mod.rs:486-497) and then work around it
rather than
fixing it. "Unpaired" should be one durable fact with one writer, not three artifacts that can
disagree.

**What the tests do not cover, and will not.** Every test in this area runs on one host, on one
kernel, with a clock the test can pause. The keepalive test asserts the options are set on this
kernel — it cannot express "the kernel refused them". The idle-timeout branch is never entered
with a non-zero value in any test in the tree, so the chrono panic is invisible to the suite;
the dead-knob lint (tests/dead_knob_lint.rs:72) only checks that the setting is read somewhere.
The unpair path is exercised, but only against a writable temp directory, so the certificate
deletion never fails. The three findings above are all "the environment is not what the code
assumes" bugs, and the suite is structurally unable to express an environment that misbehaves.

**Where I was least sure.**

1. *protocol-1's severity.* The trigger is the local config file or the CLI flag, which the
   ladder's LOW clause ("reachable only from local disk the user controls") covers by its
   letter; the consequence is a task panic and a zombie connection, which the MEDIUM clause
   ("an action the user or phone asked for silently does not happen") describes better. I chose
   MEDIUM and did not choose HIGH, because no peer can reach this value. A reviewer who weights
   the trigger over the consequence would put it at LOW.
2. *protocol-3's class.* SWALLOWED versus INTENDED is a coin flip on the site alone: a
   setsockopt failure "looks like" best-effort tuning. I filed it because the daemon's own
   comments make those options load-bearing and because the same failure is logged one file
   away — but on any kernel from 2.6.37 onward these calls do not fail, so the practical
   exposure is a decade-old kernel, not a hostile peer.
3. *protocol-2's class.* The two deletes are "best-effort cleanup" in shape, and the brief lists
   exactly that shape as INTENDED. I filed it because the trust store is durable state and not
   scratch, and because the user (or the phone) asked for the revocation. If a reviewer decides
   "removing a file" is always INTENDED, this finding disappears.
4. *protocol-4.* `if let Some(addr) = peer_addr` looks deliberate — the author wrote the `if
   let` — so it could be read as an intentional "unknown address ⇒ don't restrict". It fails
   open on a LAN-only rule, though, and `getpeername` on an accepted socket does not fail, so
   the finding is a defence-in-depth gap rather than a live hole. LOW is the honest severity.
5. *crypto.rs:690/691 and own_identity.rs:44.* I classified both INTENDED after tracing the
   recovery paths (a parse failure falls into the same "regenerate" arm the docs describe). A
   reviewer who applies DEFAULT-MASKS at the site — "a parse failure became `None`" — without
   following the fallbacks would call both DEFAULT-MASKS. I would rather defend the traced
   answer than the surface one.
6. *connection_loop.rs:209.* I called this INTENDED because `unpair`'s only `Err` is "not
   paired" — impossible at that call site. But it has exactly the shape of the pairing/mod.rs:692
   finding I did file, and it will silently swallow the first real error `unpair` grows. The
   inconsistency between those two classifications is deliberate: today one is unreachable and
   the other is not. It is the kind of inconsistency that should not survive a refactor.

**Test run**

`cargo test --offline --lib` → 1296 passed, 0 failed (31.02 s). Green baseline for the area as
audited; see "How it was verified" item 7 for why that baseline says nothing about the four
findings.
