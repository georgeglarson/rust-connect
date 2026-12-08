# FINDINGS — OpenProject #92 — shareinputdevices on GNOME: barrier position `(iiii)`, Enable after every rearm

Lane branch `wip-task-92-brief`, base `5111dfc`. Source brief: OpenProject #92.
Audit: `docs/audits/shareinputdevices-producer-audit-2026-09-20.md` (FINDING 1,
FINDING 2).

Commits: `7d4e9d3` (F1), `df7b1a3` (F2), `7d323e0` (rustfmt of the new test
helper). `REPORT-92.md` at the repo root is the fuller write-up and is not
committed.

## What changed

**Production — `src/plugins/shareinputdevices/portal.rs` (the only production
file touched):**

* `barrier_position` returns `Value::from((rect.x1, rect.y1, rect.x2, rect.y2))`
  instead of `Value::Array(...)`. zvariant marshals the tuple as the `(iiii)`
  struct the XDG InputCapture spec declares; mutter decodes that field with
  `g_variant_get(position, "(iiii)", ...)`
  (meta-input-capture-session.c:890) and refuses an `ai`. The doc comment was
  rewritten to the audit's account, and the module doc's step 4 changed from
  `position:[x1,y1,x2,y2] as `ai`` to `position:(x1,y1,x2,y2) as `(iiii)``.
* `rearm_barriers` now calls `Enable` after the `failed_barriers` check passes
  and the state is updated, with the same body `start()`'s step 7 uses and the
  error mapped to `internal(format!("Enable(rearm) call: {e}"))`. The spec says
  setting pointer barriers suspends the session and the application must call
  `Enable` afterwards; upstream kdeconnect-kde calls `enable()` in `barriersSet`
  for every `SetPointerBarriers` (inputcapturesession.cpp:251).
* One adjacent stale comment was corrected: `Options::insert_doubles` claimed
  the barrier `position` "went out as `(vvvv)` instead of `ai`", which was
  never true of this codebase and which the new `barrier_position` doc would
  have contradicted.

**Tests — the four fakes that handle `SetPointerBarriers`
(`tests/shareinputdevices_portal_lifecycle.rs`,
`tests/shareinputdevices_m4_boot_attach.rs`,
`tests/shareinputdevices_m4_peer_gated_activation.rs`,
`tests/shareinputdevices_m4_wiring.rs`):**

* Each barrier's `position` is now decoded strictly as `(i32, i32, i32, i32)`
  via `TryFrom`; every barrier whose `position` is not that struct has its id
  reported in the Response's `failed_barriers`, exactly as mutter does. The
  fakes used to accept any `position` shape and always answer
  `failed_barriers = []`, so they agreed with the producer about a shape no
  real portal accepts.
* The recorded `Call::SetPointerBarriers.position` changed from
  `Option<Vec<i32>>` to `Option<(i32, i32, i32, i32)>`.
* The lifecycle fake counts `Enable` calls per session handle.

**New tests** (`tests/shareinputdevices_portal_lifecycle.rs`):
`set_pointer_barriers_with_ai_position_is_refused_by_the_fake` and
`zones_changed_rearm_calls_enable_again`.

**Changed existing test:** `v1_session_records_call_sequence_in_spec_order`
now reads the barrier `position` as the struct `Some((0, 0, 0, 1079))` instead
of `Some(&[0, 0, 0, 1079][..])`, because the fake no longer decodes it as an
`ai` array.

## How it was verified

### F1 — the claim's own scenario, failing BEFORE and passing AFTER

The claim: the producer sends the spec's `(iiii)` struct, and the fake refuses
the `ai` array the way mutter does.

**BEFORE** — the producer still sent `ai` and the fake had already been made
strict. `cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1`:

```
running 8 tests
test probe_fails_when_caps_missing_keyboard ... ok
test probe_fails_when_version_below_one ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... FAILED
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test v1_session_aborts_on_empty_zones ... ok
test v1_session_records_call_sequence_in_spec_order ... FAILED
test zones_changed_rearm_calls_enable_again ... FAILED

thread 'release_sends_cursor_position_as_dd_offset_from_barrier_origin' panicked at tests/shareinputdevices_portal_lifecycle.rs:899:6:
PortalSession::start must succeed with one real zone: Internal("SetPointerBarriers reported failed_barriers=[1]")
thread 'v1_session_records_call_sequence_in_spec_order' panicked at tests/shareinputdevices_portal_lifecycle.rs:677:6:
PortalSession::start must succeed with one real zone: Internal("SetPointerBarriers reported failed_barriers=[1]")
thread 'zones_changed_rearm_calls_enable_again' panicked at tests/shareinputdevices_portal_lifecycle.rs:1093:6:
PortalSession::start must succeed with one real zone: Internal("SetPointerBarriers reported failed_barriers=[1]")

test result: FAILED. 5 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.26s
```

**AFTER** — the producer sends the struct:

```
running 8 tests
test probe_fails_when_caps_missing_keyboard ... ok
test probe_fails_when_version_below_one ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test v1_session_aborts_on_empty_zones ... ok
test v1_session_records_call_sequence_in_spec_order ... ok
test zones_changed_rearm_calls_enable_again ... ok

test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.29s
```

**The new test's own watched failure** — before the fake was strict, it failed
because the fake accepted the `ai`:

```
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1005:5:
assertion `left == right` failed: a barrier whose position is not the spec's (iiii) struct must land in failed_barriers — mutter refuses it the same way
  left: []
 right: [1]
```

**Mutation M1** — `barrier_position` reverted to the `ai` array on the
committed code:

```
tests/shareinputdevices_portal_lifecycle.rs
  release_sends_cursor_position_as_dd_offset_from_barrier_origin ... FAILED
  v1_session_records_call_sequence_in_spec_order ... FAILED
  zones_changed_rearm_calls_enable_again ... FAILED
  PortalSession::start must succeed with one real zone: Internal("SetPointerBarriers reported failed_barriers=[1]")
tests/shareinputdevices_m4_boot_attach.rs
  capable_peer_connect_drives_full_v1_sequence ... FAILED
tests/shareinputdevices_m4_peer_gated_activation.rs
  capable_peer_connect_drives_v1_sequence ... FAILED
  last_capable_peer_disconnect_closes_and_reconnect_reactivates ... FAILED
tests/shareinputdevices_m4_wiring.rs
  m4_activated_before_populate_is_replayed_on_populate ... FAILED
  m4_activated_signal_routes_to_consumer_via_session ... FAILED
  m4_ei_peer_disconnect_deactivates_and_allows_reactivation ... FAILED
  m4_input_relays_through_gate_and_consumer ... FAILED
```

11 tests red across all four harnesses; restored with `git checkout --`.

### F2 — the claim's own scenario, failing BEFORE and passing AFTER

The claim: a successful rearm issues `Enable` again, so the session is not
left suspended.

**BEFORE** — the rearm had no `Enable`:

```
test zones_changed_rearm_calls_enable_again ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1141:5:
the ZonesChanged-driven rearm must end in an Enable — the spec suspends the session on every SetPointerBarriers; ledger = ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers"]

test result: FAILED. 7 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.26s
```

The ledger shows the rearm's `GetZones` and `SetPointerBarriers` landing and
then nothing — the rearm stopped short of `Enable`.

**AFTER** — the rearm issues `Enable`; the same command:

```
running 8 tests
test probe_fails_when_caps_missing_keyboard ... ok
test probe_fails_when_version_below_one ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test v1_session_aborts_on_empty_zones ... ok
test v1_session_records_call_sequence_in_spec_order ... ok
test zones_changed_rearm_calls_enable_again ... ok

test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.29s
```

**Mutation M2** — the rearm's `Enable` deleted from the committed code:

```
test zones_changed_rearm_calls_enable_again ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1141:5:
the ZonesChanged-driven rearm must end in an Enable — the spec suspends the session on every SetPointerBarriers; ledger = ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers"]
test result: FAILED. 7 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.26s
```

### The other three harnesses, with the strict fakes

`cargo test --all-features --test shareinputdevices_m4_boot_attach --test shareinputdevices_m4_peer_gated_activation --test shareinputdevices_m4_wiring -- --test-threads=1`:

```
running 2 tests
test activation_times_out_on_silent_eis_peer ... ok
test capable_peer_connect_drives_full_v1_sequence ... ok
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 7.21s

running 3 tests
test capable_peer_connect_drives_v1_sequence ... ok
test fan_out_filter_only_targets_capable_peers ... ok
test last_capable_peer_disconnect_closes_and_reconnect_reactivates ... ok
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.18s

running 4 tests
test m4_activated_before_populate_is_replayed_on_populate ... ok
test m4_activated_signal_routes_to_consumer_via_session ... ok
test m4_ei_peer_disconnect_deactivates_and_allows_reactivation ... ok
test m4_input_relays_through_gate_and_consumer ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.16s
```

### The gate

```
$ cargo fmt --check
(no output — clean)

$ cargo clippy --all-features --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 43.54s

$ NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1 \
      cargo test --all-features --no-fail-fast
...
     Running tests/shareinputdevices_portal_lifecycle.rs (...)

running 8 tests
test v1_session_aborts_on_empty_zones ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test probe_fails_when_version_below_one ... ok
test probe_fails_when_caps_missing_keyboard ... ok
test zones_changed_rearm_calls_enable_again ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test v1_session_records_call_sequence_in_spec_order ... ok

test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.29s

     Running tests/clipboard_x11.rs (...)

running 1 test
test x11_backend_roundtrips_with_independent_xclip ... FAILED
...
error: 1 target failed:
    `--test clipboard_x11`
```

38 test targets report `ok`; exactly one fails —
`tests/clipboard_x11.rs`, "xclip exited with exit status: 1", which is this
sandbox's missing X display, the one failure the brief expects here.

`NO_PROXY` in this sandbox is set but **empty**, so the full-suite run sends
`127.0.0.1` HTTP through the sandbox proxy and `tests/cli_integration.rs`
fails 13 tests with `CONNECT proxy failed: proxy server responded 403/403`.
That is an environment artifact, not a code change: nothing in this lane
touches the CLI or the HTTP client, and `tests/cli_integration.rs` passes 15/15
with the localhost exclusion set.

## Critique — blunt

**The oracle is a reimplementation of the thing it claims to verify.** The
brief's central move is to make the test fake refuse `ai` "exactly as mutter
would". But mutter is GLib C doing `g_variant_get(position, "(iiii)", ...)`;
the fake is a Rust `TryFrom` over a zvariant `Structure`. The two agree on
`(iiii)` and on the one other shape we bothered to test. They are not the same
code. The claim "exactly as mutter would" is imported from reading mutter's
source (the audit's `meta-input-capture-session.c:890` citation), not from
observing mutter. Nothing in this lane executes against a portal at all — the
brief says so outright (no GNOME box). So the strict fake is a *policy check*
(spec conformance), and the report must not let it be read as evidence about
mutter's behaviour.

**We are changing a wire shape on a source reading, away from the shape that
is known to work somewhere.** Upstream kdeconnect-kde ships `ai` and it works
on KDE, because Qt's demarshaller does not check aggregate type. Our new
`(iiii)` has been seen by zero portal implementations. If the audit's reading
of xdg-desktop-portal-kde's `beginStructure()` is wrong in any detail — e.g.
the KDE portal pulls the position out of a `QDBusArgument` with
`value<>()`/`at()` and a struct argument is not iterable the way an array
argument is — then this change breaks KDE while fixing a GNOME breakage
nobody has observed either. Both portals are unverified in both directions.
The decision to follow the spec is right; the confidence with which it is
stated in the brief ("the producer is dead on GNOME") is not earned by
anything in this lane.

**F2 restores the invariant only on the happy path.** If the rearm's `Enable`
fails — portal restarting, session gone, D-Bus hiccup — `rearm_barriers`
returns `Err`, the signal handler logs
`shareinputdevices_zones_changed_rearm_failed` and continues. The session is
left suspended: precisely the state F2 exists to prevent. Nothing re-arms it
until the next `ZonesChanged`, which may never come. The brief specified
exactly this shape (map the error to `internal(...)`, keep the handler's
warn-and-continue) and no test covers it. The right failure behaviour here is
to tear the session down (Disable/Close) so the plugin's own re-activation
path can rebuild it, rather than leaving a zombie that is armed on the wire
but suspended.

**Correction (review, 2026-12-08): the ordering does not make it sticky.**
This paragraph first claimed that updating the state before `Enable` makes a
failed rearm-Enable permanent. It does not. The monotonicity filter discards
only a zone_set *below* the current one, and the portal's zone_set never goes
down, so every later `ZonesChanged` passes the filter and retries the whole
rearm, `Enable` included. If no further `ZonesChanged` arrives, the session
stays suspended under either ordering. Enable-first would be worse: a lost
`Enable` reply followed by a late `Activated` would pair the old barrier
origin with the new barrier and send wrong exit deltas. The open question is
the one above: tear down on a failed rearm-Enable, or not.

**The fake's strictness is a policy, and it will outlive the reason for it.**
If mutter later grew tolerance for `ai` — or if some compositor's portal
accepts both — the fake would still refuse `ai`, the producer would still be
forced to `(iiii)`, and the suite would still be green. The suite would then
be pinning our own choice rather than the portal's requirement, and nobody
reading a green CI run would know the difference. A test that asserted the
literal marshalled signature of the `position` field would pin the *fact*;
this one pins the *policy*.

**The F2 test cannot distinguish "Enable was called" from "Enable was called
and the session is alive".** The fake counts `Enable` calls; it does not model
the suspension that `SetPointerBarriers` causes. If a future refactor made
the producer call `Enable` twice in a row without re-setting the barrier, or
called `Enable` before `SetPointerBarriers`, the count would still be 2. The
test pins the call *sequence* as well, which is why it is not vacuous, but it
pins nothing about the session's actual state — which is the thing F2 is
about.

**Two smaller things the brief did not consider.** The `insert_doubles` doc
comment made a false claim about the barrier field's shape and would have
contradicted the new `barrier_position` doc — corrected here, but it was not
on the brief's list. And the brief's file list ("only `src/plugins/shareinputdevices/`
and `tests/shareinputdevices_*.rs`") leaves `docs/` alone: the audit file and
any coverage docs still describe the producer as sending `ai` somewhere. That
is per instructions, but it means the repo now contains a code comment saying
`(iiii)` and an audit saying `ai` without the audit being marked as
superseded.

**What I tried to break and could not.** The strict decode is genuinely
strict: zvariant's `TryFrom<Value> for i32` accepts only `Value::I32`, and
the tuple conversion requires a `Structure`, so an `ai` array, a `(vvvv)`
variant-wrapped struct, a `(uuuu)` struct and a missing `position` are all
refused — not just the `ai` the audit names. **Correction (review,
2026-12-08):** a three-field struct is not refused cleanly. zvariant 5.15.1's
tuple conversion takes fields with `remove(0)` and does not check the count
(`structure.rs:331-337`), so a three-field struct panics the fake's handler
(the test would see a 5 s response timeout), and a five-field struct is
accepted. The producer sends only `(iiii)`, so no test reaches either case. The
`(vvvv)` case matters because it is the trap the `insert_doubles` comment
describes, and the fake refuses it too. The F2 sequence assertion is also
not vacuous: under mutation M2 it goes red with the ledger showing exactly
the missing `Enable`, and the wait is on the whole eight-call sequence, so a
rearm that stopped anywhere short of the final `Enable` fails the test.

---

## Fix-up (review findings)

Fix-up lane on the branch that carries the work above: the review findings
on the first lane's own critique, turned into five changes. Commits, one per
item: `89ea608` (1), `ab9624f` (2), `373d363` (3), `b655dca` (4), `b46d207`
(5), `07884a7` (the test's deactivation wait).

### Item 1 — a failed rearm deactivates the session

**Change** (`src/plugins/shareinputdevices/portal.rs`): the `"Disabled"` arm's
callback-or-latch body moved into `deactivate_via_disabled_path`, used by that
arm unchanged; the `"ZonesChanged"` arm calls the same fn after the rearm
error, whose warn text is now "Rearm failed; deactivating the session" (event
name `shareinputdevices_zones_changed_rearm_failed` unchanged). The rearm's doc
and the comment above its `Enable` say a failed rearm deactivates. Fake knobs:
`refuse_rearm_barriers: bool` (every SetPointerBarriers after the first answers
response 0 with `failed_barriers = [the barrier's id]`) and
`fail_enable_from: Option<usize>` (the Nth and later `Enable` calls answer
with a D-Bus error); both default off.

**Tests** — `zones_changed_rearm_refused_by_the_portal_deactivates_the_session`
(new), `zones_changed_rearm_enable_refused_deactivates_the_session` (new),
`zones_changed_rearm_calls_enable_again` (changed: the callback does NOT run).

**Watched fail** (the production change reverted, the tests in place):

```
test zones_changed_rearm_enable_refused_deactivates_the_session ... FAILED
test zones_changed_rearm_refused_by_the_portal_deactivates_the_session ... FAILED
thread 'zones_changed_rearm_enable_refused_deactivates_the_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1310:5:
a rearm whose Enable was refused must deactivate the session — the session stays suspended, so capture is dead until it is rebuilt
thread 'zones_changed_rearm_refused_by_the_portal_deactivates_the_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1272:5:
a rearm the portal refused must deactivate the session — the spec suspends it on every SetPointerBarriers, so capture stays dead until the session is rebuilt
test result: FAILED. 8 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.22s
```

**Mutation** — the `deactivate_via_disabled_path` call removed from the
ZonesChanged arm: exactly the two new tests go red with the messages above,
the happy-path test stays green.

### Item 2 — the rearm decodes `failed_barriers` as strictly as `start()`

**Change**: `rearm_barriers` uses `start()`'s `failed_v`/`failed` block, with
`(rearm)` in each error message ("SetPointerBarriers(rearm) failed_barriers
try_clone: …", "… decode: …", "… reported failed_barriers=…"); a value that
is not the spec's `au` is an error, not an empty list.

**Test** — `zones_changed_rearm_with_malformed_failed_barriers_deactivates_the_session`
(new; the fake answers the rearm's SetPointerBarriers with `failed_barriers`
as a string).

**Watched fail**:

```
test zones_changed_rearm_with_malformed_failed_barriers_deactivates_the_session ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1361:5:
a rearm whose failed_barriers could not be decoded must fail the rearm and deactivate the session — a malformed answer is not 'every barrier accepted'
test result: FAILED. 10 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.53s
```

**Mutation** — the pre-fix `unwrap_or_default` decode restored: that test goes
red with the message above, the other ten stay green.

### Item 3 — the fakes check the exact `(iiii)` signature

**Change** (all four `tests/shareinputdevices_*.rs` fakes): a
`decode_spec_position` helper checks `value_signature() == "(iiii)"` BEFORE
the tuple decode and returns `None` for anything else; both
`barriers_failed_by_position_shape` and the recorded `position` use it.

**Test** — `set_pointer_barriers_with_ai_position_is_refused_by_the_fake`
(extended): one call carrying an `ai` array (id 1), a three-field `(iii)`
struct (id 2) and a five-field `(iiiii)` struct (id 3); all three ids must
land in `failed_barriers`.

**Watched fail** — before the fix the fake's handler panicked inside zvariant's
tuple decode and never answered:

```
thread 'zbus::Connection executor' panicked at .../zvariant-5.15.1/src/structure.rs:382:1:
removal index (is 0) should be < len (is 0)
thread 'set_pointer_barriers_with_ai_position_is_refused_by_the_fake' panicked at tests/shareinputdevices_portal_lifecycle.rs:1166:6:
the fake must answer the SetPointerBarriers call — a handler that panics on the (iii) struct never replies: Elapsed(())
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.04s
```

**Mutation** — the signature check dropped from all four fakes: the same test
goes red with the same panic; the other three harnesses stay green (they never
send a wrong shape).

### Item 4 — the rearm test models a real monitor change

**Change**: the fake's returned `zone_set` is a field (`zone_set: u32`,
default 0) and GetZones answers it; `enable_calls` and its increment are gone
(the fake counts the `Enable` ordinal from the ledger, which is what
`fail_enable_from` needs). The test moves the fake's zone_set to 1 and the zone
to a different geometry before the ZonesChanged, asserts the rearm carries
zone_set 1 and the barrier the new geometry gives, asserts the ledger is
EXACTLY the eight calls of the session plus its rearm, counts `Enable` from
the ledger, and the two other lifecycle tests reuse `call_kinds`.

**Watched fail** — with the fake still answering the stale zone_set:

```
test zones_changed_rearm_calls_enable_again ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1312:9:
assertion `left == right` failed: the rearm must carry the zone_set GetZones returned — the portal's CURRENT zone set, which moved on with the monitor
  left: 0
 right: 1
```

**Mutation** — GetZones' zone_set hardcoded back to 0: the same assertion goes
red with the same message.

### Item 5 — the dead `Barrier::to_wire_entry`

**Change**: the function and its unit test are deleted; `serde_json` no longer
appears in `barrier.rs`. `grep -rn to_wire_entry` found only the definition and
its own test — no production caller. Deletion, not a behaviour change: the
suite stays green (`cargo test --all-features --lib shareinputdevices` →
59 passed).

### The three cargo commands

```
$ cargo fmt --check
(no output — clean; exit 0)

$ cargo clippy --all-features --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 10.18s
(exit 0)

$ NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1 cargo test --all-features --no-fail-fast
   Doc-tests rust_connect

running 5 tests
test src/protocol/discovery.rs - protocol::discovery::DiscoveryService::new (line 72) - compile ... ok
test src/protocol/discovery.rs - protocol::discovery::DiscoveryService::start_listening (line 392) - compile ... ok
test src/lib.rs - (line 25) - compile ... ok
test src/protocol/packet.rs - protocol::packet::PacketSerializer::serialize (line 33) ... ok
test src/protocol/packet.rs - protocol::packet::PacketSerializer::deserialize (line 64) ... ok

test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s

error: 1 target failed:
    `--test clipboard_x11`
exit=101
```

One target fails: `tests/clipboard_x11.rs`, "backend set must succeed:
Internal(\"xclip exited with exit status: 1\")" — this sandbox's missing X
display. `tests/cli_integration.rs` passes 15/15 with the localhost proxy
exclusion set (`NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1`);
without it the sandbox proxy answers 403 for `127.0.0.1` and 13 of its tests
fail. Everything else is green.

## Item 1 taken out (George, 2026-12-08)

The fix-up's item 1 (a failed rearm deactivates the session through the
`Disabled` path) is reverted, with its two tests and the fake's
`refuse_rearm_barriers` / `fail_enable_from` knobs. The fix-up lane showed
the cost: the plugin's re-activation is event-driven (peer state changes),
so on a quiet desktop a torn-down session may stay down longer than a
suspended one waits for the next `ZonesChanged`, and the shared path can
blame the portal in the log for a failure it did not report. With no GNOME
box to judge which is better, the failed-rearm case stays a known gap: no
worse than before this PR, whose rearm never re-enabled at all.

The strict-decode test now observes the rearm stopping before `Enable`
(the ledger holds one `Enable`) instead of a deactivation. Mutation: the
decode restored to `unwrap_or_default` turns it red (the rearm reaches its
`Enable`).

## Review round 2 (fix-up 2)

Fix-up 2 on the branch that carries the work above. Commits, one per item:
`73dc828` (1), `0b5ee6f` (2), `db7014a` (3), `e809528` (4), `599a620` (5),
`cf31714` (6).

### The defect: two monitor changes, one session

mutter's `on_monitors_changed` (`meta-input-capture-session.c:1163-1175`)
DISABLES the session — back to INIT, barriers cleared — and THEN emits
ZonesChanged. mutter's `handle_add_barrier`
(`meta-input-capture-session.c:882-886`) refuses unless the session is INIT,
answering "Session already enabled"; `handle_disable`
(`meta-input-capture-session.c:1029-1034`) answers "Session not enabled"
when the session is not enabled. The file never emits a Disabled signal.

portal-gnome's `on_session_zones_changed` (`inputcapture.c:192-204`) emits
ZonesChanged with an EMPTY options dict — no `zone_set` — so the producer's
stale-signal filter never drops a queued signal. Its SetPointerBarriers
clears the barriers, then adds each one; an add that fails goes into
`failed_barriers` with response 0 (`inputcapture.c:1043-1090`).
xdg-desktop-portal-kde's SetPointerBarriers disables an enabled session
itself before clearing barriers (`inputcapture.cpp:361-366`).

So on GNOME, when two monitor changes land before the first rearm finishes
(a dock plug, a lid event): mutter disables twice and queues two
ZonesChanged; the first rearm sets its barriers and Enables; the second
rearm's SetPointerBarriers then hits an ENABLED session, mutter refuses the
barrier, the rearm returns Err before Enable, and capture stays dead until
the next monitor change.

### The fix: the rearm starts from a disabled session

`rearm_barriers` now calls `Disable(session_handle, {})` through
`call_input_capture` — the same body shape `close()` uses — after the
Response stream is built and before GetZones. A refused Disable is not an
error of the rearm: the portal had already disabled the session, so the
call is logged at debug level (`shareinputdevices_rearm_disable`) and the
rearm carries on.

The call cannot trip the producer's `Disabled` arm: mutter never emits a
Disabled signal for a client Disable, and KDE's SetPointerBarriers disables
an enabled session itself, so neither desktop reports a Disabled the
producer would have to act on.

### The fake models mutter's enabled state

`FakePortalState` grows `enabled: bool` — mutter's session state. `Enable`
sets it, `Disable` and a monitor change clear it, default false. The fake
grows a `Disable` method (mutter's `handle_disable`) that records the call
and answers "Session not enabled" when the session is not enabled.
`SetPointerBarriers` reads `enabled` under the same lock that records the
call: when the session is ENABLED, EVERY barrier's id goes into
`failed_barriers` (the response code stays 0), unioned with the
shape failures in barrier order, without duplicates. The recorded calls
grow a `Disable` variant and the `refused` ids of each SetPointerBarriers.

`emit_zones_changed` takes an `Option<u32>` zone_set, so a test can emit
portal-gnome's shape — an options dict with no `zone_set` key. The new
`monitors_changed` helper models mutter's `on_monitors_changed`: disable the
session, THEN emit ZonesChanged. Every test that emits ZonesChanged to
model a monitor change goes through it.

### The two tests made deterministic

`zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable`
lost its 250 ms sleep. It now waits for the ledger to hold two
SetPointerBarriers, flips `malformed_failed_barriers` off (the second
call's answer was already chosen under the lock, so the flip cannot change
the answer the first rearm already received), sends a second monitor
change, and waits for two Enables. The exact ledger shows the first rearm
stopping before its Enable and the second one finishing. The producer's
signal handler handles one signal at a time, which is what makes that
ledger deterministic rather than lucky.

`zones_changed_rearm_calls_enable_again` now uses `monitors_changed`, and
its ledger pins the rearm's Disable. The `barrier_sets.len()` and
`enable_count` asserts are gone — the exact ledger already pins both.

New: `zones_changed_burst_rearms_from_a_disabled_session`. Two monitor
changes, the second one emitted WITHOUT touching `enabled` — the second
monitor change's disable happened before the first rearm armed its barrier,
so the session the second rearm finds is the one the first rearm enabled.

### One decode helper, one decoder

`check_failed_barriers` holds the `failed_barriers` block `start()` had,
with `where_` in every message; `start()` calls it with
"SetPointerBarriers" and `rearm_barriers` with "SetPointerBarriers(rearm)".
The warn gains a `context` field carrying the same name. Behavior is
unchanged.

The strict `(iiii)` decoder and the shape check built on it now live in
`tests/common/portal_position.rs`, shared by the four portal fakes. The
lifecycle harness's `set_pointer_barriers_with_ai_position_is_refused_by_the_fake`
— which spun up a dbus-daemon to test the fake rather than the rule — is
replaced by `decode_spec_position_accepts_only_the_iiii_struct`, a plain
unit test over the decoder.

### The tests and the mutations

Watched fail (the fix reverted, the tests in place):

```
test zones_changed_burst_rearms_from_a_disabled_session ... FAILED
test zones_changed_rearm_calls_enable_again ... FAILED
test zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable ... FAILED
thread 'zones_changed_burst_rearms_from_a_disabled_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1560:5:
the second rearm must reach its Enable — a rearm that starts on an ENABLED session has its barrier refused by mutter and stops short; ledger = ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers"]
```

The burst ledger is the defect in one line: the second rearm's
SetPointerBarriers landed and no Enable followed it.

Mutation — the rearm's Disable call deleted: the same three tests go red,
the burst one with the ledger above.

Mutation — the `failed_barriers` decode restored to `unwrap_or_default`:
the malformed-answer test goes red (the first rearm reaches its Enable).

Mutation — the signature check dropped from the shared decoder: the new
unit test goes red with zvariant's panic on the three-field struct
("removal index (is 0) should be < len (is 0)").

### Corrections to the record above

- `REPORT-92.md` was a lane scratch file and was never kept.
- "The lifecycle fake counts `Enable` calls per session handle" describes
  a state later removed; the fake counts Enable calls from the ledger.
- The round-1 test list's "the callback does NOT run" describes a state
  later removed: the `on_disabled` probe and the rearm-failure
  deactivation were both taken out, and the probe's helper is now plain
  `start_session`.

## Review round 3 (main session)

Comment, log and doc corrections only; no behavior change.

* **The rearm Disable's safety argument was wrong for KDE.** KWin's
  `disable()` emits `disabled()` and portal-kde forwards it, so "neither
  desktop reports a Disabled" was false. What actually keeps our own
  Disable from reaching the `Disabled` arm is the xdg-desktop-portal
  frontend (1.20.3 `input-capture.c`): `handle_disable` marks the session
  disabled before passing the call on (776-790), and `on_disabled_cb`
  forwards a backend Disabled only while the session is enabled or active
  (1022-1050). The comment now says that. On KDE the Disable also stops a
  teardown: portal-kde's SetPointerBarriers disables an enabled session
  itself (inputcapture.cpp:361-366), and without our Disable first that
  Disabled would be forwarded while the frontend still had the session as
  enabled.
* **The Disable error log** no longer claims a cause. The frontend answers
  Disable as success whatever the backend does, so an error there is a
  transport failure or a session the frontend rejects.
* **The module doc** no longer cites upstream for the Disable; it is ours,
  for mutter.
* **The burst test's doc** says it builds the enabled-session state
  directly rather than racing signal delivery.

Declined, with reasons:

* *A Disable-first rearm that then fails kills a live session the earlier
  rearm enabled.* Without the Disable, that second rearm on GNOME already
  cleared the barrier (portal-gnome clears before adding, and mutter's
  ClearBarriers has no state check, meta-input-capture-session.c:920-937)
  and then had the new barrier refused: an enabled session with no barrier
  captures nothing. Either way a failed rearm leaves capture off until the
  next monitor change, the known gap recorded above, and no worse than
  before this PR, whose rearm never enabled.
* KDE's existing zone-change path (portal-kde disables an enabled session
  before ZonesChanged, which the frontend forwards as Disabled while the
  session is enabled) predates this change and is not touched here.
* The fake's Disable answers "Session not enabled" as mutter does, where
  the frontend would answer success; the producer ignores the answer
  either way, and the ledger records the call.

Further corrections (bot review, 2026-12-08):

* The F1 watched-fail list above names 10 failing tests, not 11.
* `portal.rs` is not the only production file the PR touches:
  `barrier.rs` loses the dead `Barrier::to_wire_entry`. `portal.rs` holds
  the only behavior change.
* "Every test that emits ZonesChanged to model a monitor change goes
  through" `monitors_changed`, except the burst test's SECOND signal, which
  calls `emit_zones_changed` directly on purpose: it keeps the fake's
  session enabled to build the state the defect needs.
