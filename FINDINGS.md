## FINDINGS — review fixes on `feat-plugin-switches` (issue #102)

Branch `fix-plugin-switch-review`, 21 commits on `8f8fd5b` (the head of
`feat-plugin-switches`), head before this file `e235f0d`. 25 files,
+1503 / −124. 22 new tests, 1 renamed; none deleted, none ignored.

All nine decisions of the brief are implemented as decided. Where a
decision rests on something that is not true of the code, or where the
brief's own test cannot see what its design is for, that is below, with
the output that shows it.

**Eight things to read before merging** (each is argued in the critique):

1. **Decision 8 makes the CLI report the wrong error for a file over a few
   MiB.** The route answers 409 before reading the upload; hyper then
   closes the connection instead of draining it; the CLI's client, which
   writes the whole file before it reads, gets a broken pipe. With share
   off for the device, `rust-connect share` of an 8 MiB file: before this
   lane `PLUGIN_DISABLED: plugin 'share' is turned off for this device`
   (exit 1); now `cannot reach daemon at …: io: Broken pipe (os error 32)`
   (exit 2). In the probe 1 MiB and under got the 409 and 8 MiB and over
   did not. **Not fixed** — the fix is in the CLI, which the brief does
   not touch. (Critique 1.)
2. **The two spec lines of decision 8 are half-true, and the 503 misleads.**
   A device that is not connected is a **400** on that route, as on every
   other; the spec now says 503. The siblings the brief says to match carry
   no such wording. Added verbatim, as decided. (Critique 2.)
3. **Decision 3's error tells the user to "fix or remove it", and neither
   clears it**: saving stays refused until the daemon restarts. And a file
   that cannot be *read* — a permission problem, not a corrupt file — is
   moved aside too, so every per-device switch falls back to the default
   for that run, behind one warn line. (Critique 3.)
4. **Decision 1 is one global lock held across plugin hooks.** A teardown
   that takes time (sftp's unmount: up to 10 s) holds every other switch
   change, for every device, and the PUT has no timeout. An unpair, which
   also changes switches, is not under it. (Critique 4.)
5. **The brief's test for decision 1 cannot see the "through the hooks"
   half of the design.** Releasing the lock right after the state is
   recorded leaves it green. A second test, with a teardown that takes
   time, kills that. (Critique 4.)
6. **Two of decision 6's four senders change nothing a user can see** —
   the dismissal and the activation relay — because each of their packet
   types has one declared sender, and it is the plugin they now name.
   Their tests add a sender the daemon does not have. The route where a
   user does see something odd, `POST …/notification`, is the one the
   brief leaves open. (Critique 5.)
7. **Decisions 3 and 5 disagree on what a failed save looks like**: 5 puts
   500 "The setting could not be saved" in the spec; 3 makes one save
   failure — the unreadable file — a 400 `INVALID_REQUEST`. (Critique 3.)
8. `cargo fmt --check` failed on `8f8fd5b` itself (two long lines in a
   registry test); fixed in its own commit. The CLI suite and the Xvfb
   test fail in this sandbox on the base too — the numbers are under
   Gates.

## What changed

### Commits, in order

| Commit | What it does |
|---|---|
| `5ba592a` | **Decision 4.** `PluginSwitches::state(plugin, device) -> (bool, SwitchSource)`: both halves of one state from one lock acquisition. `DevicePluginSwitch::of` reads the pair once. `default_enabled` stays: it is the plugin's own default, the same for every device, which `state` does not know — not redundant. |
| `db3bd8f` | `cargo fmt` for two lines `8f8fd5b` left over rustfmt's width in a registry test. Whitespace only. |
| `b229335` | **Decision 2.** `DeviceEvent::PluginSettingsChanged { device_id, plugin, enabled }`. Hooks run only when on/off changed; the event goes out when on/off **or** the source changed — `(is_enabled, source)` before against after. The SSE frame takes the two keys from the enum's own derive; a test pins the wire shape; the kind-sample table gains the event. |
| `3ecfed2` | **Decision 1.** `PluginSwitches::transition` and `begin_transition()`; `set_plugin_switch` takes the guard first and holds it to the broadcast. The hook step is its own function, `bring_a_connected_device_in_line`. Test seams: `HookRecorder` keeps the two lifecycle hooks in one list (`last_hook_connected`) and can take time to disconnect (`with_disconnect_delay`). |
| `a28703a` | **Decision 3, the "also".** The temp file is the path with `.tmp` pushed onto it, as an `OsString`, not `format!("{}.tmp", path.display())`. |
| `54d0737` | **Decision 3.** A `plugin-settings.json` that cannot be read or parsed is renamed to `plugin-settings.json.bad-<unix seconds>`; one warn line (`event = "plugin_settings_unreadable"`) names `path` and `moved_to`; the switches start empty. A file that cannot be moved stays, and `save_blocked` makes `set` and `forget_device` answer `Err(InvalidRequest("plugin-settings.json could not be read; fix or remove it"))` until restart. The two old warn blocks are gone. |
| `914dd70` | **Decision 5.** `Error::PluginNotFound(name)` → 404 `PLUGIN_NOT_FOUND`. Spec: 404 "Device or plugin not found", 500 "The setting could not be saved". |
| `a28144b` | **Decision 6.** `set_clipboard`: targets from `connected_device_ids_with(clipboard::PLUGIN_NAME)`, sent with `send_packet_from`; `devices` counts what it was sent to. |
| `6467f76` | **Decision 6.** `dismiss_notification` sends in the notification plugin's name. |
| `0b7248e` | **Decision 6.** The shareinputdevices activation relay sends `send_packet_from(PLUGIN_NAME, ..)`. |
| `7a793aa` | **Decision 6.** `send_notification`: no behaviour change; the brief's doc comment, word for word; a test pins that it still sends while either sender is on. |
| `41970bf` | **Decision 7.** `synced` is an `Arc<std::sync::Mutex<HashSet<String>>>` on `SystemVolumePlugin`, handed to the provider loop; `on_disconnected` removes the device from it. |
| `53873f4` | clippy in the decision-1 test (`is_multiple_of`). |
| `bafbcb3` | **Decision 8.** `send_file_to_device`: 409 `PluginDisabled` right after the connected check, before the permit, the upload and the listener. The send is still judged at send time. Spec gains the 400 and the 503 lines. `SharePlugin::PLUGIN_NAME`. |
| `019bcd0` | **Decision 9.** `unpair`: each arm yields its result; one `forget_plugin_switches` after the branch. |
| `372b43c` | **Decision 9.** `plugin_blocking` no longer re-checks identity and pair. |
| `24b6f5b` | **Decision 9.** CLI help: the plugin argument's help names the device argument — `rust-connect plugins <device-id>`. |
| `c4892fa` | **Decision 9.** CHANGELOG moves as given; ROADMAP lists `plugins` and `plugin`; the mpris doc line sits over `MPRIS_SERVICE_PREFIX` again. |
| `b006cde` | The shareinputdevices gate's comment follows what the event now says. No code. |
| `a67ed37` | The unreadable-file warning's `error` field carries the error's own text. |
| `e235f0d` | Test fixture: the activation test's settings event carries the state it is broadcast for. It had said "on" for the step that turns the plugin off. |
| (this) | FINDINGS.md. |

### Where each decision landed

1. `src/plugins/switches.rs` (`transition`, `begin_transition`),
   `src/services/plugin_switch.rs` (`set_plugin_switch`,
   `bring_a_connected_device_in_line`).
2. `src/device/types.rs` (the variant), `src/services/plugin_switch.rs`,
   `src/api/sse.rs` (sample and wire test). The shareinputdevices gate
   already matched with `{ .. }` and still does.
3. `src/plugins/switches.rs` (`load`, `set_aside`, `Loaded`,
   `save_blocked`, `allow_save`, `SAVE_REFUSED`, `save`).
4. `src/plugins/switches.rs` (`state`), `src/api/handlers/plugins/switches.rs` (`of`).
5. `src/api/handlers/plugins/switches.rs` (handler and spec).
6. `src/api/handlers/plugins/clipboard.rs`,
   `src/api/handlers/plugins/notification.rs` (`dismiss_notification`,
   `send_notification`'s doc comment),
   `src/plugins/shareinputdevices/mod.rs` (activation relay).
7. `src/plugins/systemvolume/mod.rs`, `src/plugins/systemvolume/provider.rs`.
8. `src/api/handlers/share.rs` (handler and spec), `src/plugins/share.rs` (`PLUGIN_NAME`).
9. `src/plugins/mpris/mod.rs`, `src/protocol/connection/mod.rs`,
   `src/protocol/pairing/mod.rs`, `src/cli/mod.rs`, `CHANGELOG.md`, `ROADMAP.md`.

### The 22 new tests

| File | Tests |
|---|---|
| `src/plugins/switches_tests.rs` | 4: `state` answers on/off and its source; the settings file can sit under a directory that is not UTF-8; a broken file is set aside and the next change writes a fresh one; a broken file that cannot be moved blocks saving until restart |
| `src/services/plugin_switch.rs` | 3: a source-only change is announced without a hook; overlapping changes leave the plugin where the last switch says; overlapping changes run their hooks in the order of their changes |
| `src/api/sse.rs` | 1: the settings frame names the plugin and its state |
| `src/plugins/shareinputdevices/mod.rs` | 1: the activation relay is judged by this plugin's switch |
| `src/api/handlers/share.rs` | 2: refused before the upload while the plugin is off; still refused at the send when the plugin goes off during the upload |
| `src/plugins/systemvolume/mod.rs` | 4: synced again after off/on; a pass while off drops the phone from the record; the running loop syncs again after the disconnect hook; the hook drops only that phone |
| `src/protocol/pairing/tests.rs` | 1: an unpair that only finishes a leftover certificate forgets the switches |
| `tests/plugin_switches_api.rs` | 6: a change that cannot be saved is 500; the spec's 404 and 500 on the PUT; the clipboard reaches only the plugin's devices; the dismissal follows the notification plugin's switch; the spec's 400 and 503 on the file share; a notification is sent while either sender is on. One rename: `put_an_unknown_plugin_is_400` → `put_an_unknown_plugin_is_404`. |

Tests that changed, and why:

- `a_change_that_changes_nothing_tells_no_one` (kept, as the brief asks):
  the device's own answer has to be "on" before a second "on" changes
  nothing, because the first "on" now moves the source and is announced.
- `a_change_is_announced_on_the_device_event_bus`,
  `a_paired_device_that_is_not_connected_gets_no_hook`,
  `switching_on_while_paired_and_connected_connects_the_plugin_once`:
  the helper that reads the event now checks the plugin and the state.
- `test_sync_peers_reaches_only_the_devices_the_plugin_is_on_for`: the
  record is a mutex now.
- `gate_re_evaluates_on_a_plugin_settings_change` and
  `tests/shareinputdevices_m4_peer_gated_activation.rs`: the event has two
  more fields.
- `tests/cli_integration.rs::test_plugin_surfaces_the_daemons_error`: the
  mock answers what the daemon now answers (404 `PLUGIN_NOT_FOUND`). The
  CLI itself does not branch on a status and did not change.
- `src/cli/mod.rs::test_plugin_subcommands_say_what_they_do`: the help
  string, red first, then green.

### Strings

`TODO-COPY`: none. Every customer-facing string is the brief's, copied:

- 404 description "Device or plugin not found"; 500 "The setting could not
  be saved"; 400 "The device does not take this packet type"; 503 "The
  device is not connected".
- "plugin-settings.json could not be read; fix or remove it".
- The `send_notification` doc comment, the CLI help line, the three
  CHANGELOG bullets, the ROADMAP names.

Reused, because the brief gives no message for it: the warn line's message
is the one the two old blocks already had ("Could not read the per-device
plugin switches; starting with none"). For a file that could not be moved
the same line is emitted, with `rename_error`; it does not say that saving
is now refused. The field names `moved_to` and `rename_error` are mine.

README: nothing to do. It does not mention a 400 for an unknown plugin.

Not written, and what a follow-up needs from the brief: CHANGELOG lines
for this lane's other user-visible changes (the 404, the event's two
fields, the clipboard counts, the set-aside file, the early 409, the
re-sync) — the brief lists only the moves.

## How it was verified

### Method

Test first for every behaviour. Where the test could not compile against
the missing behaviour (a new method), a stub with a wrong answer stood in
so that the red was the test's own assertion and not the compiler. Each
step was run red, then green, then broken on purpose. All fifty mutations
were then run again in one go against `a67ed37` (a clean tree; `e235f0d`,
which followed, changes one integration-test fixture and no code), each
restoring the file before the next.

Commands, with the shell as the sandbox hands it out:

```
cargo test --locked --lib <filter>
cargo test --locked --test plugin_switches_api <filter>
env -u HTTPS_PROXY -u https_proxy -u HTTP_PROXY -u http_proxy -u ALL_PROXY -u all_proxy \
    cargo test --locked --test cli_integration
```

The `env -u` is for the CLI suite only: the sandbox exports `HTTPS_PROXY`,
and the CLI's HTTP client sends its loopback requests through that proxy,
which answers 403. The suite fails on the base for the same reason.

### Red, then green — the claim's own scenario

| Behaviour | Test | Before the change | After |
|---|---|---|---|
| D4 `state` | `plugins::switches_tests::state_is_the_enabled_answer_and_where_it_comes_from` | against a stub answering `(true, Default)`: `left: (true, Default)` / `right: (false, Config)` | ok |
| D2 source-only change announced | `services::plugin_switch::tests::a_change_that_only_moves_the_source_is_announced_without_a_hook` | `the event names the plugin and whether it is on` / `left: None` / `right: Some(("recorder", true))` | ok |
| D2 nothing-changed PUT tells no one | `…::a_change_that_changes_nothing_tells_no_one` | `the first change moved the source and said so` / `left: None` | ok |
| D1 last hook follows last switch | `…::overlapping_changes_leave_the_plugin_where_the_last_switch_says` | `round 0: the last hook follows the last switch` / `left: Some(false)` / `right: Some(true)` | ok, 50 rounds on two worker threads, 12 runs out of 12 |
| D3 non-UTF-8 directory | `plugins::switches_tests::the_settings_file_can_sit_under_a_directory_that_is_not_utf8` | `set: Io(Os { code: 2, kind: NotFound, message: "No such file or directory" })` | ok |
| D3 broken file set aside | `…::a_broken_settings_file_is_set_aside_and_the_next_change_writes_a_fresh_one` | `the broken file is not left where the next save would write over it` | ok |
| D3 unmovable file blocks saving | `…::a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` | `set is refused: ()` — the old code wrote over the file once the directory was writable again | ok |
| D5 unknown plugin is 404 | `plugin_switches_api::put_an_unknown_plugin_is_404` | `left: 400` / `right: 404`, body `"code":"INVALID_REQUEST","message":"Invalid API request: Plugin not found: no-such-plugin"` | ok |
| D5 spec 404 and 500 on the PUT | `…::the_spec_documents_the_switch_puts_404_and_500` | `404: … "description":"Device not found"` / `right: "Device or plugin not found"` | ok |
| D6 clipboard | `…::setting_the_clipboard_reaches_only_the_devices_the_plugin_is_on_for` | `left: {"devices": 2, "failed": 1, "sent": true}` / `right: {"devices": 1, "failed": 0, "sent": true}` | ok |
| D6 dismissal | `…::a_dismissal_follows_the_notification_plugins_switch_alone` | `left: 200` / `right: 409` (with a second sender in the index) | ok |
| D6 activation relay | `shareinputdevices::tests::test_the_activation_relay_is_judged_by_this_plugins_switch` | `the announcement reaches it: Elapsed(())` after 5 s | ok |
| D7 synced again | `systemvolume::tests::test_a_phone_the_plugin_was_switched_off_for_is_synced_again` | `switched off and on, the phone is sent the initial sink list again: Elapsed(())` after 5 s | ok |
| D8 refused before the upload | `api::handlers::share::tests::a_file_share_is_refused_before_the_upload_while_the_plugin_is_off` | `the upload was read first, with 7 permits free` (8 − 1) | ok |
| D8 spec 400 and 503 | `…::the_spec_documents_the_file_shares_400_and_503` | `400: null` / `right: "The device does not take this packet type"` | ok |
| D9 CLI help | `cli::tests::test_plugin_subcommands_say_what_they_do` | `left: Some("Plugin name, as listed by `rust-connect plugins`")` | ok |

All of them are green together on the final tree: the lib target runs
1621 tests, `plugin_switches_api` 16 (Gates).

The rename-impossible case was exercised, not skipped: the test stands
down on a process that writes into a read-only directory, and this one
does not (the pre-change run failed at `set is refused`, which is after
the stand-down).

Of the 22 new tests, 13 — and the rename — were watched red and then
green, as in the table. The other nine are not red-first tests, and are
not counted as such.

Six were green before the change they sit next to. They are pins:

- `api::sse::tests::test_render_sse_plugin_settings_changed_names_the_plugin_and_its_state`.
  The wire shape is what the enum's derive produces; there is no state in
  which the fields exist and serialize differently, short of a renamed key
  (D2-M5, D2-M6 do exactly that).
- `plugin_switches_api::put_a_change_that_cannot_be_saved_is_500`: the 500
  the new spec line describes was already what the route answered.
- `plugin_switches_api::a_notification_is_sent_while_either_plugin_that_sends_the_type_is_on`:
  pins the "no behaviour change" of decision 6; red under the change the
  brief forbids (D6d-M1).
- `api::handlers::share::tests::a_file_share_is_still_refused_at_the_send_…`:
  pins the send-time check the brief says to keep.
- `systemvolume::tests::test_a_pass_while_the_plugin_is_off_drops_the_phone_from_the_record`:
  pins the pass's own pruning, which the fix keeps.
- `protocol::pairing::tests::test_unpair_with_a_leftover_certificate_forgets_the_device_plugin_switches`:
  written before the unpair refactor. That arm had no test, and the
  collapse of three calls into one could have lost it.

Three were written after the change that makes them pass, so they have
no pre-change run:

- `systemvolume::tests::test_a_disconnect_hook_drops_only_that_phone_from_the_record`
  and `…::test_the_subscribe_loop_syncs_a_phone_again_after_the_disconnect_hook`:
  red with the hook's removal gone (D7-M1 lists both), the second also
  with the loop handed a record of its own (D7-M2), the first also with
  the hook forgetting every device (D7-M4).
- `services::plugin_switch::tests::overlapping_changes_run_their_hooks_in_the_order_of_their_changes`:
  red with the guard dropped (D1-M1) and with it released before the
  hooks (D1-M3) — the mutation the brief's own test survives.

### Mutations

Fifty, against `a67ed37`. **48 killed, 2 survived** (both equivalent). The
brief's own named mutations — "drop the guard" and "on_disconnected stops
removing" — are D1-M1 and D7-M1.

Two of the kills are from a rerun; neither first run was a result:

- **D4-M1** did not compile as I first wrote it (`contains(plugin)` where
  the slice wants `&plugin`). That is not a kill. Rerun corrected:
  `left: (true, Default)` / `right: (false, Config)` — killed.
- **D9-M3** passed two filters to cargo in the first run, and cargo ran
  nothing (`exit 1`). Rerun with one filter: `15 passed; 4 failed`.

The tree was clean after the run (`# clean tree afterwards: True`).

| # | Mutation | Result | Killed by |
|---|---|---|---|
| D1-M1 | the transition guard is dropped | killed | `overlapping_changes_leave_the_plugin_where_the_last_switch_says`; `overlapping_changes_run_their_hooks_in_the_order_of_their_changes` |
| D1-M2 | the guard is taken after the old state was read and the new one saved | killed | `overlapping_changes_leave_the_plugin_where_the_last_switch_says`; `overlapping_changes_run_their_hooks_in_the_order_of_their_changes` |
| D1-M3 | the guard is released before the hooks and the broadcast | killed | `overlapping_changes_run_their_hooks_in_the_order_of_their_changes` |
| D2-M1 | the hooks also run when only the source moved | killed | `a_change_that_changes_nothing_tells_no_one`; `a_change_that_only_moves_the_source_is_announced_without_a_hook` |
| D2-M2 | the event goes out only when on/off changed | killed | `a_change_that_changes_nothing_tells_no_one`; `a_change_that_only_moves_the_source_is_announced_without_a_hook` |
| D2-M3 | the event goes out only when the source changed | killed | `switching_on_while_paired_and_connected_connects_the_plugin_once` |
| D2-M4 | the event names the device where the plugin belongs | killed | `a_change_is_announced_on_the_device_event_bus`; `a_change_that_changes_nothing_tells_no_one`; `a_change_that_only_moves_the_source_is_announced_without_a_hook`; `a_paired_device_that_is_not_connected_gets_no_hook`; `switching_on_while_paired_and_connected_connects_the_plugin_once` |
| D2-M5 | the wire key of the state is renamed | killed | `test_render_sse_plugin_settings_changed_names_the_plugin_and_its_state` |
| D2-M6 | the wire key of the plugin is renamed | killed | `test_render_sse_plugin_settings_changed_names_the_plugin_and_its_state` |
| D2-M7 | the SSE kind of the event is misnamed | killed | `test_all_kinds_matches_kind_fn_samples` |
| D3-M1 | the temp path is built from the lossy display again | killed | `the_settings_file_can_sit_under_a_directory_that_is_not_utf8` |
| D3-M2 | a broken file is not moved aside (the rename is skipped) | killed | `a_broken_settings_file_is_set_aside_and_the_next_change_writes_a_fresh_one`; `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D3-M3 | a move that fails does not block saving | killed | `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D3-M4 | forget_device saves over the unreadable file | killed | `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D3-M5 | the kept copy is named .old- instead of .bad- | killed | `a_broken_settings_file_is_set_aside_and_the_next_change_writes_a_fresh_one`; `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D3-M6 | no warning when the file was set aside | killed | `a_broken_settings_file_is_set_aside_and_the_next_change_writes_a_fresh_one`; `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D3-M7 | the kept copy carries no time stamp | killed | `a_broken_settings_file_is_set_aside_and_the_next_change_writes_a_fresh_one`; `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D3-M8 | the refused save says something else | killed | `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D3-M9 | set no longer asks whether saving is allowed | killed | `a_broken_settings_file_that_cannot_be_moved_blocks_saving_until_restart` |
| D4-M1 | state ignores the override and the config lists | not a kill (my mutation did not compile) | rerun corrected: `left: (true, Default)` / `right: (false, Config)` — killed |
| D4-M2 | the row reports the plugin's default as its state | killed | `get_reports_where_each_plugins_state_comes_from`; `put_round_trips` |
| D5-M1 | an unknown plugin is wrapped in a 400 again | killed | `put_an_unknown_plugin_is_404` |
| D5-M2 | the 404 description names the device only | killed | `the_spec_documents_the_switch_puts_404_and_500` |
| D5-M3 | the 500 is not in the spec | killed | `the_spec_documents_the_switch_puts_404_and_500` |
| D5-M4 | the message does not name the plugin | killed | `put_an_unknown_plugin_is_404` |
| D6a-M1 | the targets are every connected device again | killed | `setting_the_clipboard_reaches_only_the_devices_the_plugin_is_on_for` |
| D6a-M2 | the send goes back to the type gate (equivalent: the targets are already filtered by the same switch) | **survived** | — |
| D6a-M3 | devices counts failures instead of targets | killed | `setting_the_clipboard_reaches_only_the_devices_the_plugin_is_on_for` |
| D6b-M1 | the dismissal goes back to the type gate | killed | `a_dismissal_follows_the_notification_plugins_switch_alone` |
| D6b-M2 | the dismissal names another plugin | killed | `a_dismissal_follows_the_notification_plugins_switch_alone` |
| D6c-M1 | the activation relay goes back to the type gate | killed | `test_the_activation_relay_is_judged_by_this_plugins_switch` |
| D6c-M2 | the activation relay names another plugin | killed | `test_the_activation_relay_is_judged_by_this_plugins_switch` |
| D6d-M1 | the notification route moves to the notification plugin's own switch (the change the brief forbids) | killed | `a_notification_is_sent_while_either_plugin_that_sends_the_type_is_on` |
| D7-M1 | on_disconnected stops removing the device | killed | `test_a_disconnect_hook_drops_only_that_phone_from_the_record`; `test_a_phone_the_plugin_was_switched_off_for_is_synced_again`; `test_the_subscribe_loop_syncs_a_phone_again_after_the_disconnect_hook` |
| D7-M2 | the loop is handed a record of its own | killed | `test_the_subscribe_loop_syncs_a_phone_again_after_the_disconnect_hook` |
| D7-M3 | a pass no longer drops non-targets from the record | killed | `test_a_pass_while_the_plugin_is_off_drops_the_phone_from_the_record` |
| D7-M4 | the hook forgets every device, not the one that left | killed | `test_a_disconnect_hook_drops_only_that_phone_from_the_record` |
| D8-M1 | the early refusal is gone (refusal at the send only) | killed | `a_file_share_is_refused_before_the_upload_while_the_plugin_is_off` |
| D8-M2 | the refusal sits after the upload | killed | `a_file_share_is_refused_before_the_upload_while_the_plugin_is_off` |
| D8-M3 | the early refusal answers 400 INVALID_REQUEST | killed | `a_file_share_is_refused_before_the_upload_while_the_plugin_is_off` |
| D8-M4 | the early refusal asks another plugin's switch | killed | `a_file_share_is_refused_before_the_upload_while_the_plugin_is_off` |
| D8-M5 | the send's refusal is reported as a 500 again | killed | `a_file_share_is_still_refused_at_the_send_when_the_plugin_goes_off_during_the_upload` |
| D8-M6 | the 400 line is not in the spec | killed | `the_spec_documents_the_file_shares_400_and_503` |
| D8-M7 | the 503 line is not in the spec | killed | `the_spec_documents_the_file_shares_400_and_503` |
| D8-M8 | the refusal sits after the permit was taken (no seam sees the permit) | **survived** | — |
| D9-M1 | the one forget call after the branch is dropped | killed | `test_delete_device_forgets_the_device_plugin_switches`; `test_delete_of_a_never_paired_device_forgets_its_switches`; `test_unpair_forgets_the_device_plugin_switches`; `test_unpair_forgets_the_device_plugin_switches`; `test_unpair_with_a_leftover_certificate_forgets_the_device_plugin_switches` |
| D9-M2 | only a paired device's switches are forgotten | killed | `test_delete_of_a_never_paired_device_forgets_its_switches`; `test_unpair_with_a_leftover_certificate_forgets_the_device_plugin_switches` |
| D9-M3 | the branch's result is replaced by Ok | killed | (first run passed a second filter to cargo; rerun with one: 4 tests red — see note) |
| D9-M4 | the plugin gate stops exempting identity and pair | killed | `test_send_packet_exempts_identity_and_pair_from_the_plugin_gate`; `test_send_packet_from_exempts_identity_and_pair` |
| D9-M5 | the plugin argument's help goes back to naming no device | killed | `test_plugin_subcommands_say_what_they_do` |

The two survivors, and why they are equivalent:

- **D6a-M2** — the clipboard route's send goes back to the type gate. The
  targets already come from `connected_device_ids_with`, which applies
  the same switch, and clipboard is the only declared sender of
  `kdeconnect.clipboard`. `send_packet` and `send_packet_from` name the
  same plugin in every state a request can be in.
- **D8-M8** — the file share's refusal sits after the permit was taken.
  The permit is released when the handler returns, and nothing else
  happens in between; the only seam the test has is the body, which is
  not read either way. Harmless, and unobservable. The brief allowed for
  this ("check whichever the test seam can see"); the seam that was
  there is the upload, and it is checked.

### Gates — `e235f0d`, clean tree

```
$ cargo fmt --check
exit=0
$ cargo build --locked
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.80s
exit=0
$ cargo clippy --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 11.33s
exit=0
$ cargo clippy --all-targets --all-features --locked -- -D warnings    (the form CI runs)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.11s
exit=0
```

`cargo test --no-fail-fast`:

| Tree | Environment | Result |
|---|---|---|
| base `8f8fd5b` | as the sandbox hands it out (`HTTPS_PROXY` set) | exit 101 — 1838 passed, 25 failed, 4 ignored |
| `e235f0d` | as the sandbox hands it out | exit 101 — 1860 passed, 25 failed, 4 ignored |
| `e235f0d` | proxy variables unset | exit 101 — 1884 passed, 1 failed, 4 ignored; 39 of 40 targets ok |

The 22 new tests are the difference between the first two rows.

What fails, and why it is not this lane:

- `tests/cli_integration.rs` — 24 of 26, each with
  `cannot reach daemon at http://127.0.0.1:…: CONNECT proxy failed:
  proxy server responded 403/403`. The sandbox exports `HTTPS_PROXY`, and
  the CLI's HTTP client sends its loopback requests through it. With
  `HTTPS_PROXY`, `https_proxy`, `HTTP_PROXY`, `http_proxy`, `ALL_PROXY`
  and `all_proxy` unset the suite is 26 passed; 0 failed. The base fails
  the same 24.
- `tests/clipboard_x11.rs` —
  `x11_backend_roundtrips_with_independent_xclip … FAILED`, `Xvfb exited
  without a display (wrote "")`. The brief says this fails on main too. I
  did not build main to confirm: the sandbox allows writes only in the
  clone and the build directory, so there was nowhere to check it out.
  What I did run is Xvfb itself, with the test's arguments:
  `_XSERVTransmkdir: Owner of /tmp/.X11-unix should be set to root`, a
  backtrace, and exit. `/tmp/.X11-unix` here belongs to uid 1000. That is
  before any rust-connect code runs.

No test fails on `e235f0d` that passed on the base: the sorted list of
failing test names is the same in both runs.

`cargo fmt --check` on `8f8fd5b` itself exits 1 — two lines in
`src/plugins/registry.rs` (`switches.set("d1", "recorder", false).await.expect(…)`).
`db3bd8f` is that reformat and nothing else.

### Not verified

- **MSRV 1.91.** Only 1.97.1 is installed, so `cargo +1.91 check` could
  not run. The one thing this lane adds with a floor of its own is
  `usize::is_multiple_of` in a test, stable since 1.87 as I remember it —
  not checked here.
- **A real peer.** Nothing was run against a phone or KDE Connect.
- **The web UI.** Not exercised. It does not call the plugin routes or
  act on the settings event (`src/api/ui/index.html`: no `/plugins`, no
  `plugin_settings`); it reads `payload.type || payload.event_type` and
  ignores kinds it does not know.
- **The broken-pipe behaviour is known from a scratch test** (critique 1),
  not from a committed one. It would be a committed failing test today.
- **Name collision of `.bad-<seconds>`** (critique 3): reasoned, not
  reproduced.
- **`sync_peers` against a hook that lands mid-send** (critique 7, first bullet):
  reasoned, not reproduced.

## Critique — blunt

**1. Decision 8 fails fast past the point where the CLI can hear it.**

The route returns before it polls the body. hyper's rule for a request
body the handler dropped is, in its own words, "If the read side can be
cheaply drained, do so. Otherwise, close." (`proto/h1/conn.rs`,
`poll_drain_or_close_read`, hyper 1.13.1). A body that is not already in
the socket buffers is not cheaply drained: the daemon writes the 409 and
closes. A client that is still writing gets a broken pipe.

Measured with a scratch test, deleted after the run. It builds an
`AppState`, calls `init_plugins`, gives it one live link (`accept_test` on
the far end, `connection_manager.connect` on the near one), switches
share off for the device, serves `build_router(state)` with `axum::serve`
on `127.0.0.1:0`, and calls the CLI's own `ApiClient::post_file` with
sparse files of growing size:

```
PROBE-CLI    0 MiB … Err(Api("PLUGIN_DISABLED: plugin 'share' is turned off for this device"))
PROBE-CLI    1 MiB … Err(Api("PLUGIN_DISABLED: plugin 'share' is turned off for this device"))
PROBE-CLI    8 MiB … Err(Unreachable("cannot reach daemon at http://127.0.0.1:…/share/send?filename=x.bin: io: Broken pipe (os error 32)"))
PROBE-CLI   40 MiB … Err(Unreachable("… io: Broken pipe (os error 32)"))
PROBE-CLI  200 MiB … Err(Unreachable("… io: Broken pipe (os error 32)"))
```

The CLI prints that with `is the daemon running? systemctl --user status
rust-connect` under it and exits 2, for a daemon that is up and answered.
On the base, by reading the handler, this case read the whole upload and
then let the send's 409 through, which the CLI reported. So the decision
trades a slow right answer for a fast wrong one, for any file over a few
MiB.

The tests do not see it. The in-module test hands the handler an
in-memory body; the route tests send five bytes.

The same scratch run shows the defect is older than the lane for the
route's other early answer: with no link and the plugin on, 8 MiB through
the CLI client is `Unreachable(… Broken pipe)` where 1 MiB gets
`INVALID_REQUEST: Invalid API request: Device is not connected`. Decision
8 moves "plugin off" out of the group that was answered correctly.

Two ways out. Neither is in the brief, so neither is done:

- The CLI's `post_file` sends `Expect: 100-continue`. The daemon already
  cooperates: a raw socket that sends the headers with that header and
  waits gets `HTTP/1.1 409 Conflict` (632 bytes) in 5 ms for 8 MiB and
  1 ms for 200 MiB, and sends no body. ureq 3.6.0 waits for the 100 up to
  `timeout_await_100` (one second by default) and uploads anyway when it
  expires, so a daemon that never says 100 costs a second, not the
  upload.
- Or the CLI reads the `share` row from `GET …/plugins` before uploading.

**2. The spec lines of decision 8, and the premise under them.**

"matching the share/text and share/url siblings' wording where they have
it": neither sibling has it. `share/text` documents 400 "Invalid request",
`share/url` 400 "Invalid or disallowed URL", and neither lists a 503 — on
this branch and on `main`. With nothing to match, the brief's strings went
in, and they describe the route only in part:

- 503 "The device is not connected". A device that is not connected at
  the check answers **400** `INVALID_REQUEST`, as it did before and as
  every other route does. The 503s are a link that drops between the
  check and the send, no local address on the link, an upload that times
  out, a send timeout, and "Too many concurrent file transfers". The
  spec will tell a client that 503 means "not connected" and that 400
  does not.
- 400 "The device does not take this packet type". Also the status for a
  disconnected device, a bad device id, an invalid filename, an empty
  body, a malformed multipart body and an upload over the cap.

To settle it, either reword the two lines, or make this one route answer
503 for a disconnected device — out of step with the rest of the API.
Both need a decision and strings.

**3. Decision 3.**

- *A file that cannot be read is not a corrupt file.* The brief treats
  "cannot be read or parsed" alike. A permission problem on
  `plugin-settings.json` now ends with the file renamed to `.bad-…` and
  every per-device switch on its default for that run. The switches are
  "kept" where nothing reads them, and `GET …/plugins` shows defaults.
  Before, they were lost at the next change; now they are ignored at
  once, behind one warn line. A read error deserves the treatment the
  brief gives a file that cannot be moved: leave it, refuse to save.
- *"fix or remove it" does not do what it says.* After the user fixes or
  removes the file, every PUT keeps answering that message until the
  daemon restarts, and the message says nothing about a restart. The flag
  is set once at load. Retrying the set-aside at the next save would make
  the message true and drop "until restart" altogether.
- *Loud where it does not matter.* `forget_device` refuses before it
  checks whether the device had anything to forget, so while the file is
  stuck every unpair logs `plugin_settings_save_failed`, for devices with
  no switches too.
- *400 for a server-side condition.* Decision 5 documents 500 "The
  setting could not be saved". A save refused by decision 3 is
  `Error::InvalidRequest`: 400. A client cannot tell "your request is
  bad" from "the daemon's settings file is stuck" by status, only by
  reading the message.
- *The kept copy can overwrite an older one.* The name is
  `.bad-<unix seconds>` and `rename` replaces its target. Two loads in
  one second, or a clock that steps back, lose the earlier copy without a
  word. One load per process makes that rare, not impossible.
- The temp-path change is not cosmetic: under a data directory whose name
  is not UTF-8, no switch could be saved at all.

**4. Decision 1.**

- *One lock, every device, across the hooks.* `apply_to_connected_device`
  runs the plugin's hooks under the guard. sftp's unmount is bounded by
  `MOUNT_TIMEOUT`, 10 s. For those 10 s no switch can be changed for any
  device, and every PUT in that window is a request future waiting on a
  lock with no timeout. "PUTs are rare" speaks to contention, not to what
  one slow teardown does to the rest.
- *Not reentrant, and nothing stops a caller.* tokio's `Mutex` waits
  forever on itself. No plugin reaches `set_plugin_switch` today (the one
  caller outside its own file is the PUT handler). A plugin that one day
  asks for a switch change from inside a hook will hang every PUT after
  it, with no error.
- *An unpair is a switch change and is not under the lock.*
  `forget_device` takes only the save lock. A PUT holding the guard and an
  unpair landing inside it end with hooks run for a state that no longer
  exists. It heals at the next disconnect, and it is a hole in "end to
  end".
- *The brief's test sees half the design.* "Drop the guard" is killed by
  the brief's test. The design also holds the guard "through … the hooks
  and the broadcast", and that is not pinned: D1-M3, the guard dropped
  right after the state is read back, leaves the brief's test green in
  every round, because the first change's hook finishes before the second
  change's file save does. The second test gives the teardown 20 ms and
  kills it. Anyone trusting the brief's test alone is trusting half of
  what the lock is for.
- *Where the race is.* On the default single-threaded runtime the
  mutation fails in round 0 every time, by interleaving at awaits. On two
  worker threads — what the committed tests use — a probe that counts the
  failing rounds gave 44, 50, 50, 50 and 50 of 50 without the guard, and
  12 green runs of 12 with it.

**5. Decision 6.**

- *The dismissal and the activation relay fix nothing a user can see.*
  `kdeconnect.notification.request` has one declared sender, `notification`;
  `sendnotifications` declares that type *incoming*
  (`sendnotifications.rs:284`). `kdeconnect.shareinputdevices.request` has
  one, `shareinputdevices`, and the relay's target list is already
  filtered by that plugin's switch. For both, the type gate and the plugin
  gate name the same plugin in every state the daemon can reach. The
  brief's note for `send_notification` — "declared by both notification
  and sendnotifications" — is true of `kdeconnect.notification`, not of the
  request type the dismissal sends; the two were run together. The changes
  are right by construction and I made them. They are consistency, not a
  bug fix.
- *So their tests are honest about a fiction.* `a_dismissal_follows_…` and
  `test_the_activation_relay_…` each put a second sender into the index so
  that the two gates can disagree. That sender does not exist in the
  daemon; the test comments say so. They pin the rule — a sender names its
  plugin — and are the first to fail if the index grows a sender, which is
  the only case in which the code change matters.
- *The deferred question is the user-visible one.* `POST
  …/notification` sends while either plugin is on. A user who turns
  `sendnotifications` off to stop notifications reaching the phone finds
  the route still works. That is the one route in the list where "which
  switch is this?" has an answer a user would give, and it is the one left
  open.
- *The clipboard's `sent`.* `devices` and `failed` are honest now. `sent`
  is still `true` with `devices: 0` when the plugin is off for every
  connected device. Before it was `sent: true, failed: N`, which was
  worse.

**6. Decision 2.** The event is more specific and more frequent: one per
source-only change, one per plugin. Its one subscriber that acts on it,
the shareinputdevices gate, ignores both new fields and re-evaluates on
all of it, as the brief allows. Nothing reads `plugin` or `enabled` yet.

The fixture hazard is real. Updating by hand the one test that broadcasts
the event, I hard-coded `enabled: true` into both of its uses; the second
turns the plugin off. Every test stayed green, because nothing looks at
the field. `e235f0d` corrects it. A gate narrowed with the new fields
would be the point where such a fixture starts to lie.

**7. Decision 7.** The hook is the fix, and it covers the case the brief
names. What it does not:

- `sync_peers` checks `contains` and, two awaits later, `inserts`. A
  disconnect hook that lands in between removes the device before the
  loop puts it back, and it stays marked synced until a pass finds it off.
  The window is two sends long. Not closed, not reproduced.
- `sync_peers` and `push_local_state` have no pairing filter (there before
  this lane): the sink list goes to any connected device the plugin is on
  for, paired or not.
- It is the provider side only. The controller side already dropped its
  sinks on disconnect.

**8. Decisions 4, 5 and 9.** Small, and broken where they would break.
`default_enabled` is not redundant with `state`; the brief's "drop it if"
does not apply. For 5: a client that matched 400 on an unknown plugin now
gets 404. The CLI does not branch on a status and the bundled UI does not
call the route, so nothing in the repo breaks; an external client might.
For 9: the `unpair` collapse is a reorder in disguise — for a paired
device the switches are now dropped *after* the `Unpaired` broadcast. The
gate's decision is the same either way, since the device is out of the
paired set by then. One visible difference: with a device-level override
turning shareinputdevices on, the gate now logs
`shareinputdevices_unpaired_capable_peer_excluded` once for the device
the user just unpaired, where the already-dropped override kept it
silent. Harmless, and not nothing.

**9. No changelog line for most of it.** The brief asked for three moves
and got three. The 404, the event's two fields, the clipboard counts, the
set-aside file, the early 409 and the re-sync are user-visible and
unmentioned, because writing lines for them means writing customer-facing
words the brief did not give.

**10. What I tried to break and could not.** The two surviving mutants
above. And the green state of the overlap tests: twelve consecutive runs
on two worker threads, no flake. `is_multiple_of` aside, nothing here
needed an API younger than the crate's floor, by reading; the floor itself
could not be compiled.
