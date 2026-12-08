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
