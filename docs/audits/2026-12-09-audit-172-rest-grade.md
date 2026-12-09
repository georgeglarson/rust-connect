# FINDINGS — grade of the `rest` audit (OpenProject #172)

Graded: `docs/audits/audit-172-rest-auditor.md` (the auditor's record, written on `e61076e`,
moved unchanged in `7380447`) against the auditor's brief as quoted in the grading task.
Grading base: `7ff86ab`.

## What changed

- Commit `7380447` — `git mv FINDINGS.md docs/audits/audit-172-rest-auditor.md`, alone.
  `git show --name-status -M 7380447` prints `R100`; the blob is `aa86e1ed` before and after.
- This file, in the commit after it.
- No source, test or config file was touched: apart from this file, the diff from `e61076e` is
  the moved record and nothing else.
- Outside the clone: two builds, one clippy run and one test build in `CARGO_TARGET_DIR`;
  scratch scripts and daemon runs under `/tmp/grade-scripts` and `/tmp/grade-run` (XDG dirs
  pointed there).
- One write outside the clone and the build directory, reverted. Running an existing unit test
  (`bootstrap::tests::test_load_config_applies_explicit_file`, `src/bootstrap.rs:309-331`, which
  goes through `load_config` → `AppSettings::new()` → `ensure_api_key`) created
  `~/.local/share/rust-connect/api_key` in this sandbox's home, because that test does not
  isolate the data dir and my shell had no `RUST_CONNECT_DATA_DIR`. I matched the directory's
  birth time to the test run, then removed the file and the directory it had created.
- No customer-facing string was written. TODO-COPY: none in this tree; the fix for rest-g3
  would need a CLI message the brief does not give.

## Grades

```
rest-1   SEVERITY-WRONG  LOW   The code is as described (src/api/handlers/plugins/notification.rs:98) and the dev build does panic, but the shipped build wraps: [profile.release] (Cargo.toml:152-156) sets no overflow-checks and both packaging scripts build --release (packaging/install-user-service.sh:22, packaging/build-deb.sh:38); the release binary answered 200 to page=limit=2^64-1. The sender must hold the API key on the loopback bind (src/config/settings.rs:16, src/services/service_manager.rs:452, src/api/middleware.rs:166-183), and the wrapped value is only an iterator skip (notification.rs:100): no task dies, no state changes. Fix: saturating_mul plus a clamp is right for a Part A site and does fix it (none of the three Part B shapes applies, as the row says).
rest-2   SEVERITY-WRONG  LOW   Same code and same facts as rest-1 at src/api/handlers/plugins/sms.rs:78 (release binary: 200; dev binary: handler panic). Same fix verdict.
rest-3   SEVERITY-WRONG  LOW   Real: with an unwritable data dir the real registry's upsert_device and remove return Ok, print no WARN, and save_to_disk() fails with "Permission denied" (probe). But the trigger is local disk, the brief's LOW clause, not a peer; the file is a cache of truly-paired records (src/device/registry.rs:351-356) that the next discovery rewrites; a transient failure is repaired by the next save (probe step 2); and a persistent one is logged at shutdown (src/services/service_manager.rs:95-97), so "nothing anywhere says so" is false for the case that outlives the run. Fix (log at warn, keep the default) is allowed and works; it will warn once per discovery datagram while the disk stays broken (registry.rs:218-219).
rest-4   WRONG  —   "no mention of the surviving link" is false: disconnect() logs it before returning Ok(false), info!(... stale_generation = generation, current_generation = handle.generation, event = "stale_disconnect" ...) at src/protocol/connection/mod.rs:890-896, which is exactly the fix the row proposes. The site is HANDLED-ELSEWHERE, not SWALLOWED. What remains is not a Part B finding: the teardown is one-shot, and an unpaired device's live link is handled at src/protocol/connection_loop.rs:316-346 (packets dropped, pair:false sent once).
rest-5   CONFIRMED  MEDIUM   Verified through the real plugin: after a kdeconnect.clipboard.connect with timestamp i64::MAX, three update_content(None, .., None) calls (the handler's call, src/api/handlers/plugins/clipboard.rs:107-110) left get_content() at the phone's text; an honest timestamp does not block. Gate at src/plugins/clipboard.rs:910-914, baseline written from the peer at :691-704. A paired phone can trigger it and nothing is logged: MEDIUM. One overstatement: "permanently". A local clipboard change (:651) or a plain kdeconnect.clipboard packet (:677) resets the baseline. Fix (log at warn with the ids) is allowed; it removes the silence, nothing more.
rest-6   SEVERITY-WRONG  LOW   The code is as described (src/config/settings.rs:140-147): an unreadable api_key was replaced by a fresh UUID and no log line named the read error or the rotation. LOW: the trigger is a file in the user's own data dir (the brief's LOW clause); no peer and no requested action is involved. Two corrections. "The persist failure at 151-153 is logged" is false: that warn also runs before any subscriber exists (0 occurrences). And the proposed warn at the read site would be lost the same way (rest-g1), so as placed the fix, an allowed shape, would not fix it; it has to be emitted after src/bootstrap.rs:125.
rest-7   SEVERITY-WRONG  LOW   The code is as described (src/cli/mod.rs:327-331, :356, :427), but the daemon always emits devices as an array (src/api/types.rs:182-185, src/api/handlers/device.rs:85-88) and a truncated body fails JSON parsing first (src/cli/mod.rs:303-304), so the mask needs a foreign process or proxy on the API URL: local trust, not a peer. `pair` also fails loudly ("no device matches"), not silently. Fix (propagate with ?) is allowed and would fix it.
rest-8   SEVERITY-WRONG  LOW   Path::exists() at src/bootstrap.rs:39 is as described (a real config inside an unreadable directory was skipped and the daemon booted with the default device name). LOW: the trigger is a permission fault on the user's own config path (the brief's LOW clause), and what the site gets wrong is the classification. The premise is false: the operator does NOT get "Config file not found, using defaults". That warn fires before any subscriber exists (0 occurrences, dev and release builds), and so does the default path's warn the row holds up as doing it right. The fix is an allowed shape but, placed there, would be lost too (rest-g1).
rest-9   WRONG  —   "invisible ... logs nothing ... an empty log" is false: a task panic is printed with file:line on stderr by std's default panic hook when it happens (seen in this grade: thread 'tokio-rt-worker' ... panicked at src/api/handlers/plugins/notification.rs:98:17), nothing under src/ calls panic::set_hook, and the shipped unit sends stderr to the journal (packaging/rust-connect.service:23). The JoinError dropped at src/services/service_manager.rs:82-92 carries nothing new, so the site is best-effort cleanup (INTENDED). Not a finding at any severity; the only gap is an unlogged 5 s join timeout at shutdown.
rest-10  CONFIRMED  LOW   The code is as described (src/cli/mod.rs:729-732, :751-754, :763-766). The clipboard case is real: a fresh daemon answers content: null (src/api/handlers/plugins/clipboard.rs:14-19) and an empty line is a fair rendering. The other two need a reply the daemon's typed structs never send. Fix (keep the default but log) is allowed and works.
rest-11  CONFIRMED  LOW   Verified: GET /api/v1/devices/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/state answered 200 {"state":null,"state_since":null}. src/api/handlers/device.rs:667-668 -> src/device/lifecycle.rs:96-107 -> src/device/registry.rs:242-248. Fix (keep the default but log at warn) is allowed and works; the handler runs after logging is initialised.
```

Tally: 3 CONFIRMED, 6 SEVERITY-WRONG, 2 WRONG. No auditor finding is HIGH once the shipped
profile, the loopback bind and the API key are taken into account; one is MEDIUM (rest-5).

## Missed

| id | file:line | part | class | severity | what fails and what the user or phone sees | call chain / evidence (file:line each step) | smallest fix |
|---|---|---|---|---|---|---|---|
| rest-g1 | src/bootstrap.rs:125 (cause); src/bootstrap.rs:91-95, :52-57 and src/config/settings.rs:152 (sites) | B | SWALLOWED | MEDIUM | Every warn raised while the config and the API key are loaded is thrown away, because no tracing subscriber exists yet. What the user sees: nothing. `--config` with a mistyped path starts the daemon on the default port, with the default name and a fresh key, and the intended "Config file not found, using defaults" is recorded nowhere; an unreadable default config path is skipped the same way; a key that could not be persisted ("Failed to persist API key to disk") is never reported, so the CLI's later "no API key" has no explanation in the log. MEDIUM because the main trigger is the operator's own argument and the configuration they asked for silently does not load; on its own, each disk-triggered site would be LOW. | src/main.rs:26-35 → src/daemon.rs:39-47 `bootstrap::load_config` → src/bootstrap.rs:79 `AppSettings::new()` → src/config/settings.rs:126 `ensure_api_key` → :152 `warn!`; src/bootstrap.rs:90-96 `warn!` (`config_not_found`); :48-59 `warn!` (`config_default_path_unreadable`). The subscriber is installed only at src/bootstrap.rs:125 (`init_logging_from_env`), which src/daemon.rs:49 reaches after `load_config` returned at :47. Observed on the dev and the release binary: 0 occurrences in stdout, stderr and the file log in every case; the first recorded line is `daemon_starting` (src/bootstrap.rs:129). This is also what defeats the fixes proposed for rest-6 and rest-8. | Log at warn with the error and the path involved, after src/bootstrap.rs:125 (for example `load_config` hands the condition back and `create_state` warns once the subscriber exists). |
| rest-g2 | src/utils/logging.rs:60 (same at :144) | B | SWALLOWED | LOW | A malformed `RUST_LOG` is discarded without a word: the operator asks for debug output, gets the configured default level, and nothing says the directive was rejected. Diagnostics only. The auditor's reason ("falls back to the configured default level") describes the behaviour; it is not one of the brief's INTENDED cases (no comment says why, and a rejected setting is not harmless by nature). | src/bootstrap.rs:125 → src/utils/logging.rs:254 → :60 `EnvFilter::try_from_default_env().unwrap_or_else(\|_\| EnvFilter::new(default_level))`; tracing-subscriber 0.3.23 returns `Err` for an invalid directive (`src/filter/env/mod.rs:379-381`, `:399-401`). Observed with the release binary: `RUST_LOG=error` → 0 INFO lines; `RUST_LOG=rust_connect=debgu` → 26 INFO lines, 0 lines about it, stderr empty. | Log at warn with the error, once the subscriber is installed (the env value and the parse error are both in hand at :60). |
| rest-g3 | src/cli/mod.rs:262 | B | DEFAULT-MASKS | LOW | A key file that exists but cannot be read (mode 000, a non-UTF-8 byte) or is empty becomes `None`, meaning absent, and the CLI tells the user the daemon never wrote it: "no API key: pass --api-key, set RUST_CONNECT_API_KEY, or start the daemon once so it writes <path>". Wrong advice for a file that is there. The auditor's HANDLED-ELSEWHERE holds only for a missing file. | src/cli/mod.rs:262 `read_to_string(..).ok()?` (and :264-266, empty → `None`) → :234-240 `from_config.or(from_key_file).ok_or_else(\|\| CliError::Usage(..))` → src/main.rs:19-21 prints it and exits 1. Observed with the release binary for both an unreadable and an empty file. | Propagate with `?`: return the read error so the usage error carries the real reason. TODO-COPY: the message text. |

Checked hardest, reason holds, not filed: `src/api/handlers/device.rs:204`, `:229`, `:483`
(`reject_pairing` and `unpair` have no other `Err`: `src/protocol/pairing/mod.rs:672`, `:721`);
`src/services/connection_orchestrator.rs:414` (every return path of the packet loop logs:
`src/protocol/connection_loop.rs:284`, `:301`, `:415`, `:433`, `:451`, `:476`);
`src/api/sse.rs:180` (every field of `PluginEvent` and its nested structs is a string, an
integer, a bool or a string-keyed map: `src/plugins/events.rs:11-106`);
`src/api/handlers/plugins/remotecommands.rs:70` (the write guards at
`src/plugins/remotecommands.rs:168-173` hold only HashMap inserts, so no input can poison the
lock); `src/utils/logging.rs:123`, `:152`, `:160` (each branch installs exactly one subscriber,
with a stdout layer); `src/api/handlers/plugins/volume.rs:63`, `:67` (serde_json 1.0.157,
`src/value/index.rs`: `IndexMut` for `str` inserts into an object); `src/main.rs:36`
(tokio-macros 2.7.2, `src/entry.rs:513-519`: the runtime builder's `expect`);
`src/cli/output.rs:121`.

Two of the auditor's section-F labels are DEFAULT-MASKS but never became rows. I would not file
either: `src/api/handlers/plugins/sms.rs:70`, `:73` are the same documented lenient parse the
auditor classes INTENDED at `src/api/types.rs:242-243`, and `src/cli/client.rs:140` is an
exit-class nit (a body-read failure reported as "daemon unreachable", exit 2), LOW.

## How it was verified

Read-only grade: no fix was written, so there is no BEFORE/AFTER pair. Every claim below was
either read in the tree or produced by a command; what was neither is listed as UNVERIFIED.

**1. The move, and that nothing else changed.**

```
$ git mv FINDINGS.md docs/audits/audit-172-rest-auditor.md && git commit -m "audit(rest): keep the auditor's record"
$ git show --name-status -M 7380447
R100  FINDINGS.md  docs/audits/audit-172-rest-auditor.md
$ git diff --stat e61076e HEAD -- . ':!FINDINGS.md'
 docs/audits/audit-172-rest-auditor.md | 445 ++++++++++++++++++++++++++++++++++
```

**2. The site lists were reproduced.** Same clippy invocation as the auditor's, `--message-format=short`:

```
$ cargo clippy --lib --bins --all-features --locked --message-format=short -- \
    --force-warn clippy::indexing_slicing --force-warn clippy::expect_used --force-warn clippy::unwrap_used \
    --force-warn clippy::string_slice --force-warn clippy::let_underscore_must_use \
    --force-warn clippy::let_underscore_untyped --force-warn clippy::cast_possible_truncation --force-warn clippy::cast_sign_loss
```

Outside `src/protocol/` and `src/plugins/`: 15 panic sites, 19 discard sites, 4 cast sites, the
brief's lists exactly. The report at `src/main.rs:36:5` is the `expect` tokio-macros generates
(`registry/src/index.crates.io-*/tokio-macros-2.7.2/src/entry.rs:513-519`); there is no `expect`
in `main.rs` itself.

```
$ grep -rn '\.ok()\|unwrap_or_default()\|unwrap_or_else(|_|' src --exclude-dir=protocol --exclude-dir=plugins
39 hits; 8 inside test modules (sse.rs:346,388,556; service_manager.rs:627-630; middleware.rs:274); 31 production
$ grep -rn '\.unwrap()' src --exclude-dir=protocol --exclude-dir=plugins
16 hits, every one inside a test module
$ grep -rn "panic::set_hook\|set_hook\|take_hook" src
(no output)
```

**3. Builds** (offline, `CARGO_TARGET_DIR` as found): `cargo build --locked --bins` in 1m44s,
`cargo build --locked --release --bins` in 7m09s.

**4. Who can send a request, and what the shipped build does.** Dev binary, then release binary,
each on a scratch data dir, `--port 27163 --api-port 19291`:

Script: `/tmp/grade-scripts/exp1.sh` (dev) and `exp3.sh` (release). Cut text is marked `…`
(`metadata` values, a stale body left over from the previous request, and the "note: run with
RUST_BACKTRACE" lines).

```
2026-12-09T02:38:01.894464Z  INFO rust_connect::services::service_manager: Starting API server, bind: 127.0.0.1, port: 19291, event: "api_server_starting"

dev binary
$ GET /api/v1/notifications (noauth) -> http=401 curl_rc=0 body={"status":"error","error":{"code":"UNAUTHORIZED","message":"Invalid or missing API key"},…
$ GET /api/v1/notifications (bad key) -> http=401 body={"status":"error","error":{"code":"UNAUTHORIZED","message":"Invalid or missing API key"},…
$ GET /api/v1/notifications?page=18446744073709551615&limit=18446744073709551615 (auth) -> http=000 curl_rc=52 … curl: (52) Empty reply from server
$ GET /api/v1/devices/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/sms/threads?page=18446744073709551615&limit=18446744073709551615 (auth) -> http=000 curl_rc=52 … curl: (52) Empty reply from server
$ GET /api/v1/health (noauth) -> http=200 curl_rc=0 body={"status":"ok","uptime_seconds":0,…
--- stderr (panic hook output) ---
thread 'tokio-rt-worker' (14308) panicked at src/api/handlers/plugins/notification.rs:98:17:
attempt to multiply with overflow
thread 'tokio-rt-worker' (14308) panicked at src/api/handlers/plugins/sms.rs:78:17:
attempt to multiply with overflow
--- stdout log lines mentioning panic/overflow ---
(none in stdout log)

release binary
$ GET /api/v1/notifications?page=18446744073709551615&limit=18446744073709551615 -> http=200 body={"status":"ok","data":{"notifications":[],"total":0,"page":18446744073709551615,"limit":18446744073709551615},"metadata":{…
$ GET /api/v1/devices/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/sms/threads?page=18446744073709551615&limit=18446744073709551615 -> http=200 body={"status":"ok","data":{"device_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","threads":[],"total":0,"page":18446744073709551615,"limit":18446744073709551615},"metadata":{…
--- stderr ---
(empty)
```

The stderr lines above are also the evidence against rest-9: no code in this tree logged them;
std's panic hook did. The wrapped value, with the handler's expression
(`fn start(page: usize, limit: usize) -> usize { (page.saturating_sub(1)) * limit }`) compiled
each way:

```
$ rustc -O -o ovf_off ovf.rs && ./ovf_off
page=18446744073709551615 limit=18446744073709551615 -> start=2
exit=0
$ rustc -C overflow-checks=on -C opt-level=0 -o ovf_on ovf.rs && ./ovf_on
thread 'main' (17481) panicked at /tmp/grade-scripts/ovf.rs:1:48:
attempt to multiply with overflow
exit=101
```

**5. rest-11, same dev run:**

```
$ GET /api/v1/devices/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/state (auth) -> http=200 curl_rc=0 body={"status":"ok","data":{"device_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","state":null,"state_since":null},"metadata":{…
```

**6. Boot-order warns (rest-g1, rest-6, rest-8).** Script `/tmp/grade-scripts/exp2.sh` (dev
binary): each case is one daemon start in its own XDG and data dir, and "occurrences" counts a
string over stdout, stderr and the daemon's file log. Case names: `missing` = `--config <path
that does not exist>`; `rodefault` = no `--config`, default config path under a mode-000
`XDG_CONFIG_HOME`; `roexplicit` = `--config <a real file that says device_name =
"grade-explicit-name">` inside a mode-000 directory; `unread` = `api_key` present with mode 000;
`isdir` = `api_key` is a directory.

```
[missing] occurrences of "Config file not found" in stdout+stderr+file log: 0
[rodefault] occurrences of "Cannot stat the default config path" in stdout+stderr+file log: 0
[roexplicit] occurrences of "Config file not found" in stdout+stderr+file log: 0
[roexplicit] state_initialized: device_name: laptop-RustConnect, tcp_port: 27163, udp_port: 27163, api_enabled: true, even
[unread] key before boot: 11111111-2222-3333-4444-555555555555
[unread] key after boot:  60de6367-fcec-4d80-aeab-39c235857acf  (changed: yes)
[unread] log lines naming the old key or a rotation: 2
INFO rust_connect::bootstrap: API key available - use with X-API-Key header, key_index: 0, key_length: 36, event: "api_key_configured"
INFO rust_connect::bootstrap: src/bootstrap.rs:195: API key available - use with X-API-Key header key_index=0 key_length=36 event="api_key_configured"
[isdir] occurrences of 'Failed to persist API key': 0
```

The two "naming" lines are the generic key-length line, once per sink. The same `--config
<missing>` case on the release binary:

```
release binary, --config <missing path>: lines total=140; 'Config file not found' occurrences=0; stderr bytes=0
first 3 log lines the daemon records:
  2026-12-09T02:58:43.178119Z  INFO rust_connect::bootstrap: Rust Connect daemon starting, version: "0.2.0", event: "daemon_starting"
    at src/bootstrap.rs:129
```

**7. rest-g2 and rest-g3, release binary.** Script `/tmp/grade-scripts/exp4.sh`; the last line is
a follow-up run with `NO_PROXY=127.0.0.1` exported.

```
=== 1. valid RUST_LOG=error (control) ===
control: INFO lines=0  WARN/ERROR lines=1  stderr bytes=0
=== 2. malformed RUST_LOG=rust_connect=debgu (typo'd level) ===
malformed: INFO lines=26  DEBUG lines=0  lines naming RUST_LOG/ignoring/invalid=0  stderr bytes=0
=== 3. CLI against an UNREADABLE key file (mode 000) ===
$ rust-connect status   (api_key exists, mode 000) -> exit=1: error: no API key: pass --api-key, set RUST_CONNECT_API_KEY, or start the daemon once so it writes /tmp/grade-run/exp4/data/api_key
=== 4. CLI against an EMPTY key file ===
$ rust-connect status   (api_key exists, 0 bytes) -> exit=1: error: no API key: pass --api-key, set RUST_CONNECT_API_KEY, or start the daemon once so it writes /tmp/grade-run/exp4/data/api_key
$ rust-connect --api-port 19291 status (valid key, default) -> exit=2: error: cannot reach daemon at http://127.0.0.1:19291/api/v1/health: CONNECT proxy failed: proxy server responded 403/403|is the daemon running? systemctl --user status rust-connect|
$ rust-connect --api-port 19291 status (valid key, noproxy) -> exit=0: Daemon:  ok (up 0s)|Devices: 0 known|
```

The `default` line is this sandbox's `HTTPS_PROXY` (set) and `NO_PROXY` (empty) at work; it is the
observation in the critique, not part of any grade.

**8. rest-5 and rest-3, through the real code.** A scratch crate outside the clone
(`/tmp/grade-scripts/rest5probe`, path dependency on this tree, the tree's own `Cargo.lock`)
calls the same functions the daemon calls:

```
$ cargo run --offline --quiet                                   (src/main.rs, the clipboard gate)
control  | after peer(honest ts) + REST set  -> get_content = Some("desktop text A")
poisoned | after peer(future ts)             -> get_content = Some("phone text (future ts)")
poisoned | REST set #1 ignored?           -> get_content = Some("phone text (future ts)")
poisoned | REST set #2 ignored?           -> get_content = Some("phone text (future ts)")
poisoned | REST set #3 ignored?           -> get_content = Some("phone text (future ts)")
chronological check: now = 1796785007142 < i64::MAX = 9223372036854775807

$ cargo run --offline --quiet --bin registry                   (ANSI colour codes stripped)
=== step 0: writable data dir ===
2026-12-09T02:58:21.645361Z  INFO Adding new device via upsert device_id=probe-phone-aaaaaaaaaaaaaaaaaaaaaaaa event="device_upserted"
2026-12-09T02:58:21.645781Z  INFO Saved device registry to disk path=/tmp/grade-registry-probe/devices.json
>>> upsert_device returned Ok; devices.json exists=true and names the device=true
=== step 1: data dir made read-only (chmod 555); the peer-driven path mutates again ===
>>> upsert_device returned Ok; in-memory name="Phone v2 (re-announced)"; on-disk file still says v1=true
2026-12-09T02:58:21.645957Z  INFO Device removed from registry device_id=probe-phone-aaaaaaaaaaaaaaaaaaaaaaaa event="device_removed"
>>> remove returned Ok; in-memory count=0; on-disk file still names the device=true
>>> the same write, called directly: save_to_disk() -> Err(I/O error: Permission denied (os error 13))
=== step 2: dir writable again ===
2026-12-09T02:58:21.646080Z  INFO Adding device to registry device_id=probe-phone-bbbbbbbbbbbbbbbbbbbbbbbb event="device_added"
2026-12-09T02:58:21.646169Z  INFO Saved device registry to disk path=/tmp/grade-registry-probe/devices.json
>>> add returned Ok; on-disk file names the removed device=false (re-saved whole)
```

Step 1 prints no WARN or ERROR: the site is silent, as rest-3 says. Step 2 shows the file
repaired by the next successful save.

**8b. An attempt to reach that registry path the way a peer would.** One UDP identity datagram
with a foreign device id, sent from 127.0.0.1 to the release daemon's discovery port
(`/tmp/grade-scripts/exp6.py`, run with `python3 -I`):

```
split_brain_suspected: 1
Discovered device on network: 0
device_upserted: 0
listen_error: 0
 WARN rust_connect::protocol::discovery: Another KDE Connect implementation is announcing from THIS host: two daemons will compete for the same paired phones, device_id: gradefakephone0000000000000000
    at src/protocol/discovery.rs:354
```

A production build treats loopback as this host and refuses the identity, so the peer-driven
path into the registry could not be driven end to end from here.

**9. Existing tests that settle a point** (`cargo test --locked --lib -- <names>`):

```
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 1288 filtered out
  plugins::clipboard::tests::test_update_content_ignores_older_timestamp
  plugins::clipboard::tests::test_handle_clipboard_connect_newer_timestamp_written
  protocol::connection::tests::test_stale_disconnect_does_not_remove_current_connection
  config::settings::tests::test_load_from_file_ignores_malformed_api_key_file
  api::handlers::device::tests::test_device_state_response_emits_null_state
  cli::tests::test_read_api_key_file
  bootstrap::tests::test_effective_config_path_precedence
  bootstrap::tests::test_load_config_applies_explicit_file
```

**10. Read in the tree** for every row's call chain: `src/api/handlers/device.rs`,
`plugins/notification.rs`, `plugins/sms.rs`, `plugins/clipboard.rs`, `plugins/volume.rs`,
`plugins/remotecommands.rs`, `share.rs`, `src/api/{router,middleware,auth,extractors,types,sse}.rs`,
`src/cli/{mod,client,output}.rs`, `src/config/settings.rs`, `src/bootstrap.rs`, `src/daemon.rs`,
`src/main.rs`, `src/lib.rs`, `src/app.rs`, `src/device/{registry,lifecycle,types,events}.rs`,
`src/services/{service_manager,connection_orchestrator,network_watcher,broadcast_fallback,discovery_coordinator}.rs`,
`src/utils/logging.rs`; and outside the audited area where a row's evidence points there:
`src/protocol/{connection/mod.rs,connection_loop.rs,pairing/mod.rs,discovery.rs,packet.rs,types.rs,mod.rs}`,
`src/plugins/{clipboard,remotecommands,events}.rs`, `packaging/`.

**UNVERIFIED** (could not be checked here; not assumed anywhere above):

- rest-4's residue (a link that outlives its unpair) and rest-9's residue (an unlogged join
  timeout) were not reproduced; both are read from code only.
- No 32-bit target was built. `src/cli/mod.rs:332` (`u64 as usize`) is CAST-OK by reading.
- The journald sink was not exercised (no systemd here); the claim about it rests on
  `StandardError=journal` in `packaging/rust-connect.service:23`.
- rest-5 was driven through the plugin's `handle_packet`, not over a TLS link from a phone.
- The registry probe drives the registry directly. The peer-driven path into it
  (`src/services/service_manager.rs:404-407`) was not driven end to end: a production build
  refuses a loopback-sourced foreign identity as split-brain (8b;
  `src/protocol/discovery.rs:349-367`), and there is no second interface here.
- The peer-can-rewrite-a-paired-record observation in the critique is read from code. It was
  not reproduced, for the same reason.

## Critique — blunt

**The grading brief has no verdict for a finding that is right about the code and wrong about
the fact that makes it a finding.** rest-4 and rest-9 both describe their sites accurately.
Both are findings only because "nothing logs it", and both are wrong about that: `disconnect()`
logs the stale generation itself (`src/protocol/connection/mod.rs:890-896`), and std's panic
hook logs every task panic on stderr. I had to choose between WRONG, which erases the small true
residue in each, and SEVERITY-WRONG, which would credit a finding whose premise failed. I chose
WRONG and wrote the residue into the reason. A fourth verdict would have been honest.

**"One of the three the brief allows" is a Part B rule, and I did not apply it to Part A.** For
rest-1 and rest-2 no log/propagate/keep-default shape makes sense, as the auditor said. I judged
their fix as a panic-site fix instead and am flagging that I stepped outside the instruction.

**The severity ladder overlaps and the brief does not say which clause wins.** rest-6 and
rest-8 are a user-visible failure (MEDIUM clause) triggered only by the user's own disk (LOW
clause). I let reach decide and graded both LOW. I rated rest-g1 MEDIUM because its main trigger
is a command-line argument, not disk. A reader who weighs consequence over reach would put
rest-6, rest-8 and rest-g1 all at MEDIUM, or all at LOW, and the brief's text supports either.

**The two briefs contradict each other on the REST API.** The auditor's brief calls an HTTP
request to the local API "peer input" and makes "a peer can crash a task" HIGH. The grading
brief says the bind address and the key decide who can send. Taken together, the same request is
HIGH and local-only. I followed the grading brief: loopback (`src/config/settings.rs:16`), key
required (`src/api/middleware.rs:166-183`), so no API finding rises above LOW on reach. That
also means the auditor's live reproduction was real and still not a HIGH: a panic only a local
key holder can trigger, in a profile nobody ships.

**The brief asks for one line per finding and gives no place for a correction that does not
change the verdict.** rest-6's "the persist failure is logged", rest-8's "gets the warn",
rest-5's "permanently" and rest-3's "nothing anywhere says so" are false as written. I put them
inside the reason text, where they are easy to miss.

**What I could not test, and where that leaves the grade.** rest-5 and rest-3 were verified
through the real plugin and registry, not through a phone: no paired TLS peer exists in this
sandbox. The end-to-end path into the registry (a discovery datagram from another host) is
UNVERIFIED. Everything about the journal under systemd is read from the unit file.

**What neither audit looked at, because it is in none of the three parts.**

- *A peer can rewrite a paired device's record.* `on_device_discovered`
  (`src/services/service_manager.rs:379-413`) upserts every valid UDP identity unconditionally:
  for a known id, `upsert_device` overwrites name, type, protocol version and capabilities
  (`src/device/registry.rs:181-209`) and saves. The datagram is unauthenticated
  (`src/protocol/discovery.rs:290-380` checks the source address, the tcpPort range, own id and
  split-brain, nothing else). Read from code, not reproduced (see UNVERIFIED). If it holds, it
  is the one thing in this area that meets the HIGH rule as written ("a peer can make state on
  disk wrong"), and no clippy list or grep in either brief reaches it.
- *The CLI cannot reach a loopback daemon behind a proxy variable.* In this sandbox
  (`HTTPS_PROXY` set, `NO_PROXY` empty) the release CLI failed against a running daemon:
  `error: cannot reach daemon at http://127.0.0.1:19291/api/v1/health: CONNECT proxy failed:
  proxy server responded 403/403` followed by "is the daemon running?", exit 2. With
  `NO_PROXY=127.0.0.1` the same command succeeded. `src/cli/client.rs:36-53` builds both agents
  without a proxy setting. Reproduced once, by accident; not graded.
- *The daemon manufactures rest-6's trigger itself.* `persist_api_key` truncates the key file
  and writes it in place (`src/config/settings.rs:174-181`); a crash or a full disk between the
  two leaves the empty or partial file that the next boot rotates away.
- *The test suite is not hermetic.* `src/bootstrap.rs:309-331` reaches the platform data dir
  unless `RUST_CONNECT_DATA_DIR` is set, which is how this grade came to write a file under a
  home directory.
- *The registry is written once per discovery datagram.* `upsert_device` saves on every call
  (`src/device/registry.rs:178-220`), so any host on the LAN sets the rate at which
  `devices.json` is rewritten. It matters for rest-3's fix: a warn per failed save becomes a warn
  per datagram once the disk is full.

**What I tried to break and could not.** I looked for a peer-reachable panic in all 15 listed
sites and in a fresh sweep of the five patterns, and for a cast that changes behaviour beyond
the four listed; the GUARDED and CAST-OK reasons hold for every line. I sent one discovery
datagram at the daemon to reach the registry's silent save the way a peer would; it was refused
as split-brain (8b), so that path stays UNVERIFIED. The auditor's site list is exact, and its
weakest rows are the ones it reasoned from rather than ran: its own reproduction printed the
stderr line that disproves rest-9, and it did not notice.
