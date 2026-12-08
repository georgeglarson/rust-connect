# FINDINGS — OpenProject #90: honour `settings.udp_port` on both outbound identity-unicast paths

## What changed

The rule: we unicast our identity to the PEER's discovery port. A deployment
that sets `udp_port` sets it on every node, so the peer's port is our own
configured `settings.udp_port`. Default 1716 → production behaviour unchanged.

- `src/protocol/types.rs` — `fallback_udp_port()` is gone. `peer_udp_port(configured: u16) -> u16`
  replaces it: production returns `configured`; test builds (`cfg(test)` or the
  `test-helpers` feature) return `TEST_UDP_PORT` when `configured == DEFAULT_UDP_PORT`
  and `configured` otherwise. The existing test is renamed to
  `test_peer_udp_port_never_targets_the_production_port_in_test_builds` and calls
  `peer_udp_port(DEFAULT_UDP_PORT)`; a new `test_peer_udp_port_keeps_a_configured_port`
  pins `peer_udp_port(50123) == 50123`.
- `src/protocol/connection/mod.rs` — `ConnectionManager` gains
  `discovery_udp_port: std::sync::atomic::AtomicU16` (initialised to `DEFAULT_UDP_PORT`
  in `new`) plus `pub fn set_discovery_udp_port(&self, port: u16)` and
  `pub fn discovery_udp_port(&self) -> u16` (Relaxed ordering).
- `src/protocol/connection/outbound.rs` — `connect_to_device` resolves the
  reverse-connection fallback target through
  `crate::protocol::types::peer_udp_port(self.discovery_udp_port())`; the seam
  parameter of `connect_to_device_with_fallback_port` is renamed
  `fallback_udp_port` → `peer_udp_port`, and its doc comment now names the
  configured port.
- `src/app.rs` — `AppState::new_inner` calls
  `connection_manager.set_discovery_udp_port(settings.udp_port)` directly after
  the `ConnectionManager::new` line.
- `src/services/service_manager.rs` — `on_mdns_device_resolved` resolves its
  unicast target through `crate::protocol::types::peer_udp_port(state.settings.udp_port)`;
  the doc comments that named the old function now name `peer_udp_port`.
  `test_state_with_udp_port(port)` was added beside `test_state()`.
- `CHANGELOG.md` — one `TODO-COPY` line under `[Unreleased] / Changed` (see the
  note at the end of this file).
- `grep -rn fallback_udp_port src tests` → no hits.

New tests (all four are new behaviour, not renamed ones):

| test | file |
| --- | --- |
| `test_peer_udp_port_never_targets_the_production_port_in_test_builds` (renamed) | `src/protocol/types.rs` |
| `test_peer_udp_port_keeps_a_configured_port` | `src/protocol/types.rs` |
| `test_state_carries_the_configured_discovery_port` | `src/app.rs` |
| `test_mdns_resolve_unicasts_to_the_configured_udp_port` | `src/services/service_manager.rs` |
| `test_connect_to_device_dial_failure_unicasts_to_the_configured_discovery_port` | `src/protocol/connection/outbound.rs` |

## How it was verified

### The claim's own scenario, failing BEFORE and passing AFTER

The scenario is a deployment that sets `udp_port`: the peer must receive our
identity on the CONFIGURED port. Two tests exercise it end to end through the
production entry points (the public `connect_to_device` and the production
`on_mdns_device_resolved` wrapper), each against a real loopback capture socket
whose port is the configured one.

**BEFORE the change** (the unicast went to the default, so the capture socket
saw nothing):

```
$ cargo test --all-features --lib test_connect_to_device_dial_failure_unicasts_to_the_configured_discovery_port
running 1 test
test protocol::connection::outbound::tests::test_connect_to_device_dial_failure_unicasts_to_the_configured_discovery_port ... FAILED

thread '...' panicked at src/protocol/connection/outbound.rs:651:10:
the fallback datagram must arrive on the CONFIGURED discovery port: Elapsed(())
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1241 filtered out
```

```
$ cargo test --all-features --lib test_mdns_resolve_unicasts_to_the_configured_udp_port
running 1 test
test services::service_manager::tests::test_mdns_resolve_unicasts_to_the_configured_udp_port ... FAILED

thread '...' panicked at src/services/service_manager.rs:874:13:
the production wrapper must unicast to the CONFIGURED discovery port (settings.udp_port), i.e. the capture socket's port here, within 2 s
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1243 filtered out
```

**AFTER the change** (both green, plus the pre-existing tripwire):

```
$ cargo test --all-features --lib test_connect_to_device_dial_failure_unicasts_to_the_configured_discovery_port
test protocol::connection::outbound::tests::test_connect_to_device_dial_failure_unicasts_to_the_configured_discovery_port ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1241 filtered out

$ cargo test --all-features --lib mdns_resolve
running 10 tests
test services::service_manager::tests::test_mdns_resolve_unicasts_our_identity_and_never_dials ... ok
test services::service_manager::tests::test_mdns_resolve_with_srv_port_zero_still_reaches_the_peer ... ok
test services::service_manager::tests::test_mdns_resolve_production_wrapper_targets_the_test_udp_port ... ok
test services::service_manager::tests::test_mdns_resolve_leaves_the_registry_untouched ... ok
test services::service_manager::tests::test_mdns_resolve_split_brain_is_refused ... ok
test services::service_manager::tests::test_mdns_resolve_self_is_ignored ... ok
test services::service_manager::tests::test_mdns_resolve_already_connected_does_not_unicast ... ok
test services::service_manager::tests::test_mdns_resolve_unicasts_to_the_configured_udp_port ... ok
test services::service_manager::tests::test_mdns_resolve_throttles_repeat_answers_to_one_address ... ok
test services::service_manager::tests::test_mdns_resolve_throttle_is_keyed_per_address ... ok
test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 1234 filtered out
```

The tripwire `test_mdns_resolve_production_wrapper_targets_the_test_udp_port` keeps
its logic unchanged (bind `TEST_UDP_PORT`, call the production wrapper,
drain-and-match on `OUR_ID` + the marker TCP port 1764); only its assertion
message now says `peer_udp_port`.

### The other two new tests, watched failing for the right reason

`src/protocol/types.rs` — the test-build remap was missing when the test first
ran (the function existed, the mapping did not):

```
$ cargo test --all-features --lib peer_udp_port
running 2 tests
test protocol::types::tests::test_peer_udp_port_keeps_a_configured_port ... ok
test protocol::types::tests::test_peer_udp_port_never_targets_the_production_port_in_test_builds ... FAILED
thread '...' panicked at src/protocol/types.rs:574:9:
assertion `left == right` failed
  left: 1716
 right: 41716
test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 1239 filtered out
```

`src/app.rs` — the connection manager carried the default instead of the
configured port:

```
$ cargo test --all-features --lib test_state_carries_the_configured_discovery_port
test app::tests::test_state_carries_the_configured_discovery_port ... FAILED
thread '...' panicked at src/app.rs:287:9:
assertion `left == right` failed: the connection manager must carry the configured discovery port
  left: 1716
 right: 50123
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1242 filtered out
```

### Mutations (each one broke the behaviour on purpose and the named test went red)

| mutation | test that went red | result |
| --- | --- | --- |
| `outbound.rs`: `peer_udp_port(self.discovery_udp_port())` → `peer_udp_port(DEFAULT_UDP_PORT)` | `test_connect_to_device_dial_failure_unicasts_to_the_configured_discovery_port` | FAILED — "the fallback datagram must arrive on the CONFIGURED discovery port: Elapsed(())" |
| `service_manager.rs`: `peer_udp_port(state.settings.udp_port)` → `peer_udp_port(DEFAULT_UDP_PORT)` | `test_mdns_resolve_unicasts_to_the_configured_udp_port` | FAILED — "the production wrapper must unicast to the CONFIGURED discovery port (settings.udp_port) … within 2 s" |
| `app.rs`: `set_discovery_udp_port(settings.udp_port)` → `set_discovery_udp_port(DEFAULT_UDP_PORT)` | `test_state_carries_the_configured_discovery_port` | FAILED — left 1716, right 50123 |
| `types.rs`: drop the test-build remap (return `configured` in both builds) | `test_peer_udp_port_never_targets_the_production_port_in_test_builds` | FAILED — left 1716, right 41716 |

Every mutation was reverted and the suite re-run green.

### Final command output

`cargo test --all-features` — 1468 passed, 1 failed. The one failure is the
sandbox's missing X display, exactly as the brief predicts:

```
$ cargo test --all-features --no-fail-fast
...
---- x11_backend_roundtrips_with_independent_xclip stdout ----
thread 'x11_backend_roundtrips_with_independent_xclip' panicked at tests/clipboard_x11.rs:129:10:
backend set must succeed: Internal("xclip exited with exit status: 1")
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.05s
...
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.49s

error: 1 target failed:
    `--test clipboard_x11`
```

Totals across the 38 test binaries: `passed=1468 failed=1` (the X11 one).

**Sandbox note (not a code failure):** with the environment's proxy variables
in place, `tests/cli_integration.rs` fails 13 of its 15 tests with
`cannot reach daemon at http://127.0.0.1:…/api/v1/…: CONNECT proxy failed:
proxy server responded 403/403`. The sandbox exports
`HTTPS_PROXY=http://127.0.0.1:18080`, and the CLI's `ureq` agent honours it, so
the CLI's calls to its own loopback daemon are tunnelled through the egress
proxy, which answers 403. Unsetting the proxy variables makes all 15 pass:

```
$ env -u HTTPS_PROXY -u NO_PROXY -u ALL_PROXY -u HTTP_PROXY -u http_proxy -u https_proxy -u all_proxy \
    cargo test --all-features --test cli_integration
running 15 tests
test test_unreachable_maps_to_exit_2_with_hint ... ok
test test_share_rejects_unreadable_file_before_any_request ... ok
test test_unauthorized_maps_to_exit_1_with_message ... ok
test test_api_error_maps_to_exit_1 ... ok
test test_clipboard_set_sends_json_body ... ok
test test_devices_table_request_shape_and_output ... ok
test test_devices_json_merged_output ... ok
test test_pair_incoming_json_without_yes_refuses_instead_of_prompting ... ok
test test_share_resolves_prefix_and_streams_file_body ... ok
test test_pair_incoming_request_without_yes_refuses_when_not_a_tty ... ok
test test_pair_incoming_refuses_when_request_vanishes_before_accept ... ok
test test_pair_incoming_refuses_when_verification_key_changed ... ok
test test_pair_incoming_reports_failure_when_daemon_did_not_pair ... ok
test test_pair_shows_sas_and_polls_until_paired ... ok
test test_pair_incoming_request_prints_sas_and_accepts_with_yes ... ok
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

`cargo clippy --all-features --all-targets -- -D warnings`:

```
    Checking rust-connect v0.2.0 (/tmp/delegate-rust-connect-wip-task-90-brief)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 13.42s
exit=0
```

`cargo fmt --check`:

```
exit=0
```

### Contradictions with the brief

None. Every instruction in the brief matched the code as written, including the
names of the settings binding in `src/app.rs` (`settings`) and the seam
parameter in `outbound.rs`.

## Critique — blunt

**1. The rule is an unverifiable operational convention, and violating it is
invisible.** The peer's UDP discovery port is never advertised. The mDNS TXT
record carries only `id`/`name`/`type`/`protocol` and the SRV record carries the
TCP port (`src/protocol/mdns_discovery.rs:263-278`), so
`peer_udp_port(settings.udp_port)` is a GUESS that the peer runs the same
`udp_port`. If one node is configured and the other is not, the datagram is
dropped on the floor: `send_to` succeeds, nobody answers, no error is logged,
and the peer never learns our identity. The symptom is "discovery is broken".

**Correction (review, 2026-12-08):** the journal does name the port. Both legs
log the target address, port included, at info on a successful send
(`outbound.rs:410-415` `reverse_fallback_sent`, `service_manager.rs:347-352`
`mdns_identity_unicast_sent`) and at warn on a send error. What no log can say
is which port the peer actually listens on, since that is not advertised.

**2. The audit-A2 guard now covers only the exact default, and that is a hole
this change opens.** `peer_udp_port` remaps 1716 onto 41716 and passes every
other value through unchanged — including 1717-1764. **Correction (review,
2026-12-08):** 1717-1764 is KDE Connect's TCP range (`MIN_PORT..=MAX_PORT`); its
UDP discovery listener is on 1716 only, and no test configures a UDP port in
that range, so the hole below is latent. A test that
configures `udp_port = 1717` in a test build aims straight at a live daemon's
port: the exact incident class the 2026-09-06 audit A2 write-up is about. The
old code had no such hole (it always aimed at `TEST_UDP_PORT`). The same hole
already exists in `DiscoveryService::new` (`src/protocol/discovery.rs:100`
refuses only the exact default), so the change is at least consistent with the
repo — but consistency with a hole is not the same as safety. Remapping
anything inside `MIN_PORT..=MAX_PORT` in test builds would close both.

**3. Two sources of truth for one number.** The mDNS path reads
`state.settings.udp_port`; the outbound path reads
`connection_manager.discovery_udp_port()`, a copy taken at boot. The brief
mandates both, and the atomic was chosen precisely so the port could change at
runtime — and if it ever does, the mDNS path keeps using the stale
`settings.udp_port` and the two unicast paths diverge silently, with no test
covering the divergence. One source (the connection manager) for both paths
would be strictly better.

**4. The strongest argument for the brief is that the other legs of the same
handshake already assumed the symmetry — I tried to break this and could not.**
The UDP broadcast leg was already custom-port-aware before this change:
`DiscoveryService::new` binds the configured port (`discovery.rs:126`) and
broadcasts to it (`discovery.rs:204-206`). So a deployment with a custom
`udp_port` was ALREADY viable only in a fully symmetric deployment — our
broadcast to 5000 is invisible to a peer listening on 1716, and our listener on
5000 never hears the peer's broadcast to 1716. The two unicast paths were the
last legs that ignored the setting, and this change closes that gap rather than
creating a new asymmetry. (It also means `--port N`, which sets `tcp_port` AND
`udp_port` (`bootstrap.rs:100-103`), now moves the unicast as well — consistent
with the broadcast leg it always moved.) The corollary nobody writes down:
**stock Android listens on 1716 and cannot be told otherwise**, so a desktop
configured with a custom `udp_port` can never complete an mDNS handshake with
an Android phone. Before this change the phone's leg (phone → us, aimed at
1716) already failed, so the mixed deployment was already broken; after this
change our leg fails too. Nothing is lost — but "set `udp_port`" reads like a
supported per-node knob and it is not, and the docs should say so.

**5. What the tests do not cover.**
- No test drives the whole chain in one go: `AppState::new` → `start_services`
  → an mDNS resolve against a non-default port. The chain is covered
  piecewise (app test: settings → connection manager; outbound test: connection
  manager → datagram; service_manager test: settings → datagram), and the seam
  between "the daemon actually runs with a non-default port" and "the unicast
  aims there" is untested end to end.
- Nothing pins that the configured port is in the KDE Connect range.
  `AppSettings::validate()` (`src/config/settings.rs:286`) only rejects 0, so a
  user can point the unicast at port 50000, where no KDE Connect peer listens,
  and get a silent no-op. Android's own range check is on the identity's
  `tcpPort` (a peer drops an identity whose `tcpPort` falls outside
  1716-1764, live-proven 2026-07-29); the UDP DESTINATION port this change
  introduces is not checked anywhere.
- `udp_port = 0` is rejected by `AppSettings::validate()` but `AppState::new`
  does not validate, so a state built outside `bootstrap::create_state` can
  carry 0 and aim the unicast at port 0.
- The IPv6 leg of the unicast is exercised at the default port only
  (`test_reverse_fallback_reaches_an_ipv6_peer`); the port resolution itself is
  address-family agnostic, so this is a minor gap.

**6. The names say the wrong thing.** `peer_udp_port(configured)` reads like it
resolves the peer's port FROM something; it actually takes OUR configured port
and returns the port to aim at. `discovery_udp_port` on the connection manager
reads like it describes OUR listener; it describes the port we aim the
unicast AT. `unicast_target_port` / `peer_discovery_udp_port` would be honest.
The doc comments carry the distinction; the identifiers do not.

**7. `peer_udp_port` is a build-dependent free function, and one caller
forgetting it is the whole incident.** The function silently returns a
different port in a test build than in a production build. Every call site
must remember it; the old code had the same hazard, but the hazard is now
spread over two call sites that read their port from two different places.
A method on the port itself (`configured.peer_udp_port()`) or a wrapper type
would make the omission impossible to compile.

## Notes on strings

`CHANGELOG.md` carries a single `TODO-COPY` line under `[Unreleased] /
Changed`. `CONTRIBUTING.md` ("Pull requests") asks for a changelog line for a
user-visible change, and this change is user-visible, but the brief supplies no
customer-facing wording and I was told not to write customer-facing text. The
line to replace the placeholder with, in the file's own voice:

> The identity unicast (the mDNS resolve and the reverse-connection fallback
> after a failed dial) now goes to the configured `udp_port` instead of always
> the default 1716. A deployment that sets `udp_port` on every node now reaches
> its peers on that port. Nodes with different `udp_port` settings still cannot
> see each other.
