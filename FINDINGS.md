## FINDINGS — a plugin that is off sends nothing to that device (fix-up on `feat-plugin-switches`)

Branch `fix-plugin-switch-senders`, eighteen commits on `14565ef` (the head
of `feat-plugin-switches`), head before this file `eb421c2`. 39 files,
+1820 / −98. 23 new tests; none deleted, none ignored.

The rule the branch now keeps: **a sender names its plugin, and the named
plugin's switch decides.** The type gate is left for callers that name no
plugin.

**Five things to read before merging** (each is argued in the critique):

1. The brief's sendnotifications test does not go red under the brief's
   own mutation 4. I added the test that does.
2. The 409 on the action route is reachable only in a race; the test can
   be written only by feeding the plugin behind the switch's back.
3. Decision 5's rule matches 29 handlers; six of them cannot answer the
   409, and a seventh answered 500 until its mapping was changed.
4. The sender table missed a pusher (fixed) and leaves three senders on
   the type gate (not fixed, with reasons).
5. Decision 4 opens a corner that was closed: an unpair of a never-paired
   device keeps its overrides.

## What changed

| Commit | What it does |
|---|---|
| `990e59e` | `ConnectionManager::send_packet_from(plugin, ..)`. Same path as `send_packet` (link, capability gate, serialize, write); the plugin gate is one private `plugin_gate` behind a `SendGate { ByType, ByPlugin(&'a str) }`. `ByPlugin` refuses with `PluginDisabled { plugin }` when the named plugin is off for the device, at debug under `send_refused_plugin_disabled`; identity and pair exempt. `send_packet` keeps its signature and behaviour. |
| `ebc67ac` | `ConnectionManager::connected_device_ids_with(plugin)`: the connected IDs minus the devices the plugin is off for. Test seam `test_support::link_from`: one more live link out of an existing manager. (The brief hoped a test could feed `connected_device_ids` without TLS; no seam does — `mark_fake_connected_for_test` feeds `capable_consumer_ids` and `is_connected` — so the test stands up two real links.) |
| `08499c3` | sendnotifications: `PLUGIN_NAME`; `monitor_notifications`'s loop is `send_to_devices(cm, pairing, packet)` — targets from `connected_device_ids_with`, sent with `send_packet_from`. |
| `a3b3b46` | clipboard watcher: `PLUGIN_NAME`; targets filtered, named send. |
| `1636e1a` | mpris watcher: `PLUGIN_NAME`; targets filtered, named send. |
| `ae6aadf` | systemvolume `push_local_state`: `PLUGIN_NAME`; targets filtered, named send (deltas and the full list). |
| `8358b5f` | systemvolume `sync_peers` — the file's second pusher, not in the brief's table — same change. |
| `99994ec` | notification: `PLUGIN_NAME`; `deliver_dismiss` asks the plugin's switch first (no log when off) and sends in its name. |
| `62d9869` | shareinputdevices wire relay sends `mousepad.request` in its own name. |
| `e225936` | API `activate_notification_action` sends in the notification plugin's name: 409 `PLUGIN_DISABLED` where the packet used to go out. |
| `b6ec7d3` | Test only: the dismissal test's type index mirrors the daemon's (it had listed `sendnotifications` as a sender of the dismissal's type; the daemon does not). |
| `77788ae` | `PairingHandler`: `plugin_switches: OnceLock<Arc<PluginSwitches>>`, `set_plugin_switches` (wired in `AppState::new_inner`); `unpair` drops the device's overrides inside `if removed`, after `save_to_disk`; a failed save is `plugin_settings_save_failed` at warn. |
| `f7d4bc4` | `services::plugin_switch::forget_device_switches` and the unpair handler's call to it are deleted: one place. |
| `f75488d` | `send_file_to_device` lets the send's error through instead of wrapping it in a 500 (409 for an off plugin). `tests/plugin_switches_api.rs` gets the table of every send route and a test that drives all of them. |
| `48f455a` | The 23 send routes document `(status = 409, description = "The plugin is turned off for this device", body = ApiError)`; a test checks the spec against the same table. |
| `f8a9e2d` | `docs/parity-checklist.md`: the two rows read **CONFORMANT\*** (kde-only), carry the kde lines the brief gives, and the enable/disable row describes the send side as it now is. |
| `f8fd9d1` | The five `TODO-COPY`s; README exit-code line and the `[plugins]` sentence. |
| `eb421c2` | Two code comments that the moved fan-out had made stale. |

### Where each decision landed

1. `send_packet_from` — `src/protocol/connection/mod.rs`, `plugin_gate`,
   `log_refusal`, `send_gated`.
2. `connected_device_ids_with` — same file.
3. Senders that name themselves — the seven sites in the brief's table, plus
   `systemvolume::sync_peers` (see critique 4).
4. Unpair forgets on every path — `src/protocol/pairing/mod.rs`
   (`unpair`, `forget_plugin_switches`, `set_plugin_switches`),
   `src/app.rs`.
5. 409 in the contract — 23 handlers, listed below.
6. Parity rows — `docs/parity-checklist.md:119-120`, revision note.
7. Copy — `src/cli/mod.rs`, `src/cli/commands.rs`, `README.md`.
8. This file replaces the old `FINDINGS.md` in the last commit.

### The 23 new tests

| File | Tests |
|---|---|
| `src/protocol/connection/tests.rs` | 6: `send_packet_from` refuses on the named plugin / is judged by it / still exempt of identity and pair / checks the peer first; `send_packet` still refuses by type; `connected_device_ids_with` leaves out off devices |
| `src/plugins/sendnotifications.rs` | 3: the claim's scenario; only the phones the plugin is on for; an unpaired device is never sent to |
| `src/plugins/clipboard/mod.rs` | 1: the watcher reaches only the devices the plugin is on for |
| `src/plugins/mpris/mod.rs` | 1: same, for the player watcher |
| `src/plugins/systemvolume/mod.rs` | 2: same, for the sink push and for the connect-time sync |
| `src/plugins/notification/desktop_close.rs` | 1: a dismissal is not delivered while the plugin is off |
| `src/plugins/shareinputdevices/mod.rs` | 1: the wire relay is judged by its own switch |
| `src/protocol/pairing/tests.rs` | 2: unpair forgets; it succeeds though the save fails |
| `src/api/handlers/device_tests.rs` | 1: `delete_device` forgets |
| `src/cli/mod.rs` | 1: the plugin subcommands' help |
| `tests/cli_integration.rs` | 1: a reply with an incomplete row is an error |
| `tests/plugin_switches_api.rs` | 3: the action route's 409; every send route's 409; the spec's 409 on each |

One existing test changed, by gaining an assertion
(`test_plugins_reply_without_a_plugin_list_is_an_error` now checks the
message).

### The 23 operations that document the 409

All POST. `{id}` is `{device_id}`.

| Path | Handler |
|---|---|
| `/api/v1/ping` | `send_ping` |
| `/api/v1/devices/{id}/battery/request` | `request_device_battery` |
| `/api/v1/devices/{id}/sms/request` | `request_sms_threads` |
| `/api/v1/devices/{id}/sms/send` | `send_sms` |
| `/api/v1/devices/{id}/clipboard/request` | `request_clipboard` |
| `/api/v1/devices/{id}/mpris/request` | `request_mpris` |
| `/api/v1/devices/{id}/mpris/{player}/action` | `mpris_action` |
| `/api/v1/devices/{id}/telephony/mute` | `mute_device_call` |
| `/api/v1/devices/{id}/lock` | `lock_device` |
| `/api/v1/devices/{id}/findmyphone` | `find_my_phone` |
| `/api/v1/devices/{id}/contacts/sync` | `sync_contacts` |
| `/api/v1/devices/{id}/volume` | `set_volume` |
| `/api/v1/devices/{id}/remotecommands/{key}/trigger` | `trigger_remotecommand` |
| `/api/v1/devices/{id}/remotekeyboard/keypress` | `send_remotekeyboard_keypress` |
| `/api/v1/devices/{id}/remotecontrol/pointer` | `send_remotecontrol_pointer` |
| `/api/v1/devices/{id}/sftp/request` | `request_sftp` |
| `/api/v1/devices/{id}/share/send` | `send_file_to_device` |
| `/api/v1/devices/{id}/share/text` | `send_text_to_device` |
| `/api/v1/devices/{id}/share/url` | `send_url_to_device` |
| `/api/v1/devices/{id}/notification` | `send_notification` |
| `/api/v1/devices/{id}/notification/{nid}/reply` | `reply_notification` |
| `/api/v1/devices/{id}/notification/{nid}/action` | `activate_notification_action` |
| `/api/v1/devices/{id}/notification/{nid}/dismiss` | `dismiss_notification` |

Found by reading every `send_packet` / `send_packet_from` site under
`src/api` and each handler's calls, not by the name-based script I tried
first (it linked every handler to `new()` and said 45). Six more handlers
reach a send and cannot answer this 409, so they do not document it:
`pair_device`, `unpair_device`, `delete_device` and `connect_device` send
pair packets, which the gate exempts; `set_clipboard` logs and counts a
failed fan-out target; `set_device_plugin_switch` logs at debug.

There is no OpenAPI snapshot or spec file to update: the spec is built
from the code (`ApiDoc::openapi()`), and the existing spec lints
(`tests/openapi_lint.rs`, `tests/route_table_lint.rs`) pass unchanged.

### Strings

`TODO-COPY`: none. The five the brief lists are replaced with its wording.
No customer-facing string was written. Two places needed care:

- **The by-plugin refusal's debug line** has an event name from the brief
  and no message. The type gate's sentence ("…a packet type sent only by
  plugins that are turned off…") would be false for it, so the line
  carries the `PluginDisabled` error's own text — "plugin 'x' is turned
  off for this device" — which already exists. If a "Refusing to send …"
  line is wanted, that is a string to supply.
- **The new warning** in `PairingHandler::unpair` reuses the message the
  deleted service function had, as the brief says.

Not written, and why:

- **CHANGELOG.** CONTRIBUTING asks for a line when user-visible behaviour
  changes, and some did (a file share refused with 409 instead of 500; a
  phone unpairing from its own side now drops its switches). The brief
  gives no wording. The `Unreleased` entry's claim — sendnotifications is
  off by default — becomes true with this branch and needed no edit.
- **README's unpair sentence** (critique 5).

Code comments, the parity row's revision sentence (which the brief asked
me to reword), commit messages and this file are the only prose I wrote.

## How it was verified

### Environment

- `cargo 1.97.1`, offline (`CARGO_NET_OFFLINE=true`). Every cargo command
  after the first build ran through a six-line wrapper in `.review/` (inside
  the clone, git-ignored) that puts the stable toolchain's own `bin` first
  on `PATH`, points `HOME` at a scratch directory there and unsets the
  sandbox's `HTTPS_PROXY`. I did not run the suite without it; the
  previous lane's report says that with the proxy set and `NO_PROXY`
  empty, 16 CLI integration tests send their loopback HTTP to the proxy
  and fail, and that two tests write into the real home.
- `CARGO_HOME` and `CARGO_TARGET_DIR` left as the sandbox set them. The
  first `cargo test --no-run --locked` built everything from scratch; the
  target directory stood at 15 GB after the baseline build.
- Nothing of the work was written outside the clone and that build
  directory. The one shell redirect I sent to `/tmp` before writing the
  wrapper (the first build's log) was moved into `.review/logs/`. One
  note about this sandbox's cargo setup went into the agent's own memory
  directory, which the harness provides; it is not part of the repo.
- No kde source on this machine (`~/repos/kdeconnect-kde` does not exist;
  `tests/interop/.kde/` holds only a manifest for tag `v26.04.3`). The web
  reader refused the one request I made (network error), so the kde line
  numbers in the parity rows are the brief's, unverified.

### Baseline — `14565ef`, before any change

```
$ cargo test --no-fail-fast
passed=1834 failed=1 ignored=4     (40 targets)
test x11_backend_roundtrips_with_independent_xclip ... FAILED
thread 'x11_backend_roundtrips_with_independent_xclip' (14504) panicked at tests/clipboard_x11.rs:56:29:
Xvfb exited without a display (wrote "")
error: 1 target failed:
    `--test clipboard_x11`
exit=101
```

Same numbers as the previous lane's gates on `adebd24`. The one failure is
the Xvfb test, which fails in this sandbox on `main` too.

### The claim's own scenario, failing BEFORE and passing AFTER

The claim: *sendnotifications is off by default — a paired, connected phone
is sent no desktop notification unless the plugin is turned on for it.*

The test drives the real fan-out on a real `AppState` with every plugin
loaded (so the switches' type index is the daemon's) and a paired phone on
a live TLS link:
`sendnotifications::send_targets_tests::a_paired_connected_phone_is_sent_no_desktop_notifications_by_default`.

BEFORE — `monitor_notifications`'s loop body extracted verbatim into
`send_to_devices` (a refactor with no behaviour change, so that the tests
could compile against what `14565ef` does; it is not a commit on the
branch):

```
$ cargo test --lib sendnotifications
test ...a_paired_connected_phone_is_sent_no_desktop_notifications_by_default ... FAILED
thread '...' panicked at src/plugins/sendnotifications.rs:678:9:
  left: Some("kdeconnect.notification")
 right: None
test ...only_the_paired_phones_the_plugin_is_on_for_are_sent_to ... FAILED
test result: FAILED. 15 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out
```

(`left` is what the phone received: with the default config, the packet
reached it.)

AFTER — targets from `connected_device_ids_with`, sent with
`send_packet_from`:

```
$ cargo test --lib sendnotifications
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

The same test then turns the plugin on for the phone and reads the packet
off the link.

### Red first, for the right reason

Each behaviour was a test before it was code. Where nothing existed the
first red is a compile error; that is followed by the assertion a stub
makes reachable, so the red never rests on a missing symbol alone.

| Behaviour | What the red run printed | Green |
|---|---|---|
| `send_packet_from` | `error[E0599]: no method named `send_packet_from` found` ×5. With a stub that ignores the plugin (the old behaviour): `expected PluginDisabled, got: Ok(())`; `the relay's own plugin is on for the device: PluginDisabled { device_id: "gate-peer-device-aaaaaaaaaaaaaaaa", plugin: "remotekeyboard" }` — `3 passed; 3 failed` | 6 |
| `connected_device_ids_with` | with a stub returning `connected_device_ids()`: `left: ["switch-off-peer-…", "switch-on-peer-…"] / right: ["switch-on-peer-…"]` | (same run) |
| sendnotifications targets | the claim's scenario above: `left: Some("kdeconnect.notification") / right: None` | 3 |
| clipboard watcher | `a switch the user set is not a failed send: […]` — `2 passed; 1 failed` | 1 |
| mpris watcher | `a switch the user set is not a failed send: […]` — `2 passed; 1 failed` | 1 |
| systemvolume `push_local_state` | `a switch the user set is not a failed send (systemvolume_send_list_failed): […]` — `0 passed; 1 failed` | 1 |
| systemvolume `sync_peers` | `a switch the user set is not a failed push: […]` — `0 passed; 1 failed` | 1 |
| desktop dismissal | `a switch the user set is not a failed send: […]` — `0 passed; 1 failed` | 1 |
| shareinputdevices relay | `the relay's own plugin is on for the consumer: the body reaches it` (5 s, nothing arrived) — `0 passed; 1 failed` | 1 |
| `DELETE /devices/{id}` forgets | `the removed device is back on the defaults` — `0 passed; 1 failed` | 1 |
| `PairingHandler::unpair` forgets | `error[E0599]: no method named `set_plugin_switches` found for struct `pairing::PairingHandler`` ×2 | 2 |
| action route 409 | `left: 200 / right: 409` — `7 passed; 1 failed` | 1 |
| every send route 409 | `POST /api/v1/devices/{device_id}/share/send: {"error":{"code":"INTERNAL_ERROR","message":"Internal error: Failed to send share request: plugin 'share' is turned off for this device"},…} / left: 500` | 1 |
| the spec's 409 | `POST /api/v1/ping: null / left: Null / right: "The plugin is turned off for this device"` | 1 |
| CLI copy | `left: Some("TODO-COPY") / right: Some("List the plugins and whether each is on for a device")`; `test_plugins_reply_without_a_plugin_list_is_an_error`, `test_plugins_reply_with_an_incomplete_row_is_an_error` FAILED — `0 passed; 2 failed` | 2 |

What the off device cost before each fix — the `WARN` line each of those
tests found in its capture when run against the pre-fix code:

```
WARN Failed to send clipboard packet device_id=clip-peer-aaaaaaaaaaaaaaaaaaaa error=plugin 'clipboard' is turned off for this device event="clipboard_send_failed"
WARN Failed to send MPRIS packet device_id=mpris-off-phone-aaaaaaaaaaaaaaaaa error=plugin 'mpris' is turned off for this device event="mpris_send_failed"
WARN Failed to tell the device about the desktop dismissal error=plugin 'notification' is turned off for this device device_id=0123456789abcdef0123456789abcdef event="notification_dismiss_send_failed"
```

In every one of these the packet already stayed off the wire — the type
gate saw to that, since each type has one owner. What the fix removes is
the failed-send warning for a switch the user set, and the attempt itself.

Two reds I had to earn:

- **The relay test passed before the fix.** I had built the switches and
  never handed them to the connection manager, so every plugin read as on.
  A test that is green before its fix proves nothing; with
  `cm.set_plugin_switches(..)` added it went red for the reason above.
- **A test I wrote for `dismiss_notification` stayed green.** I expected
  the API dismissal to have the action route's defect and wrote its test
  first; it passed on the unchanged code, because `sendnotifications`
  declares `kdeconnect.notification.request` *incoming* only, so the type
  has one owner and the by-type gate already answers 409. No fix was
  needed there and none was made; the route is one row of the 409 table.

### Mutation checks

21 mutations, one at a time, on `eb421c2`, the code head. A driver
(`.review/mutate.py`, not committed) applied each change, ran the suites
that should notice, restored the file from git and checked the tree was
clean again. **19 killed, 2 survived.** The brief's six are the first six
rows.

| # | Mutation | Tests that went red |
|---|---|---|
| M1 | **`send_packet_from` ignores the named plugin's switch** | `connection::test_send_packet_from_refuses_when_the_named_plugin_is_off` |
| M2 | **`send_packet_from` applies the type gate instead** | `connection::test_send_packet_from_is_judged_by_the_named_plugins_switch`, `shareinputdevices::test_the_wire_relay_is_judged_by_this_plugins_switch`, and M1's test |
| M3 | **`connected_device_ids_with` returns `connected_device_ids()` unfiltered** | `connection::test_connected_device_ids_with_leaves_out_devices_the_plugin_is_off_for`, the clipboard, mpris and both systemvolume fan-out tests, `sendnotifications::only_the_paired_phones_the_plugin_is_on_for_are_sent_to` |
| M4 | **sendnotifications loop back on `connected_device_ids()`** | `sendnotifications::only_the_paired_phones_the_plugin_is_on_for_are_sent_to` — **only** that one; see below |
| M5 | **`PairingHandler::unpair` stops forgetting** | `pairing::{test_unpair_forgets_the_device_plugin_switches, test_unpair_succeeds_though_the_switches_cannot_be_saved}`, `device_tests::{test_unpair_forgets_the_device_plugin_switches, test_delete_device_forgets_the_device_plugin_switches}` |
| M6 | **`activate_notification_action` back on `send_packet`** | `plugin_switches_api::{an_action_is_refused_while_the_notification_plugin_is_off, every_send_route_answers_409_while_the_plugin_is_off}` |
| M7 | clipboard watcher back on `connected_device_ids()` + `send_packet` | `clipboard::test_watcher_change_reaches_only_the_devices_the_plugin_is_on_for` |
| M8 | mpris watcher, same | `mpris::test_watcher_reaches_only_the_devices_the_plugin_is_on_for` |
| M9 | systemvolume `push_local_state`, same | `systemvolume::test_push_local_state_reaches_only_the_devices_the_plugin_is_on_for` |
| M10 | systemvolume `sync_peers`, same | `systemvolume::test_sync_peers_reaches_only_the_devices_the_plugin_is_on_for` |
| M11 | `deliver_dismiss` drops its switch check (named send kept) | `desktop_close::test_a_dismissal_is_not_delivered_while_the_plugin_is_off_for_the_phone` |
| M13 | shareinputdevices relay back on `send_packet` | `shareinputdevices::test_the_wire_relay_is_judged_by_this_plugins_switch` |
| M14 | `AppState` does not hand the switches to the pairing handler | both `device_tests::test_*_forgets_the_device_plugin_switches` |
| M15 | `share/send` wraps the send's error in a 500 again | `plugin_switches_api::every_send_route_answers_409_while_the_plugin_is_off` |
| M16 | one documented 409 removed from the spec | `plugin_switches_api::the_spec_documents_the_409_on_every_send_route` |
| M17 | the by-plugin gate stops exempting identity and pair | `connection::test_send_packet_from_exempts_identity_and_pair` |
| M18 | the plugin gate runs before the capability gate | `connection::test_send_packet_from_checks_the_peer_before_the_switch` |
| M19 | `send_packet` (by type) never refuses | `connection::{test_send_packet_refuses_a_type_whose_only_owner_is_off, test_send_packet_still_refuses_by_type_when_no_plugin_is_named}` |

**Survived:**

| # | Mutation | Why it survives |
|---|---|---|
| M4b | sendnotifications sends by type again, targets still filtered | The brief's mirror of M4. At a fan-out whose targets are filtered by the switch, the named send and the by-type send differ only if the switch flips between listing the targets and sending. No test can put the flip there without a seam; I added none. |
| M12 | the desktop dismissal sends by type, its switch check kept | Same shape. |

The same holds at the other filtered sites (clipboard, mpris, both
systemvolume pushes): under M2 their tests stay green, because for a
device the plugin is on for the by-type gate lets the type through. The
relay's test is the exception — it goes red under M2, since its type's
only owner is another plugin.

**The brief's own test does not kill the brief's own mutation.** Decision
3 names one sendnotifications test — "default config → nothing arrives;
turned on → the packet arrives" — and the mutation list says "send the
loop back on `connected_device_ids()` … it must go red". Under M4 the
packet is still refused, by `send_packet_from`, so "nothing arrives"
stays green (2 passed, 1 failed above: the green ones are the brief's
scenario and the unpaired-device test). What goes red is the
no-failed-send assertion, a test the brief does not ask for.

Limits of this: the no-WARN assertions read a capture of the test's own
thread; they hold because `#[tokio::test]` is single-threaded and the
watcher tasks under test are polled on it. And M4b/M12 are not killed.

### Probes (throwaway, not committed)

Four probes in a temporary `tests/zz_probe_for_findings.rs`, run with
`--nocapture`, then deleted. They are evidence for the critique, not tests.

```
PROBE1 before: on disk = {"probe-phone-aaaaaaaaaaaaaaaaaaaaa":{"battery":false}}
PROBE1 unpair route -> 200 OK null
PROBE1 after:  on disk = {"probe-phone-aaaaaaaaaaaaaaaaaaaaa":{"battery":false}}  battery enabled for device = false
PROBE1 delete route -> 200 OK "ok"
PROBE1 after delete: on disk = {"probe-phone-aaaaaaaaaaaaaaaaaaaaa":{"battery":false}}  battery enabled for device = false

PROBE2 set_clipboard with clipboard off -> 200 OK {"data":{"devices":1,"failed":1,"sent":true},"metadata":{…},"status":"ok"}

PROBE3 send_notification, notification off + sendnotifications on -> 200 OK "ok"
PROBE3 the phone received: Some("kdeconnect.notification")

PROBE4 kdeconnect.notification: by-type gate names Some("sendnotifications") when every plugin is off
PROBE4 kdeconnect.notification.request: by-type gate names Some("notification") when every plugin is off
PROBE4 kdeconnect.notification.reply: by-type gate names Some("notification") when every plugin is off
PROBE4 kdeconnect.notification.action: by-type gate names None when every plugin is off
PROBE4 kdeconnect.mousepad.request: by-type gate names Some("remotekeyboard") when every plugin is off
PROBE4 kdeconnect.shareinputdevices.request: by-type gate names None when every plugin is off
```

### The copy, on the built binary

```
$ rust-connect plugin d p maybe >/dev/null 2>&1; echo $?
2
$ rust-connect --definitely-not-a-flag >/dev/null 2>&1; echo $?
2
$ rust-connect plugins --help | head -1
List the plugins and whether each is on for a device
$ rust-connect plugin --help | sed -n 1p
Turn one plugin on or off for a device
```

### Gates — `eb421c2`, the code head, tracked tree clean

This file is the only thing in the commit after it, so these runs cover
every line of code on the branch.

```
$ git rev-parse --short HEAD
eb421c2
modified tracked files: 0
$ cargo fmt --check
exit=0
$ cargo build --locked
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 6.55s
exit=0
$ cargo clippy --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 12.14s
exit=0
$ cargo test --no-fail-fast
exit=101
passed=1857 failed=1 ignored=4      (40 targets)
test x11_backend_roundtrips_with_independent_xclip ... FAILED
thread 'x11_backend_roundtrips_with_independent_xclip' (98186) panicked at tests/clipboard_x11.rs:56:29:
Xvfb exited without a display (wrote "")
error: 1 target failed:
    `--test clipboard_x11`
```

**`cargo test` does not pass here, and cannot.** The one failure is the
Xvfb test; it fails identically on `14565ef` (the baseline above), and the
previous lane's report and the brief both say it fails on `main`. Every
other target passes: 1857 tests, 23 more than the baseline. Not shimmed,
as the brief says.

CI's form of the test gate, `cargo test --all-features --locked
--no-fail-fast`, gives the same: `passed=1857 failed=1 ignored=4`, the one
failure the same test. `Cargo.lock` is unchanged on the branch.

Also run, and green, between commits: `share_security_tests` (5),
`api_plugin_endpoints` (25), `api_integration` (42),
`shareinputdevices_m4_{wiring,peer_gated_activation,pairing_gate}` (4, 4,
6), `openapi_lint`, `route_table_lint`, `functional_coverage_lint`,
`rust_capability_inventory`.

Two things I did that a reader of the log should know: a `git checkout
<file>` of mine once discarded the uncommitted sendnotifications edit
(redone in full before any commit), and every mutation was applied to a
committed tree and restored from git, with a clean-tree check after.

## Critique — blunt

### 1. The brief's sendnotifications test cannot fail the way the brief says it must

Decision 3 names one test for the claim: "default config → nothing
arrives; `set(device, "sendnotifications", true)` → the packet arrives",
and adds that mutating the loop "back to `connected_device_ids()` … must
go red". It does not (M4): with the targets unfiltered the packet is
still refused, one call later, by `send_packet_from`, which the same
decision also mandates. The test that sees M4 is one the brief does not
ask for — that an off device is not *attempted*, so no
`sendnotifications_send_failed` line is written. I added it; without it
the brief's mutation would have survived its own test plan.

The mirror mutant (M4b: targets filtered, send by type) survives
everything. That is not a gap in the tests so much as a fact about the
design: at a fan-out that already filters its targets by the switch, the
named send is redundant except in the race between listing and sending.
The brief presents both halves as independently load-bearing. They are
not; each covers the other's failure.

### 2. The 409 on `activate_notification_action` is reachable only in a race

The brief's test ("with `notification` off for the device → HTTP 409")
can only be written by feeding the plugin a packet behind the switch's
back. Every real path to a stored action is closed while the plugin is
off: the router drops the phone's packets, and turning the plugin off
while the device is paired and connected calls `on_disconnected`, which
drops that device's history. So `has_action` is false and the handler
answers 400 ("does not expose action") before it reaches the send —
unless the switch flips between the handler's check and its send.

The change is still right: no plugin declares
`kdeconnect.notification.action`, so the type gate never refused it
(PROBE4 below). But "a `PluginDisabled` reaches the caller as 409"
describes a code path, not a flow a caller can produce at will, and the
brief's test proves less than it appears to.

### 3. Decision 5's rule is wrong for six handlers and says nothing about a seventh

"Every `#[utoipa::path]` whose handler reaches `send_packet` or
`send_packet_from`" matches 29 handlers. Six of them cannot answer this
409: `pair_device`, `unpair_device`, `delete_device` and `connect_device`
send pair packets, which the gate exempts; `set_clipboard` logs and
counts a failed fan-out target and answers 200; `set_device_plugin_switch`
logs at debug. Documenting a 409 on them would put a response in the
contract that never happens — the same defect class the constitution's
"if it's not in the spec, it doesn't exist" is guarding, inverted. I
documented 23.

The seventh, `send_file_to_device`, reaches `send_packet` and wraps the
send's error in `Error::Internal` — a 500. Following the rule literally
would have documented a 409 the route did not answer. Making it answer
meant changing the mapping, which the brief does not mention: a failed
share send now carries the send's own status (503 for a dead link, 400 for
a type the peer lacks, 409 for an off plugin) where all three used to be
500 "Failed to send share request: …". I think that is an improvement and
it matches the text and url routes beside it, but it is a behaviour
change outside the brief's list, and no test pinned the old 500.

### 4. "Every pusher names itself" is not every pusher

- **`systemvolume::sync_peers` was missing.** The table names one line in
  the file; the file has two pushers. `sync_peers` fanned out over every
  connected device too — one `systemvolume_initial_list_failed` warning
  per connection for an off device, and a sink request refused in
  silence. Converted (red/green as for the others).
- **`POST /api/v1/clipboard` is not in the table and still fans out by
  type.** With `clipboard` off for the only connected phone it answers
  `200 {"data":{"devices":1,"failed":1,"sent":true}}` and writes
  `clipboard_send_failed` at WARN for each call (PROBE2). One line per
  call, not a stream, so it is defensible as "the target you asked for
  was refused" — but it is the only remaining place where a switch the
  user set is reported as a failed send. Converting it changes what
  `devices` and `failed` count, which the brief did not ask for. Left.
- **The relay's other arm still sends by type.** `kdeconnect.shareinputdevices.request`
  has no owner in the daemon's index at all (PROBE4), so the type gate
  never fires for it; only `capable_consumer_ids`' switch filter stands
  between an off device and that packet. It holds today. The named send
  would make it hold under a race too, but that difference is not
  testable without a seam, so I did not change it.
- **`POST /devices/{id}/notification` sends with `notification` off.**
  The type has two owners and the gate is satisfied by either: with
  `notification` off and `sendnotifications` on the route answers 200 and
  the phone receives the packet (PROBE3). Arguably right — pushing a
  notification to the phone is sendnotifications' direction — but
  nothing in the brief decides it, and the route is filed under the
  notification tag.

### 5. Decision 4 closes four leaks and opens one

Before: the unpair REST route dropped a device's overrides whether or
not the device was paired. Now the drop sits inside `if removed` in
`PairingHandler::unpair`, and the route does not call `unpair` for a
device with nothing to unpair. PROBE1: a device that was never paired,
with an override, `DELETE /devices/{id}/unpair` → `200 OK`, and the
override is still on disk afterwards (`battery` still off for it);
`DELETE /devices/{id}` leaves it there too. With no "back to default"
command (critique 11 of the last report), such an override can never be
removed without pairing the device first or editing the file by hand.

A device that is paired and connected, turned off for a plugin, and then
unpaired from its own side is handled — that is the common case and the
one the decision is for. The corner it opens is narrow and was closed
before. `forget_device` writes nothing when there is nothing to drop, so
forgetting on the not-paired arm as well would cost nothing; the brief
pins the call to `if removed`.

The README sentence `adebd24` wrote ("is dropped when the device is
unpaired with `rust-connect unpair` or `DELETE …/unpair`") was true
before this branch and is now false for that corner and an under-claim
for the rest. The copy list does not include it; I left it.

### 6. Decision 6's citations are the brief's word

The kde line numbers (`core/device.cpp:448-460`, `:462-469`,
`:153-185`, the three plugin JSONs) and the revision `39ddfd1a7` are in
the checklist because the brief gives them. I could not check one of
them: no kde source here, no network (the web reader refused). The rows
now carry the honest mark — CONFORMANT\* (kde-only) — but they moved from
"trusted on the brief's word without lines" to "trusted on the brief's
word with lines". The premise the whole lane rests on, that upstream does
not instantiate a disabled plugin for the device, rests on the same word.

### 7. A log line without wording

The brief gives the by-plugin refusal an event name and no message, and
is careful elsewhere about message text. The type gate's sentence is
false for it. I reused the `PluginDisabled` error's own text rather than
write a journal sentence or ship a `TODO-COPY` into a debug line; that is
a judgment the brief leaves to the delegate.

Neighbouring, and not in the brief: a desktop dismissal that is not
delivered because the plugin is off still logs, one level up,
`notification_desktop_dismiss_not_delivered` — "could not reach the
device; the notification is kept" — at INFO. The brief's "(no log)" is
kept in `deliver_dismiss`; the line that remains says the wrong thing.

### 8. The type index is still a boot-time snapshot

The last report's critique 4 stands. PROBE4, with every plugin off:
`kdeconnect.shareinputdevices.request` has no owner, so the type gate
never refuses it; `kdeconnect.systemvolume` is owned by a plugin that
lists it only while its provider is available. The named gate steps
around the index for senders that name themselves. Every other sender —
the REST API's 23 send routes, the connect-time init packets —
still depends on it.

### 9. What the tests do not cover

- No phone and no running daemon. Everything is in process.
- The D-Bus watchers are driven at the extracted function
  (sendnotifications) or through the mock backends (clipboard, mpris).
  systemvolume's provider loop — the `pactl subscribe` path that calls
  `push_local_state` and `sync_peers` — is not driven end to end.
- The race each named send guards: a switch flipped between listing the
  targets and sending (M4b, M12).
- The web UI, which has no handling for a 409 and no test for one.
- `set_clipboard`'s fan-out under a switch has no test (PROBE2 is a
  probe, not a committed test).
- The 409 table is a list. A new route that sends and does not document
  the 409 joins the list only if someone adds it; nothing finds it. A
  source-level lint in the style of `tests/route_table_lint.rs` would,
  for direct senders; the brief did not ask and I did not write one.

### 10. Constitution and layering

- `protocol/connection/mod.rs` 1160 → 1260 production lines,
  `protocol/pairing/mod.rs` 1280 → 1313, both on the over-500 list; not
  split, as the brief says, and `plugins/mpris/mod.rs` 882 → 886.
  `systemvolume/mod.rs` 668 → 678 and `notification.rs` 980 → 984 are
  over 500 too, though not on the list.
  `send_gated` is the 100-line function `send_packet` already was, minus
  the gate, behind two entry points.
- `PairingHandler` now holds `Arc<plugins::PluginSwitches>`: the second
  place the protocol layer reaches up into the plugins layer, after
  `ConnectionManager`. It follows the
  brief ("`PairingHandler` gets `plugin_switches`") and the pattern the
  last lane set; the alternative — a tiny trait in `protocol` that
  `plugins` implements — is what the constitution asks for and nobody
  has written.

### 11. What I tried to break and could not

- The named gate follows the sender, not the type's owner (M2: three
  tests).
- No switch blocks identity or pair packets, on either gate (M17; the
  previous lane's M18).
- The peer is checked before the switch (M18).
- `send_packet` still refuses by type — the previous lane's tests catch a
  gate that never refuses (M19).
- An unpair forgets wherever it is asked, through the handler's wiring
  (M5, M14), and a save that fails is a warning, not a failed unpair.
- The spec and the behaviour are pinned to one list: a missing 409 in the
  spec (M16), a route that stops answering it (M6, M15) and a route whose
  409 is undocumented each go red.
- `dismiss_notification`: I expected the action route's defect and wrote
  its test first. It stayed green on unchanged code — the dismissal's
  type has one owner in this daemon — so the brief's leaving it out of
  the table was right.

One slip of mine, caught by the discipline: the relay test was green
before its fix because my fixture never handed the switches to the
connection manager. A test that cannot fail had been about to be
committed as evidence.
