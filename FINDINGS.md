# FINDINGS

## What changed

Tests and wire fixtures for the cells that had none. No production code
changed; the only edits outside test modules are the fixture files and
their provenance entries.

- `tests/plugin_switches_api.rs` (router, beside
  `the_history_route_sends_the_phone_a_conversation_request`):
  `locking_sends_the_device_a_lock_request` (lock and unlock),
  `the_pointer_route_sends_what_the_mouse_does` (reads
  `remotecontrol/pointer_motion.json`, numbers compared as f64),
  `a_send_route_tells_what_the_device_does_not_take` (400
  `CAPABILITY_NOT_SUPPORTED`, peer gets nothing).
- `src/api/handlers/computer.rs` (unit test; the ringer seam is
  `pub(crate)`, so the router test file cannot see it):
  `the_found_route_ends_the_ring`.
- `src/plugins/digitizer.rs`: `a_session_ends_with_the_connection`.
- `src/plugins/presenter.rs`: `what_is_left_of_a_move_ends_with_the_connection`.
- `src/protocol/connection/tests.rs` (beside the capability gating tests):
  `a_device_that_comes_back_with_less_is_sent_less`.
- `src/plugins/virtualmonitor/tests.rs`:
  `the_about_it_hears_and_the_about_it_sends_have_the_same_keys`,
  `the_request_it_hears_and_the_request_it_sends_have_the_same_keys`,
  `a_failed_it_hears_stops_nothing_that_runs`. The `Fake` desktop gained a
  `screens` field so one test can be a desktop with a single 1920x1080
  screen; `fake()` keeps the two screens it had.
- `src/plugins/mmtelephony.rs`: `the_calls_it_tells_of_are_the_upstream_ones`.
- `src/plugins/shareinputdevicesremote.rs`:
  `the_request_it_hears_enters_at_the_opposite_edge`,
  `the_release_it_sends_has_the_upstream_keys`.
- `src/protocol/pairing/tests.rs`:
  `the_pair_packets_it_builds_have_the_upstream_keys` — **left failing
  under `#[ignore = "..."]`**, see below.
- `src/device/lifecycle.rs` (beside
  `test_reconnect_empty_capabilities_do_not_clobber_known_ones`):
  `a_known_device_announced_with_no_capabilities_keeps_the_ones_it_had`.
- `src/protocol/discovery.rs` (beside the Announcer broadcast tests):
  `the_identity_sent_again_after_message_too_long_has_the_same_keys`.
- `src/protocol/connection/outbound.rs`:
  `test_reverse_fallback_sends_valid_udp_shaped_identity` now also asserts
  the datagram's type and that every key of the body of
  `identity/basic.json` is in it.
- Twelve fixtures under `tests/fixtures/upstream-wire/`
  (`remotecontrol/pointer_motion.json`, `virtualmonitor/{about,request,failed}.json`,
  `mmtelephony/{ringing,over}.json`,
  `shareinputdevicesremote/{request,release}.json`,
  `pairing/{request,accept,reject}.json`,
  `identity/no_capabilities.json`), each with a `provenance.yaml` entry
  (`kind: upstream-derived`, pin `f5ed3ed843032f61c25d7c1b589cff97ffc2edaa`,
  `extraction_date: "2026-12-13"`, source file and lines, one-sentence
  note, `used_by` naming the test).

## How it was verified

Gates:

    $ cargo fmt
    (no output)
    $ cargo clippy --offline --all-features --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1m 40s
    $ cargo test --offline --all-features --no-fail-fast
    ...
    test result: FAILED. 2233 passed; 6 failed; 4 ignored; 0 measured; 0 filtered out; finished in 39.96s   (src/lib.rs)
    ...
    test result: FAILED. 24 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.64s   (tests/plugin_switches_api.rs)
    ...
    test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s   (tests/functional_coverage_lint.rs)
    <every other target: ok>

The seven failures are all pre-existing environment failures, none of them
in code this work touches: `utils::x11::…`, `utils::overlay::…`,
`plugins::desktop_input::tests::every_character_gets_a_key_on_x11` and
`plugins::desktop_session::tests::a_program_that_locks_is_found` need an
X11 session and desktop programs this sandbox has no display for, and
`cli::commands::…test_pair_wait_ends_on_time…`,
`cli::commands::browser::…the_daemons_devices…` and
`the_command_line_is_told_that_share_is_off` fail because the sandbox's
HTTP proxy answers `403` to the test client's loopback requests ("CONNECT
proxy failed: proxy server responded 403"). Confirmed pre-existing: with
the whole work stashed (`git stash push -u`), the same six lib tests fail
the same way on the clean tree:

    $ git stash push -u -m findcheck
    $ cargo test --offline --all-features --lib -- a_program_that_locks_is_found … a_window_is_over_the_screen_where_it_has_pixels
    test result: FAILED. 0 passed; 6 failed; 0 ignored; 0 measured; 2224 filtered out; finished in 1.00s

Break checks — each test first run green, then the thing it names broken
in one line of the source, the failure observed, the line restored, the
test confirmed green again:

| test | one line broken | failure message |
| --- | --- | --- |
| `locking_sends_the_device_a_lock_request` | `src/api/handlers/plugins/lock.rs`: `"lock" => true` / `"unlock" => false` swapped | `assertion left == right failed: lock: Object {"setLocked": Bool(false)}` — `left: {"setLocked": Bool(false)}` / `right: {"setLocked": Bool(true)}` |
| `the_pointer_route_sends_what_the_mouse_does` | `src/api/handlers/plugins/remotecontrol.rs`: `move_relative(*dx, *dy)` → `move_relative(*dy, *dx)` | `Object {"dx": Number(-4.0), "dy": Number(3.0)} is not Object {"dx": Number(3.0), "dy": Number(-4.0)}` |
| `a_send_route_tells_what_the_device_does_not_take` | `src/protocol/connection/mod.rs`: the capability-gate `if` made `false && …` | `assertion left == right failed` — status `200 OK` vs `400 BAD_REQUEST` (the gate off lets the lock through) |
| `the_found_route_ends_the_ring` | `src/api/handlers/computer.rs`: `state.plugins.findthisdevice.stop()` → `let _ = …ringing_for();` | `assertion left == right failed` — `left: Some("device1")` / `right: None` |
| `what_is_left_of_a_move_ends_with_the_connection` | `src/plugins/presenter.rs`: `on_disconnected` no longer calls `self.stop(device_id)` | `assertion left == right failed` — `right: (0.0, 0.0)` with the leftover `(0.4, 0.4)` on the left |
| `a_device_that_comes_back_with_less_is_sent_less` | `src/protocol/connection/mod.rs`: `record_peer_capabilities` keeps the first list (`entry().or_insert_with`) | `a type the peer no longer takes must be refused: ()` |
| `the_about_it_hears_and_the_about_it_sends_have_the_same_keys` (heard half) | `src/plugins/virtualmonitor.rs`: `peer.shows = shows.unwrap_or(…)` → `peer.shows = false` | status assert at `tests.rs:383` (not the capable-peer fields) |
| `the_about_it_hears_and_the_about_it_sends_have_the_same_keys` (sent half) | `src/plugins/virtualmonitor.rs`: `about()` body key `supports_virt_mon` → `supports_virt` | `left: {"resolutions", "supports_rdp", "supports_virt"}` / `right: {"resolutions", "supports_rdp", "supports_virt_mon"}` |
| `the_request_it_hears_and_the_request_it_sends_have_the_same_keys` (heard half) | `src/plugins/virtualmonitor.rs`: `with_port(address, port)` → `with_port(address, port + 1)` | `left: "rdp://user:secret@127.0.0.1:47011"` / `right: "rdp://user:secret@127.0.0.1:47010"` |
| `the_request_it_hears_and_the_request_it_sends_have_the_same_keys` (sent half) | `src/plugins/virtualmonitor.rs`: `request()` body key `password` → `pass` | `left: {"pass", "port", "protocol", "username"}` / `right: {"password", "port", "protocol", "username"}` |
| `a_failed_it_hears_stops_nothing_that_runs` | `src/plugins/virtualmonitor.rs`: `hears_about` takes the peer with `get_mut(…).expect("known")` | panics at `virtualmonitor.rs:352` for a device that has said nothing yet |
| `the_calls_it_tells_of_are_the_upstream_ones` | `src/plugins/mmtelephony.rs`: `body["isCancel"] = true` → `false` | `assertion left == right failed: over.json` — `isCancel: Bool(false)` vs `Bool(true)` |
| `the_request_it_hears_enters_at_the_opposite_edge` | `src/plugins/shareinputdevicesremote.rs`: `opposite(2)` → `Left` instead of `Right` | `left: (0, 600)` / `right: (1999, 1600)` |
| `the_release_it_sends_has_the_upstream_keys` | `src/plugins/shareinputdevicesremote.rs`: `release()` key `releaseDeltax` → `releaseDeltaX` | `left: {"releaseDeltaX", "releaseDeltay"}` / `right: {"releaseDeltax", "releaseDeltay"}` |
| `a_known_device_announced_with_no_capabilities_keeps_the_ones_it_had` | `src/device/types.rs`: `apply_capability_update` guard → `if true` | `assertion left == right failed` — `left: []` / `right: ["kdeconnect.notification"]` |
| `the_identity_sent_again_after_message_too_long_has_the_same_keys` | `src/protocol/discovery.rs`: `stripped.incoming_capabilities.clear()` → `truncate(1)` | fails the "both lists empty" assert at `discovery.rs:1072` |
| `test_reverse_fallback_sends_valid_udp_shaped_identity` (extended) | `src/protocol/udp_unicast.rs`: `to_packet()` → `to_tcp_packet()` | fails the "must carry tcpPort" key assert at `outbound.rs:639` |
| `the_pair_packets_it_builds_have_the_upstream_keys` | not applicable — the test is already red, see below | (its own failure message is recorded below) |
| `a_session_ends_with_the_connection` | `src/plugins/digitizer.rs`: `on_disconnected` no longer calls `end_session` | **the test stayed green** — see below |

### Two tests that do not count as verified

**`a_session_ends_with_the_connection` (digitizer) stays green when
`on_disconnected` is emptied.** The behavior it names cannot be set up
here: a session only enters `sessions` when `builder.build()` returns a
real `evdev` uinput device, and there is no seam that yields one without
opening `/dev/uinput` (which this task forbids and this machine does not
have). The neighbouring seam — `plugin.builder = || Err(…)` — only models
the refused tablet, so the map is empty before `on_disconnected` and the
assertion cannot tell whether the disconnect hook runs. The test is left
in place as a smoke test of the sequence; it must not be cited as
evidence that sessions end with the connection.

**`the_pair_packets_it_builds_have_the_upstream_keys` is left failing
under `#[ignore = "the acceptance and the rejection this program builds
carry a timestamp the upstream wire has none of"]`.** Its own run:

    $ cargo test --offline --all-features --lib -- --ignored the_pair_packets_it_builds
    thread 'protocol::pairing::tests::the_pair_packets_it_builds_have_the_upstream_keys' panicked at src/protocol/pairing/tests.rs:3275:
    assertion `left == right` failed: accept.json
      left: {"pair", "timestamp"}
     right: {"pair"}

The request half passes (`{pair, timestamp}` both sides, timestamp in
seconds within a minute of now). The acceptance and the rejection this
program builds (`Packet::pair_response`) carry `timestamp`; the pinned
upstream wire (`core/backends/pairinghandler.cpp:132,148`) has only
`pair`. The repo's own `test_pair_response_includes_timestamp` asserts
the opposite of the fixture, so this is a real divergence the brief
wanted surfaced, not a test bug: either the pin is wrong or the program
is. Nothing in the code was changed to make it green.

## Critique — blunt

The brief's item 5 is not writable as specified. "Begin a session as the
neighbouring tests do" points at a seam (`DigitizerPlugin::builder`) that
can only return an error; the neighbouring tests never start a session
either, they only cover the refused tablet and the pure event mapping.
Making a `DigitizerSession` requires a `VirtualDevice`, and `evdev` has
no constructor that does not open `/dev/uinput`. So the requested test
either vacuously passes (what is in the tree now) or is written against a
uinput mock the plugin does not have. The brief should have named a
device-builder trait as the seam — the same way `DesktopInput::recording`
and `RingBackend` exist for the plugins around it. As written, the task
asks for a test that cannot fail.

Item 15 is a trap that only half works. The fixtures say upstream's
acceptance and rejection are `{"pair": true}` / `{"pair": false}`, and
this program deliberately adds `timestamp` to both — with its own tests
pinning that choice ("protocol v8 pair packets carry a timestamp … that
includes the response"). One of the two is wrong. The brief's answer —
write the test, then ignore it — buries the decision instead of making
it. A wire-shape ledger that can only grow `#[ignore]` rows when the
program diverges will end up full of them.

Items 10 and 14 quietly accept type drift the fixtures expose: upstream
sends `port` as a number and `releaseDeltax` as a float, this program
sends `"47010"` and `-5`. "The same set of keys" papers over that; a peer
that does `getInt("port")` the strict way will not read ours. If the
numbers are meant to match, the test must say so and fail today.

`identity/no_capabilities.json` is "the body of `identity/basic.json`"
— including its `deviceId: "test_device_id_a"`, which this program's own
`Identity::from_packet` rejects ("device_id must be 32-38 characters").
So the fixture cannot announce itself through the real receive path; the
lifecycle test has to deserialize the body straight into `Identity` to
even reach the code under test. A fixture that the program's own parser
refuses is a poor oracle.

Item 11 ("returns Ok and does not panic while nothing runs") can only
fail by panicking. Anything short of a crash — a wrongly recorded
failure, a stopped session that was never started — passes. The break
check needed a deliberately panicking `get_mut` to turn it red.

Finally, item 4 is pushed into `src/api/handlers/` only because
`RingBackend` and `with_backend` are `pub(crate)`/`#[cfg(test)]`. The
brief noticed the possibility but not the cost: the route's behavior is
then checked against a hand-swapped `AppState` (`Arc::get_mut`) rather
than through the same `create_test_app` path every other router test
uses, so it will not notice a regression in how the daemon wires
`findthisdevice` into `AppState`.
