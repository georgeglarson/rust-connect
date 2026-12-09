# Protocol audit (OpenProject #172): grade of the auditor's record

The record graded here is `docs/audits/audit-172-protocol-auditor.md` (the auditor's
`FINDINGS.md`, unchanged). Verdicts are against the auditor's brief, quoted in the grading
brief.

## What changed

No source, test or config file.

- The auditor's `FINDINGS.md` moved, byte for byte, to
  `docs/audits/audit-172-protocol-auditor.md`: commit `67c5c8e`, a pure rename.
- This file.

Nothing was built into the crate, so the standing build-test-first requirement does not
apply (there is no behavior to write a test for). The experiments under "How it was
verified" ran from throwaway crates in the build directory with this crate as a read-only
dependency. Those crates and their artifacts are deleted; the build directory holds
`cargo-home` and `target` only.

## Grades

`severity-after` is the tier the finding takes under the brief's severity rules once reach
is checked in the shipped build. In that build integer overflow wraps (`[profile.release]`
in Cargo.toml sets no `overflow-checks`), and the local API is loopback-only and
key-checked by default (bind at src/services/service_manager.rs:452, `auth_middleware` on
the `/api/v1` routes at src/api/router.rs:262-264, key check at
src/api/middleware.rs:135-175 and src/api/auth.rs:7-22).

protocol-1  SEVERITY-WRONG  LOW  The panic is real and reproduces on the real `run_packet_loop` (src/protocol/connection_loop.rs:458; 40 of 40 runs per value, the link still registered and its cancel token still held afterwards), but its only inputs are the config file (src/config/settings.rs:36) and `--idle-timeout` (src/cli/mod.rs:69): nothing writes `state.settings` at runtime, no peer reaches it, and the brief's LOW clause "reachable only from local disk the user controls" applies.

protocol-2  CONFIRMED  MEDIUM  Reproduced: with the cert dir read-only, `unpair` returns `Ok` (src/protocol/pairing/mod.rs:684-723) although the peer-certificate delete at :693 failed unlogged (the delete at :692 drops its error the same way); `<id>_fingerprint.txt` and `<id>_peer.crt` stay, the stale pin then refuses a regenerated peer key (src/protocol/crypto.rs:828-848), and no later `unpair` reaches the deletes again (src/protocol/pairing/mod.rs:720-721). The row mislabels :692 and overstates one consequence (notes below).

protocol-3  SEVERITY-WRONG  LOW  The code is as described (three `setsockopt` results dropped at src/protocol/keepalive.rs:29, :32, :38; no other dead-idle-link detector exists, src/protocol/connection_loop.rs:372-392), but the dropped `Err` has no carrier I could find in the shipped build: the options date from Linux 2.4 and 2.6.37 (`man 7 tcp`), take constants this kernel accepts (src/protocol/keepalive.rs:56-104), need no privilege, and the unit's syscall filter allows them (packaging/rust-connect.service:83). MEDIUM needs an action that silently does not happen; what is missing at the site is a log line on a branch that does not run.

protocol-4  CONFIRMED  LOW  `tcp_stream.peer_addr().ok()` (src/protocol/connection/inbound.rs:32) feeds `if let Some(addr) = peer_addr` (src/protocol/connection/inbound.rs:43-50), so an unreadable peer address skips the LAN-only rule; nothing crashes and no asked-for action fails, no live accepted socket yields the `None`, and LOW is the only tier left.

protocol-c1  CONFIRMED  LOW  The liveness claim is protocol-3 restated and takes its severity: kernel keepalive is the only dead-idle-link detector and its arming is unlogged (src/protocol/keepalive.rs:29-38, src/protocol/connection_loop.rs:373-386; the 2026-08-06 ping removal is commit 42fd4df). Two of its supporting statements are wrong (notes below).

protocol-c2  CONFIRMED  off-ladder  The payload leg dials the peer's `ip` and `port` with no check (src/protocol/payload_transfer.rs:210-224) and a present `ip` is kept verbatim (src/plugins/share.rs:351-357). The claim states no severity, and no tier of the ladder names "a peer can make the daemon connect to an arbitrary host". Two supporting statements are wrong (notes below).

protocol-c3  CONFIRMED  LOW  As claimed, not atomic: the certificate and fingerprint are stored at src/protocol/pairing/mod.rs:545-548 before `paired.insert` at src/protocol/pairing/mod.rs:550-551 and the save at :560, and the gate at src/protocol/pairing/mod.rs:532 passes on a stored fingerprint alone. A leftover pin only constrains, so nothing the user or phone asked for fails.

### Notes on the grades

**protocol-1**

- The fix is "keep the default but log" and removes the panic. The alternative the row
  offers ("equivalently: clamp") is not one of the three the brief allows and silently
  rewrites a configured value; drop it.
- "30 s after the link comes up" is not what the code does. The idle branch
  (src/protocol/connection_loop.rs:453-482) is rebuilt on every pass of the loop and
  competes with the 30 s read timeout at src/protocol/connection/mod.rs:794-798.
  `tokio::select!` polls its branches from a random start (tokio-1.54.1,
  src/macros/select.rs:808), and the idle branch (index 3) comes before the read branch
  (index 0) in three of the four starts. Measured: the panic hit on the first idle tick in
  33 of 40 and 30 of 40 runs, on the second in 3 and 9, later otherwise.
- "clipboard/share/ping do nothing" is half right. The daemon's own sends still go out
  (`send_packet` takes only the write half, src/protocol/connection/mod.rs:623-626); what
  stops is everything the phone sends.
- Exact input ranges, measured: config and CLI values from 9223372036854776 (i64::MAX /
  1000 + 1) to i64::MAX panic directly; values from 9223372036854775808 to
  18437520701672696840 panic after the `as i64` wrap; every other `u64` is accepted. A
  config value above u64::MAX or below 0 is rejected by the TOML parser.

**protocol-2**

- The appendix line for :692 says "the peer-certificate delete failure". :692 is
  `delete_certificate`, which removes the legacy `<id>.crt` and `<id>.key`
  (src/protocol/crypto.rs:730-764). The peer certificate and the fingerprint are removed at
  :693 (`delete_peer_certificate`, src/protocol/crypto.rs:956-984).
- "a later accept/force-accept ... completes with no fresh certificate at all" holds only
  for force-accept with nothing staged. On a live link a pinned device must present a
  matching certificate (src/protocol/connection/tls.rs:100-104,
  src/protocol/connection/outbound.rs:320-325), and the packet loop stages it
  (src/protocol/connection_loop.rs:110-112 and :193-194).
- The consequence the row leaves out, and the one that hurts: the surviving pin is
  enforced. A peer that regenerated its key under the same device id is refused at every
  handshake, and because `unpair` answers `DeviceNotPaired` for an unpaired device
  (src/protocol/pairing/mod.rs:720-721), an error the delete-device handler also drops
  (src/api/handlers/device.rs:483), the daemon has no path that removes the stale files.

**protocol-3**

- Everything else in the row holds: both callers (src/protocol/connection/inbound.rs:39,
  src/protocol/connection/outbound.rs:174), the liveness comment
  (src/protocol/connection_loop.rs:373-378), the logged `SO_RCVBUF` contrast
  (src/protocol/discovery.rs:151-157).
- "if the kernel rejects one of them" is wider than the code: with `SO_KEEPALIVE` and the
  three `TCP_KEEP*` options set, a refused `TCP_USER_TIMEOUT` does not stop the probe count
  (`TCP_KEEPCNT`) from ending a dead idle link (`man 7 tcp`). Only a refused `SO_KEEPALIVE`
  leaves an idle link undetectable. UNVERIFIED by experiment; read from the manual.

**protocol-4**

- Measured on this kernel (step 9 under "How it was verified"): `getpeername` answers on a
  live accepted socket and fails with ENOTCONN only after the peer's RST, after which a
  read on the same socket fails with ECONNRESET. The only socket that yields the `None`
  cannot carry the identity read, so the fail-open has no carrier. The row says the path is
  theoretical; it is.

**protocol-c1** (the Critique's liveness paragraph)

- "anything older than 2.6.37" is wrong for `TCP_KEEPIDLE`: `TCP_KEEPIDLE`,
  `TCP_KEEPINTVL` and `TCP_KEEPCNT` date from Linux 2.4; 2.6.37 is `TCP_USER_TIMEOUT`
  (`man 7 tcp`).
- "a link it can never declare dead" is true only when `SO_KEEPALIVE` is the call that
  fails (see protocol-3).
- The proposed "TCP-level zero-byte write" sends no segment and probes nothing.

**protocol-c2** (the Critique's payload paragraph)

- "a leaked client certificate" is wrong when a fingerprint is on file. rustls verifies the
  server certificate before it emits the client's Certificate
  (rustls-0.23.48, src/client/tls12.rs:885-896, then :943), so a host that is not the
  pinned peer gets a TCP connection and a ClientHello. The daemon then reads and never
  writes payload (src/protocol/payload_transfer.rs:254-261).
- "Every other peer-supplied address in this area IS checked" is wrong twice. The mDNS leg
  is checked too, uncited (src/protocol/mdns_discovery.rs:627-629 and :674-690). The API's
  connect address is not: the handler parses any `SocketAddr`
  (src/api/handlers/device.rs:526-579; address parsed at :557, dialed at :570) and the dial
  has no private-address test (src/services/connection_orchestrator.rs:401-403,
  src/protocol/connection/outbound.rs:151-154). The brief counts a local-API request as
  peer input.

**protocol-c3** (the Critique's "Paired is a boolean" paragraph)

- The doc comment the claim cites (src/protocol/pairing/mod.rs:486-497) describes the other
  window, a PEM stored without its fingerprint, not this one.

## Missed

One appendix line's reason does not hold:

> src/protocol/pairing/mod.rs:912  GUARDED  `before_out - outgoing.len()` cannot underflow:
> the only writer that grows `outgoing` is `initiate_pairing` ..., and it must take
> `incoming.read()` (pairing/mod.rs:256) first, while this sweeper holds the `incoming`
> write guard across the subtraction

`initiate_pairing` does not hold `incoming.read()` when it inserts. The guard at
src/protocol/pairing/mod.rs:256 is a temporary of that `let` statement and is dropped at
its semicolon; the insert at :273-274 takes only `outgoing.write()`. Two defects sit behind
that line.

| id | file:line | part | class | severity | what fails and what the user or phone sees | call chain / evidence (file:line each step) | smallest fix |
|---|---|---|---|---|---|---|---|
| protocol-g1 | src/protocol/pairing/mod.rs:912 (with :899), :384 and :256, :886 | A: the lock order behind a line the auditor marked GUARDED. No part of the brief asks for it. | lock-order deadlock reachable from peer input. Not one of the brief's classes: nothing panics, no error is swallowed, nothing is cast. | HIGH | Three packet loops handling a `kdeconnect.pair` packet at the same moment park the pairing handler forever. The daemon still lists every phone as connected, and from then on nothing that touches pairing returns: each phone that sends a pair packet has its packet loop parked, so nothing else it sends is processed; `GET /api/v1/devices` and `GET /api/v1/devices/{id}` hang (src/api/handlers/device.rs:71-79 and :138-148); the pair endpoint hangs (src/api/handlers/device.rs:183); the connect-time setup of every unpaired outbound link hangs (src/services/connection_orchestrator.rs:70-72). Nothing is logged. A restart is the only way out. No pairing is needed: the inbound handshake accepts any certificate before pairing (src/protocol/connection/tls.rs:100-105), and the packet loop handles pair packets ahead of the paired check (src/protocol/connection_loop.rs:68-315; the check is at :316). | A phone sends `kdeconnect.pair {pair:true, timestamp}` → src/protocol/connection_loop.rs:194 `receive_pair_request_with_cert` → src/protocol/pairing/mod.rs:346 `cleanup_expired` → :899 takes the `incoming` write guard and holds it to the end of the function (:926) across `self.outgoing.read().await` at :912 (caller A). A second caller at :384, or the API's `initiate_pairing` at :256, holds the `outgoing` read guard of that one statement across `self.incoming.read().await` (caller B). A third asks for `outgoing.write()` and queues behind B (caller C): :886 in its own sweep, :273, :442 or :656. tokio's RwLock is write-preferring: "a read lock will not be given out until all write lock requests that were queued before it have been acquired and released" (tokio-1.54.1, src/sync/rwlock.rs:41-46). A's read waits behind C, C waits for B's guard, B waits for A's. Reproduced three ways (outputs under "How it was verified", step 7): the model in step 7 deadlocks with the guard held and completes with it dropped; the real handler driven by three tasks calling `receive_pair_request` in a loop stalled for good after 242 to 1322 iterations, while two tasks ran 336,317 and 690,150 iterations without a stall; end to end, over real TLS links through the real `run_packet_loop`, 19 to 23 unpaired links sending 190 to 276 pair requests wedged the handler about half a second into each of 3 runs. | None of the three applies; they describe swallowed errors. In `cleanup_expired`, count the removals inside the two `retain` closures (src/protocol/pairing/mod.rs:888-896 and :901-909) instead of re-reading `outgoing` at :912, so no `incoming` guard is ever live across an `outgoing` acquisition. Also split :256 and :384 into two statements, so no `outgoing` read guard is live across `incoming.read()`. The first change alone was run in a scratch copy of the module: 8 casts, 20 s each, no stall; the untouched copy stalled within 2 s. |
| protocol-g2 | src/protocol/pairing/mod.rs:912 | A (pattern 4: subtraction on a count) | PANIC-REACHABLE in a debug build; wraps in the shipped build | LOW | `before_out - self.outgoing.read().await.len()` underflows when `initiate_pairing` inserts between the sweeper's `drop(outgoing)` (:897) and its re-read (:912). A debug build panics the calling task with "attempt to subtract with overflow": the API handler's task, or a phone's packet loop when the sweep was the phone's. The shipped build wraps: `cleanup_expired` returns a count near usize::MAX, logs "Cleaned up expired pairing requests" with it (src/protocol/pairing/mod.rs:918-922) and takes the `pending_certs` lock for nothing (:914). The wrapped value is only compared with 0 and logged, so release loses a truthful log line and nothing else. | Two overlapping `POST /api/v1/devices/{id}/pair` calls (src/api/handlers/device.rs:261 → src/protocol/pairing/mod.rs:243 sweep → :273-274 insert), or one of them against a phone-driven sweep (src/protocol/connection_loop.rs:194 → src/protocol/pairing/mod.rs:346). Reproduced: two tasks calling `initiate_pairing` in a loop panicked at src/protocol/pairing/mod.rs:912 after 236 iterations (25 ms); with overflow checks off the same casts never panicked: a `cleanup_expired` caller saw an oversized count in 1 run of 6, and two `initiate_pairing` tasks ran 441,068 iterations. | None of the three applies. The same change as protocol-g1 (count inside the `retain` closures). The scratch copy with it returned no oversized count and panicked in none of 8 casts. |

HIGH for protocol-g1 is the nearest tier, not a literal one. The rule says a peer can "crash
the daemon or a task"; here a peer parks tasks for good, with no panic message and with
their locks still held, which is worse than a crash. The rule has no rung for it.

All 71 classed appendix lines were read against the code. The ones I checked hardest:

- src/protocol/pairing/mod.rs:912. The one that fails.
- src/protocol/payload_transfer.rs:72. `Instant + Duration` with a peer-sized payload:
  `payload_size / 65536` bounds the duration at 2.8e14 s, so no overflow. Holds.
- src/protocol/connection/mod.rs:146, :159, :200, :226. `buf.len() - start`: `buf` is a
  `&mut Vec` local to the call and `truncate(start)` never goes below `start`. Holds.
- src/protocol/types.rs:393 and :545, src/protocol/own_identity.rs:44,
  src/protocol/crypto.rs:690-691, src/protocol/connection_loop.rs:209. Hold.
- src/protocol/connection/inbound.rs:33 and src/protocol/connection/outbound.rs:175. The
  reason is incomplete without being wrong: it says the consumer of a `None` local address
  answers with a clear error and cites one of two consumers
  (src/api/handlers/share.rs:172-176). The other (src/plugins/mpris/mod.rs:977) declines
  album art silently, by that plugin's own documented upstream parity
  (src/plugins/mpris/mod.rs:1066-1069), and `getsockname` answered on every socket I tried,
  a reset one included (step 9). Not written up as a finding.
- Two lines lack the gate note the auditor's scope note promises for gated code:
  src/protocol/connection/outbound.rs:40 sits in a `test-helpers`-gated function (:24), and
  src/protocol/replay.rs:100 and :105 are in a module declared only under
  `cfg(any(test, feature = "test-helpers"))` (src/protocol/mod.rs:22-23).

## How it was verified

Host: Linux 7.3.7-300.fc45.x86_64, 32 CPUs, rustc 1.97.1, cargo 1.97.1, offline.

1. The move.

   ```
   git mv FINDINGS.md docs/audits/audit-172-protocol-auditor.md
   git commit -m "audit(protocol): keep the auditor's record"
   ```

   The first commit (`0a79808`) took only the new path, because the pathspec I gave
   covered that path alone. I amended it before anything else was committed: `67c5c8e`,
   `FINDINGS.md => docs/audits/audit-172-protocol-auditor.md | 0`, 0 insertions, 0
   deletions.

2. Baseline and site lists.

   - `cargo test --offline --lib` → `test result: ok. 1296 passed; 0 failed; 0 ignored; 0
     measured; 0 filtered out; finished in 32.00s`. The same count the auditor reports.
   - `cargo clippy --offline --all-targets -- --force-warn clippy::indexing_slicing
     --force-warn clippy::expect_used --force-warn clippy::string_slice --force-warn
     clippy::cast_possible_wrap --force-warn clippy::cast_possible_truncation
     --force-warn clippy::cast_lossless --force-warn clippy::cast_sign_loss --force-warn
     clippy::let_underscore_must_use --force-warn clippy::let_underscore_untyped`. I paired
     each warning with its `-->` line and dropped every line at or after a file's first
     bare `#[cfg(test)]`. Result: 8 `indexing_slicing`, 1 `string_slice`, 1 `expect_used`,
     24 `let_underscore` sites, 1 `cast_possible_wrap`, 3 `cast_possible_truncation`, 1
     `cast_lossless`, 1 `cast_sign_loss`. That is the brief's 10, 24 and 6 exactly.
   - The brief's Part B grep, `grep -rn '\.ok()\|unwrap_or_default()\|unwrap_or_else(|_|'
     src/protocol`, filtered the same way: 22 production hits, the same 22 lines the
     auditor's appendix lists.
   - The Part A pattern greps (duration constructors, `Instant + Duration`, capacity
     sized by a value, subtraction, `allow(clippy::unwrap_used)`): every `allow` in
     `src/protocol` sits inside a `#[cfg(test)]` module; the only production subtraction
     on a count that can move underneath the reader is src/protocol/pairing/mod.rs:912.
   - `grep -rn 'run_packet_loop(' tests`: 14 callers, every one passing `0` for the idle
     timeout.
   - `grep -rn 'settings' src/api`: no handler writes `state.settings`.

3. Reading the pinned sources, from the crate cache and from
   `$CARGO_HOME/registry/src` after the build: chrono-0.4.45 `src/time_delta.rs` (`seconds`
   is `expect(try_seconds(..))`; `MAX.secs = i64::MAX / 1000`, `MIN.secs = -i64::MAX /
   1000 - 1`), toml-1.2.3+spec-1.1.0 `src/de/deserializer/value.rs` (a non-negative integer
   goes to the `u64` visitor as `i64`; `u64` is forwarded to `deserialize_any`),
   rustls-0.23.48 `src/client/tls12.rs`, tokio-1.54.1 `src/macros/select.rs` and
   `src/sync/rwlock.rs`.

4. `man 7 tcp`: `TCP_KEEPCNT (since Linux 2.4)`, `TCP_KEEPIDLE (since Linux 2.4)`,
   `TCP_KEEPINTVL (since Linux 2.4)`, `TCP_USER_TIMEOUT (since Linux 2.6.37)`.

5. `git log --format='%h %ad %s' --date=short -S'kdeconnect.ping' --
   src/protocol/connection_loop.rs` → `42fd4df 2026-08-06 fix(keepalive): remove the
   user-visible ping probe — kernel owns liveness`.

6. Protocol-1, run. A scratch binary (tokio 1.54.1, chrono 0.4.45, tempfile, this crate
   with `test-helpers`) did three things.

   - `chrono::Duration::seconds` under `catch_unwind`:

     ```
     i64::MAX/1000 - 1                                              -> OK
     i64::MAX/1000                                                  -> OK
     i64::MAX/1000 + 1                                              -> PANIC: TimeDelta::seconds out of bounds
     9223372036854776 (one year in ns)                              -> PANIC: TimeDelta::seconds out of bounds
     i64::MAX (largest integer a config file can carry)             -> PANIC: TimeDelta::seconds out of bounds
     9223372036854775808u64 as i64                                  -> PANIC: TimeDelta::seconds out of bounds
     18437520701672696840u64 as i64 (=-i64::MAX/1000 - 1: last wrap value that panics) -> PANIC: TimeDelta::seconds out of bounds
     18437520701672696841u64 as i64 (=-i64::MAX/1000: first wrap value that is OK) -> OK
     u64::MAX as i64 (-1)                                           -> OK
     ```

     (Between these lines the default panic hook printed `TimeDelta::seconds out of bounds`
     once per `PANIC`; left out here.)

   - `AppSettings::load_from_file` on `idle_timeout_secs = ...`:

     ```
     9223372036854776       -> parsed as u64 9223372036854776
     9223372036854775807    -> parsed as u64 9223372036854775807
     9223372036854775808    -> parsed as u64 9223372036854775808
     18446744073709551615   -> parsed as u64 18446744073709551615
     18446744073709551616   -> rejected: TOML error: TOML parse error at line 1, column 21 ... invalid type: integer `18446744073709551616` as i128, expected u64
     -1                     -> rejected: TOML error: TOML parse error at line 1, column 21 ... invalid value: integer `-1`, expected u64
     ```

     (The parser's two caret lines are left out of each rejection.)

   - The real `run_packet_loop` over a real in-process TLS link (`AppState::new_without_input`,
     `ConnectionManager::accept_test` on the daemon side, `ConnectionManager::connect` on
     the peer side, one registered cancel token), on a current-thread runtime with
     `start_paused(true)`, 40 runs per value:

     ```
     == run_packet_loop with out-of-range idle 9223372036854776: 40 runs on the paused clock ==
       tick on which the loop task panicked (30 s of idle per tick) -> runs:
         tick  1: 33
         tick  2: 3
         tick  3: 2
         tick  4: 1
         tick  6: 1
       panic message x40: TimeDelta::seconds out of bounds
       after the panic: link still registered as connected in 40/40 runs; cancel tokens still registered: 40

     == run_packet_loop with out-of-range idle i64::MAX: 40 runs on the paused clock ==
         tick  1: 30
         tick  2: 9
         tick  3: 1
       panic message x40: TimeDelta::seconds out of bounds
       after the panic: link still registered as connected in 40/40 runs; cancel tokens still registered: 40

     == run_packet_loop with in-range idle 3600 (control): 40 runs on the paused clock ==
       no panic x40: tick 14: no panic within the tick budget
     ```

7. Protocol-g1 and protocol-g2, run. A model on two tokio `RwLock`s, a stress harness on
   the real handler (4-worker multi-thread runtime), an end-to-end run over real links, and
   a run of a fixed copy of the module. The first three drive this crate's public API.

   - A model of the three acquisitions on two tokio `RwLock`s, interleaving forced with a
     barrier and two `Notify`s on a current-thread runtime:

     ```
     incoming guard held across outgoing.read() = true: A finished false, B finished false, C finished false
     incoming guard held across outgoing.read() = false: A finished true, B finished true, C finished true
     ```

     The model, which is the reproducer to turn into a test (tokio with `macros`,
     `rt-multi-thread`, `sync`, `time`):

     ```rust
     use std::sync::Arc;
     use std::time::Duration;
     use tokio::sync::{Barrier, Notify, RwLock};

     #[tokio::main(flavor = "current_thread")]
     async fn main() {
         for hold_guard_across in [true, false] {
             let (outgoing, incoming) = (Arc::new(RwLock::new(0u32)), Arc::new(RwLock::new(0u32)));
             let taken = Arc::new(Barrier::new(3)); // A, B and the conductor
             let go_a = Arc::new(Notify::new());
             let go_b = Arc::new(Notify::new());

             // B: pairing/mod.rs:384 and :256 — the `outgoing` read guard of that
             // statement is still held while `incoming.read()` is awaited.
             let b = tokio::spawn({
                 let (l, r, t, g) = (outgoing.clone(), incoming.clone(), taken.clone(), go_b.clone());
                 async move {
                     let out = l.read().await;
                     t.wait().await;
                     g.notified().await;
                     let _inp = r.read().await;
                     drop(out);
                 }
             });
             // A: pairing/mod.rs:899-912 — `incoming` write guard held across
             // `self.outgoing.read().await.len()`.
             let a = tokio::spawn({
                 let (l, r, t, g) = (outgoing.clone(), incoming.clone(), taken.clone(), go_a.clone());
                 async move {
                     let inp = r.write().await;
                     t.wait().await;
                     g.notified().await;
                     if !hold_guard_across {
                         drop(inp);
                     }
                     let _n = l.read().await;
                 }
             });
             taken.wait().await; // A holds incoming, B holds outgoing
             // C: pairing/mod.rs:886, :273, :442 or :656 — any `outgoing.write()`.
             let c = tokio::spawn({
                 let l = outgoing.clone();
                 async move {
                     let _out = l.write().await;
                 }
             });
             for _ in 0..50 {
                 tokio::task::yield_now().await; // C queues behind B's read guard
             }
             go_a.notify_one();
             for _ in 0..50 {
                 tokio::task::yield_now().await; // A asks for outgoing.read()
             }
             go_b.notify_one();
             for _ in 0..50 {
                 tokio::task::yield_now().await; // B asks for incoming.read()
             }
             async fn finished(h: tokio::task::JoinHandle<()>) -> bool {
                 tokio::time::timeout(Duration::from_millis(300), h).await.is_ok()
             }
             println!(
                 "incoming guard held across outgoing.read() = {hold_guard_across}: A finished {}, B finished {}, C finished {}",
                 finished(a).await,
                 finished(b).await,
                 finished(c).await
             );
         }
     }
     ```

   - The real handler, hammered. Tasks of three kinds share one `PairingHandler`: `peer`
     calls `receive_pair_request` then `reject_pairing`; `peerrecv` calls
     `receive_pair_request` with a fresh id each time; `user` calls `initiate_pairing` then
     `reject_pairing`; `probe` calls `cleanup_expired` and watches its return value. A
     stall is "no iteration completed for 1.5 s".

     | cast | tasks | result |
     |---|---|---|
     | `probe` | 12 | 4,368,992 iterations in 20 s, no stall, no panic |
     | `peerrecv` | 2 | 690,150 iterations in 10 s, no stall |
     | `peerrecv` | 3 | stalled after 1,322 iterations; all three tasks inside `receive_pair_request` |
     | `peer` | 2 | 336,317 iterations in 10 s, no stall |
     | `peer` | 3 | stalled after 242 iterations; two tasks in `receive_pair_request`, one in `reject_pairing` |
     | `user` | 2 | `attempt to subtract with overflow @ src/protocol/pairing/mod.rs:912` after 236 iterations (25 ms) |
     | `mixed` (`probe`, `user`, `peer`) | 12 | stalled after 1 iteration |

     `eu-stack -p` on a hung 12-task run: the main thread in `Runtime::block_on` →
     `CachedParkThread::park`, three workers in `park_condvar`, one in the driver's
     `ep_poll`; 0 % CPU for 10 minutes until I killed it.

   - The same binary with `overflow-checks = false` (a `wrap` profile inheriting `dev`, the
     release arithmetic): `probeuser` with 3 tasks stalled in 6 runs of 6 and
     `cleanup_expired` returned an oversized `removed` in 1 of them; `user` with 2 tasks ran
     441,068 iterations in 10 s without a panic.

   - End to end. Real TLS links (one peer certificate, a fresh device id per link, a link
     opened every 5 ms up to 48), the real `run_packet_loop` per link with idle timeout 0,
     every link sent `Packet::pair_request_with_timestamp(Utc::now().timestamp())` in a
     tight loop, and an observer called `pair_state()` under a 500 ms timeout every 10 ms.
     Three runs:

     ```
     links opened: 21 (cap 48), pair packets sent: 231
     pairing handler WEDGED after 946.481589ms: pair_state() did not return within 500 ms
       pair_state() still stuck 3 s later: true
       get_verification_key() stuck 3 s later: true
     links still registered as connected in the daemon: 21/21
     cancel tokens still registered: 21

     links opened: 19 (cap 48), pair packets sent: 190
     pairing handler WEDGED after 1.061602849s: pair_state() did not return within 500 ms
       pair_state() still stuck 3 s later: true
       get_verification_key() stuck 3 s later: true
     links still registered as connected in the daemon: 19/19
     cancel tokens still registered: 19

     links opened: 23 (cap 48), pair packets sent: 276
     pairing handler WEDGED after 1.123192853s: pair_state() did not return within 500 ms
       pair_state() still stuck 3 s later: true
       get_verification_key() stuck 3 s later: true
     links still registered as connected in the daemon: 23/23
     cancel tokens still registered: 23
     ```

   - The fix. I copied the production part of src/protocol/pairing/mod.rs into the scratch
     crate twice, with `get_verification_key` stubbed (it calls a `pub(crate)` function).
     The untouched copy still stalled (70 and 44 iterations) and still panicked at its
     line 864 (the original's :912). The copy that counts removals inside the `retain`
     closures ran 8 casts (`peerrecv` 3 and 12 tasks, `peer` 3 and 12, `user` 2 and 12,
     `probeuser` 3, `mixed` 12) for 20 s each, 586,408 to 3,758,039 iterations each: no
     stall, no panic, no oversized count.

8. Protocol-2, run. A scratch binary paired a device through the real handler
   (`set_pending_peer_cert` + `force_accept_pairing`), made the cert dir mode 0555, then
   called the real `unpair`:

   ```
   paired: true, fingerprint on file: true
   before unpair: cert dir holds ["grade-unpair-dev-aaaaaaaaaaaaaaaaaaaa_fingerprint.txt", "grade-unpair-dev-aaaaaaaaaaaaaaaaaaaa_peer.crt"]
   unpair() returned: Ok(())
   after unpair: paired: false, fingerprint on file: true (pin still enforced: true), peer certificate on file: true
   after unpair : cert dir holds ["grade-unpair-dev-aaaaaaaaaaaaaaaaaaaa_fingerprint.txt", "grade-unpair-dev-aaaaaaaaaaaaaaaaaaaa_peer.crt"]
   a regenerated peer certificate under the same id: verify_peer_certificate -> Err("Certificate error: Certificate fingerprint mismatch for device grade-unpair-dev-aaaaaaaaaaaaaaaaaaaa: expected ac23f37c..., got 4900eff7...")
   unpair() on the now-unpaired device: Err("Device not paired: grade-unpair-dev-aaaaaaaaaaaaaaaaaaaa") (delete path not reached)
   fingerprint on file after the second unpair: true
   ```

   (The two fingerprints are shortened here.)

9. `getpeername` and `getsockname` on an accepted socket, with Python's `socket` module
    (`python3 -I`), the client closed with `SO_LINGER` 0 so that it sends a RST:

    ```
    live accepted socket: getpeername -> ('127.0.0.1', 44284)
    after the peer sent RST: getpeername -> OSError 107 ENOTCONN Transport endpoint is not connected
    read on that socket -> OSError 104 ECONNRESET Connection reset by peer
    getsockname on that socket -> ('127.0.0.1', 45729)
    ```

10. Not checked, and not assumed:

   - No kernel refused the keepalive options, and none was made to. Protocol-3 and
     protocol-c1 rest on reading src/protocol/keepalive.rs and `man 7 tcp`; "the calls do
     not fail in the shipped build" is an inference from the manual, the existing test and
     the unit file, not a survey.
   - The kernel behavior attributed to `TCP_KEEPCNT` without `TCP_USER_TIMEOUT`
     (protocol-3 note) was not measured.
   - No failure of `getsockname` could be produced, and no failure of `getpeername` other
     than the reset socket of step 9 (protocol-4, and the inbound.rs:33 note).
   - The end-to-end wedge used the `test-helpers` link setup (`accept_test`, `connect`)
     instead of `accept_incoming` and the identity exchange, because the TLS helpers are
     `pub(crate)`. Everything from the packet loop inward is production code. It was not
     reproduced against a running daemon binary, on a real network interface, or under
     the release profile's optimizer settings.
   - The fix for protocol-g1 and protocol-g2 ran only in the scratch copy described above,
     never in the crate. The fixes for protocol-1 to protocol-4 were not applied or run;
     "would fix it" is from reading.
   - The release profile itself was not built; the wrap check used a `dev` profile with
     `overflow-checks = false`.
   - How fast a real attacker wedges the handler over a LAN was not measured.

## Critique — blunt

**The audit brief's three parts cannot see the worst defect in the area.** Protocol-g1 is
a lock-order inversion. Part A enumerates panics, Part B swallowed errors, Part C casts,
and the brief's own pattern 4 walked the auditor up to the line and stopped there. The
GUARDED class then accepted a lock argument that nobody ran, and the argument was wrong
twice. A brief for this area needs a part that lists every pair of locks taken together,
or it must refuse a GUARDED reason that cites a lock unless a test drives concurrent
callers through it.

**The severity ladder has no rung for a hang and none for a peer-chosen destination.**
Protocol-g1 fits "crash the daemon or a task" only by analogy: nothing crashes, the tasks
park forever and hold their locks. Protocol-c2 fits no rung at all. The ladder also leaves
two questions open that this grade had to settle by fiat. Whether the LOW clause beats the
MEDIUM clause for a disk-only input (protocol-1), and whether a trigger with no carrier in
the shipped build demotes (protocol-3). The grading brief's sentence about reach in the
shipped build settles the second. The audit brief says nothing about either.

**The fix menu covers one part.** "Log at warn, propagate with `?`, keep the default but
log" describes swallowed errors and nothing else. For Part A the auditor had to invent
fixes, and one of the two offered for protocol-1 is off-menu. Protocol-g1 and protocol-g2
have no menu entry, so both rows say so.

**CONFIRMED is too coarse.** Protocol-2 is real at the right severity, and its row still
mislabels one line and overstates a consequence. The three verdicts have no slot for "real,
right tier, narrative partly wrong", so those corrections sit in notes that a reader
skimming the verdict lines will miss. A fourth verdict would have forced them into the
line.

**The auditor executed nothing.** Every finding was verified by reading; three of the four
say "read in full", and the first was settled from chrono's source. Two of the four were
reproducible from outside the crate in minutes, on the real packet loop and with a
read-only cert dir. The other two have no carrier to reproduce. The one GUARDED reason that
rested on a lock order was not exercised either. An audit whose findings are all unexecuted
is a reading list with severities attached.

**The critique paragraphs padded a real find with wrong support.** The payload leg is a
real design hole and outside all three parts, which is what the Critique section is for.
Around it: a client-certificate leak that does not happen, a kernel version that is wrong
(`TCP_KEEPIDLE` is from Linux 2.4, not 2.6.37), a "zero-byte write" probe that probes
nothing, and a universal claim about address checks that the API's connect endpoint
disproves.

**What will break in production that the tests do not cover.** The suite is green at 1296
tests and blind to every finding here. No test calls the pairing handler from three tasks
at once (protocol-g1, protocol-g2). All fourteen test callers of `run_packet_loop` pass 0
for the idle timeout, so the idle branch has never run with a value; with a sane value it
also only wins its race against the read timeout on about three idle ticks in four. The
keepalive test asserts the options are set on this kernel. The unpair tests use writable
temp directories.

**What I tried to break and could not.** All ten clippy panic sites hold for every peer or
disk input I could construct. The 24 discard sites hold. The six cast sites hold, and my
clippy run and greps reproduce the brief's 10, 24 and 6 and the auditor's 22 grep lines
exactly. My wider grep for swallowed-error shapes (`Err(_) =>`, `if let Ok(..)`, `if let
Err(..)` without a log) found nothing else worth a finding. The closest is
`if let Ok(Some(sas)) = self.get_verification_key(..)` at src/protocol/pairing/mod.rs:416,
which skips the SAS log line when the key cannot be computed; its ordinary cause, no peer
certificate, is refused with a warn at src/protocol/pairing/mod.rs:532-543 before a pairing
completes.

**The grading brief's two hints.** "`[profile.release]` decides whether integer overflow
panics or wraps" mattered once, to protocol-g2. "The local HTTP API's bind address and
auth decide who can send a request" mattered to no auditor finding: none has an input that
arrives through the API. It did cut against protocol-c2's claim that every other
peer-supplied address is checked.
