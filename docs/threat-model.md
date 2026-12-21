# Threat Model

Scope: the `rust-connect` daemon, its REST API, and its implementation of
the KDE Connect protocol (UDP/TCP 1716 discovery and transport, TLS,
pairing, payload transfers). Assets: paired-device trust, local files
(received shares, identity keys in `~/.local/share/rust-connect`), the
REST API control surface, and desktop session access (notifications,
clipboard, input injection, MPRIS).

## Adversary class A: unauthenticated LAN attacker

Anyone on the same broadcast domain; no credentials.

**Reach.** UDP discovery replies, inbound TCP on 1716, the TLS handshake,
and pair-request packets. They see identity broadcasts (name, device ID,
capabilities) sent every 60 s by default — inherent to the protocol.

**Mitigations.**

- Unpaired peers can only send pair/unpair packets; every other packet
  type is dropped before reaching plugins.
- TOFU SHA256 fingerprint pinning enforced during the TLS handshake by
  custom certificate verifiers (`src/protocol/connection/tls.rs`).
- Pairing acceptance itself is refused without a peer certificate —
  either presented on the live session or already pinned — so a
  pairing can never exist without an identity anchor
  (`src/protocol/pairing/mod.rs` `has_identity_anchor`, vk #1056).
- Pairing requires a human-confirmed 32-bit SAS (Short Authentication
  String) with a 1800 s freshness window, matching Android's
  `PairingHandler`; pairing rate-limited to 10 concurrent pending.
- Pre-auth identity reads capped at 512 KiB (mirrors Android
  `LanLinkProvider`).
- Per-IP outbound rate limit throttles what a spoofed discovery
  response can make this host emit. Two paths carry it: the dials such a
  response triggers (`CONNECTION_RATE_LIMIT`, `connection/outbound.rs`),
  and the identity unicast that answers an mDNS resolve
  (`ConnectionManager::allow_mdns_unicast`, same window, deliberately a
  separate map so a failing dial loop cannot suppress the unicast that
  recovers the peer).

**Residual risks.** An active MITM during the first-connection pairing
window can attempt to race the SAS comparison — the SAS is the only
defense, as upstream. Spoofed identity broadcasts can cause outbound
dials to attacker hosts (rate-limited, and no trust is gained without
pairing). LAN discovery disclosure cannot be disabled without disabling
discovery (`rust-connect computer --visible off`, or `--lan off`).

### Over Bluetooth

Off by default. KDE Connect does not encrypt there itself: the link has the
encryption of Bluetooth, and a certificate is sent along without proof that the
sender has its key.

**Reach.** Only devices that are paired with this computer in the system's
Bluetooth settings (`RequireAuthentication`, and the caller checks for it too).

**Mitigations.** The certificate sent has to be the one the device was paired
with here, and one for its ID. A device that already has a link is not let in a
second time. Files go over the same encrypted link.

**Residual risk.** Certificates are public. A device that is paired in the
Bluetooth settings, such as a headset or someone's old phone, could send the
certificate of a device that is paired here and be taken for it while that one
is away. KDE Connect has the same gap. Whoever turns Bluetooth on trusts every
device in that list: remove the ones that should not have it.

## Adversary class B: malicious paired device

A device that completed pairing — e.g. a compromised phone or a device
paired under class-A MITM.

**Reach.** The full paired packet surface: every plugin the device
advertised capabilities for, plus payload (file) transfers.

**Mitigations.**

- Received files one at a time per device, cancellable, and payload transfers
  bounded to the `payloadSize` where the device declares one, over TLS.
- Packet size caps (512 KiB pre-auth identity reads, 32 MiB steady-state)
  and per-connection rate limits bound resource exhaustion.
- Plugins only honor capabilities negotiated at handshake; runcommand
  and input injection are limited to what the local configuration
  exposes.
- A device can run only the commands set up here.

**Residual risks.** Pairing is the trust boundary — a paired device can
inject input, read notifications, and push files of any size, so it can
fill the disk unless the user cancels the transfer. The commands set up for it
run as the user and outside the service's sandbox, as from a terminal. Resource exhaustion is
only partially mitigated by the packet size and rate caps. Pair deliberately; unpair aggressively.

## Adversary class C: malicious local process

Code running as the same user (or root) on the host.

**Reach.** The REST API, the identity key material, the session D-Bus.

**Mitigations.**

- REST API binds 127.0.0.1 by default — not reachable off-host unless
  explicitly reconfigured.
- API key authentication with constant-time comparison; the key is
  auto-generated, stored owner-only (mode 0600), and never logged.
- Per-IP API rate limiting.
- systemd hardening in `packaging/rust-connect.service`:
  `NoNewPrivileges`, a system call filter,
  `ProtectSystem=strict`, `ProtectKernelTunables`, `ProtectControlGroups`,
  `ProtectHostname`, a hidden `/dev/kmsg`, and the `Restrict*` settings. Those
  from `ProtectSystem` to `/dev/kmsg` need a namespace of the user's own. Where
  the system does not allow that (Ubuntu 24.04) they have no effect; the
  others hold.

**Residual risks.** A same-user process can read the API key and
identity keys from disk — this is inherent to running unprivileged; the
API key is the only barrier, and it is weak against a local reader. If
the API is rebound to a LAN address, weak key handling turns it into a
remote control surface: generate a fresh key and treat it as a secret.
systemd hardening limits post-compromise damage, not compromise.

The D-Bus interface of KDE Connect has no key: whoever is on the user's
session bus can do with the devices what its methods do, as with
kdeconnect-kde. That is the same user's programs, which can read the API key
too. A sandboxed one (Flatpak, Snap) reaches it only if it was given
`org.kde.kdeconnect`, or the whole bus.

## The check for a new version

On by default. A minute after it starts and then once an hour, the daemon sends
one `HEAD` request to
`github.com/georgeglarson/rust-connect/releases/latest`
(`src/services/update_check.rs`). It is the only thing it asks the internet by
itself. "Check for updates" on the web page and `rust-connect check-for-updates`
send the same request at once, also when the hourly check is off.

**Reach.** GitHub learns that this IP address runs rust-connect. Whoever is on
the way to it sees a connection to `github.com`, not what is asked. Whoever can
answer in GitHub's name can claim that there is a new version.

**Mitigations.** TLS, with the system's list of trusted certificates. The
request carries the program's name and nothing else. Of the answer only the
`Location` header is read, and of that only a version of three numbers. The link
shown is built from that number here, so an answer cannot send the user to
another page. Nothing is downloaded or installed. A failed check is shown only
to who asked for it; the web page says when GitHub last answered.

**Residual risk.** An answer can be held back, so that the user does not hear of
a new version. `rust-connect computer --update-check off` ends the hourly
requests.
