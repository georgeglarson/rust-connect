# FINDINGS — OpenProject #92 fix-up 2 (shareinputdevices on GNOME, PR #86)

Branch `wip-task-92-fixup2-brief`, base `ab553c4`. Source brief: the fix-up-2
brief for OpenProject #92. Earlier lanes' work is recorded in
`docs/audits/2026-12-08-shareinputdevices-gnome-findings.md`.

Commits, one per brief item: `73dc828` (1), `0b5ee6f` (2), `db7014a` (3),
`e809528` (4), `599a620` (5), `cf31714` (6), `dbee574` (7).

Two deviations from the brief, both forced:

* The brief says "do not write a root `FINDINGS.md`"; the standing
  requirements for this lane say to write one and commit it. The standing
  requirement wins — this file is the internal review artifact, and the
  brief's prohibition is about lane scratch reports (`REPORT-*.md`).
* The brief's item 6 says all four harnesses import
  `decode_spec_position`. The wiring harness's fake records no barrier
  position, so that import is unused there and
  `clippy --all-targets -- -D warnings` fails on it; that one file imports
  only `barriers_failed_by_position_shape`.

## What changed

**Production — `src/plugins/shareinputdevices/portal.rs` (the only production
file touched):**

* `rearm_barriers` now calls `Disable(session_handle, {})` through
  `call_input_capture` — the same body shape `close()` uses — after the
  Response stream is built and before `GetZones`. A refused Disable is not an
  error of the rearm: the portal had already disabled the session, so the
  call is logged at debug level (`shareinputdevices_rearm_disable`) and the
  rearm carries on. This is the fix for the round-2 defect: two monitor
  changes can land before the first rearm finishes, and the second rearm
  then finds the session ENABLED, where mutter refuses AddBarrier
  (`meta-input-capture-session.c:882-886`).
* New `check_failed_barriers(results, where_)` holds the `failed_barriers`
  block `start()` had, with `where_` in every message; `start()` calls it
  with `"SetPointerBarriers"` and `rearm_barriers` with
  `"SetPointerBarriers(rearm)"`. Both inline copies are gone. Behaviour is
  unchanged — a value that is not the spec's `au` is still an error, not an
  empty list.
* The known gap (a failed rearm leaves the session suspended until the next
  ZonesChanged) is now stated at the `shareinputdevices_zones_changed_rearm_failed`
  warn and in `rearm_barriers`' doc, pointing at the audit's "Item 1 taken
  out" section.
* Three module-doc corrections: step 4 no longer claims the cpp "logs and
  continues" the way this code does; the signal list says what `Disabled`
  really does (deactivate through `on_disabled`, or set the pending-disabled
  latch) and names the `Disable` the ZonesChanged rearm does first, plus the
  fact that portal-gnome sends no `zone_set` so the stale filter never
  applies on GNOME; `spawn_signal_handler`'s doc no longer says
  "Deactivated/Disabled → logged".

**Tests — `tests/shareinputdevices_portal_lifecycle.rs`:**

* The fake models mutter's session state. `FakePortalState` grows
  `enabled: bool` (INIT until `Enable`, back to INIT on `Disable` and on a
  monitor change); the fake grows a `Disable` method that records the call
  and answers "Session not enabled" when the session is not enabled
  (mutter's `handle_disable`, `meta-input-capture-session.c:1029-1034`);
  `SetPointerBarriers` reads `enabled` under the same lock that records the
  call and, on an ENABLED session, refuses EVERY barrier into
  `failed_barriers` (the response code stays 0), unioned with the shape
  failures in barrier order without duplicates.
* The recorded calls grow a `Disable` variant and each SetPointerBarriers'
  `refused` ids.
* `emit_zones_changed` takes an `Option<u32>` zone_set, so a test can emit
  portal-gnome's shape — an options dict with no `zone_set` key
  (`inputcapture.c:192-204`). The new `monitors_changed` helper models
  mutter's `on_monitors_changed`: disable the session, THEN emit
  ZonesChanged.
* `start_session_with_disabled_probe` becomes `start_session`: the
  `on_disabled` probe had no reader left once the rearm-failure
  deactivation was taken out.
* New `zones_changed_burst_rearms_from_a_disabled_session`; changed
  `zones_changed_rearm_calls_enable_again` and
  `zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable`
  (the 250 ms sleep is gone — the exact ledger replaces it).

**Tests — `tests/common/portal_position.rs` (new) and the four fakes:**

* The strict `(iiii)` decoder and the shape check built on it moved out of
  the four fakes into one shared module, so the four cannot drift apart.
* `set_pointer_barriers_with_ai_position_is_refused_by_the_fake` — which
  spun up a dbus-daemon to test the fake rather than the rule — is replaced
  by `decode_spec_position_accepts_only_the_iiii_struct`, a plain unit test.

## How it was verified

### The claim's own scenario, failing BEFORE and passing AFTER

The claim: on GNOME, two monitor changes that land before the first rearm
finishes leave the second rearm on an ENABLED session, where mutter refuses
the barrier; the rearm must start by disabling the session.

**BEFORE** — the fake models mutter's enabled state and the three tests are
in place, but `rearm_barriers` has no Disable yet (commit `73dc828`):

```
$ cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1
running 10 tests
test probe_fails_when_caps_missing_keyboard ... ok
test probe_fails_when_version_below_one ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test v1_session_aborts_on_empty_zones ... ok
test v1_session_records_call_sequence_in_spec_order ... ok
test zones_changed_burst_rearms_from_a_disabled_session ... FAILED
test zones_changed_rearm_calls_enable_again ... FAILED
test zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable ... FAILED

---- zones_changed_burst_rearms_from_a_disabled_session stdout ----
thread 'zones_changed_burst_rearms_from_a_disabled_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1550:5:
the second rearm must reach its Enable — a rearm that starts on an ENABLED session has its barrier refused by mutter and stops short

---- zones_changed_rearm_calls_enable_again stdout ----
thread 'zones_changed_rearm_calls_enable_again' panicked at tests/shareinputdevices_portal_lifecycle.rs:1342:5:
the ZonesChanged-driven rearm must end in an Enable — the spec suspends the session on every SetPointerBarriers; ledger = ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers", "Enable"]

---- zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable stdout ----
thread 'zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable' panicked at tests/shareinputdevices_portal_lifecycle.rs:1459:5:
assertion `left == right` failed: the ledger must show the FIRST rearm stopping before its Enable (no Enable between the second SetPointerBarriers and the second Disable) and the SECOND rearm finishing with one; got ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers", "GetZones", "SetPointerBarriers", "Enable"]
  left: ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers", "GetZones", "SetPointerBarriers", "Enable"]
 right: ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "Disable", "GetZones", "SetPointerBarriers", "Disable", "GetZones", "SetPointerBarriers", "Enable"]

test result: FAILED. 7 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.53s
```

The burst test's own message carries the defect's ledger — the second
rearm's SetPointerBarriers landed and no Enable followed it:

```
$ cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1 zones_changed_burst
thread 'zones_changed_burst_rearms_from_a_disabled_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1560:5:
the second rearm must reach its Enable — a rearm that starts on an ENABLED session has its barrier refused by mutter and stops short; ledger = ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers"]

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.07s
```

**AFTER** — `rearm_barriers` disables the session first (commit `0b5ee6f`):

```
$ cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1
running 10 tests
test probe_fails_when_caps_missing_keyboard ... ok
test probe_fails_when_version_below_one ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test v1_session_aborts_on_empty_zones ... ok
test v1_session_records_call_sequence_in_spec_order ... ok
test zones_changed_burst_rearms_from_a_disabled_session ... ok
test zones_changed_rearm_calls_enable_again ... ok
test zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable ... ok

test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.54s
```

### The mutations

**M1 — the rearm's Disable call deleted** from the committed code (the
brief's mutation for item 2). The same three tests go red, the burst one
with the ledger above:

```
$ cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1
test zones_changed_burst_rearms_from_a_disabled_session ... FAILED
test zones_changed_rearm_calls_enable_again ... FAILED
test zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable ... FAILED
thread 'zones_changed_burst_rearms_from_a_disabled_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1560:5:
the second rearm must reach its Enable — a rearm that starts on an ENABLED session has its barrier refused by mutter and stops short; ledger = ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers", "Enable", "GetZones", "SetPointerBarriers"]

test result: FAILED. 7 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.55s
```

**M2 — the `failed_barriers` decode restored to `unwrap_or_default`** in
`check_failed_barriers` (item 3). The malformed-answer test goes red: the
first rearm now reaches its Enable.

```
$ cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1
test zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1459:5:
assertion `left == right` failed: the ledger must show the FIRST rearm stopping before its Enable (no Enable between the second SetPointerBarriers and the second Disable) and the SECOND rearm finishing with one; got ["CreateSession", "ConnectToEIS", "GetZones", "SetPointerBarriers", "Enable", "Disable", "GetZones", "SetPointerBarriers", "Enable"]

test result: FAILED. 9 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.54s
```

**M3 — the signature check dropped from the shared decoder**
(`tests/common/portal_position.rs`, item 6). The new unit test goes red
inside zvariant's tuple decode on the three-field struct:

```
$ cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1 decode_spec_position
running 1 test
test decode_spec_position_accepts_only_the_iiii_struct ... FAILED

thread 'decode_spec_position_accepts_only_the_iiii_struct' panicked at .../zvariant-5.15.1/src/structure.rs:382:1:
removal index (is 0) should be < len (is 0)

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

### The other three harnesses

```
$ cargo test --all-features --test shareinputdevices_portal_lifecycle --test shareinputdevices_m4_boot_attach --test shareinputdevices_m4_peer_gated_activation --test shareinputdevices_m4_wiring -- --test-threads=1
     Running tests/shareinputdevices_m4_boot_attach.rs
running 2 tests
test activation_times_out_on_silent_eis_peer ... ok
test capable_peer_connect_drives_full_v1_sequence ... ok
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 7.23s

     Running tests/shareinputdevices_m4_peer_gated_activation.rs
running 3 tests
test capable_peer_connect_drives_v1_sequence ... ok
test fan_out_filter_only_targets_capable_peers ... ok
test last_capable_peer_disconnect_closes_and_reconnect_reactivates ... ok
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s

     Running tests/shareinputdevices_m4_wiring.rs
running 4 tests
test m4_activated_before_populate_is_replayed_on_populate ... ok
test m4_activated_signal_routes_to_consumer_via_session ... ok
test m4_ei_peer_disconnect_deactivates_and_allows_reactivation ... ok
test m4_input_relays_through_gate_and_consumer ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.22s

     Running tests/shareinputdevices_portal_lifecycle.rs
running 10 tests
test decode_spec_position_accepts_only_the_iiii_struct ... ok
test probe_fails_when_caps_missing_keyboard ... ok
test probe_fails_when_version_below_one ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok
test v1_session_aborts_on_empty_zones ... ok
test v1_session_records_call_sequence_in_spec_order ... ok
test zones_changed_burst_rearms_from_a_disabled_session ... ok
test zones_changed_rearm_calls_enable_again ... ok
test zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable ... ok

test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.52s
```

### The three end commands

```
$ cargo fmt --check
(no output — exit 0)

$ cargo clippy --all-features --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 10.40s
(exit 0)

$ NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1 cargo test --all-features --no-fail-fast
     Running tests/cli_integration.rs
running 15 tests
test test_unreachable_maps_to_exit_2_with_hint ... ok
test test_share_rejects_unreadable_file_before_any_request ... ok
test test_clipboard_set_sends_json_body ... ok
test test_devices_json_merged_output ... ok
test test_devices_table_request_shape_and_output ... ok
test test_api_error_maps_to_exit_1 ... ok
test test_unauthorized_maps_to_exit_1_with_message ... ok
test test_pair_incoming_json_without_yes_refuses_instead_of_prompting ... ok
test test_pair_incoming_request_without_yes_refuses_when_not_a_tty ... ok
test test_share_resolves_prefix_and_streams_file_body ... ok
test test_pair_incoming_refuses_when_verification_key_changed ... ok
test test_pair_incoming_refuses_when_request_vanishes_before_accept ... ok
test test_pair_incoming_request_prints_sas_and_accepts_with_yes ... ok
test test_pair_incoming_reports_failure_when_daemon_did_not_pair ... ok
test test_pair_shows_sas_and_polls_until_paired ... ok

test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s

     Running tests/clipboard_x11.rs
running 1 test
test x11_backend_roundtrips_with_independent_xclip ... FAILED

---- x11_backend_roundtrips_with_independent_xclip stdout ----
thread 'x11_backend_roundtrips_with_independent_xclip' (37045) panicked at tests/clipboard_x11.rs:129:10:
backend set must succeed: Internal("xclip exited with exit status: 1")

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s

     Running tests/shareinputdevices_portal_lifecycle.rs
running 10 tests
test decode_spec_position_accepts_only_the_iiii_struct ... ok
test zones_changed_burst_rearms_from_a_disabled_session ... ok
test zones_changed_rearm_with_malformed_failed_barriers_stops_before_enable ... ok
test probe_fails_when_caps_missing_keyboard ... ok
test v1_session_records_call_sequence_in_spec_order ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test zones_changed_rearm_calls_enable_again ... ok
test probe_fails_when_version_below_one ... ok
test v1_session_aborts_on_empty_zones ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok

test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.48s

   Doc-tests rust_connect
running 5 tests
test src/protocol/discovery.rs - protocol::discovery::DiscoveryService::new (line 72) - compile ... ok
test src/protocol/discovery.rs - protocol::discovery::DiscoveryService::start_listening (line 392) - compile ... ok
test src/lib.rs - (line 25) - compile ... ok
test src/protocol/packet.rs - protocol::PacketSerializer::deserialize (line 64) ... ok
test src/protocol/packet.rs - protocol::PacketSerializer::serialize (line 33) ... ok

test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.40s

error: 1 target failed:
    `--test clipboard_x11`
```

38 test targets report `ok`; exactly one fails — `tests/clipboard_x11.rs`,
"backend set must succeed: Internal(\"xclip exited with exit status: 1\")",
which is this sandbox's missing X display, the one failure the brief
expects here. `tests/cli_integration.rs` passes 15/15 with the localhost
proxy exclusion set; without it the sandbox proxy answers 403 for
`127.0.0.1` and 13 of its tests fail. Nothing else fails.


## Critique — blunt

**The fix's safety rests on an unverified claim, and getting it wrong is worse
than the bug.** The brief argues that the new Disable "cannot trip the
`Disabled` arm" because "mutter never emits a Disabled signal for a client
Disable". That is a claim about mutter's file. The producer listens to the
PORTAL's `Disabled` signal — `org.freedesktop.portal.InputCapture` — and the
portal is a different program with its own rules. xdg-desktop-portal-gnome's
`Disabled` is emitted from its own session handler, and the brief's citation
list says nothing about that path. If ANY portal implementation emits
`Disabled` in answer to a client `Disable`, the new call trips the producer's
`Disabled` arm, which deactivates the plugin's session: the slot is taken,
`backend_available` flips false, the session is torn down. The bug being
fixed — "capture stays dead until the next monitor change" — becomes "the
session is destroyed on every monitor change". Nothing in the suite can catch
this: the fake never emits `Disabled`, in any test, in any harness, and there
is no test that a client-initiated Disable must not produce one. This is the
one thing I would want a real GNOME box (or a portal that emits `Disabled`)
to answer before this ships, and the brief's "the file never emits a Disabled
signal" does not answer it.

**The fake is now a model of a spec that exists only in the brief's reading
of mutter.** `enabled: bool` plus "every barrier is refused when the session
is enabled" is a policy this lane wrote from a source reading; the test then
proves the producer agrees with the policy we wrote. If mutter actually
REPLACES the barriers on an enabled session instead of refusing them, the
whole fix is aimed at a non-problem and the producer now issues a Disable on
every monitor change for nothing. And if mutter's `handle_disable` on an
ENABLED session does something other than return to INIT — say it drops the
EI connection — the fix breaks capture on the happy path. The fake has no EI
model, so it cannot notice.

**The fix adds a Disable to every rearm on every desktop, including the one
where the brief says it is redundant.** KDE's SetPointerBarriers disables an
enabled session itself (inputcapture.cpp:361-366), so on KDE the new call is
an extra D-Bus round trip before every rearm for no state change. The brief
accepts that as harmless; it is not verified on KDE either, and it is a new
failure point in a path that used to be a straight GetZones/Set/Enable.

**The burst test reproduces the STATE, not the TIMING.** The test emits the
second ZonesChanged only after the first rearm's Enable has landed in the
ledger. In the real burst, both signals are queued while the first rearm is
still in flight. Because the producer's handler is a single sequential task,
the two are equivalent for the state machine — the second rearm starts after
the first finishes and finds the session ENABLED — so the test does pin the
defect. But it is a choreography, not a race: a producer that needed to
REFUSE to start a second rearm while one was running (a lock, a coalescing
queue) would still pass this test, and the test says nothing about what
happens with five queued signals instead of two.

**The stale filter is dead on the platform this PR targets, and the fix does
not change that.** The brief's own doc correction now records that
portal-gnome sends no `zone_set`, so on GNOME the stale filter never drops
anything and every queued ZonesChanged is acted on. With Disable-first, a
stale queued signal now causes a full Disable + re-GetZones +
re-SetPointerBarriers + Enable cycle. The end state is better than before
(the session ends up enabled rather than suspended), but a dock plug that
produces five ZonesChanged now produces five disable/enable cycles in a few
hundred milliseconds, and nothing in the suite models that.

**The oracle is inconsistent across the four harnesses.** Only the lifecycle
fake models `enabled`. The m4_boot_attach, m4_peer_gated_activation and
m4_wiring fakes would happily accept a barrier on an enabled session, so
"mutter refuses on an enabled session" is enforced in one harness and
unenforced in three. The shared `tests/common/portal_position.rs` removes the
drift in the DECODER; the same class of drift, one level up, is now free to
reappear in the session-state model.

**Two smaller things.** (a) `check_failed_barriers` changes a log line: the
rearm's warn message goes from "Portal refused one or more barriers (rearm)"
to "Portal refused one or more barriers" plus a `context` field. Behaviour is
unchanged; the text is not, and anything scraping the old string loses the
rearm distinction unless it reads the new field. (b) The debug message the
brief specifies — "Disable before rearm refused; the portal had already
disabled the session" — asserts one cause among several (the session could
be gone, the portal could have restarted, the call could have failed on the
bus) as if it were the cause. It ships as the brief words it, but the code
cannot support the claim.

**The brief's item-6 instruction does not compile-clean for one of the four
files.** It says each of the four harnesses gets
`use portal_position::{barriers_failed_by_position_shape, decode_spec_position};`.
The wiring harness's fake records no barrier position, so
`decode_spec_position` is an unused import there and
`clippy --all-targets -- -D warnings` fails on it. I imported only
`barriers_failed_by_position_shape` in that one file; the other three get
both.

**The known gap is documented, not bounded.** A failed rearm still leaves the
session suspended until the next ZonesChanged, and the "Item 1 taken out"
decision was made on the argument that the plugin's re-activation is
event-driven and therefore slow to fire. Nothing in this round changes that
— but note that the new Disable makes the gap slightly WORSE in one case:
after a Disable-then-failed-rearm the portal session is in INIT, so even a
re-activation that reuses the session object would find it disabled. The
plugin's `do_activate` builds a fresh `PortalSession`, so this is fine
today, but the invariant "a re-arm failure leaves the session in a state the
plugin can recover from" is now one refactor away from being false.

**What I tried to break and could not.** The burst test is not vacuous:
deleting the production Disable turns it red with the ledger showing the
second rearm's SetPointerBarriers and NO Enable after it — the defect in one
line. The malformed-answer test's determinism holds: the fake chooses the
malformed answer under the same lock that records the call, so flipping
`malformed_failed_barriers` after the ledger shows two SetPointerBarriers
cannot change the answer the first rearm already received, and the
producer's signal handler is a single sequential task, so the second rearm
cannot start before the first has returned. The shared decoder is genuinely
strict: with the signature check dropped, the three-field struct panics
inside zvariant's tuple decode (structure.rs:382) and the five-field struct
decodes to `Some` — the new unit test catches both.

**What I could not try to break, and it is the thing that matters.** There is
no test — and no fake — that a client-initiated `Disable` must not produce a
`Disabled` signal. If I had to bet on where this PR breaks in production, it
is not the burst: it is the `Disabled` arm firing on our own Disable and
tearing the session down on every monitor change on a portal that answers a
client Disable with the `Disabled` signal. The brief's reasoning is about
mutter's C file; the signal we listen to belongs to the portal.
