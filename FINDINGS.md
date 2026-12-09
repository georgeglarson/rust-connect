# FINDINGS — OpenProject #172, LOW audit findings in plugins (+ three housekeeping items)

Base: `main` at `f7ee747`. Sixteen commits: one per item, plus one for the
test-only log-capture helper the log assertions need, one for the positive
controls that keep those assertions from passing vacuously, and one for the
boundary tests that pin the two range checks.

## What changed

**plugins-1 — sftp port.** `src/plugins/sftp/mod.rs`: the peer's `port` was read
with `as u16`, so 70000 became 4464 and the sshfs mount went to a port the phone
never offered. `handle_packet` now returns
`Err(Error::InvalidPacket("sftp port out of range: {value}"))` for a port that
does not fit; an absent port still reads as 1740.

**plugins-3, plugins-4 — digitizer.** `src/plugins/digitizer.rs`: the peer's `x`
and `y` and the session's `width` and `height` were read with `as i32`, so
`i32::MAX + 1` wrapped to `i32::MIN` and the clamp into the session bounds
turned the wrap into a plausible coordinate (or, for the dimensions, a negative
size that silently skipped the session start). Peer integers now go through
`i32::try_from`; a value that does not fit makes `handle_packet` return
`Err(Error::InvalidPacket("digitizer {field} out of range: {value}"))`.
`build_digitizer_events` now returns `Result` so the refusal can travel out of
it. An absent field still reads as absent.

**plugins-10 — connectivity.** `src/plugins/connectivity.rs`: `signalStrength`
was read with `as i32`; it now goes through `i32::try_from` and an
out-of-range value makes `handle_packet` return
`Err(Error::InvalidPacket("connectivity signalStrength out of range: {value}"))`.
An absent `signalStrength` still reads as 0.

**plugins-9 — keymap buffer.** `src/plugins/shareinputdevices/ei.rs`:
`build_xkb_state` allocated `vec![0u8; size]` from the compositor's claim before
it looked at the fd. The `File` is built first, its length is read with
`metadata()`, and a size beyond that length is refused with
`Error::Xkb { size, err: "keymap size {size} exceeds the fd's length {len}" }`
before anything is allocated.

**plugins-11 — contacts timestamp.** `src/plugins/contacts.rs`: a uid whose
timestamp field was present but not a timestamp became the same empty default
as a uid the phone never gave a timestamp for. `parse_uids_timestamps` now
warns (`contacts_timestamp_invalid`) for the present-but-unreadable case and
stays silent for the absent one; the stored default is unchanged.

**plugins-12 — share batch totals.** `src/plugins/share.rs`: a `numberOfFiles`
the peer sent that does not fit in u32 became 0 without a word.
`parse_batch_totals` now reports the rejection (`BatchTotals` grows a
`rejected` flag) and `record_batch_totals` warns once
(`share_batch_totals_invalid`) when it is set. The value still reads as 0.

**plugins-13 — notification payload info.** `src/plugins/notification.rs`: a
`payloadTransferInfo` that does not parse was dropped with `.ok()?`, so the
notification was shown without its icon and nobody could tell why. The parse
failure is now warned (`notification_payload_info_invalid`) and the icon is
still skipped.

**plugins-14 — remotecommands lock poison.** `src/plugins/remotecommands.rs`:
both state readers used `.read().ok()`, so a poisoned lock read as "this device
has no commands" — the same answer as a device that has not sent a list yet.
Both now warn (`remotecommands_lock_poisoned`) and keep the empty answer.

**plugins-15 — MPRIS metadata conversions.** `src/plugins/mpris/zbus_backend.rs`:
a metadata field the player sent that does not convert, and a property the
player would not hand over at all, both read as the default without a word.
Both now say so at debug level (`mpris_property_unreadable`) — debug, not warn,
because local players emit odd metadata routinely. An absent property stays
silent and every default is unchanged.

**plugins-g3 — portal activation id.** `src/plugins/shareinputdevices/portal.rs`:
a missing or mistyped `activation_id` (or `barrier_id`) became 0, which is the
same answer as a portal that sent 0. Both are now reported
(`portal_activation_id_invalid`, `portal_barrier_id_invalid`) and the 0 is kept.
The decoding moves into `activated_u32`, which the signal handler calls with the
session handle, so the warning can name the session.

**plugins-c6 — stale allows.** The eight item-level
`#[allow(clippy::expect_used)]` attributes listed in the brief decorated items
that hold no `expect()` call; all eight are removed. No allow is kept.

**device ids: ASCII only.** `src/protocol/crypto.rs`: `validate_device_id` used
`is_alphanumeric`, which also accepts Unicode letters, so a device id carrying
one passed validation even though `DeviceInfo.kt`'s alphabet is
`[a-zA-Z0-9_-]`. The charset check now uses `is_ascii_alphanumeric`.

**plugins-c7 — registry hook panics.** `src/plugins/registry.rs`: the packet
router catches a plugin's panic around `handle_packet`; the registry's own
fan-outs did not, so a plugin that panicked in a lifecycle hook unwound out of
`notify_connected` / `notify_disconnected` / `handle_packet` and killed the
whole dispatch. Each per-plugin hook call is now caught the same way the router
catches one: a panic is logged (`plugin_hook_panicked`, naming the plugin and
the hook) and the loop continues with the next plugin. A panicking
`on_connected` contributes no packets; a panicking `handle_packet` counts as a
failed handler. The panic-payload rendering moves to `src/utils/panic.rs` so
the router and the registry say the same thing about the same panic.

### Items where the code contradicted the brief

None of the thirteen items contradicted the brief. Two places needed a design
decision the brief left open, both recorded here rather than invented silently:

* **plugins-11** — the brief says "the default stays 0" and gives the log
  message "treating it as 0". The code's default is the EMPTY STRING
  (`String::default()`), not `"0"`. The message was copied exactly as the brief
  gives it; the stored default was left exactly as it was, which is what
  "the default stays" asks for. The message does not describe the value.
* **plugins-14** — the brief's log line has no `device_id` field. The crate's
  style (and the brief's own standing requirement) puts the device id on every
  warn line, and `device_id` is in scope at both sites, so it was included.

### Not in scope, but found while working

* `src/plugins/digitizer.rs` still reads `resolutionX` and `resolutionY` with
  `as i32`, three lines below the `peer_i32` helper that now guards the
  coordinates and the dimensions. Those two are not in the brief's list
  (plugins-3 covers x/y, plugins-4 covers width/height); they are left alone
  and are called out in the critique below.
* `src/plugins/mpris/zbus_backend.rs`: `meta_track_id` — the `mpris:trackid`
  conversion — still fails silently. It is not among the brief's six sites.
* `src/plugins/shareinputdevices/portal.rs` and `src/plugins/mpris/mod.rs` carry
  two further item-level `#[allow(clippy::expect_used)]` attributes
  (`portal.rs:1679`, `mpris/mod.rs` inside a test module). The
  `portal.rs` one decorates an `expect()` call itself; the `mpris/mod.rs` one
  is a module-level allow on a test module that calls `expect()`. Neither is
  stale, and neither is in the brief's list of eight.

## How it was verified

Every item was built test-first: the test was written and watched failing for
the reason the brief describes, the fix went in, the test went green, then the
fix was reverted (or the guard broken) and the test was watched failing again.
The commands below are the ones actually run.

### plugins-1 — sftp port

Test: `plugins::sftp::tests::handle_packet_rejects_port_outside_u16`
(a packet with `port: 70000`).

```
$ cargo test --lib plugins::sftp::tests::handle_packet_rejects_port_outside_u16
test plugins::sftp::tests::handle_packet_rejects_port_outside_u16 ... FAILED
thread 'plugins::sftp::tests::handle_packet_rejects_port_outside_u16' (9624) panicked at src/plugins/sftp/mod.rs:1276:14:
a port outside u16 must be refused, not truncated: None
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1299 filtered out
```

`None` is the handle_packet result: the packet was accepted and 70000 was
stored as 4464.

After the fix, the whole sftp module is green:

```
$ cargo test --lib plugins::sftp
test result: ok. 52 passed; 0 failed; 0 ignored; 0 measured; 1248 filtered out
```

Mutation — the port read reverted to `as u16`:

```
test plugins::sftp::tests::handle_packet_rejects_port_outside_u16 ... FAILED
thread '...' panicked at src/plugins/sftp/mod.rs:1276:14:
a port outside u16 must be refused, not truncated: None
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1299 filtered out
```

Boundary test added afterwards (`handle_packet_accepts_the_largest_port_that_fits`):
65535 is kept, 65536 is refused. Mutating the comparison to refuse `u16::MAX`
too makes it fail:

```
thread 'plugins::sftp::tests::handle_packet_accepts_the_largest_port_that_fits' (78496) panicked at src/plugins/sftp/mod.rs:1307:14:
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1330 filtered out
```

### plugins-3, plugins-4 — digitizer

Tests: `plugins::digitizer::tests::test_coordinate_outside_i32_is_refused`
(`x = i32::MAX + 1`) and `test_session_dimension_outside_i32_is_refused`
(`width = i32::MAX + 1`).

`build_digitizer_events` had to change shape (it now returns `Result`), so the
signature change was made first, on its own, and the new tests were then
watched fail with the range check still missing:

```
$ cargo test --lib plugins::digitizer
test plugins::digitizer::tests::test_coordinate_outside_i32_is_refused ... FAILED
thread '...' panicked at src/plugins/digitizer.rs:434:18:
a coordinate outside i32 must be refused: [InputEvent { time: SystemTime { tv_sec: 0, tv_nsec: 0 }, type: ABSOLUTE, code: ABS_X, value: 0 }, InputEvent { time: SystemTime { tv_sec: 0, tv_nsec: 0 }, type: SYNCHRONIZATION, code: SYN_REPORT, value: 0 }]
test plugins::digitizer::tests::test_session_dimension_outside_i32_is_refused ... FAILED
thread '...' panicked at src/plugins/digitizer.rs:462:18:
a session dimension outside i32 must be refused: None
test result: FAILED. 7 passed; 2 failed; 0 ignored; 0 measured; 1293 filtered out
```

The first failure is the bug itself: the wrapped value became an `ABS_X` event
with `value: 0` — a plausible coordinate at the far edge of the screen.

After the fix:

```
$ cargo test --lib plugins::digitizer
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 1293 filtered out
```

Mutation — `peer_i32` back to a truncating cast:

```
$ cargo test --lib plugins::digitizer
test plugins::digitizer::tests::test_session_dimension_outside_i32_is_refused ... FAILED
test plugins::digitizer::tests::test_coordinate_outside_i32_is_refused ... FAILED
test result: FAILED. 7 passed; 2 failed; 0 ignored; 0 measured; 1293 filtered out
```

### plugins-10 — connectivity

Test: `plugins::connectivity::tests::test_signal_strength_outside_i32_is_refused`.

```
$ cargo test --lib plugins::connectivity
thread 'plugins::connectivity::tests::test_signal_strength_outside_i32_is_refused' (18660) panicked at src/plugins/connectivity.rs:183:14:
a signal strength outside i32 must be refused: None
test result: FAILED. 9 passed; 1 failed; 0 ignored; 0 measured; 1293 filtered out
```

After the fix: `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 1293 filtered out`.

Mutation — the read reverted to `as i32`:

```
test plugins::connectivity::tests::test_signal_strength_outside_i32_is_refused ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1302 filtered out
```

### plugins-9 — keymap buffer

Test:
`plugins::shareinputdevices::ei::tests::keymap_size_beyond_the_fd_length_is_refused_before_allocating`
(a 10-byte tempfile, `size = 1_000_000`).

```
$ cargo test --lib shareinputdevices::ei::tests::keymap_size_beyond_the_fd_length
thread '...' panicked at src/plugins/shareinputdevices/ei.rs:1292:9:
the refusal must say the size exceeds the fd's length: xkb keymap load failed (size=1000000, err=keymap fd read: failed to fill whole buffer)
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1303 filtered out
```

The pre-fix error is a read error and does not say "exceeds".

After the fix: `test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 1293 filtered out`.

Mutation — the `size as u64 > len` guard removed:

```
test plugins::shareinputdevices::ei::tests::keymap_size_beyond_the_fd_length_is_refused_before_allocating ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1309 filtered out
```

Boundary test added afterwards (`keymap_size_matching_the_fd_length_is_accepted`):
a size that exactly matches the fd's length is accepted. Mutating the
comparison to `>=` makes it fail:

```
thread 'plugins::shareinputdevices::ei::tests::keymap_size_matching_the_fd_length_is_accepted' (79063) panicked at src/plugins/shareinputdevices/ei.rs:1330:9:
test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 1329 filtered out
```

### plugins-11 — contacts timestamp

Tests: `test_present_but_unparseable_timestamp_is_reported` and
`test_absent_timestamp_stays_silent`.

```
$ cargo test --lib plugins::contacts
thread 'plugins::contacts::tests::test_present_but_unparseable_timestamp_is_reported' (14957) panicked at src/plugins/contacts.rs:1241:9:
an unparseable timestamp must be reported: [" INFO Received contact uids/timestamps from device device_id=device1 reported=1 to_fetch=1 event=\"contacts_uids_received\""]
test result: FAILED. 29 passed; 1 failed; 0 ignored; 0 measured; 1277 filtered out
```

After the fix: `test result: ok. 30 passed; 0 failed; 0 ignored; 0 measured; 1277 filtered out`.

Mutation — the warn branch removed:

```
$ cargo test --lib plugins::contacts::tests::test_present_but_unparseable_timestamp_is_reported
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1306 filtered out
```

The "absent stays silent" test stayed green under this mutation, as it must —
it is the other half of the contract and is only pinned by its own mutation
(the capture must be live; see the positive-control note below).

### plugins-12 — share batch totals

Tests: `test_parse_batch_totals_reports_a_value_that_did_not_fit`,
`test_parse_batch_totals_does_not_flag_a_value_that_fits` and
`test_batch_totals_out_of_range_is_reported`.

```
$ cargo test --lib plugins::share
test plugins::share::tests::test_parse_batch_totals_reports_a_value_that_did_not_fit ... FAILED
test plugins::share::tests::test_batch_totals_out_of_range_is_reported ... FAILED
test result: FAILED. 95 passed; 2 failed; 0 ignored; 0 measured; 1213 filtered out
```

After the fix: `test result: ok. 97 passed; 0 failed; 0 ignored; 0 measured; 1213 filtered out`.

Two mutations, one per half of the contract:

```
# rejected always false
test plugins::share::tests::test_parse_batch_totals_reports_a_value_that_did_not_fit ... FAILED
test plugins::share::tests::test_batch_totals_out_of_range_is_reported ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1309 filtered out

# the warn block removed
test plugins::share::tests::test_batch_totals_out_of_range_is_reported ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1309 filtered out
test plugins::share::tests::test_parse_batch_totals_reports_a_value_that_did_not_fit ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1309 filtered out
```

### plugins-13 — notification payload info

Test:
`plugins::notification::tests::test_unparseable_payload_transfer_info_is_reported`.

```
$ cargo test --lib plugins::notification::tests::test_unparseable_payload_transfer_info_is_reported
thread '...' panicked at src/plugins/notification.rs:1035:9:
an unparseable payload transfer info must be reported: []
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1310 filtered out
```

After the fix: `test result: ok. 101 passed; 0 failed; 0 ignored; 0 measured; 1210 filtered out`.

Mutation — the parse reverted to `.ok()?`:

```
test plugins::notification::tests::test_unparseable_payload_transfer_info_is_reported ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1310 filtered out
```

### plugins-14 — remotecommands lock poison

Tests: `test_poisoned_commands_lock_is_reported` and
`test_poisoned_can_add_lock_is_reported`. Each poisons its lock the way a
panic inside a writer does (a thread takes the write guard and panics).

```
$ cargo test --lib plugins::remotecommands
thread 'plugins::remotecommands::tests::test_poisoned_commands_lock_is_reported' (33206) panicked at src/plugins/remotecommands.rs:237:9:
a poisoned lock must be reported: []
thread 'plugins::remotecommands::tests::test_poisoned_can_add_lock_is_reported' (33207) panicked at src/plugins/remotecommands.rs:263:9:
a poisoned lock must be reported: []
test result: FAILED. 7 passed; 2 failed; 0 ignored; 0 measured; 1304 filtered out
```

After the fix: `test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 1304 filtered out`.

Mutation — the reader reverted to `.read().ok()`:

```
$ cargo test --lib plugins::remotecommands::tests::test_poisoned_commands_lock_is_reported
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1312 filtered out
```

### plugins-15 — MPRIS metadata conversions

Tests: `test_metadata_field_that_does_not_convert_is_reported`,
`test_artist_list_that_does_not_convert_is_reported`,
`test_length_that_does_not_convert_is_reported`,
`test_absent_metadata_field_stays_silent` and
`test_property_the_player_would_not_hand_over_is_reported`.

```
$ cargo test --lib plugins::mpris::zbus_backend
test plugins::mpris::zbus_backend::tests::test_metadata_field_that_does_not_convert_is_reported ... FAILED
thread '...' panicked at src/plugins/mpris/zbus_backend.rs:819:9:
test result: FAILED. 15 passed; 1 failed; 0 ignored; 0 measured; 1299 filtered out
```

After the fix: `test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 1299 filtered out`.

Two mutations, one per helper:

```
# meta_value back to a silent .ok()
test plugins::mpris::zbus_backend::tests::test_metadata_field_that_does_not_convert_is_reported ... FAILED
test plugins::mpris::zbus_backend::tests::test_artist_list_that_does_not_convert_is_reported ... FAILED
test plugins::mpris::zbus_backend::tests::test_length_that_does_not_convert_is_reported ... FAILED
test result: FAILED. 15 passed; 3 failed; 0 ignored; 0 measured; 1299 filtered out

# read_property back to a silent Err(_) => default
test plugins::mpris::zbus_backend::tests::test_property_the_player_would_not_hand_over_is_reported ... FAILED
test result: FAILED. 18 passed; 1 failed; 0 ignored; 0 measured; 1299 filtered out
```

### plugins-g3 — portal activation id

Tests (in `plugins::shareinputdevices::portal::activated_id_tests`):
`test_missing_activation_id_is_reported`,
`test_mistyped_activation_id_is_reported`,
`test_missing_barrier_id_is_reported` and
`test_a_usable_activation_id_is_not_reported`.

```
$ cargo test --lib shareinputdevices::portal
test plugins::shareinputdevices::portal::activated_id_tests::test_missing_barrier_id_is_reported ... FAILED
test plugins::shareinputdevices::portal::activated_id_tests::test_missing_activation_id_is_reported ... FAILED
test plugins::shareinputdevices::portal::activated_id_tests::test_mistyped_activation_id_is_reported ... FAILED
test result: FAILED. 4 passed; 3 failed; 0 ignored; 0 measured; 1315 filtered out
```

After the fix: `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 1315 filtered out`.

Mutation — `activated_u32` back to the silent `.unwrap_or(0)`:

```
test plugins::shareinputdevices::portal::activated_id_tests::test_missing_activation_id_is_reported ... FAILED
test plugins::shareinputdevices::portal::activated_id_tests::test_missing_barrier_id_is_reported ... FAILED
test plugins::shareinputdevices::portal::activated_id_tests::test_mistyped_activation_id_is_reported ... FAILED
test result: FAILED. 4 passed; 3 failed; 0 ignored; 0 measured; 1315 filtered out
```

### plugins-c6 — stale allows

This item has no runtime behaviour, so the red/green discipline does not apply
to it, and saying so is more honest than manufacturing a test for it. What was
verified instead:

* Each of the eight decorated items was extracted from the source (brace
  matched from the attribute to the end of the function body) and searched for
  `expect(`: **0 hits in all eight**. `handle_remote_update`, the largest of
  the eight at 86 lines, was checked the same way as the seven one-liners.
* `cargo clippy --all-features --all-targets -- -D warnings` is clean after the
  removal. Note that it was equally clean before: `clippy::expect_used` is a
  restriction lint (allow by default) and `src/lib.rs` already carries
  `#![allow(clippy::expect_used)]`, so the eight item-level attributes were
  no-ops on top of a no-op. Removing them cannot change a build, and no test
  could have gone red. That is a property of the item, not a gap in the work.

The remaining `expect_used` allows under `src/plugins/` are module-level ones
on test modules that do call `expect()`, plus one on `mousepad.rs`'s
single-character branch that decorates an `expect()` call itself. None is
stale; none was in the brief's list.

### device ids: ASCII only

Test: `protocol::crypto::tests::test_validate_device_id_rejects_non_ascii_letters`
(a 32-character id containing `é`).

```
$ cargo test --lib protocol::crypto::tests::test_validate_device_id
test protocol::crypto::tests::test_validate_device_id_rejects_non_ascii_letters ... FAILED
thread '...' panicked at src/protocol/crypto.rs:1245:9:
test result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 1318 filtered out
```

After the fix: `test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 1281 filtered out`.

Mutation — the charset check back to `is_alphanumeric`:

```
test protocol::crypto::tests::test_validate_device_id_rejects_non_ascii_letters ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1322 filtered out
```

### plugins-c7 — registry hook panics

Tests: `test_panicking_on_connected_does_not_stop_the_fan_out`,
`test_panicking_on_disconnected_does_not_stop_the_fan_out` and
`test_panicking_handle_packet_does_not_stop_the_fan_out`.

```
$ cargo test --lib plugins::registry
thread 'plugins::registry::tests::test_panicking_on_disconnected_does_not_stop_the_fan_out' (51758) panicked at src/plugins/registry.rs:388:39:
thread 'plugins::registry::tests::test_panicking_on_connected_does_not_stop_the_fan_out' (51757) panicked at src/plugins/registry.rs:381:36:
thread 'plugins::registry::tests::test_panicking_handle_packet_does_not_stop_the_fan_out' (51756) panicked at src/plugins/registry.rs:374:39:
test result: FAILED. 12 passed; 3 failed; 0 ignored; 0 measured; 1311 filtered out
```

The panic escaped the fan-out and killed the test — which is the bug.

After the fix: `test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 1314 filtered out`.

Three mutations, one per hook, each breaking only its own test:

```
# notify_connected loses the catch
test plugins::registry::tests::test_panicking_on_connected_does_not_stop_the_fan_out ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1328 filtered out

# notify_disconnected loses the catch
thread 'plugins::registry::tests::test_panicking_on_disconnected_does_not_stop_the_fan_out' (55250) panicked at src/plugins/registry.rs:452:39:
this plugin's disconnect hook is broken
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1328 filtered out

# handle_packet loses the catch
test plugins::registry::tests::test_panicking_handle_packet_does_not_stop_the_fan_out ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1328 filtered out
```

### The log assertions, and why they carry positive controls

Eight of the thirteen items are proved by asserting on a log line, which needs
a subscriber. `src/utils/log_capture.rs` installs a thread-scoped
`tracing` subscriber for the duration of a closure (`capture_logs`, and
`capture_logs_async` for the async paths) and returns the formatted lines; a
helper checks a line for its `event="…"` marker.

That mechanism has a hole: a "must stay silent" assertion passes on an EMPTY
capture, so a broken capture would make those tests pass vacuously. Three
tests assert a negative ("this event must not appear") and each now also
asserts that the capture was live — the contacts test uses the packet's own
`contacts_uids_received` line, the MPRIS and portal tests emit a test-only
marker. Without that, the three negative assertions would have been worth
nothing.

The helper itself is tested (`src/utils/log_capture.rs`): it records the event
name and the message, it records DEBUG lines (two of the items are
debug-level on purpose, and a capture that dropped them would make those
tests vacuous too), it records nothing when nothing is logged, and its async
twin records too.

### The whole suite

```
$ NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1 cargo test --all-features --no-fail-fast
```

1561 passed, 1 failed, 4 ignored. The one failure is `tests/clipboard_x11.rs`,
which the brief names as a sandbox failure (no X display):

```
     Running tests/clipboard_x11.rs (.../deps/clipboard_x11-ee59725d21501998)

running 1 test
test x11_backend_roundtrips_with_independent_xclip ... FAILED

---- x11_backend_roundtrips_with_independent_xclip stdout ----

thread 'x11_backend_roundtrips_with_independent_xclip' (86903) panicked at tests/clipboard_x11.rs:129:10:
backend set must succeed: Internal("xclip exited with exit status: 1")

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.07s

error: 1 target failed:
    `--test clipboard_x11`
```

`tests/cli_integration.rs` passes with the proxy bypass the brief names
(`NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1`); without it the
same binary fails with `CONNECT proxy failed: proxy server responded 403/403`,
which is the sandbox's proxy, not the code. The netns tests skip without root.
Nothing else fails.

```
$ cargo clippy --all-features --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 12.02s
CLIPPY_EXIT=0

$ cargo fmt --check
FMT_EXIT=0
```

## Critique — blunt

**The brief mixes two contradictory policies for one class of defect, and
never says why.** Findings plugins-1, plugins-3, plugins-4 and plugins-10 say:
a peer value that does not fit → `handle_packet` returns `Err`, the router logs
`plugin_error`. Findings plugins-11, plugins-12, plugins-13, plugins-14,
plugins-15 and plugins-g3 say: a value that does not fit → keep the default and
log a warning. Both are about "the peer sent something we cannot use", both
were filed as LOW, and the brief is silent on which is intended. The result is
that a peer which gets one field wrong can now *suppress* an entire report in
one plugin (connectivity, digitizer, sftp) while in the sibling plugins the
same mistake costs one field. If the policy is "the daemon must not act on a
value it could not read", then warn-and-default is the policy and four of the
findings are wrong. If the policy is "a malformed body is not a body", then
eight of them are wrong. Pick one and apply it to all thirteen; right now the
codebase answers the same question two ways depending on which file the
question was asked in.

**plugins-10's blast radius is much wider than its finding.** `handle_packet`
walks every subscription in `signalStrengths` and writes each into the report
map. The new check returns `Err` from inside that loop, so one out-of-range
`signalStrength` on ONE subscription discards the report for ALL of that
device's subscriptions, and the router logs a plugin error. Before the change
the report was stored, with one wrapped value in it. The finding was about one
field's truncation; the fix's effect is to drop the whole packet. A per-field
skip with a warning keeps the finding's blast radius at one field.

**plugins-1's severity is understated, and its error choice is off.** The
truncated port is not a rounding error: 70000 → 4464 is a port the phone may
genuinely be running sshfs on, so the daemon would hand the phone's SSH
*password* to a different service on the phone. That is the real finding and
the brief never says it. What the brief does say — "propagate with message
`sftp port out of range: {value}`" — lands in `Error::InvalidPacket`, whose
Display is "Invalid packet format: ...". The packet's format is fine; one
field's value is out of range. `InvalidPacket` is the closest existing
variant, so it is defensible, but the log line tells the operator the packet
was malformed when it was merely out of range.

**plugins-3/4 fix half the digitizer's truncation and leave the other half
three lines away.** `resolutionX` and `resolutionY` are still `as i32` in the
same function the fix touches. A reviewer reading `peer_i32` two lines above
`resolution_x ... as i32` will ask why one is checked and the other two are
not, and the honest answer is "a different audit item" — which is a reason to
put a comment there, not a reason to leave it looking like an oversight. Note
also that the digitizer's `x`/`y` path is only reachable when a `/dev/uinput`
session exists, so on a machine without uinput the new coordinate check is
unreachable end to end; the unit test covers `build_digitizer_events`
directly, which is the right level, but the `Err` path through `handle_packet`
is only exercised by the dimension test.

**plugins-9's severity is mis-stated: the `size` is not network-controlled.**
The keymap fd and its size come from the EI `DeviceAdded` event, which the
*local* compositor sends over the local EI socket. "A peer could ask for a
gigabyte" is not this threat model; a buggy compositor could. The fix is still
right — allocate from the fd, not from a claim — but the framing sends a
reader hunting for a remote DoS that does not exist and makes the change look
more urgent than it is. The check is also one-sided: `size == 0` with a
non-empty fd is accepted and produces an empty keymap, which then fails
later in the xkb parser with a different message.

**plugins-11's message does not describe what the code does.** The brief says
"the default stays 0" and the log says "treating it as 0"; the code's default
is the EMPTY STRING. Empty sorts below every numeric timestamp, so it behaves
like a very old timestamp rather than like 0 — and it is not equal to "0", so
a phone that starts sending "0" looks like a changed contact and triggers a
re-fetch of that vCard. The message is wrong about the value. The brief said
to copy the string exactly, so it was copied; the finding should have said
"the default stays empty".

**plugins-12 is incomplete against its own wording, and it changes a public
type.** "Reports whether a present value did not fit" is only true for a
present *numeric* value that overflows u32. A present `numberOfFiles` of
`"3"` (a string) still reads as 0 and is not flagged, because presence is
detected through `as_u64()`, which returns `None` for a non-number — the very
"present but unusable" conflation the other findings in this brief are about.
And the flag was added to `BatchTotals`, a public struct with public fields,
which breaks any downstream constructor, and the flag is now stored per device
in the registry even though it describes a one-shot parse event. A wrapper
struct would have kept the data type pure and left the public API alone.

**plugins-14 leaves the daemon permanently warning.** Only the two *readers*
were changed. The writers (`on_disconnected`, `handle_packet`) still use
`if let Ok(...)` and silently skip on a poisoned lock, so the state stays
poisoned forever and every subsequent read warns. The daemon ends up warning
on every API read and never recovering. Reading a poisoned lock as "empty" is
defensible; reading it as "empty" *and warning on every call forever* needs a
recovery path (clear the map) rather than a log line.

**plugins-15's list is incomplete and its key vocabulary is muddled.**
`meta_track_id` — the `mpris:trackid` conversion, which is the one property
every spec-conformant player gets "wrong" on the first try — is not among the
brief's six sites and still fails silently. And the `key` field mixes two
namespaces: D-Bus property names ("Metadata", "Identity") for the fetches,
metadata keys ("xesam:title") for the conversions. Both are "properties" in
MPRIS's own documentation but not in the same namespace, so a journald filter
on `key` mixes two unrelated things.

**plugins-g3's warning fires on a portal-version difference, not a bug.**
`activation_id` is absent from the `Activated` signal on some portal versions
and from some compositor implementations that never set it. Warning on every
activation of such a session produces a permanent warning stream that says
nothing is wrong. The brief's wording ("carried no usable activation_id") also
does not match the code in one respect: 0 is a *meaningful* activation id (the
first activation), so "no usable id" and "id 0" are indistinguishable to
everything downstream. The log says which; no code can act on it.

**plugins-c6 changed nothing, and the decision that actually governs was left
in place.** `clippy::expect_used` is a restriction lint — allow by default.
The crate already has `#![allow(clippy::expect_used)]` at the top of
`src/lib.rs`, so the eight item-level attributes were no-ops on top of a no-op.
Removing them cannot change any build; there was no test that could have gone
red and there is none now. The crate-level allow — the decision that actually
governs, and the one that would let an `expect()` into production code — was
left untouched. If the audit's point is "expect() should be deliberate", the
eight removals are window-dressing and the crate-level allow is the finding.

**The device-id fix leaves the length check counting bytes.**
`validate_device_id` still uses `id.len()`, which is bytes, while the error
message and the doc comment say "characters". After the alphabet fix a
non-ASCII id is rejected anyway, so the mismatch is harmless — but the
message lies about what it measured, and a 38-character id of non-ASCII
letters is now rejected for the alphabet and not for the length, which is the
right outcome reached by the wrong route.

**plugins-c7's containment makes cleanup failures quieter, not louder.**
Catching a panic in `on_disconnected` keeps the connection loop alive, which
is the point. But a plugin that panics *during cleanup* has, by definition, not
finished cleaning up: the sftp plugin's unmount did not happen, the
notification history was not dropped, the screensaver slot is still held.
Before the change the panic unwound into the connection task, where it was at
least conspicuous; now the registry logs one line, moves on to the next
plugin, and the leaked state is permanent. Containment and
cleanup-correctness are different problems and this change only addresses the
first. A plugin whose disconnect hook panics needs its state torn down by
something other than "the next plugin carries on".

**The tests assert on log text, which is the least stable thing to assert
on.** Every log-assertion test here matches on `event="…"`, and two of them
(contacts and portal) also match the full message string. The event names are
the stable part and are what a journald operator filters on; the messages are
prose and will be edited by whoever writes the next sentence, at which point
those two tests break for no reason. Separately, the capture helper installs a
thread-local subscriber, so a plugin that logs from a spawned task would not
be captured at all — which is why the negative assertions carry positive
controls, but it also means these tests can only ever see same-thread logs.

**The event vocabulary grew by eight names with nothing documenting them.**
`contacts_timestamp_invalid`, `share_batch_totals_invalid`,
`notification_payload_info_invalid`, `remotecommands_lock_poisoned`,
`mpris_property_unreadable`, `portal_activation_id_invalid`,
`portal_barrier_id_invalid`, `plugin_hook_panicked`. The brief forbids editing
`docs/`, so the vocabulary documentation could not be updated — but an
operator filtering on `EVENT=` now has eight new names that appear nowhere in
the repository's own documentation. The brief created that gap and did not
close it.

**What I tried to break and could not.** The sftp port boundary: 65535 is
kept and 65536 is refused, and there is no value that both fits and does not —
the check is `u16::try_from`, not a comparison that can be off by one. The
keymap size boundary: a size that exactly matches the fd's length is accepted
and the read proceeds; only a claim *beyond* the fd is refused, so the check
cannot catch a legitimate keymap. The digitizer's coordinate check: the range
test runs before the clamp, so a value that does not fit is refused rather than
wrapped — but note that a value that *does* fit and is negative (`i32::MIN`)
is still clamped to 0, which is the pre-existing, correct behaviour for a
coordinate below the screen.
