## FINDINGS — per-device plugin on/off, with KDE Connect's defaults (issue #102)

Branch `feat-plugin-switches`, eleven commits on `c2e7ef5`, head `adebd24`.
This file is added after them and changes no code.

**Read this before trusting the changelog line.** The brief says
screensaver-inhibit, sendnotifications and shareinputdevices are now off by
default. For two of the three that is true of the daemon this builds. For
**sendnotifications it is not**: the API and the CLI report it OFF, and
desktop notifications still reach the phone. Rule 3 refuses a packet by its
*type* when every plugin declaring that type is off; `kdeconnect.notification`
is declared by two plugins and the other one (`notification`) is on. The
brief's own test list pins this ("owned by A (off) and B (on) → `None`"), and
its five enforcement points do not include the watcher that pushes these
packets. The CHANGELOG entry and the README sentence are the brief's own
words and say the same. I implemented the rule as written and did not add a
sixth point — the brief forbids choosing another design. Details and the
smallest fix are the first item of the critique.

---

## What changed

| Commit | What it does |
|---|---|
| `d5ade44` | `[plugins] enable` / `disable` in config.toml (`PluginsConfig`); `src/plugins/switches.rs` (`PluginSwitches`, `SwitchSource`, `DEFAULT_OFF`); `AppState` builds the one instance from `settings.plugins` and `<data_dir>/plugin-settings.json` and hands it to the connection manager (`set_plugin_switches`, `plugin_enabled`). |
| `9a9e232` | Incoming packets and hooks: the router closure drops a packet for a device the plugin is off for; `PluginRegistry::handle_packet`, `notify_connected`, `notify_disconnected` skip such a plugin; `init_plugins` indexes outgoing types and warns `unknown_plugin_in_config`. |
| `7ed6e9c` | `send_packet` returns the new `Error::PluginDisabled` (`PLUGIN_DISABLED`, HTTP 409) when every plugin sending the type is off for the device. |
| `36a9f21` | `capable_consumer_ids` drops devices the shareinputdevices switch is off for; the gate re-evaluates on the new `DeviceEvent::PluginSettingsChanged` (SSE kind `device.plugin_settings_changed`). |
| `aaea2b3` | `GET/PUT /api/v1/devices/{device_id}/plugins[/{name}]`, OpenAPI entries, `services/plugin_switch.rs` (switch change reaches a paired, connected device at once), unpair forgets the device's overrides. |
| `1568957` | `rust-connect plugins <device>` and `rust-connect plugin <device> <name> on\|off`. |
| `0b5571e` | README, CHANGELOG, parity-checklist.md, functional-coverage.md. |
| `183ee78`, `307d4c8`, `dbec5b1` | Clippy fix in a test; the #102 scenario against the real screensaver plugin; the unpair's switch cleanup moved into the switch service. |
| `adebd24` | README: names the two unpair routes that drop a device's switches (the sentence had said "when the device is unpaired"). |

36 files, +3616 / −34. 93 new tests; none deleted, none ignored.
Four existing tests changed, each by gaining something: the count in
`test_all_kinds_matches_kind_fn_samples` went from 21 to 22 because an SSE
kind was added; `test_all_error_codes_are_unique`,
`test_error_code_matches_for_each_variant` and `test_http_status_categories`
now also cover `PluginDisabled`. One assertion in a test I had written
earlier in this branch was corrected (the shared recorder answers two
packets, not one).

New production files (lines before the first `#[cfg(test)]`):
`src/plugins/switches.rs` 266, `src/api/handlers/plugins/switches.rs` 135,
`src/services/plugin_switch.rs` 96.

### Where each rule landed

1. Names are `Plugin::name()` strings. `DEFAULT_OFF` is exactly the three.
2. `PluginSwitches::resolve`: device override → config (`disable` before
   `enable`) → `!DEFAULT_OFF.contains(name)`.
3. Incoming: `AppState::wire_packet_router` and `PluginRegistry::handle_packet`.
   Hooks: `PluginRegistry::is_off_for` guards both `notify_*`.
   Outgoing: `ConnectionManager::plugin_blocking`, called right after the
   capability gate, identity and pair exempt.
   shareinputdevices: `capable_consumer_ids` reads `cm.plugin_enabled`;
   `gate_re_evaluates` (extracted from the gate loop's `matches!`) names
   `PluginSettingsChanged`.
   While connected: `services::plugin_switch::apply_to_connected_device`.
4. API: `get_device_plugins`, `set_device_plugin_switch`; unpair calls
   `forget_device_switches`.
5. CLI: `Command::Plugins`, `Command::Plugin`, `cmd_plugins`, `cmd_plugin`,
   `output::render_plugin_switch_row`, `ApiClient::put_json`.

### Decisions the brief left open (mine; overrule freely)

- **"Then broadcast `PluginSettingsChanged`."** I broadcast whenever the
  effective value changed, paired or not, connected or not. Only the hooks
  are conditional on paired-and-connected. A change that alters nothing
  effective (PUT `on` for a plugin already on) records the override and
  broadcasts nothing.
- **`set` saves first and publishes only once the file is written.** A save
  that fails returns the error and switches nothing, so the caller's error
  means "not applied". Writers are serialized by the save mutex from
  snapshot to publish, which is what stops two overlapping saves from
  dropping one change.
- **`forget_device` on a device without overrides writes nothing.** Unpairing
  such a device cannot fail on a pointless rewrite.
- **Unpair: a failed save is a `plugin_settings_save_failed` warning, not a
  failed request** — the unpair itself has already completed by then.
- **400 for an unknown plugin name** is `Error::InvalidRequest(Error::PluginNotFound(name).to_string())`,
  i.e. `INVALID_REQUEST` / "Invalid API request: Plugin not found: <name>".
  `Error::PluginNotFound` itself maps to 404, and the brief says 400.
- **CLI:** no header line (the brief says "rows"); a state other than `on` /
  `off` is refused by clap's possible-values parser before any request is
  made, exit code 2; `--json` prints the raw envelope, like the siblings.
- **CHANGELOG entry under `Unreleased / Changed`**, because the part an
  upgrading user must notice is the default flip.
- **functional-coverage.md:293.** I replaced the sentence with a pointer to
  the switch *and* one clause saying the switch turns pausemusic on or off and
  does not choose pause over mute. A bare pointer would have sent readers to
  a switch that cannot do what the removed sentence was about.

### Things I added that the brief does not name

- Two log event names besides the brief's four: `plugin_switch_init_send_failed`
  (debug; a turned-on plugin's init packet could not be sent) and
  `plugin_settings_save_failed` (warn; unpair could not save).
- `shareinputdevices::PLUGIN_NAME`, so `Plugin::name` and the switch filter
  read one string.
- `utils::test_support::HookRecorder`, a shared recording plugin (registry,
  switch-service and app tests use it).
- `ApiClient::put_json` — the CLI client had no PUT.

### Strings

`TODO-COPY` (customer-facing text the brief gives no wording for):

| Where | What |
|---|---|
| `src/cli/mod.rs:105` | help line for the `plugins` subcommand |
| `src/cli/mod.rs:110` | help line for the `plugin` subcommand |
| `src/cli/mod.rs:114` | help line for the `<NAME>` argument |
| `src/cli/commands.rs:38` | "daemon reply has no plugin list" message |
| `src/cli/commands.rs:41` | "reply row has no name / on-off state / source" message |

Reused from existing strings rather than written: the `<DEVICE_ID>` help
("Device ID or unique prefix (see `rust-connect devices`)", copied from
`ping`), the 401 / 404 / 400 response descriptions in the OpenAPI paths, the
400 message above. The 200 descriptions and the `<NAME>` parameter
description are the brief's own words.

Sentences I wrote that a reader will see, so they can be rewritten:

- README `[plugins]` section: "A plugin's state for a device resolves in a
  fixed order: …", and the sentence on where a device override is set, lives,
  and is dropped (it names the two unpair routes that actually drop it, see
  critique 6). The TOML block, the plugin-name sentence, the "off by
  default" line and the resolution order are the brief's words.
- Journal messages: the four named events plus the two above. They follow the
  repo's existing style; if journal text counts as customer-facing, these
  need the owner's wording.

---

## How it was verified

### Environment

- `cargo 1.97.1`, offline. Every cargo command after the first baseline ran
  through a six-line wrapper in the build directory that sets `HOME` to a
  scratch directory there and unsets the sandbox's `HTTPS_PROXY`.
- **One write outside the clone and the build directory, reverted.** My first
  baseline `cargo test`, run without that wrapper, created
  `~/.local/share/rust-connect/api_key` and `~/.config/pulse/laptop-runtime`
  in the real home (two existing tests do not isolate the data dir). I
  checked both were born during that run, deleted them and the two
  directories they created, and ran everything else under the wrapper.
- `tests/clipboard_x11.rs` cannot pass in this sandbox: Xvfb aborts here when
  GLX is on (nvidia EGL libraries in the backtrace, no `/dev/dri`). This is
  the same on the base commit.

### Baseline — `c2e7ef5`, before any change

```
$ cargo test --no-fail-fast            (sandbox's default environment)
passed=1725 failed=17 ignored=4
error: 2 targets failed:
    `--test cli_integration`           16 of 18 failed
    `--test clipboard_x11`             1 of 1 failed
```

The 16 CLI failures are the sandbox's proxy: `HTTPS_PROXY=http://127.0.0.1:18080`
with an empty `NO_PROXY` sends the tests' loopback HTTP to it —
`CONNECT proxy failed: proxy server responded 403/403`. With the proxy
variables unset, on the base commit:

```
$ cargo test --test cli_integration
test result: ok. 18 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

So the baseline under the wrapper is 1741 passed by addition (1725 + those
16), 1 failed (Xvfb), 4 ignored. I did not re-run the whole baseline under
the wrapper.

### The claim's own scenario, failing BEFORE and passing AFTER

"A paired phone is connected and the laptop never locks." The test drives
the real `ScreensaverInhibitPlugin` on a counting screensaver, through the
real connect path (`send_plugin_init_packets` → `PluginRegistry::notify_connected`),
in a real `AppState` with every plugin loaded:

`services::plugin_switch::tests::a_connected_paired_phone_does_not_keep_the_laptop_awake_by_default`

BEFORE — with the hook skip in `notify_connected` removed, which is what
`c2e7ef5` does (the test cannot compile on that commit as it stands; this is
the one guard the fix adds, taken out):

```
$ cargo test --lib a_connected_paired_phone
test ...a_connected_paired_phone_does_not_keep_the_laptop_awake_by_default ... FAILED
assertion `left == right` failed: the laptop can lock: screensaver-inhibit is off by default
  left: 3
 right: 0
```

(Three: `send_plugin_init_packets` calls `notify_connected` on each of its
three attempts, since the test's link is a stand-in that cannot carry a packet.)

AFTER — skip restored:

```
$ cargo test --lib a_connected_paired_phone
test ...a_connected_paired_phone_does_not_keep_the_laptop_awake_by_default ... ok
test result: ok. 1 passed; 0 failed
```

The same test then turns the plugin on for the phone and waits for the
inhibition, so it covers both directions of the report.

### Red first, for the right reason

Each behaviour was written as a test and watched fail before the code
existed. The failure is a compile error where nothing existed yet, and an
assertion where a stub or a half-implementation could compile.

| Behaviour | What the red run printed | Green |
|---|---|---|
| `[plugins]` config lists | `error[E0609]: no field `plugins` on type `settings::AppSettings`` ×10 | 41 settings tests |
| the field has a reader | dead-knob lint: `AppSettings has field(s) with no registered reader evidence: ["plugins"]` | 2 |
| `PluginSwitches` (37 tests vs a stub where everything is on, nothing persists, nothing is blocked) | `test result: FAILED. 10 passed; 27 failed` | 37 |
| `AppState` wiring, CM `plugin_enabled` | `no field `plugin_switches` on type `app::AppState``; `no method named `plugin_enabled``; `no method named `set_plugin_switches`` | 4 + 2 |
| hook skip in `notify_connected` / `notify_disconnected` (builder present, skip absent) | `test_a_plugin_off_for_a_device_gets_no_hook_or_packet_for_it ... FAILED` — "a plugin that is off contributes no connect-time packet" | 21 registry tests |
| `handle_packet` skip | `test_handle_packet_is_ok_none_when_every_consumer_is_off ... FAILED`, `..._skips_the_consumer_that_is_off_... ... FAILED` | |
| router gate, outgoing index | `test_router_drops_a_packet_for_a_plugin_that_is_off_for_the_device ... FAILED`; `test_state_indexes_each_plugins_outgoing_packet_types ... FAILED` — `left: None / right: Some("battery")` | 8 app tests |
| switches reach the registry | `test_state_hands_the_switches_to_the_plugin_registry ... FAILED` | |
| `Error::PluginDisabled`, 409 | `no variant named `PluginDisabled` found for enum `utils::errors::Error`` | 12 + 8 |
| send-side refusal | `test_send_packet_refuses_a_type_whose_only_owner_is_off ... FAILED`, `..._refusal_lifts_when_the_device_turns_the_plugin_on ... FAILED` (`7 passed; 2 failed`) | 76 |
| shareinputdevices filter | `wrapper_excludes_paired_peer_while_the_plugin_is_off_for_it ... FAILED`, `wrapper_includes_paired_peer_once_the_plugin_is_on_for_it ... FAILED` (`4 passed; 2 failed`) | 6 |
| gate reacts to the new event | unit: `the gate must re-evaluate on PluginSettingsChanged { device_id: "dev-1" }`; `kind`: `error[E0004]: non-exhaustive patterns`; integration: `the_plugin_switch_gates_activation_and_a_change_makes_the_gate_look_again ... FAILED` (ran 10.80 s, never activated) | 1 + 4 |
| switch change reaches a live device | `cannot find function `set_plugin_switch`` / `apply_to_connected_device`` | 10 |
| API endpoints | `1 passed; 6 failed`, each at `tests/plugin_switches_api.rs:78` — the route did not exist, axum's bare 404 has no envelope | 7 |
| unpair forgets | `the unpaired device is back on the defaults` | 15 |
| CLI | `no variant named `Plugins` found for enum `rust_connect::cli::Command`` | 30 + 25 |

### Gates — `adebd24`, tracked tree clean

```
$ git rev-parse --short HEAD
adebd24
modified tracked files: 0
$ cargo fmt --check
exit=0
$ cargo build --locked
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.47s
exit=0
$ cargo clippy --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 11.59s
exit=0
$ cargo test --no-fail-fast
exit=101
passed=1834 failed=1 ignored=4
test x11_backend_roundtrips_with_independent_xclip ... FAILED
thread 'x11_backend_roundtrips_with_independent_xclip' (143281) panicked at tests/clipboard_x11.rs:56:29:
Xvfb exited without a display (wrote "")
```

(`cargo build --locked` is the fourth gate in CONTRIBUTING.md; the brief
lists three.)

**`cargo test` does not pass here, and cannot.** The one failure is the
pre-existing Xvfb problem above; it fails identically on `c2e7ef5`. Every
other target passes: 1834 tests in 39 targets. That is 93 more than the
baseline's 1741.

As a check on the test itself rather than the sandbox, I ran that one target
once with a throwaway `Xvfb` shim on `PATH` (outside the repo) that appends
`-extension GLX`:

```
$ cargo test --test clipboard_x11            (with the shim)
test x11_backend_roundtrips_with_independent_xclip ... ok
```

That run is not the gate; the gate is the unshimmed one above.

### Mutation checks

27 mutations, one at a time, on `dbec5b1`, restored from git after each.
The commit after it, `adebd24`, changes README.md only, so the results hold
for the head. M01 was then run once more on `adebd24` with the
switch-service suite added to its list; its row shows that run.
A driver applied each change, ran the suites that should notice, and
verified the tree was clean again. **27 killed, 0 survived.** The five the
brief asks for are the first five.

| # | Mutation | Tests that went red |
|---|---|---|
| M01 | **drop rule 2's default-off check** | `switches_tests::default_off_plugins_are_off_for_every_device`, `...::a_default_off_owner_blocks_its_type_...`, `registry::...::test_a_default_off_plugin_gets_no_hooks_until_the_config_enables_it`, `plugin_switch::...::a_connected_paired_phone_does_not_keep_the_laptop_awake_by_default`, `plugin_switches_api::{get_lists_every_registered_plugin_sorted_with_its_source, get_reports_where_each_plugins_state_comes_from, put_round_trips}`, `pairing_gate::{wrapper_excludes_paired_peer_while_the_plugin_is_off_for_it, wrapper_includes_paired_peer_once_the_plugin_is_on_for_it}` |
| M02 | **swap the precedence of device vs config** | `switches_tests::{device_override_beats_config_disable, device_override_beats_config_enable, set_is_persisted_and_read_back_by_a_fresh_instance, blocked_outgoing_lifts_for_a_device_that_turns_the_plugin_back_on}`, `plugin_switches_api::get_reports_where_each_plugins_state_comes_from` |
| M03 | **remove the send-side refusal** | `connection::tests::{test_send_packet_refuses_a_type_whose_only_owner_is_off, test_send_packet_refusal_lifts_when_the_device_turns_the_plugin_on}` |
| M04 | **remove the shareinputdevices filter** | `pairing_gate::{wrapper_excludes_paired_peer_while_the_plugin_is_off_for_it, wrapper_includes_paired_peer_once_the_plugin_is_on_for_it}`, `peer_gated_activation::the_plugin_switch_gates_activation_and_a_change_makes_the_gate_look_again` |
| M05 | **remove the hook skip in `notify_connected`** | `registry::...::{test_a_plugin_off_for_a_device_gets_no_hook_or_packet_for_it, test_a_default_off_plugin_gets_no_hooks_until_the_config_enables_it}`, `app::tests::test_state_hands_the_switches_to_the_plugin_registry`, `plugin_switch::...::a_connected_paired_phone_does_not_keep_the_laptop_awake_by_default` |
| M06 | router closure stops dropping | `app::tests::test_router_drops_a_packet_for_a_plugin_that_is_off_for_the_device` |
| M07 | hook skip removed in `notify_disconnected` | `registry::...::test_a_plugin_off_for_a_device_gets_no_hook_or_packet_for_it` |
| M08 | `handle_packet` stops skipping | `...::test_handle_packet_is_ok_none_when_every_consumer_is_off`, `..._skips_the_consumer_that_is_off_and_keeps_the_rest` |
| M09 | `set` publishes without saving | 5 in `switches_tests` (persist-and-read-back, file shape, forget-only-that-device, failed-save, concurrent), `plugin_switches_api::put_round_trips` |
| M10 | `set` ignores a failed save | `switches_tests::a_failed_save_reports_the_error_and_keeps_the_switch_unchanged`, `plugin_switch::...::a_change_that_could_not_be_saved_tells_no_one` |
| M11 | `enable` wins over `disable` | `switches_tests::config_disable_wins_over_enable_for_a_name_in_both` |
| M12 | unpair no longer forgets | `device_tests::test_unpair_forgets_the_device_plugin_switches` |
| M13 | gate ignores `PluginSettingsChanged` | `shareinputdevices::tests::gate_re_evaluates_on_a_plugin_settings_change`, `...::the_plugin_switch_gates_activation_and_a_change_makes_the_gate_look_again` |
| M14 | off no longer calls `on_disconnected` | 3 in `plugin_switch` |
| M15 | on no longer calls `on_connected` | 3 in `plugin_switch`, incl. the #102 scenario |
| M16 | hooks run for unpaired or disconnected devices | `...::a_connected_device_that_is_not_paired_gets_no_hook`, `...::a_paired_device_that_is_not_connected_gets_no_hook` |
| M17 | `PluginDisabled` maps to 400 | 2 in `utils::errors`, `api::extractors::test_plugin_disabled_is_409_with_the_plugin_in_the_message` |
| M18 | identity / pair no longer exempt | `connection::tests::test_send_packet_exempts_identity_and_pair_from_the_plugin_gate` |
| M19 | refuse when ANY owner is off | `switches_tests::blocked_outgoing_is_none_when_any_owner_is_on`, `connection::tests::test_send_packet_sends_when_any_owner_is_on` |
| M20 | CLI prints ON for off | `output::tests::test_render_plugin_switch_row`, 2 in `cli_integration` |
| M21 | CLI sends the opposite state | `cli_integration::test_plugin_puts_the_state_and_prints_the_updated_row` |
| M22 | unknown plugin accepted | `plugin_switches_api::put_an_unknown_plugin_is_400` |
| M23 | unknown device not 404 on GET | `...::an_unknown_device_is_404_on_both_endpoints` |
| M24 | GET unsorted | `...::get_lists_every_registered_plugin_sorted_with_its_source` |
| M25 | outgoing types not indexed | `app::tests::test_state_indexes_each_plugins_outgoing_packet_types` |
| M26 | no-change still notifies the device | `plugin_switch::...::a_change_that_changes_nothing_tells_no_one` |
| M27 | routes point at the wrong handler | 6 in `plugin_switches_api` |

Limits of this: M09's concurrency test cannot force the lost update it
guards against, so it is a smoke check, not a proof of the save mutex. The
live-switch integration test's "still no session" check is a 750 ms wait.

---

## Critique — blunt

### 1. "sendnotifications is off by default" is false of what this builds, and the changelog will say it

Evidence, from a throwaway probe (not committed) on a real `AppState` after
`init_plugins` with the default config:

```
PROBE default is_enabled(sendnotifications) = false
PROBE default blocked_outgoing(kdeconnect.notification) = None
```

`monitor_notifications` (`src/plugins/sendnotifications.rs`, the loop over
`connected_device_ids`) starts unconditionally in `bootstrap::create_state`,
and for every desktop notification calls `cm.send_packet(kdeconnect.notification)`.
The only gate on that path is rule 3, which asks who *declares* the type:
`notification` and `sendnotifications`. `notification` is on, so the answer
is `None` and the packet goes. Rules 1, 2 and 5 never see it: the watcher is
not a packet and not a hook. Rule 4 was written for exactly this shape in
shareinputdevices and was not written for sendnotifications.

So after this change: `GET .../plugins` says `sendnotifications: enabled
false, source default`; the phone still gets every desktop notification; and
the CHANGELOG line the brief dictated says it is off.

Smallest fix, not applied: in that loop, `if !cm.plugin_enabled("sendnotifications", &device_id) { continue; }`
— the rule-4 shape. The better fix is below (item 2). I did not apply either:
the brief fixes the enforcement points at five and forbids another design.

### 2. Five enforcement points are a list of today's call sites, not a boundary

The switch is not a property of the plugin; it is five `if`s. Everything that
does not pass through one is unaffected, and nothing makes a sixth path
noticeable:

- **Pushers keep pushing.** The clipboard watcher, mpris, systemvolume and
  the notification-dismissal watch all call `send_packet` outside any hook.
  For types one plugin owns the send is refused — and each of these logs a
  **warning** per attempt (`clipboard_send_failed`, `mpris_send_failed`,
  `systemvolume_send_delta_failed`, `notification_dismiss_send_failed`).
  Turn `clipboard` off and every local copy while a phone is connected writes
  "plugin 'clipboard' is turned off for this device" at WARN. A setting the
  user chose is reported as a stream of failures. None of that is tested.
- **Read-only API routes ignore the switch.** `GET` battery, notifications,
  SMS threads, contacts, connectivity, telephony, remote commands and the
  SFTP info read the plugin's stored state directly and keep answering for
  a plugin that is off.
- **A type nobody declares is never refused.** The index holds only what
  `outgoing_capabilities()` lists. A scan of every `Packet::new` site outside
  tests finds one type the daemon builds that no plugin declares:
  `kdeconnect.notification.action`, sent by `activate_notification_action`
  straight through `send_packet`. With `notification` off the phone's packets
  are dropped on the way in and actions still go out.

A gate the sender identifies itself to (`send_packet_from(plugin, ..)`, or
every plugin asking `is_enabled(self.name(), device)` before it acts) would
close all three and item 1 at once.

### 3. Ownership by declared type blames the wrong plugin

`kdeconnect.mousepad.request` is declared by `remotekeyboard` alone; the
shareinputdevices relay sends it too, on purpose (it relies on that
declaration for advertisement). Turn `remotekeyboard` off and the relay — a
different plugin that is on — is refused with "plugin 'remotekeyboard' is
turned off for this device", once per motion event, each at WARN from
`shareinputdevices_wire_send_failed`. Same shape for `kdeconnect.notification`
in the other direction. The error names a plugin the caller never invoked.

### 4. The index is a boot-time snapshot of lists that change

`outgoing_capabilities()` is dynamic for shareinputdevices (empty until a
portal session is live) and systemvolume (the `kdeconnect.systemvolume` half
depends on the provider). `init_plugins` reads it once. In the probe,
`kdeconnect.shareinputdevices.request` has no owner with every plugin off.
Rule 3 therefore never fires for it; rule 4 is what makes that plugin's
default-off real, and only by accident of the brief having written it.

### 5. The phone and the tool catalogue are not told

`Daemon::load_identity` advertises every plugin's packet types and
`GET /api/v1/tools` lists every plugin's tools, whatever the switch says. A
phone paired with a daemon whose `battery` is off is still told
`kdeconnect.battery` is supported, keeps sending, and gets silence (a debug
line). An agent is offered `ping_device` and then receives a 409 the spec
does not document (item 8). I could not check whether upstream filters its
advertisement by enabled plugins; the kde source is not here.

### 6. Overrides outlive the pairing on four of the five paths that unpair

Rule 6 is wired into the unpair handler only. `PairingHandler::unpair` has
five callers; the other four leave the device's overrides in
`plugin-settings.json`: a phone unpairs from its own side
(`link_packets.rs:195`, `:258`), a paired phone asks to pair again
(`pairing/mod.rs:496`), and `DELETE /devices/{id}` (`device.rs:508`). Pair
the same phone again and its old switches apply silently — against the
reason the brief gives for rule 6 ("upstream deletes device config on
unpair"). The file gains an entry for every device id ever toggled and
loses one only on an API unpair. The fix is one line in `delete_device` and
a call inside `PairingHandler::unpair`, where all five callers meet. The
second is a design change, so I left both.

### 7. Turning a plugin on while connected is weaker than the connect path

Rule 5 sends the plugin's `on_connected` packets once, best-effort, at debug
on failure. The connect path (`send_plugin_init_packets`) retries three
times because the phone replaces its link around pairing. That cause is not
specific to pairing and the retry was not carried over, so a toggle that
lands in such a window loses the advertisement set until the next
reconnect.

Also on that path: `on_disconnected` has real side effects — sftp unmounts
the phone's filesystem — which the API does not mention; the hooks are
called directly, so a panicking plugin is not contained the way the registry
contains it; and a toggle racing a connect in flight can call `on_connected`
twice or `on_disconnected` for a device that never connected.

### 8. `409 PLUGIN_DISABLED` is not in the contract

About twenty endpoints can now return it. The OpenAPI paths for them
document 200/400/401/404 only. The constitution says what is not in the
spec does not exist. The brief asked for the mapping and for OpenAPI entries
for the two new endpoints, not for this.

### 9. The refusal is unreachable without a connection

The gate sits after the connection lookup, where the brief puts it. A send
to an offline device with the plugin off answers `CONNECTION_ERROR` (503),
not the plugin error. An agent cannot learn the switch from a send; only
from `GET`. (No test can get the error out of `send_packet` without a live
link; the two that do stand one up.)

### 10. A typo in the config fails open, with one startup line

`disable = ["screensaver_inhibit"]` leaves the laptop unlocked — the report
in #102 — with a single `unknown_plugin_in_config` warning at boot. The
brief mandates "kept and logged once". For an agent-first product the GET
makes it discoverable; for a human reading a journal it does not.

### 11. No way back to the default

One PUT pins the device's answer forever; `[plugins]` lists stop reaching
that device and plugin, and only the unpair handler clears it. There is no
DELETE and no "unset"; the brief specifies none. The README does not say
so.

### 12. The documentation instructions

- **functional-coverage.md:293** asked for a pointer to the switch in place
  of a sentence about enabling pausemusic's *mute action*. The switch cannot
  do that. I added the clause saying so; a bare pointer would have made the
  ledger wrong.
- **Two parity rows marked CONFORMANT** rest on kde alone, and on the brief's
  word: the kde source is not vendored and this ran offline, so I cited the
  symbols the brief names and no line numbers. The checklist's own
  definition requires that no reference mismatch; the android column says
  "not audited". That is not a CONFORMANT row by the file's rules.
- The README says exit code 2 means "daemon unreachable". `rust-connect
  plugin d p maybe` exits 2 (clap's usage error). Every bad clap invocation
  already did; the new one makes the sentence wrong in one more place.

### 13. Constitution

Three files on the constitution's list of those over the 500-line target
grew, in production lines, and I did not split them, as the constitution
asks: `protocol/connection/mod.rs` 1109 → 1161 (the gate the brief places
inline, plus its helper), `plugins/shareinputdevices/mod.rs` 1981 → 2011,
`api/handlers/device.rs` 752 → 755. `cli/commands.rs` was already over and
went 552 → 636. `plugins/registry.rs` went 359 → 411 and is still under.

### 14. What the tests do not cover

- No phone, no real daemon run. Everything here is in-process. Whether a
  stock Android app copes with packets it is still told we support (item 5)
  is untested.
- The sendnotifications watcher, and every other D-Bus pusher, under a
  switch. No test drives them.
- The toggle while connected is tested with a recording plugin on a real
  TLS link and with the real screensaver plugin on a stand-in link; not
  through HTTP.
- The web UI has no control for either endpoint (not asked for).
- Crash safety of the settings file: write-then-rename, no `fsync`, the same
  as `DeviceRegistry`.

### 15. What I tried to break and could not

- The resolution order: moving the override check behind the config lists
  (M02), or `enable` ahead of `disable` (M11), each turns distinct tests red.
- The default-off set: dropping it (M01) fails nine tests in four suites,
  including the real-plugin scenario.
- Save semantics: publishing without saving (M09) and ignoring a failed save
  (M10) are both caught, including the "nothing recorded, nobody told"
  behaviour through the service.
- Pairing can never be blocked by a plugin switch: removing the identity and
  pair exemption (M18) fails a test that stands up a real TLS pair.
- The gate reads the switch live, not a cached refusal: M03's second test
  fails on the refusal-lifts case.
- An unpaired or disconnected device never gets a hook (M16), and a
  no-change PUT tells nobody (M26).
