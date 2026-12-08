# FINDINGS — fix-up lane for OpenProject #92 (shareinputdevices on GNOME)

Base: the branch that carries the first lane's work (`(iiii)` barrier position,
`Enable` after every rearm). This lane implements the five review findings
that lane's own critique raised.

Commits, one per item: `89ea608` (1), `ab9624f` (2), `373d363` (3), `b655dca`
(4), `b46d207` (5), `07884a7` (test robustness), `7607848` (the audit record).

## What changed

**Production — `src/plugins/shareinputdevices/portal.rs`:**

* The signal handler's `"Disabled"` arm body (invoke the `on_disabled`
  callback, or latch `pending_disabled` when no callback is installed yet)
  moved into a new `deactivate_via_disabled_path` fn; the arm uses it
  unchanged.
* The `"ZonesChanged"` arm now calls that same fn after a rearm error. The
  warn text is "Rearm failed; deactivating the session"; the event name
  (`shareinputdevices_zones_changed_rearm_failed`) is unchanged. A failed
  rearm now deactivates the session the way a portal `Disabled` does.
* `rearm_barriers` decodes `failed_barriers` with `start()`'s block
  (`failed_v`/`failed`), with `(rearm)` in each error message: a value that is
  not the spec's `au` is an error, not "no barrier failed".
* Docs: the handler's doc, the rearm's doc and the comment above the rearm's
  `Enable` say a failed rearm deactivates.

**Production — `src/plugins/shareinputdevices/barrier.rs`:** the dead
`Barrier::to_wire_entry` and its unit test are deleted (`serde_json` no
longer appears in the file).

**Tests — `tests/shareinputdevices_portal_lifecycle.rs`:**

* Fake knobs: `refuse_rearm_barriers: bool`, `fail_enable_from: Option<usize>`,
  `malformed_failed_barriers: bool`, and `zone_set: u32` (the fake's CURRENT
  zone set). `enable_calls` and its increment are gone — the fake counts the
  `Enable` ordinal from the ledger.
* New tests: `zones_changed_rearm_refused_by_the_portal_deactivates_the_session`,
  `zones_changed_rearm_enable_refused_deactivates_the_session`,
  `zones_changed_rearm_with_malformed_failed_barriers_deactivates_the_session`.
* Changed: `zones_changed_rearm_calls_enable_again` (models a monitor change,
  asserts the rearm's zone_set and geometry, pins the whole eight-call ledger,
  counts `Enable` from the ledger, and asserts the session was NOT
  deactivated);
  `set_pointer_barriers_with_ai_position_is_refused_by_the_fake` (now sends an
  `ai` array, a `(iii)` struct and a `(iiiii)` struct in one call);
  `v1_session_records_call_sequence_in_spec_order` and
  `v1_session_aborts_on_empty_zones` (reuse `call_kinds`).

**Tests — the other three fakes (`m4_boot_attach`, `m4_peer_gated_activation`,
`m4_wiring`):** a `decode_spec_position` helper checks the value's SIGNATURE
(`"(iiii)"`) before the tuple decode, so a three-field struct is refused
without panicking the handler and a five-field struct is refused at all.

**Two additions beyond the brief's list, both forced by it.** The brief named
two fake knobs; item 2's test needs a third (`malformed_failed_barriers:
bool` — the fake answers the rearm's SetPointerBarriers with `failed_barriers`
as a string), and there is no other way to produce that answer. And the
rearm's refusal warning says "Portal refused one or more barriers (rearm)":
the brief put "(rearm)" in the ERROR messages, and the warn line keeps
`start()`'s event name (`shareinputdevices_barriers_failed`) — without the
marker the two paths' refusals are indistinguishable in the log.


## How it was verified

### Item 1 — a failed rearm deactivates the session

The claim: a rearm that fails (barrier refused, or the rearm's Enable
refused) deactivates the session.

**BEFORE** (the production change reverted, the new tests in place) —
`cargo test --all-features --test shareinputdevices_portal_lifecycle -- --test-threads=1`:

```
running 10 tests
test zones_changed_rearm_enable_refused_deactivates_the_session ... FAILED
test zones_changed_rearm_refused_by_the_portal_deactivates_the_session ... FAILED

thread 'zones_changed_rearm_enable_refused_deactivates_the_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1310:5:
a rearm whose Enable was refused must deactivate the session — the session stays suspended, so capture is dead until it is rebuilt
thread 'zones_changed_rearm_refused_by_the_portal_deactivates_the_session' panicked at tests/shareinputdevices_portal_lifecycle.rs:1272:5:
a rearm the portal refused must deactivate the session — the spec suspends it on every SetPointerBarriers, so capture stays dead until the session is rebuilt

test result: FAILED. 8 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.22s
```

**AFTER** (same command):

```
running 11 tests
test probe_fails_when_caps_missing_keyboard ... ok
test probe_fails_when_version_below_one ... ok
test probe_passes_when_supported_caps_have_keyboard_pointer_v1 ... ok
test release_sends_cursor_position_as_dd_offset_from_barrier_origin ... ok
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test v1_session_aborts_on_empty_zones ... ok
test v1_session_records_call_sequence_in_spec_order ... ok
test zones_changed_rearm_calls_enable_again ... ok
test zones_changed_rearm_enable_refused_deactivates_the_session ... ok
test zones_changed_rearm_refused_by_the_portal_deactivates_the_session ... ok
test zones_changed_rearm_with_malformed_failed_barriers_deactivates_the_session ... ok

test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.53s
```

**Mutation** — the `deactivate_via_disabled_path` call removed from the
ZonesChanged arm: exactly the two new tests go red with the messages above;
the happy-path test (the callback must NOT run) stays green.

### Item 2 — the rearm decodes `failed_barriers` as strictly as `start()`

The claim: a malformed `failed_barriers` fails the rearm (and, with item 1,
deactivates the session) instead of counting as "every barrier accepted".

**BEFORE** (the strict decode reverted to `unwrap_or_default`):

```
test zones_changed_rearm_with_malformed_failed_barriers_deactivates_the_session ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1361:5:
a rearm whose failed_barriers could not be decoded must fail the rearm and deactivate the session — a malformed answer is not 'every barrier accepted'
test result: FAILED. 10 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.53s
```

**AFTER**: the same test passes (the run above).

**Mutation** — the pre-fix `unwrap_or_default` decode restored on the committed
code: that test goes red with the message above; the other ten stay green.

### Item 3 — the fakes check the exact `(iiii)` signature

The claim: the fake refuses every position that is not the spec's `(iiii)`
struct — including a three-field struct, which the tuple decode would PANIC on
— and still answers the call.

**BEFORE** (the signature check absent):

```
thread 'zbus::Connection executor' panicked at .../zvariant-5.15.1/src/structure.rs:382:1:
removal index (is 0) should be < len (is 0)
thread 'set_pointer_barriers_with_ai_position_is_refused_by_the_fake' panicked at tests/shareinputdevices_portal_lifecycle.rs:1166:6:
the fake must answer the SetPointerBarriers call — a handler that panics on the (iii) struct never replies: Elapsed(())
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.04s
```

**AFTER** (same command, the four harnesses together):

```
test set_pointer_barriers_with_ai_position_is_refused_by_the_fake ... ok
test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.54s
```

**Mutation** — the signature check dropped from all four fakes: the same test
goes red with the same panic; the other three harnesses stay green (10 passed,
0 failed across `m4_boot_attach`, `m4_peer_gated_activation`, `m4_wiring`) —
they never send a wrong shape, so nothing there notices the check's removal.

### Item 4 — the rearm test models a real monitor change

The claim: the rearm carries the portal's CURRENT zone set and the barrier the
new geometry gives.

**BEFORE** (the fake still answering zone_set=0 and the old geometry):

```
test zones_changed_rearm_calls_enable_again ... FAILED
thread '...' panicked at tests/shareinputdevices_portal_lifecycle.rs:1312:9:
assertion `left == right` failed: the rearm must carry the zone_set GetZones returned — the portal's CURRENT zone set, which moved on with the monitor
  left: 0
 right: 1
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.08s
```

**AFTER**: the same test passes (the run above), and it now also pins the
ledger as EXACTLY the eight calls of the session plus its rearm, the barrier
`(100, 50, 100, 1073)` the new 1280x1024 zone at (100, 50) gives, and the
`Enable` count read from the ledger.

**Mutation** — GetZones' zone_set hardcoded back to 0: the same assertion goes
red with the same message; the other ten stay green.

### Item 5 — the dead `Barrier::to_wire_entry`

Deletion, not a behaviour change, so there is no failing-before to show. The
deadness proof: `grep -rn to_wire_entry` over the tree matched only the
definition and its own unit test — no production caller (`portal.rs` builds
the D-Bus entry with `barrier_position`). After the deletion:

```
$ cargo test --all-features --lib shareinputdevices
test result: ok. 59 passed; 0 failed; 0 ignored; 0 measured; 1180 filtered out; finished in 0.00s
```

### The gate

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
```

Exactly one target fails: `tests/clipboard_x11.rs` — "backend set must
succeed: Internal(\"xclip exited with exit status: 1\")", this sandbox's
missing X display. `tests/cli_integration.rs` passes 15/15 with the localhost
proxy exclusion set; without it the sandbox proxy answers 403 for `127.0.0.1`
and 13 of its tests fail. Everything else is green. Nothing was downloaded or
installed: every crate came from the machine's existing cargo cache
(`CARGO_NET_OFFLINE=true`), and `dbus-daemon` was already on PATH — the
portal fakes need it and the four harnesses pass.

## Critique — blunt

**The brief picked the destructive branch of an open question and priced
nothing.** The first lane's critique ended: "The right failure behaviour here
is to tear the session down (Disable/Close) so the plugin's own re-activation
path can rebuild it, rather than leaving a zombie that is armed on the wire
but suspended." The brief took that. But the plugin's re-activation path is
EVENT-driven: `do_evaluate_after_event` (mod.rs) runs on `StateChanged`,
`Paired` and `Unpaired` device events, and on a broadcast lag. A failed rearm
therefore closes the session and waits for the next device event to rebuild
it. With a stable peer, a stable capability set and a quiet bus, no event
fires — the session stays torn down and capture stays dead until the user
touches something. The pre-fix state (session live, barrier suspended) had a
recovery path the fix removes: a later `ZonesChanged` rearmed it. The brief's
own sentence — "the plugin's own re-activation path can rebuild it" — is an
assumption, and nothing in this lane tests it: the three new tests install
their OWN callback and never drive `mod.rs`'s teardown/rebuild loop.

**Nothing verifies the consequence, only the seam.** "The session deactivates"
is verified by a flag the test sets itself. The production callback's actual
work — take the session slot, flip `backend_available=false`, spawn the
close — is not exercised by any of the new tests, and neither is the
re-activation that is supposed to follow. The `m4_peer_gated_activation`
harness drives deactivate/reconnect, but never "rearm fails → deactivate →
re-activate". If the brief's central claim is about the session's fate, the
test stops one call short of it.

**The shared deactivation conflates two different portal facts.** `Disabled`
means the portal ended the session: it is gone, the plugin must rebuild it. A
failed rearm means the portal is alive and OUR rearm failed — a transient,
possibly retryable condition, on a path the portal itself drives (a monitor
change). Funnelling both through `deactivate_via_disabled_path` also drags
the pending-disabled latch into a case it was not designed for: a
`ZonesChanged` landing between `start()`'s Enable and `do_activate`'s
`set_on_disabled` sets the latch, and `do_activate`'s post-install re-check
then ABORTS the whole activation with the log line "do_activate aborted:
portal Disabled consumed the pending latch during start()" — blaming a portal
Disabled that never arrived, and cancelling a session that was doing fine.
The shared latch warning ("Portal Disabled arrived before callback install")
is equally wrong on the rearm path. Two different events, one teardown, one
message: the log will lie to whoever reads it in production.

**Strictness multiplied by teardown is a product decision nobody made.**
After item 2, ANY decode hiccup in the rearm's `failed_barriers` fails the
rearm; after item 1, every rearm failure tears the session down. So a portal
that answers `failed_barriers` as a variant-wrapped array — a shape a real
portal could plausibly send — now kills the session on every monitor change
instead of once. The strict decode is right on its own; "strict × teardown"
is a separate, unargued choice with a different failure cost.

**Item 3 makes the fakes stricter than the portal they stand in for, and the
four copies are already drifting.** The check is an exact string,
`value_signature() == "(iiii)"`. Mutter's `g_variant_get(position, "(iiii)",
...)` is exact too, so on THIS field the fake matches mutter. But the fake now
also pins the producer's own choice: if some portal accepted both `(iiii)`
and something wider, the fake would still refuse the wider one and the suite
would still be green — the same "policy, not fact" trap the first lane's
critique named, now with a signature check on top. And the mutation run
shows the drift concretely: removing the check from all four fakes turned
exactly ONE test red. The other three copies are decoration — nothing would
notice their removal. The brief put "a shared test module for the four fakes"
out of scope, which is precisely the decision that leaves three unchecked
copies in the tree.

**The `(iiiii)` case was never a producer bug; it was an oracle bug, and the
brief's framing puts the burden on the wrong side.** zvariant's tuple decode
accepts a five-field struct (it takes the first four fields), so the
pre-fix fake would have accepted a barrier carrying a fifth coordinate. The
producer never sends one, so nothing in the tree could produce it. The fix is
right; but "the fakes check the exact `(iiii)` signature" reads as if the
producer had been at risk, and it had not.

**Item 4's ledger assertion is exact-equality on a shared, growing ledger.**
`assert_eq!(kinds, EXPECTED)` pins the ledger to exactly eight calls at that
instant. Any future call on that path — a `Disable` before the teardown, a
`Session.Close` racing the drop, a retry — turns the test red even though the
behaviour is fine. It also races: the test waits for the eight-call PREFIX
and then asserts equality, so a ninth call landing in that window fails it
spuriously. The prefix assertion it replaced was, for this purpose, the
safer shape; the exactness buys "no extra call happened", which nothing in
this lane cares about.

**The fake knobs encode unverified claims about mutter as if they were
observations.** "On GNOME a burst of two ZonesChanged can also make the
second SetPointerBarriers fail because the first rearm already re-enabled the
session" — nothing in this lane runs against a portal; the knob is our model
of a portal behaviour inferred from the spec's wording. That is fine for a
fake, but the knob's name and the test's doc will be read later as if a
portal had been watched doing it.

**What I tried to break and could not.** The strict `failed_barriers` decode:
a malformed value now fails the rearm, and the failure reaches the
deactivation — I could not get a malformed answer to be read as "accepted".
The fake's signature check: a three-field struct is refused without the
handler panicking and the call is still answered (the pre-fix panic and the
5 s no-answer are in the record above), and a five-field struct is refused.
The rearm's ordering: the state update happens before the `Enable`, so a
failed `Enable` cannot leave a stale barrier origin paired with the new
geometry — I could not construct the mismatch the earlier lane worried about.
The pending-disabled latch: it still fires the callback exactly once when the
callback is installed after the deactivation, and the rearm path now shares
it without double-firing.

**Sandbox notes.** `dbus-daemon` is present and every portal harness ran
against a real private bus. `tests/clipboard_x11.rs` fails for the lack of an
X display and `tests/cli_integration.rs` needs
`NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1`; both are this
sandbox, not this lane. No crate was downloaded (the cache on this machine had
everything) and none was added.
