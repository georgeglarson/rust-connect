# FINDINGS — SRP lane 1: pure moves into their own files

Base: `main` @ `b9c56e3`. Five refactors, five commits, no behaviour change.

## What changed

| # | commit | what moved | where |
|---|--------|------------|-------|
| 1 | `7c54792` | the desktop session-clipboard backends: the `ClipboardBackend` trait, `DisplayServer`, `WaylandClipboard`, `X11Clipboard`, `X11Tool`, `binary_in_path`, the wl-copy/xclip writers, the wl-paste/clipnotify/poll watchers, `WatcherExit`, `content_hash` and the watcher supervisor | `src/plugins/clipboard.rs` → `src/plugins/clipboard/mod.rs` + new `src/plugins/clipboard/backend.rs` |
| 2 | `9822284` | the mDNS send-storm sensor: `MDNS_STORM_THRESHOLD_PER_MIN`, `MDNS_METRICS_SAMPLE_PERIOD`, `SEND_COUNTERS`, `StormReport`, `storm_verdict`, `sample_metrics` | `src/protocol/mdns_discovery.rs` → new `src/protocol/mdns_storm.rs` |
| 3 | `be1478a` | `create_destination`, `collision_candidate`, `create_unique_destination` | `src/protocol/payload_transfer.rs` → new `src/utils/unique_file.rs` |
| 4 | `1fa78ae` | `on_mdns_device_resolved`, `on_mdns_device_resolved_with_udp_ports`, `on_device_discovered` | `src/services/service_manager.rs` → new `src/services/discovery_handlers.rs` |
| 5 | `43894f6` | `run`, `execute`, `envelope_data`, `device_path`, `fetch_all_devices`, `resolve_device_id`, `match_device_id`, every `cmd_*`, `is_paired` and the constants only they use | `src/cli/mod.rs` → new `src/cli/commands.rs` |

Everything else is a path the move forced: `use` lines, `super::`/`crate::` paths, and
visibility widened to `pub(super)`/`pub(crate)` exactly where a moved item is now
called across a module boundary (`DisplayServer` + its `from_env_presence`,
`create_destination`, `sample_metrics`, `on_mdns_device_resolved`,
`on_device_discovered`). Nothing else changed.

Two side effects the moves forced, both outside `src/`:

* `tests/fixtures/upstream-wire/provenance.yaml` cites the file each fixture is
  used by; the two clipboard citations now name `src/plugins/clipboard/mod.rs`.
  `tests/functional_coverage_lint.rs::upstream_wire_provenance_is_consistent`
  fails otherwise (it resolves the cited path and greps the named `fn`).
* Live "where to look" pointers in `docs/parity-checklist.md`,
  `docs/functional-coverage.md` and `docs/functional-completeness-plan.md` were
  repointed at the moved files. `docs/audits/*` was left alone — those are
  dated point-in-time records, and `docs/constitution.md`'s "as of 2026-09-06"
  file-length snapshot was left alone for the same reason.

Not touched: `CHANGELOG.md`, `src/main.rs`, `tests/cli_integration.rs`,
`docs/constitution.md`, `docs/audits/*`.

## How it was verified

### Baseline (before the first change)

```
$ NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1 cargo test --all-features
```

stopped at the first failing binary:

```
     Running tests/clipboard_x11.rs (.../deps/clipboard_x11-70dca127d7a99d3e)
running 1 test
test x11_backend_roundtrips_with_independent_xclip ... FAILED
thread 'x11_backend_roundtrips_with_independent_xclip' panicked at tests/clipboard_x11.rs:56:29:
Xvfb exited without a display (wrote "")
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
```

That failure is **environmental and pre-existing**: `Xvfb` is installed
(`/usr/bin/Xvfb`) but crashes in this container —

```
$ Xvfb -displayfd 1 -screen 0 1024x768x24
_XSERVTransmkdir: Owner of /tmp/.X11-unix should be set to root
(EE) 0: Xvfb (?+0x0) [0x598815]
(EE) 3: /lib64/libnvidia-egl-gbm.so.1 (?+0x0) ...
(EE) 5: /lib64/libEGL_nvidia.so.0 (?+0x0) ...
```

— an NVIDIA EGL driver fault in the sandbox's userspace, not a missing tool and
not something the repo can fix. Because `cargo test` stops at the first failing
binary, the full count came from `--no-fail-fast`:

```
$ cargo test --all-features --no-fail-fast
passed=1715 failed=1 ignored=4     (39 test binaries)
```

`cargo fmt --check` and `cargo clippy --all-features --all-targets -- -D warnings`
were both clean at the baseline.

### After each item

Each item was followed by `cargo fmt`, then
`cargo clippy --all-features --all-targets -- -D warnings`, then the full suite:

| after | passed | failed | ignored |
|-------|--------|--------|---------|
| baseline | 1715 | 1 (Xvfb) | 4 |
| item 1 | 1715 | 1 (Xvfb) | 4 |
| item 2 | 1715 | 1 (Xvfb) | 4 |
| item 3 | 1715 | 1 (Xvfb) | 4 |
| item 4 | 1715 | 1 (Xvfb) | 4 |
| item 5 | 1715 | 1 (Xvfb) | 4 |

The failing test is byte-for-byte the same failure in every run (same test
name, same file, same line 56, same message). The brief's exact command
(`cargo test --all-features`, no `--no-fail-fast`) was also re-run at the end
and stops at the same place with the same message.

The test count is the load-bearing check here: it is what proves no test was
silently dropped by a move. A pure relocation that loses a test keeps the suite
green and lowers the count; the count did not move.

### The moves are verbatim

Each moved block was diffed against the pre-move file with the line ranges
extracted programmatically, so "verbatim" is a measured fact, not an assertion:

* item 1: `diff` of the original `clipboard.rs:92-602` against the moved
  `backend.rs` body → **identical** except the two forced `pub(super)`
  widenings (`enum DisplayServer`, `fn from_env_presence`).
* item 1 plugin half: `clipboard.rs:604-1090` vs the same range of the new
  `mod.rs` → **byte-identical**.
* item 2: `mdns_discovery.rs:60-225` vs `mdns_storm.rs` → **identical** except
  `sample_metrics` gaining `pub(crate)`.
* item 3: `payload_transfer.rs:117-176` vs `unique_file.rs` → **identical**
  except `create_destination` gaining `pub(crate)`.
* item 4: `service_manager.rs:223-413` vs `discovery_handlers.rs` → **identical**
  except the two forced `pub(super)` widenings.
* item 5: `cli/mod.rs:305-812` vs `cli/commands.rs` → **identical**.
* every moved test body was diffed the same way → **identical** in all five
  items (no assertion, no expected value and no setup line was touched).

Remaining differences in the host files are only the `use` lines, the
`super::`/`crate::` paths and `rustfmt` collapsing the blank lines left where a
block was cut out.

### No log text, event name or error text changed

```
$ git grep -ho 'event = "[^"]*"' b9c56e3 -- src | sort | uniq -c > before
$ git grep -ho 'event = "[^"]*"' HEAD    -- src | sort | uniq -c > after
$ diff before after
```

→ identical: **561 distinct event names, byte-identical before and after.**

The same diff over every long string literal in `src/` showed exactly two added
lines — `"svc-mgr-our-device-aaaaaaaaaaaaaaa"` and
`"svc-mgr-peer-device-aaaaaaaaaaaaaa"` — which are the deliberately duplicated
test constants the brief asked for.

### The moved tests still bite (mutation checks)

A move that leaves its tests behind is a silent coverage loss. Each item's
moved test was therefore broken on purpose, the suite re-run, and the mutation
reverted. Every mutation turned the moved test red in its new home:

| item | mutation | red test |
|------|----------|----------|
| 1 | `supervise_watcher`: `sleep(backoff)` → `break` (stop instead of restart) | `plugins::clipboard::backend::tests::test_supervise_restarts_failures_until_shutdown` — `left: 1, right: 4` |
| 1 | `X11Tool::choose`: prefer `xsel` over `xclip` | `…backend::tests::test_x11_tool_choose_prefers_xclip` — `left: Some(Xsel), right: Some(Xclip)` |
| 2 | drop `"register-resend"` from `SEND_COUNTERS` | `protocol::mdns_storm::tests::test_storm_verdict_register_resend_over_threshold` **and** `…test_storm_verdict_deltas_never_negative` — "700 outbound sends must trigger the storm" |
| 3 | `create_unique_destination`: return the create error instead of retrying on `AlreadyExists` | `utils::unique_file::tests::test_unique_destination_preserves_existing_file`, `…collision_uses_first_candidate`, `…skips_symlink_without_following_it` |
| 4 | `on_mdns_device_resolved_with_udp_ports`: `if false && …SplitBrainPolicy::Refuse` | `services::discovery_handlers::tests::test_mdns_resolve_split_brain_is_refused` — "a split-brain id must not be handed our identity" |
| 5 | `match_device_id`: exact-match comparison `==` → `!=` | `cli::commands::tests::test_match_device_id_exact_match_wins` — `left: "abcdef9999999999", right: "abcdef1234567890"` |

**One mutation did NOT bite, and that is a finding.** The first item-5 mutation
removed the exact-match early return from `match_device_id` entirely —
`test_match_device_id_exact_match_wins` stayed **green**. The test's ids are
`["abcdef1234567890", "abcdef9999999999"]` and the query is
`"abcdef1234567890"`; that id is not a prefix of the other one, so the
*prefix* fallback resolves to the same answer and the exact-match branch is
never distinguished. The test's own comment ("An exact full ID resolves even
when it prefixes another ID") describes a case it does not construct. The
mutation that does bite is the one in the table above. **The test as written
does not pin what its name claims** — see the critique.

### Public surface

`pub` items stay reachable at their old paths: `crate::plugins::clipboard::{ClipboardBackend,
WaylandClipboard, X11Clipboard}` are re-exported from `mod.rs`
(`tests/clipboard_x11.rs` imports the first and third and compiles unchanged),
and `crate::cli::{run, execute}` are re-exported from `cli/mod.rs`
(`src/main.rs` and `tests/cli_integration.rs` are byte-unchanged and compile
unchanged).

## Critique — blunt

**The brief's own rules contain a contradiction it does not resolve.** Item 1
says "no changed visibility seen outside the crate" and the per-item rules say
"visibility widened to `pub(super)`/`pub(crate)` where a moved item is now called
across a module boundary (never wider)". But `create_destination` was **private**
and had to become `pub(crate)` in item 3, because `payload_transfer.rs` calls
it. A private helper becoming crate-visible is a real widening of the crate's
internal API surface, in a repo whose constitution treats "one reason to change"
as a hard rule. The brief accepts this for `pub` items but does not name the
private-helper case, and the result is that `create_destination` and
`create_unique_destination` are now two crate-visible ways to make a file,
sitting next to each other with different policies (one refuses, one
renames). A caller can pick the wrong one. The brief did not ask for a single
entry point, and did not get one.

**Item 3 moves a file across a layer, and the layer boundary is now the wrong
shape.** `protocol::payload_transfer` used to own its own file-creation policy.
It now calls *down* into `utils::unique_file`, and the *plugin* layer
(`plugins/share.rs`) calls the same helper. So the daemon's "never clobber a
file" guarantee is now a leaf utility with two unrelated callers in two
different layers, and there is **no test that pins the two callers to the same
policy** — the payload receiver's tests and the share plugin's tests exercise
the same helper through different paths and would both stay green if the two
call sites started disagreeing about what "unique" means. The brief's rule
"a test that exercises both sides stays and gets its paths updated" has no
test that exercises both sides here.

**Item 1 leaves both halves over the constitution's 500-line target.** The
constitution (`docs/constitution.md`, § Single Responsibility Principle) says
files ≤ 500 production lines is "the target, not an enforced gate", and names
`plugins/clipboard.rs` 1036 as a file that "should split before it grows".
After the split: `clipboard/mod.rs` is 582 production lines and
`clipboard/backend.rs` is 528. The seam the brief chose — trait + backends +
watcher on one side, state + packet rules on the other — is defensible, but the
backend half still carries three jobs (the trait, the two backend
implementations, and the watcher supervisor with its three watcher variants).
`backend.rs` and `watcher.rs` would each land under 500 and would each have one
name. The brief bundled them, so they are bundled.

**`content_hash` is in the wrong file.** The brief said to move it "only if
nothing in the plugin half uses it", and nothing in the plugin half does — but
nothing in the *backend* half needs it to be clipboard-specific either. It is
a `DefaultHasher` wrapper with no clipboard semantics, now living in a module
about session clipboards for no domain reason. It is a `utils` helper wearing a
clipboard hat.

**`mdns_storm` mixes a pure decision with the I/O that feeds it.** The brief
moved "everything belonging to the sensor", which puts `storm_verdict` (pure,
no I/O — the reason it has its own unit tests) in the same file as
`sample_metrics` (awaits a `flume` receiver from the mdns-sd daemon, owns the
2 s timeout, owns the WARN log). The pure half and the impure half have
different reasons to change and different failure modes; a stricter SRP split
would put them in two files, with the pure one tested without a daemon. As it
stands, the file that exists to be testable without a daemon still imports the
daemon.

**Item 5 meets the file-level rule and misses the function-level one.**
`commands.rs` is 546 production lines — still over the target — and it now
contains `cmd_pair` at ~170 lines, which still does "resolve the device → fetch
the detail → detect an incoming request → prompt → re-read and compare the SAS
→ accept → poll until paired". Describing that needs "and then" several times
over. Splitting `cmd_pair` was the real SRP win in the CLI and the brief did
not ask for it; the brief moved the seam without questioning whether the seam
was in the right place.

**The clipboard module doc is now half-moved.** `clipboard/mod.rs` still
carries the whole "X11 backend (Task 1.6 Backend C, vk #1010)" paragraph —
`xclip`/`xsel` preference, the `clipnotify` divergence, the checksum-dedup
rationale — describing code that now lives in `backend.rs`, whose own module
doc points back at the parent for the citations. The brief said to move code
and not prose, and the paragraph does document plugin-level policy (the
backend-pick order at `enable_session_backend`), so it was left whole. The
result is a reader of `backend.rs` has to go hunting for the rationale of the
code in front of them.

**`docs/constitution.md` is now naming a file that does not exist.** Its §2
snapshot still lists `plugins/clipboard.rs` 1036 and `cli/mod.rs` 773 among the
16 over-target files. The first path no longer exists (the file is now
`plugins/clipboard/mod.rs`, 582 production lines); the second still exists but
is now 281. The snapshot is dated ("As of 2026-09-06") and the brief
said nothing else changes, so it was left alone — but the file that is supposed
to be the repo's SRP authority is now citing a path that was deleted by this
lane.

**The suite's green is weak evidence for item 1 specifically.**
`tests/clipboard_x11.rs` is the *only* end-to-end proof that the moved
`X11Clipboard` backend reaches a real X11 CLIPBOARD selection, in both
directions, against an independent `xclip`. It cannot run here (Xvfb crashes in
the NVIDIA EGL driver — the tooling is present, the container is at fault). What
remains for the moved backend is unit tests that pin the command-line shape and
the tool-preference order — real, but they would not notice a moved path that
still produced the right argv. A pure relocation makes that unlikely; "unlikely"
is not "verified". This is the one place where the green run is materially
weaker than it looks, and it is the item with the largest moved surface.

**The crate-internal path courtesy was extended to item 1 only.** The brief
required `crate::plugins::clipboard::X` to keep resolving. Items 2 and 3 broke
crate-internal paths without a shim: `crate::protocol::payload_transfer::create_unique_destination`,
`crate::protocol::mdns_discovery::MDNS_STORM_THRESHOLD_PER_MIN`,
`crate::protocol::mdns_discovery::storm_verdict`. All three were `pub(crate)`,
so nothing outside the crate noticed, and no in-tree consumer exists today. But
the brief's own principle ("`pub` items stay reachable at their old path,
re-export where needed") applied to exactly one of the five items, and the
asymmetry is arbitrary rather than reasoned.

**And the brief moved the tests without checking that the tests were worth
moving.** `test_match_device_id_exact_match_wins` is a test that cannot fail
for the reason its name gives (proven by mutation, above). Moving it faithfully
into `commands.rs` preserved a test that does not test what it says. A refactor
lane that inherits a weak test inherits the weakness; a lane that is also the
occasion to fix it would have caught it. The brief's "never change what a test
asserts" rule forbids the fix, which is the right rule for a move — but it also
means this lane could not notice.
