# FINDINGS — notification memory across restarts (OpenProject #171, PR #88)

> The task brief for this lane said "do not write a root FINDINGS.md" (the
> main session owns the repo-level docs). The standing requirements for this
> lane say the opposite — write it at the repo root and commit it with the
> work. Both cannot hold; this file follows the standing requirements, and
> the full audit report lives in
> `docs/audits/2026-12-08-notification-memory-v2-findings.md`.

## What changed

Three commits, one per step.

**1. `37ecba4` refactor(notification): move the shown-notification memory into
its own module.**
`src/plugins/notification/shown_memory.rs` is new and owns the desktop dedupe
state that used to be inline in `notification.rs`: the live map
(`(device_id, notification id)` → what we posted), the disconnect-surviving
shadow, `DedupeEntry`, `ShadowEntry`, `DesktopAction`,
`DEDUPE_SHADOW_TTL`, and the rules that read and write them. `ShownMemory`
owns both maps; the plugin holds `shown: Arc<ShownMemory>` instead of the two
maps. The plugin keeps `dedupe_track`, `dedupe_record_shown`, `dedupe_take`,
`dedupe_size` and `dedupe_shadow_size` as one-line forwards, so the existing
tests call what they called. No behaviour change: test count before 56, after
56 in `plugins::notification`; 1242 before, 1242 after in the lib.

**2. `bca9bd6` fix(notification): suppress only what is actually on screen.**
`DedupeEntry` and `ShadowEntry` grew a `restored: bool`. The rule in
`ShownMemory::track`, in the live map and in the shadow alike: an identical
re-send suppresses only when `replaces_id != 0 || restored`, otherwise it
posts; changed content replaces only when there is a server id to replace,
otherwise it posts. Before this step an identical re-send was suppressed even
when the earlier post never landed — the map recorded the *intent* to post,
and the user saw nothing on either attempt, so the notification was
swallowed. A failed post is now retried.

**3. `15657ae` feat(notification): remember shown notifications across
restarts.**
`src/plugins/notification/shown_store.rs` is new and owns the file format and
the file I/O: `ShownFile { version, entries }` /
`ShownFileEntry { device_id, id, signature, expires_unix }`,
`SHOWN_FILE_VERSION = 1`, `read_shown_file`, `write_shown_file` (parent
directory 0700, `<path>.tmp` at 0600, `sync_all`, atomic rename), and
`shown_memory_path_from_env()` → `$XDG_RUNTIME_DIR/rust-connect/notifications-shown.json`
(`None` in test builds, so no test can touch the running daemon's file).
`ShownMemory` gained a path, a save lock, `load()` and `save()`. The plugin
gained `with_shown_memory(path)` and `save_shown_memory()`; the loader chains
the path from the environment, `on_disconnected` saves after the handover, and
`daemon.rs` saves at shutdown. The file holds a device id, a notification id, a
content hash and an expiry — no titles, no texts, no popup ids. It lives in the
runtime directory, so a reboot starts with an empty memory and the phone's
list pops once more.

No new crates, no new timeouts, no change to `Cargo.toml`/`Cargo.lock`.

## How it was verified

### The claim's own scenario, failing BEFORE

The claim: *after a restart, a re-send of a notification we already showed
pops nothing.* Run against the base commit (`40c870e`, the branch this work
started from), with the scenario written as a test: the first plugin instance
shows the notification and disconnects, then a **brand new plugin instance**
(the daemon restarted) sees the phone's re-send.

```
---- test_restart_makes_the_phone_notification_pop_again stdout ----

thread 'plugins::notification::restart_memory_before_tests::test_restart_makes_the_phone_notification_pop_again' panicked at src/plugins/notification.rs:2242:9:
assertion `left == right` failed: the re-send must not pop the notification again
  left: Post
 right: Suppress

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1242 filtered out
```

`Post` is the popup coming back — the defect.

### The same scenario, passing AFTER

`plugins::notification::shown_memory_persistence_tests::test_shown_notification_is_suppressed_after_a_restart`:
plugin A shows n1 and disconnects (saving the memory); plugin B, built on the
same file, sees the identical re-send → `Suppress`; the changed re-send →
`Post` (not `Replace`: no popup id was saved).

```
running 7 tests
test plugins::notification::shown_memory_persistence_tests::test_a_post_that_never_appeared_is_not_saved ... ok
test plugins::notification::shown_memory_persistence_tests::test_a_restored_entry_survives_a_second_restart ... ok
test plugins::notification::shown_memory_persistence_tests::test_an_implausible_expiry_is_skipped ... ok
test plugins::notification::shown_memory_persistence_tests::test_cancel_of_a_restored_notification_has_no_popup_to_close ... ok
test plugins::notification::shown_memory_persistence_tests::test_shown_notification_is_suppressed_after_a_restart ... ok
test plugins::notification::shown_memory_persistence_tests::test_the_saved_memory_holds_no_notification_content ... ok
test plugins::notification::shown_memory_persistence_tests::test_without_a_path_nothing_is_saved ... ok

test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

### Watched fails, per step

Step 1 is a move: no new test, no changed test. The proof that the move did
not defang the suite is the mutation — the moved `Suppress` branch in
`ShownMemory::track` was changed to `Post` and four existing tests went red
(`test_dedupe_track_post_suppress_replace`,
`test_dedupe_is_per_device_and_link_agnostic`, `test_cancel_drops_dedupe_entry`,
`test_history_eviction_removes_dedupe_key`).

Step 2, before the code (4 failed / 57 passed):

```
---- test_unshown_post_is_not_suppressed_live stdout ----
assertion `left == right` failed: a notification that never appeared must post again
  left: Suppress
 right: Post
---- test_unshown_post_is_not_suppressed_after_disconnect stdout ----
assertion `left == right` failed: a notification that never appeared must post again after a disconnect
  left: Suppress
 right: Post
---- test_changed_content_replaces_only_what_is_on_screen stdout ----
assertion `left == right` failed: changed content with no server id must post
  left: Replace(0)
 right: Post
---- test_dedupe_track_post_suppress_replace stdout ----
assertion `left == right` failed: an identical re-send of a notification that never appeared must post
  left: Suppress
 right: Post
```

Step 3, before the code: the store's six tests failed with
`not yet implemented: read/write the shown-notification memory`; the seven
persistence tests (plus the nine existing shadow tests, which now reach
`save()`) failed with `not yet implemented: load/save the shown-notification
memory`.

### Mutations, per step

| Step | Mutation | Result |
|---|---|---|
| 1 | the moved `Suppress` branch posts | 4 existing tests red |
| 2 | drop `replaces_id != 0` from the same-signature condition (live and shadow) | 8 tests red |
| 2 | changed content always posts, never replaces | 2 tests red |
| 3 | `save` keeps entries that were never shown | 1 test red (`test_a_post_that_never_appeared_is_not_saved`) |
| 3 | `load` restores entries with `restored: false` | 3 tests red |
| 3 | drop the 0600 mode on the saved file | 2 tests red (`left: 420, right: 384`) |
| 3 | drop the far-future expiry skip | 1 test red, with a panic: `overflow when adding duration to instant` |

### The three commands

```
$ NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1 cargo test --all-features --no-fail-fast
running 1260 tests
test result: ok. 1260 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 30.94s
...
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
     Running tests/clipboard_x11.rs (...)
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
...
   Doc-tests rust_connect
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.41s

error: 1 target failed:
    `--test clipboard_x11`
```

The single failure is the sandbox's, not the change's: `tests/clipboard_x11.rs`
needs an X display and there is none here
(`backend set must succeed: Internal("xclip exited with exit status: 1")`).
It fails the same way on the base commit. `tests/cli_integration.rs` needs the
`NO_PROXY` above, because it talks to a local daemon through the sandbox's
proxy; with it, all 15 of its tests pass.

```
$ cargo clippy --all-features --all-targets -- -D warnings
   Compiling rust-connect v0.2.0
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 25.60s
```

(exit 0, no warnings)

```
$ cargo fmt --check
```

(exit 0, no output)

## Critique — blunt

**The Step 2 rule is wrong about what "shown" means.** `replaces_id != 0`
means "the notification server handed us an id", not "the user saw a
popup". The server may have shown nothing, or shown it and dropped it, or
shown it and had the user dismiss it inside the five-second timeout — the
map cannot tell. Worse, the id stays non-zero for the life of the entry, so
a notification the user dismissed on the desktop still counts as shown and
the phone's next re-send is suppressed. The old rule ("tracked ⇒ shown")
was wrong the other way; the new rule is wrong this way. The truth lives in
the notification server, and reading it back needs the D-Bus watch the brief
puts out of scope.

**`restored` is a second way of saying "shown".** One boolean, carried on
two structs, has to stay consistent across three paths (post, disconnect
handover, restore), and it ends up describing the past ("we showed it
before a restart") where the map wants to describe the present ("it is on
screen"). A single enum — `NeverShown` / `Shown` / `ShownBeforeRestart` —
would make the suppress rule one match instead of a disjunction over two
flags. It also leaks: after a restored entry is re-posted because the
content changed, the entry keeps `restored: true` even though it is now a
live, on-screen notification.

**The atomic write is not durable.** The bytes go to `<path>.tmp`, are
`sync_all`ed and renamed over `path`, but the *directory* is never synced,
so a crash right after the rename can leave the old file back in place. The
consequence is only a duplicate popup, but the write is sold as atomic and
is not.

**Two daemons on one user session will fight over the file.** The path has
no instance discriminator and the temporary file is a fixed `<path>.tmp`.
One daemon's `remove_file` of the temporary file can pull the other's
half-written file out from under it. `save_lock` only serialises writers
inside one process.

**The save blocks the async worker.** `save_shown_memory` is `async` but
does a blocking write and an `fsync` on a tokio worker; the same is true of
the save inside `on_disconnected`. "Moving the save off the async thread"
is out of scope per the brief, but the scope decision is not free: an
`fsync` on a slow disk can hold a worker for tens of milliseconds, on the
shutdown path where the daemon is trying to exit.

**The saved file is unbounded and remotely sized.** The live map is capped
by the history limit (100) and the shadow by the same, but the file holds
every live and every shadow entry with a 24-hour expiry. A peer that sends
thousands of unique notification ids writes thousands of entries to disk,
and the load reads them all back. The peer controls the size of a file the
daemon writes; the existing bound test only covers the in-memory maps.

**The memory is lost if the daemon dies badly.** It is saved on disconnect
and at shutdown, not on every change. `SIGTERM` is fine; `SIGKILL` and a
panic are not — and then the phone's whole list pops again, which is
exactly the complaint this change exists to fix.

**`$XDG_RUNTIME_DIR` is not quite "until the machine reboots".** On a
systemd user unit the runtime directory is `/run/user/<uid>`, a tmpfs that
is cleared at boot — so a logout/login cycle also loses the memory, and the
brief's stated lifetime is only approximately what the implementation
delivers. It works out (the daemon recreates the directory), but the goal
and the mechanism do not line up exactly.

**And the real problem is upstream.** The phone re-sends its whole list
because the protocol says "here is everything I have". kdeconnect-kde
survives that by letting the *notification server* hold the state — the
server already knows the id, so a re-send replaces rather than re-pops. The
dedupe map here exists because we deliberately drop the notify-rust handle
(`NotificationHandle::on_close` blocks, and it fires on timeout expiry too
— see the comment in `handle_packet`). That decision is defensible, but it
means this whole feature is a workaround, and the workaround now has a file
format, a version, a TTL, a save lock and a persistence layer. If the
handle decision is ever revisited, all of this should be deleted rather than
merged around.
