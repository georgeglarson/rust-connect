use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, error, info, trace, warn};

use tokio_util::sync::CancellationToken;

use crate::device::types::{DeviceId, DeviceType};
use crate::protocol::address::Asked;
use crate::protocol::bluetooth::Channels;
use crate::protocol::crypto::CertificateManager;
use crate::protocol::packet::PacketSerializer;
use crate::protocol::payload_transfer::PayloadTransfer;
use crate::protocol::transcript::{self, Direction};
use crate::protocol::types::{ConnectionInfo, Identity, Packet, DEFAULT_UDP_PORT};
use crate::utils::errors::{Error, Result};

pub(crate) mod closing;
mod inbound;
mod outbound;
pub(crate) mod over_bluetooth;
pub(crate) mod tls;

#[cfg(any(test, feature = "test-helpers"))]
pub(crate) use tls::TlsStream;

pub(crate) trait Duplex:
    tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin
{
}
impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> Duplex for S {}

/// What packets go over: TLS on a network, a channel on Bluetooth.
pub(crate) type LinkStream = Box<dyn Duplex>;

pub(crate) type Halves = (
    tokio::io::ReadHalf<LinkStream>,
    tokio::io::WriteHalf<LinkStream>,
);

pub(crate) fn halves(stream: impl Duplex + 'static) -> Halves {
    tokio::io::split(Box::new(stream) as LinkStream)
}

pub(crate) struct Connection {
    pub(crate) read_stream: Mutex<BufReader<tokio::io::ReadHalf<LinkStream>>>,
    /// How many packets have begun to arrive.
    pub(crate) packets_begun: std::sync::atomic::AtomicU64,
    pub(crate) write_stream: Mutex<tokio::io::WriteHalf<LinkStream>>,
    pub(crate) info: Mutex<ConnectionInfo>,
    pub(crate) generation: u64,
    pub(crate) peer_cert: Option<Vec<u8>>,
    pub(crate) peer_addr: Option<std::net::SocketAddr>,
    /// Our own address on this link, captured before TLS. The payload
    /// sender advertises it (2026-09-02 audit, D3): a route probe picked
    /// the default-route address, which is wrong under a VPN exit node.
    pub(crate) local_addr: Option<std::net::SocketAddr>,
    /// What else goes over the same Bluetooth connection. None on a network.
    pub(crate) channels: Option<Channels>,
    /// [`ConnectionManager::network`], watched for as long as the link is
    /// there: off and on again ends it, also before its packets are read.
    network: tokio::sync::watch::Receiver<bool>,
    /// The state of the pins ([`CertificateManager::pins_revision`]) in
    /// which `peer_cert` was seen to be the one its device is paired with.
    /// 0: not seen yet.
    pinned: AtomicU64,
    /// Our encrypted identity has been sent, so other packets may follow.
    greeted: AtomicBool,
    sending: SendState,
}

/// What every sender on one link has to know about it.
#[derive(Default)]
struct SendState {
    /// The link is being closed: a write stuck on it lets go of
    /// `write_stream` at once.
    closing: CancellationToken,
    /// A packet was cut off partway, so whatever is sent next would be read
    /// as the rest of it. Nothing more is sent, and the read side ends the
    /// link.
    broken: CancellationToken,
    /// When the first of ours, past the identity, went out, and how many
    /// packets the other side had begun to send by then
    /// (`protocol::quiet_link`).
    first_sent: std::sync::OnceLock<(u64, tokio::time::Instant)>,
}

/// Marks the link broken when a packet is left half sent: by an error, or
/// because the caller stopped waiting and its future was dropped. Until the
/// flush is done, the end of it may still be in the TLS buffer.
struct HalfSent<'a> {
    link: &'a SendState,
    armed: bool,
}

impl Drop for HalfSent<'_> {
    fn drop(&mut self) {
        // A link being closed is already on its way out.
        if self.armed && !self.link.closing.is_cancelled() {
            self.link.broken.cancel();
        }
    }
}

impl Connection {
    /// Let go of a link that `by`, to the same device, has replaced. The
    /// device closes it itself when it takes the new one, and is given
    /// `TAKEN_WITHIN` for that once it knows who we are. Not longer: when
    /// both sides made a link at once, the device may have taken this one,
    /// and has to hear that it is not used here. Closed at once, it would be the only link
    /// the device knows: kdeconnect-kde then drops a device that is not
    /// paired, and has no D-Bus object for the one that comes back at once
    /// (daemon.cpp, onDeviceStatusChanged).
    fn replaced(self: Arc<Self>, by: Arc<Self>) {
        self.sending.closing.cancel();
        tokio::spawn(async move {
            // On one that never heard who we are, the device is not yet.
            if self.greeted.load(Ordering::Relaxed) {
                let greeted = async {
                    while !by.greeted.load(Ordering::Relaxed) {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                };
                let _ = tokio::time::timeout(EXCHANGE_WAIT, greeted).await;
                drop(by);
                tokio::time::sleep(TAKEN_WITHIN).await;
            }
            self.close().await;
        });
    }

    /// Close the sending side. A packet still on its way is cut short.
    async fn close(&self) {
        self.sending.closing.cancel();
        let _ = tokio::time::timeout(CLOSE_WAIT, async {
            self.write_stream.lock().await.shutdown().await
        })
        .await;
    }
}

/// What a manager with no paired source assumes. Test builds link two bare
/// managers without pairing them; everything else sends nothing.
const PAIRING_UNCHECKED: bool = cfg!(any(test, feature = "test-helpers"));

/// The pairing handler's live map of paired devices
/// (`PairingHandler::paired_handle`).
pub type PairedDevices = Arc<RwLock<HashMap<DeviceId, jiff::Timestamp>>>;

pub struct ConnectionManager {
    /// Whether devices are to be reached over the network at all. Off,
    /// nothing is sent there and nobody listens.
    pub(crate) network: tokio::sync::watch::Sender<bool>,
    pub(crate) connections: Arc<RwLock<HashMap<DeviceId, Arc<Connection>>>>,
    pub(crate) closing: closing::Closing,
    pub(crate) cancel_tokens: Arc<RwLock<HashMap<DeviceId, CancellationToken>>>,
    pub(crate) last_connection_attempt: Arc<RwLock<HashMap<DeviceId, Instant>>>,
    /// Per-IP throttle for the mDNS identity unicast (vk #1101). Kept
    /// SEPARATE from `last_connection_attempt` on purpose: sharing that
    /// map would let a failing dial loop suppress the very unicast that
    /// recovers the peer, which is the case vk #1101 exists to fix.
    pub(crate) last_mdns_unicast: Arc<RwLock<HashMap<String, Instant>>>,
    pub(crate) asked: Arc<Asked>,
    pub pending_connections: Arc<std::sync::Mutex<std::collections::HashSet<DeviceId>>>,
    /// Phones whose last link was dropped for answering nothing, and that
    /// have not answered since (`protocol::quiet_link`).
    quiet_links: std::sync::Mutex<std::collections::HashSet<DeviceId>>,
    pub(crate) cert_manager: Arc<CertificateManager>,
    pub(crate) device_id: Arc<std::sync::RwLock<String>>,
    pub(crate) device_name: Arc<std::sync::RwLock<String>>,
    device_type: std::sync::OnceLock<DeviceType>,
    pub incoming_caps: Arc<std::sync::RwLock<Vec<String>>>,
    pub outgoing_caps: Arc<std::sync::RwLock<Vec<String>>>,
    pub(crate) generations: Arc<RwLock<HashMap<DeviceId, u64>>>,
    /// The actual bound TCP port, once known (Task 2.3 gap A plumbing):
    /// `get_identity()` uses this instead of always advertising
    /// `DEFAULT_TCP_PORT`, which matters for the reverse-connection
    /// fallback's UDP identity — Android silently drops a tcpPort outside
    /// 1716-1764 (live-proven 2026-07-29), and if the daemon actually
    /// bound a DIFFERENT free port in that range (1716 taken), the
    /// fallback identity must carry the real one. `None` (the default for
    /// any caller that never calls `set_tcp_port`, e.g. tests) preserves
    /// the prior DEFAULT_TCP_PORT behavior exactly.
    pub(crate) tcp_port: Arc<std::sync::RwLock<Option<u16>>>,
    /// The configured discovery port the identity unicast targets. The
    /// unicast goes to 1716 — where stock Android listens, and where it
    /// cannot be told otherwise — AND to this port when it differs; this
    /// value is the configured `settings.udp_port`. Default 1716, set at
    /// boot by `AppState::new_inner`. Read through
    /// [`ConnectionManager::discovery_udp_port`]; the target LIST and the
    /// test-build port remap (`types::peer_udp_ports`) are applied by the
    /// caller.
    pub(crate) discovery_udp_port: std::sync::atomic::AtomicU16,
    /// Peer's last-known advertised `incomingCapabilities` (Task 2.3 gap D;
    /// `core/device.cpp:358-363` `Device::sendPacket`). Populated on a
    /// fresh identity exchange (`accept_incoming`, `connect_to_device`)
    /// with the SAME non-empty-both guard as
    /// `Device::apply_capability_update` (device/types.rs) — a
    /// legitimately empty pre-exchange identity, or a hostile empty-caps
    /// one, must not erase capabilities already learned. No entry means
    /// "unknown" (never gates) rather than "empty" (would gate
    /// everything) — see `record_peer_capabilities` and `send_packet`'s
    /// gate for why that distinction is load-bearing for the pairing flow.
    pub(crate) peer_capabilities: Arc<RwLock<HashMap<DeviceId, Vec<String>>>>,
    /// Disposition of a split-brain identity on the mDNS resolve path
    /// (`discovery_handlers::on_mdns_device_resolved`); the UDP path keeps
    /// its own copy on `DiscoveryService`. Build default via
    /// `SplitBrainPolicy::default_for_build`.
    pub(crate) split_brain_policy: Arc<std::sync::RwLock<crate::protocol::SplitBrainPolicy>>,
    /// The per-device plugin switches, handed over once at boot by
    /// `AppState::new_inner` ([`Self::set_plugin_switches`]). Unset (every
    /// manager a test builds by hand) means every plugin is on — the
    /// behaviour before switches existed.
    plugin_switches: std::sync::OnceLock<Arc<crate::plugins::PluginSwitches>>,
    /// The devices the user paired ([`Self::set_paired_source`]). Unset
    /// means no device is paired; see [`PAIRING_UNCHECKED`] for tests.
    paired: std::sync::OnceLock<PairedDevices>,

    /// Test-only shadow set: device IDs declared "connected" without
    /// a real TLS link. The capability gate's
    /// `capable_consumer_ids` checks this set in addition to the
    /// real `connections` map, so integration tests can drive
    /// peer-connect/disconnect cycles without standing up a real
    /// TLS handshake. The set is empty in production — populated
    /// only by `mark_fake_connected_for_test`. Gated on
    /// `test-helpers` so production builds carry zero overhead.
    #[cfg(any(test, feature = "test-helpers"))]
    pub(crate) fake_connected: Arc<std::sync::Mutex<std::collections::HashSet<DeviceId>>>,
    /// Test-only generation shadow. Lets the registry-level
    /// supersede guard (audit §C) be exercised without standing up a
    /// real TLS pair: a test inserts a generation here, and
    /// `get_generation` consults it under `cfg(test)` after the real
    /// `connections` map. Empty in production — the test path is
    /// compiled out and `get_generation` skips the shadow entirely.
    #[cfg(any(test, feature = "test-helpers"))]
    pub(crate) test_generations: Arc<std::sync::RwLock<HashMap<DeviceId, u64>>>,
}

/// Android caps identity/packet lines at 512 KiB (LanLinkProvider.java:68,
/// MAX_IDENTITY_PACKET_SIZE).
pub(crate) const MAX_PACKET_SIZE: usize = 524_288;
/// The references' STEADY-STATE line cap: 32 MiB (landevicelink.cpp:19,
/// LanLink.java:46). Applies only after the link is established — the
/// pre-auth identity reads keep the 512 KiB cap above.
pub(crate) const MAX_STEADY_PACKET_SIZE: usize = 32 * 1024 * 1024;
/// Android allows a minimum of 1 second between connections to the same
/// device (LanLinkProvider.java:71,
/// MILLIS_DELAY_BETWEEN_CONNECTIONS_TO_SAME_DEVICE). `pub` (not
/// `pub(crate)`) so the fault suite (Task 2.4, vk #990) can pace its
/// redial scenarios off the real value instead of guessing a sleep
/// duration that silently drifts from it.
pub const CONNECTION_RATE_LIMIT: Duration = Duration::from_millis(1000);

/// Read one `\n`-delimited packet line, enforcing `max_len` DURING the read
/// rather than after it: as soon as the accumulated bytes would exceed the
/// cap the read fails with `PacketTooLarge`, without waiting for the
/// delimiter or EOF. Mirrors Android's `readLineBounded`
/// (LanLinkProvider.java:153,308) — a plain `read_until(b'\n', …)` buffers
/// unboundedly from a peer that never sends `\n`.
///
/// Semantics otherwise match `read_until(b'\n', ...)`: the delimiter is
/// included in `buf`, the number of bytes appended is returned, and 0 means
/// EOF with nothing read.
pub(crate) async fn read_line_bounded<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_len: usize,
) -> Result<usize>
where
    R: AsyncBufRead + Unpin,
{
    let start = buf.len();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(buf.len() - start);
        }
        let newline_at = available.iter().position(|&b| b == b'\n');
        let take = newline_at.map_or(available.len(), |p| p + 1);
        if buf.len() + take > max_len {
            return Err(Error::PacketTooLarge {
                size: buf.len() + take,
                max: max_len,
            });
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline_at.is_some() {
            return Ok(buf.len() - start);
        }
    }
}

/// Outcome of one steady-state line read.
pub(crate) enum SteadyLine {
    /// A `\n`-terminated line (or a partial line at EOF) is in `buf`.
    Line(usize),
    /// A line exceeded the cap: it was consumed to its delimiter and
    /// DISCARDED. The references skip oversized lines instead of killing
    /// the link (landevicelink.cpp:98-101, LanLink.java:85-88).
    OversizeSkipped,
    /// EOF with nothing read.
    Eof,
}

/// How long a read waits for the peer to send anything. Between packets it
/// ends in an idle tick; within one it means the peer is stuck. A packet
/// that keeps arriving may take as long as it needs.
const READ_WAIT: Duration = Duration::from_secs(30);

/// How long a write waits for the peer to take any more of a packet. A
/// packet that keeps moving may take as long as it needs; one that stops
/// means the peer is stuck or gone, and other packets wait behind it.
const WRITE_WAIT: Duration = Duration::from_secs(10);

/// How long a device that connected may take to say who it is.
pub(crate) const EXCHANGE_WAIT: Duration = Duration::from_secs(15);

/// How long a device may take to use a new link once it knows who we are.
pub(crate) const TAKEN_WITHIN: Duration = Duration::from_secs(2);

/// How long closing a link waits for the goodbye to be sent.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Steady-state variant of `read_line_bounded`: same framing, but a line
/// over `max_len` is skipped (consumed and discarded, reported as
/// `OversizeSkipped`) instead of failing the read — the next call reads the
/// NEXT line. The link must survive a peer's oversized packet.
pub(crate) async fn read_steady_line<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_len: usize,
) -> Result<SteadyLine>
where
    R: AsyncBufRead + Unpin,
{
    let start = buf.len();
    let mut discarding = false;
    loop {
        let available = tokio::time::timeout(READ_WAIT, reader.fill_buf())
            .await
            .map_err(|_| {
                Error::ConnectionError("the peer stopped in the middle of a packet".to_string())
            })??;
        if available.is_empty() {
            return Ok(if discarding {
                // EOF mid-discard: the link is closing anyway; let the
                // caller take its normal EOF path.
                SteadyLine::Eof
            } else if buf.len() == start {
                SteadyLine::Eof
            } else {
                SteadyLine::Line(buf.len() - start)
            });
        }
        let newline_at = available.iter().position(|&b| b == b'\n');
        let take = newline_at.map_or(available.len(), |p| p + 1);
        if discarding {
            reader.consume(take);
            if newline_at.is_some() {
                return Ok(SteadyLine::OversizeSkipped);
            }
            continue;
        }
        if buf.len() + take > max_len {
            // Cap exceeded: drop the accumulated bytes and consume the rest
            // of the line without buffering it.
            buf.truncate(start);
            discarding = true;
            reader.consume(take);
            if newline_at.is_some() {
                return Ok(SteadyLine::OversizeSkipped);
            }
            continue;
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline_at.is_some() {
            return Ok(SteadyLine::Line(buf.len() - start));
        }
    }
}

/// How a send is held to the per-device plugin switches
/// (src/plugins/switches.rs).
enum SendGate<'a> {
    /// The caller names no plugin. The packet type decides: the send is
    /// refused when every plugin that sends the type is off for the device.
    ByType,
    /// The caller is the plugin it names. That plugin's switch alone
    /// decides, whatever other plugins send the same type.
    ByPlugin(&'a str),
    /// Our identity, which belongs to the one link it was asked for on.
    OnLink(u64),
    /// The last word of a plugin that is being turned off.
    Farewell,
}

impl ConnectionManager {
    pub fn new(cert_manager: Arc<CertificateManager>) -> Result<Self> {
        Ok(Self {
            network: tokio::sync::watch::Sender::new(true),
            connections: Arc::new(RwLock::new(HashMap::new())),
            cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
            last_connection_attempt: Arc::new(RwLock::new(HashMap::new())),
            last_mdns_unicast: Arc::new(RwLock::new(HashMap::new())),
            asked: Arc::default(),
            pending_connections: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            quiet_links: std::sync::Mutex::new(std::collections::HashSet::new()),
            cert_manager,
            closing: closing::Closing::default(),
            device_id: Arc::new(std::sync::RwLock::new(String::new())),
            device_name: Arc::new(std::sync::RwLock::new("Rust Connect".to_string())),
            device_type: std::sync::OnceLock::new(),
            incoming_caps: Arc::new(std::sync::RwLock::new(vec![])),
            outgoing_caps: Arc::new(std::sync::RwLock::new(vec![])),
            generations: Arc::new(RwLock::new(HashMap::new())),
            tcp_port: Arc::new(std::sync::RwLock::new(None)),
            discovery_udp_port: std::sync::atomic::AtomicU16::new(DEFAULT_UDP_PORT),
            peer_capabilities: Arc::new(RwLock::new(HashMap::new())),
            split_brain_policy: Arc::new(std::sync::RwLock::new(
                crate::protocol::SplitBrainPolicy::default_for_build(),
            )),
            plugin_switches: std::sync::OnceLock::new(),
            paired: std::sync::OnceLock::new(),
            #[cfg(any(test, feature = "test-helpers"))]
            fake_connected: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            #[cfg(any(test, feature = "test-helpers"))]
            test_generations: Arc::new(std::sync::RwLock::new(HashMap::new())),
        })
    }

    /// How many packets have begun to arrive on the current link.
    pub(crate) async fn packets_begun(&self, device_id: &DeviceId) -> u64 {
        let connections = self.connections.read().await;
        connections.get(device_id).map_or(0, |link| {
            link.packets_begun
                .load(std::sync::atomic::Ordering::Relaxed)
        })
    }

    /// How many packets `device_id` has begun on its link of `generation`,
    /// and, once the first of ours past the identity has gone out, when
    /// that was and how many had begun by then; None when that link is
    /// gone (`protocol::quiet_link`). The first send is read before the
    /// count, so the count is never below the one it took.
    pub(crate) async fn begun_and_first_sent(
        &self,
        device_id: &DeviceId,
        generation: u64,
    ) -> Option<(u64, Option<(u64, tokio::time::Instant)>)> {
        let connections = self.connections.read().await;
        let link = connections
            .get(device_id)
            .filter(|link| link.generation == generation)?;
        let first_sent = link.sending.first_sent.get().copied();
        Some((link.packets_begun.load(Ordering::Relaxed), first_sent))
    }

    /// Note that `device_id` answered nothing on its link. False when that
    /// was already so the last time.
    pub(crate) fn mark_quiet(&self, device_id: &DeviceId) -> bool {
        self.quiet_links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(device_id.clone())
    }

    /// `device_id` has answered, or its link was not dropped.
    pub(crate) fn clear_quiet(&self, device_id: &DeviceId) {
        self.quiet_links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device_id);
    }

    pub async fn add_pending_connection(&self, device_id: &DeviceId) -> bool {
        let mut pending = self
            .pending_connections
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let added = pending.insert(device_id.clone());
        if !added {
            tracing::info!(device_id = %device_id, event = "duplicate_pending", "Connection already pending");
        }
        added
    }

    pub async fn remove_pending_connection(&self, device_id: &DeviceId) {
        let mut pending = self
            .pending_connections
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending.remove(device_id);
    }

    /// May we unicast our identity to `peer_ip` right now? Records the
    /// send when it returns true.
    ///
    /// The mDNS resolve leg used to reach the peer through
    /// `connect_to_device_with_fallback_port`, whose first act is the
    /// `CONNECTION_RATE_LIMIT` check — the throttle `docs/threat-model.md`
    /// credits under adversary class A for capping what a spoofed
    /// discovery response can make this host emit. vk #1101 replaced that
    /// dial with a unicast, which would have left the leg unthrottled: an
    /// attacker able to publish mDNS records could name any private IPv4
    /// address and set the rate. Same window, same per-IP shape, own map.
    pub(crate) async fn allow_mdns_unicast(&self, peer_ip: &std::net::IpAddr) -> bool {
        let key = peer_ip.to_string();
        let mut sent = self.last_mdns_unicast.write().await;
        if let Some(last) = sent.get(&key) {
            if last.elapsed() < CONNECTION_RATE_LIMIT {
                return false;
            }
        }
        sent.insert(key, Instant::now());
        sent.retain(|_, v| v.elapsed() < Duration::from_secs(60));
        true
    }

    pub fn split_brain_policy(&self) -> crate::protocol::SplitBrainPolicy {
        *self
            .split_brain_policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Production never calls this (the build default is `Refuse`);
    /// tests that pin the mDNS-path refusal do.
    pub fn set_split_brain_policy(&self, policy: crate::protocol::SplitBrainPolicy) {
        *self
            .split_brain_policy
            .write()
            .unwrap_or_else(|e| e.into_inner()) = policy;
    }

    pub fn set_capabilities(&self, incoming: Vec<String>, outgoing: Vec<String>) {
        *self
            .incoming_caps
            .write()
            .unwrap_or_else(|e| e.into_inner()) = incoming;
        *self
            .outgoing_caps
            .write()
            .unwrap_or_else(|e| e.into_inner()) = outgoing;
    }

    /// Merge additional capabilities into the advertised sets (panel
    /// b152dcc0). The daemon's capability collection runs ONCE at
    /// boot (daemon.rs:101-118), so a backend that comes alive later
    /// — e.g. shareinputdevices' portal session when M3 attaches the
    /// EI transport — must push its delta through here or its
    /// capability is never advertised. Duplicates are skipped;
    /// `get_identity` reads the sets live, so the next identity
    /// exchange carries the addition. Already-connected peers keep
    /// the boot-time identity until a re-advertisement — pushing one
    /// is the activating plugin's follow-up concern.
    pub fn add_capabilities(&self, incoming: &[String], outgoing: &[String]) {
        let mut inc = self
            .incoming_caps
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for cap in incoming {
            if !inc.contains(cap) {
                inc.push(cap.clone());
            }
        }
        let mut out = self
            .outgoing_caps
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for cap in outgoing {
            if !out.contains(cap) {
                out.push(cap.clone());
            }
        }
    }

    /// Empty before this computer has an identity.
    pub(crate) fn our_id(&self) -> String {
        let id = self.device_id.read();
        id.unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_device_identity(&self, device_id: &str, device_name: &str) {
        *self.device_id.write().unwrap_or_else(|e| e.into_inner()) = device_id.to_string();
        *self.device_name.write().unwrap_or_else(|e| e.into_inner()) = device_name.to_string();
    }

    pub fn set_device_name(&self, device_name: &str) {
        *self.device_name.write().unwrap_or_else(|e| e.into_inner()) = device_name.to_string();
    }

    /// What kind of computer this is. Call once at startup; until then it
    /// is a desktop.
    pub fn set_device_type(&self, device_type: DeviceType) {
        let _ = self.device_type.set(device_type);
    }

    /// Hand over the pairing handler's paired devices. Any device on the
    /// network can hold a link here, so from then on one that is not paired
    /// is sent identity and pair packets only. Call once at startup; a
    /// second call keeps the first source.
    pub fn set_paired_source(&self, paired: PairedDevices) {
        let _ = self.paired.set(paired);
    }

    /// Whether a paired device's link carries the certificate it is paired
    /// with. The handshake checks that too, but a link can finish its
    /// handshake before the pairing pins a certificate and be used only
    /// after. A pin that cannot be read matches nothing.
    fn has_pinned_cert(&self, device_id: &str, link: &Connection) -> bool {
        if self.paired.get().is_none() && PAIRING_UNCHECKED {
            return true;
        }
        // Read ahead of the pin: one that changes meanwhile is looked at
        // again.
        let revision = self.cert_manager.pins_revision();
        if link.pinned.load(Ordering::Relaxed) == revision {
            return true;
        }
        let matches = link.peer_cert.as_ref().is_some_and(|cert| {
            self.cert_manager
                .verify_peer_fingerprint(device_id, cert)
                .is_ok()
        });
        if matches {
            link.pinned.store(revision, Ordering::Relaxed);
        }
        matches
    }

    /// [`Self::has_pinned_cert`] for the link a packet loop reads from. A
    /// link that has been replaced meanwhile is not that link.
    pub(crate) async fn link_has_pinned_cert(&self, device_id: &str, generation: u64) -> bool {
        let link = self.connections.read().await.get(device_id).cloned();
        link.is_some_and(|link| {
            link.generation == generation && self.has_pinned_cert(device_id, &link)
        })
    }

    pub(crate) async fn is_paired(&self, device_id: &str) -> bool {
        match self.paired.get() {
            Some(paired) => paired.read().await.contains_key(device_id),
            None => PAIRING_UNCHECKED,
        }
    }

    /// Hand over the per-device plugin switches `send_packet` and
    /// `send_packet_from` read before they send, [`Self::plugin_enabled`]
    /// answers from and [`Self::connected_device_ids_with`] filters by.
    /// Call once at startup; a second call keeps the first switches.
    pub fn set_plugin_switches(&self, switches: Arc<crate::plugins::PluginSwitches>) {
        let _ = self.plugin_switches.set(switches);
    }

    /// The device's switch lock (see `PluginSwitches::begin_transition`),
    /// for work outside a packet handler that a switch change must not
    /// land in the middle of. `None` when no switches are wired.
    pub async fn begin_plugin_transition(
        &self,
        device_id: &str,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        match self.plugin_switches.get() {
            Some(switches) => Some(switches.begin_transition(device_id).await),
            None => None,
        }
    }

    /// Whether `plugin` is on for `device_id`. True when no switches were
    /// ever handed over.
    pub fn plugin_enabled(&self, plugin: &str, device_id: &str) -> bool {
        self.plugin_switches
            .get()
            .is_none_or(|switches| switches.is_enabled(plugin, device_id))
    }

    /// Records the ACTUAL bound TCP port, once `listener::bind_port` has
    /// resolved it (Task 2.3 gap A plumbing — see the `tcp_port` field's
    /// doc). Call once at startup, after binding, alongside
    /// `set_device_identity`/`set_capabilities`.
    pub fn set_tcp_port(&self, port: u16) {
        *self.tcp_port.write().unwrap_or_else(|e| e.into_inner()) = Some(port);
    }

    /// Records the configured UDP port our identity unicast must target,
    /// alongside the default 1716. Call once at startup with
    /// `settings.udp_port`.
    pub fn set_discovery_udp_port(&self, port: u16) {
        self.discovery_udp_port
            .store(port, std::sync::atomic::Ordering::Relaxed);
    }

    /// The configured UDP port our identity unicast targets, as
    /// configured — the target list and the test-build port remap happen
    /// at the call site (`types::peer_udp_ports`), not here.
    pub fn discovery_udp_port(&self) -> u16 {
        self.discovery_udp_port
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn get_identity(&self) -> Option<Identity> {
        let device_id = self
            .device_id
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let device_name = self
            .device_name
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if device_id.is_empty() {
            return None;
        }
        let mut identity = Identity::new(
            device_id,
            device_name,
            self.device_type
                .get()
                .copied()
                .unwrap_or(DeviceType::Desktop),
            self.incoming_caps
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            self.outgoing_caps
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        );
        if let Some(port) = *self.tcp_port.read().unwrap_or_else(|e| e.into_inner()) {
            identity.tcp_port = Some(port);
        }
        Some(identity)
    }

    /// Records the peer's advertised `incomingCapabilities` from a fresh
    /// identity exchange, applying the same non-empty-both guard as
    /// `Device::apply_capability_update` (device/types.rs): the update
    /// lands only when BOTH the incoming and outgoing lists on the new
    /// identity are non-empty. Real peers always send both; a legitimately
    /// empty pre-exchange identity, or a hostile empty-caps one, must not
    /// erase (or falsely establish) gating capabilities. Feeds
    /// `send_packet`'s gate (Task 2.3 gap D, `core/device.cpp:358-363`).
    pub async fn record_peer_capabilities(
        &self,
        device_id: &DeviceId,
        incoming: &[String],
        outgoing: &[String],
    ) {
        if incoming.is_empty() || outgoing.is_empty() {
            return;
        }
        let mut caps = self.peer_capabilities.write().await;
        caps.insert(device_id.clone(), incoming.to_vec());
    }

    /// Whether the device has said that it takes this type of packet. Until
    /// it has said what it takes, it has not.
    pub(crate) async fn peer_takes(&self, device_id: &str, packet_type: &str) -> bool {
        let caps = self.peer_capabilities.read().await;
        let incoming = caps.get(device_id);
        incoming.is_some_and(|incoming| incoming.iter().any(|c| c == packet_type))
    }

    /// [`Self::record_peer_capabilities`], unless the link `generation` was
    /// replaced meanwhile. The newer one's own must stay.
    /// Returns whether they were recorded.
    pub(crate) async fn record_capabilities_if_current(
        &self,
        identity: &Identity,
        generation: u64,
    ) -> bool {
        let connections = self.connections.read().await;
        let link = connections.get(&identity.device_id);
        let is_current = link.is_some_and(|link| link.generation == generation);
        if is_current {
            self.record_peer_capabilities(
                &identity.device_id,
                &identity.incoming_capabilities,
                &identity.outgoing_capabilities,
            )
            .await;
        }
        is_current
    }

    /// Read-only access to the recorded incoming-capability list
    /// for `device_id`. Returns `Some(list)` when an entry exists
    /// (post-identity-exchange), `None` otherwise. Used by
    /// `shareinputdevices::capable_consumer_ids` to AND-match the
    /// full set (panel M4 round 2 fix — P5).
    pub async fn peer_incoming_capabilities(&self, device_id: &str) -> Option<Vec<String>> {
        let caps = self.peer_capabilities.read().await;
        caps.get(device_id).cloned()
    }

    /// Snapshot the live set of device IDs that BOTH have a live
    /// connection AND advertise at least one of `wanted` as an
    /// incoming capability. The connection-manager half of the
    /// capability gate — the lifecycle half is the broadcast
    /// subscription that triggers the call.
    ///
    /// `peer_capabilities` entries are NOT removed on disconnect
    /// (the live connection presence is the source of truth), so a
    /// snapshot reads BOTH `is_connected` and the recorded caps.
    /// A device that's disconnected is filtered out even if its
    /// caps linger in the map — the next reconnect will re-rewrite
    /// the entry, but until then it is not a consumer candidate.
    pub async fn capable_consumer_ids(&self, wanted: &[&str]) -> Vec<String> {
        // Gather the live set: real connections + (under cfg(test))
        // the fake_connected shadow set. The fake set exists so the
        // capability gate can drive activation/deactivation in
        // integration tests without a real TLS handshake; in
        // production it is always empty, so the cost is one map
        // iteration.
        let mut ids: Vec<String> = {
            let connections = self.connections.read().await;
            connections.keys().cloned().collect()
        };
        #[cfg(any(test, feature = "test-helpers"))]
        {
            let fake = self
                .fake_connected
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for id in fake.iter() {
                if !ids.iter().any(|x| x == id) {
                    ids.push(id.clone());
                }
            }
        }
        // Suppress the production-only "variable does not need to
        // be mutable" warning: under cfg(test) the loop above pushes
        // into `ids`, so it must be `mut`; in production the block
        // is compiled out. Without this allow, the warning fires on
        // every cargo build.
        #[cfg(not(any(test, feature = "test-helpers")))]
        let _ = &mut ids;
        let caps = self.peer_capabilities.read().await;
        let mut out = Vec::with_capacity(ids.len());
        for device_id in &ids {
            let Some(incoming) = caps.get(device_id) else {
                continue;
            };
            if wanted.iter().any(|w| incoming.iter().any(|c| c == w)) {
                out.push(device_id.clone());
            }
        }
        out
    }

    /// Test-only mutator: declare `device_id` as live for the
    /// capability gate without a real TLS connection. The shadow
    /// set is consulted by `capable_consumer_ids` only
    /// (panel M4 round 2 fix — P8c — narrowed from also being
    /// read by `is_connected`, which only had one test-assertion
    /// consumer and now consults the real `connections` map
    /// exclusively), and only in cfg(test) /
    /// `feature = "test-helpers"` builds — production builds see an
    /// empty set, and `mark` itself is compiled out, so the path
    /// cannot leak.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn mark_fake_connected_for_test(&self, device_id: &str) {
        let mut fake = self
            .fake_connected
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fake.insert(device_id.to_string());
    }

    /// Test-only mutator: remove `device_id` from the shadow
    /// connected set. Symmetric with
    /// `mark_fake_connected_for_test`. Idempotent.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn unmark_fake_connected_for_test(&self, device_id: &str) {
        let mut fake = self
            .fake_connected
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fake.remove(device_id);
    }

    /// Test-only mutator: declare a generation as live for `device_id`
    /// without a real TLS handshake, so `get_generation` returns `Some`
    /// for it. The registry-level supersede guard (audit §C) reads
    /// `get_generation`; without this seam the only way to exercise
    /// the guard in a unit test is to spin up a real TLS pair. Empty
    /// in production — the helper and the shadow it writes to are
    /// both compiled out.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn mark_generation_for_test(&self, device_id: &str, generation: u64) {
        let mut shadow = self
            .test_generations
            .write()
            .unwrap_or_else(|e| e.into_inner());
        shadow.insert(device_id.to_string(), generation);
    }

    /// Test-only mutator: remove the test-only generation entry for
    /// `device_id`. Symmetric with `mark_generation_for_test`.
    /// Idempotent.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn unmark_generation_for_test(&self, device_id: &str) {
        let mut shadow = self
            .test_generations
            .write()
            .unwrap_or_else(|e| e.into_inner());
        shadow.remove(device_id);
    }

    /// Send `packet` to `device_id` on behalf of no plugin in particular:
    /// the caller reaches for a packet type (the REST API, the protocol
    /// itself). The packet type decides — it is refused with
    /// [`Error::PluginDisabled`] when every plugin that sends it is turned
    /// off for the device, and with [`Error::DeviceNotPaired`] when the
    /// device is not paired. A plugin sending outside its hooks names
    /// itself instead: [`Self::send_packet_from`].
    pub async fn send_packet(&self, device_id: &DeviceId, packet: &Packet) -> Result<()> {
        self.send_gated(SendGate::ByType, device_id, packet).await
    }

    /// Send `packet` to `device_id` on behalf of `plugin`. Only that
    /// plugin's switch decides, whatever other plugins send the same type:
    /// the packet goes when the plugin is on for the device and is refused
    /// with [`Error::PluginDisabled`], naming it, when it is off. A plugin
    /// that pushes packets outside its hooks (a desktop watcher, a
    /// fan-out) sends this way, so the switch set for it is the one that
    /// counts — upstream does not load a disabled plugin for the device at
    /// all (`Device::reloadPlugins`), so nothing it does reaches it.
    /// [`Error::DeviceNotPaired`] when the device is not paired.
    pub async fn send_packet_from(
        &self,
        plugin: &str,
        device_id: &DeviceId,
        packet: &Packet,
    ) -> Result<()> {
        self.send_gated(SendGate::ByPlugin(plugin), device_id, packet)
            .await
    }

    /// For what a plugin has to take back when it is turned off for a
    /// device, and for nothing else: its switch does not count any more.
    pub(crate) async fn send_farewell(&self, device_id: &DeviceId, packet: &Packet) -> Result<()> {
        self.send_gated(SendGate::Farewell, device_id, packet).await
    }

    /// Send our identity on the link of `generation`, and on no other that
    /// has replaced it.
    pub(crate) async fn send_identity(
        &self,
        device_id: &DeviceId,
        generation: u64,
        packet: &Packet,
    ) -> Result<()> {
        self.send_gated(SendGate::OnLink(generation), device_id, packet)
            .await
    }

    /// The one send path: find the link, check the plugin switch, check
    /// the peer advertises the type, serialize, check the device is still
    /// paired, write. Identity and pair packets skip the three checks.
    async fn send_gated(
        &self,
        gate: SendGate<'_>,
        device_id: &DeviceId,
        packet: &Packet,
    ) -> Result<()> {
        trace!(
            device_id = %device_id,
            packet_type = %packet.packet_type,
            event = "send_packet_start",
            "Starting send_packet"
        );

        // Such a device takes whatever it is sent.
        #[cfg(any(test, feature = "test-helpers"))]
        if self
            .fake_connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(device_id)
        {
            return Ok(());
        }
        let conn_handle = {
            let connections = self.connections.read().await;
            connections.get(device_id).cloned().ok_or_else(|| {
                Error::ConnectionError(format!("No connection for device: {}", device_id))
            })?
        };
        if matches!(gate, SendGate::OnLink(wanted) if wanted != conn_handle.generation) {
            return Err(Error::ConnectionError(format!(
                "The link to {device_id} has been replaced"
            )));
        }

        // Send-side plugin gating (src/plugins/switches.rs): a plugin
        // the user turned off is refused as off, whatever the peer takes.
        // Identity and pair packets are exempt, as below: a plugin switch
        // must never block pairing.
        self.plugin_gate(gate, device_id, packet)?;

        // Send-side capability gating (Task 2.3 gap D, `core/device.cpp:
        // 358-363` `Device::sendPacket`): kdeconnect.identity and
        // kdeconnect.pair are exempt exactly as upstream exempts
        // isProtocolPacket(); everything else is refused when the peer's
        // last-known incomingCapabilities are NON-EMPTY and don't list
        // this packet type. A device we've never exchanged capabilities
        // with (no map entry — legitimately empty pre-identity-exchange,
        // e.g. mid-pairing) is NOT gated: upstream gates unconditionally
        // because its caps always arrive with identity, but ordering here
        // isn't guaranteed the same way, and gating on unknown caps would
        // silently start failing plugin sends in the existing pairing-flow
        // test suite (see record_peer_capabilities's doc + the brief's
        // named call).
        if !packet.is_identity() && !packet.is_pair() {
            let caps = self.peer_capabilities.read().await;
            if let Some(incoming) = caps.get(device_id) {
                if !incoming.iter().any(|c| c == &packet.packet_type) {
                    debug!(
                        device_id = %device_id,
                        packet_type = %packet.packet_type,
                        event = "capability_not_supported",
                        "Refusing to send a packet type the peer hasn't advertised support for"
                    );
                    return Err(Error::CapabilityNotSupported {
                        device_id: device_id.clone(),
                        packet_type: packet.packet_type.clone(),
                    });
                }
            }
        }

        let bytes = PacketSerializer::serialize(packet)?;
        trace!(
            device_id = %device_id,
            packet_type = %packet.packet_type,
            bytes_len = bytes.len(),
            event = "packet_serialized",
            "Packet serialized to {} bytes", bytes.len()
        );
        let outcome = {
            let mut write_stream = conn_handle.write_stream.lock().await;
            // The other side expects our identity first and drops the link
            // over anything else. Other tasks can see the link before that.
            if !packet.is_identity() && !conn_handle.greeted.load(Ordering::Relaxed) {
                return Err(Error::ConnectionError(format!(
                    "Device {device_id} is still connecting"
                )));
            }
            // Checked with the writer in hand: a packet can wait here
            // behind another while the user unpairs the device. Upstream
            // loads no plugin for an unpaired device
            // (`Device::reloadPlugins`), so none can send to it.
            if !packet.is_identity() && !packet.is_pair() && !self.is_paired(device_id).await {
                debug!(
                    device_id = %device_id,
                    packet_type = %packet.packet_type,
                    event = "send_refused_unpaired",
                    "Refusing to send to a device that is not paired"
                );
                return Err(Error::DeviceNotPaired(device_id.clone()));
            }
            if !packet.is_identity()
                && !packet.is_pair()
                && !self.has_pinned_cert(device_id, &conn_handle)
            {
                drop(write_stream);
                let _ = self.disconnect(device_id, conn_handle.generation).await;
                return Err(Error::CertificateError(format!(
                    "The link to {device_id} does not carry the certificate it was paired with"
                )));
            }
            // Taken before the write: an answer can begin before it returns.
            let begun = conn_handle.packets_begun.load(Ordering::Relaxed);
            let outcome =
                Self::write_framed(&mut *write_stream, &bytes, device_id, &conn_handle.sending)
                    .await;
            if outcome.is_ok() && !packet.is_identity() {
                let sent = (begun, tokio::time::Instant::now());
                let _ = conn_handle.sending.first_sent.set(sent);
            }
            if outcome.is_ok() && packet.is_identity() {
                conn_handle.greeted.store(true, Ordering::Relaxed);
            }
            outcome
        };

        match outcome {
            Ok(()) => {
                conn_handle.info.lock().await.increment_sent();
                debug!(
                    device_id = %device_id,
                    packet_type = %packet.packet_type,
                    event = "packet_sent",
                    "Sent packet"
                );
                transcript::record(device_id, Direction::Out, packet);
                Ok(())
            }
            Err(e) => {
                // A failed or timed-out write leaves the stream's framing
                // undefined: tokio-rustls hands back partial counts under
                // backpressure, so a cancelled `write_all` has queued part
                // of this packet and never written the rest, and the next
                // packet would land after the truncated line (the peer
                // drops both). The link is no longer usable — tear it down
                // (2026-09-02 audit, A3). Generation-scoped, so a same-cert
                // replacement that already holds the slot is untouched. The
                // write guard is released above: `disconnect` takes the
                // connections lock and then this same write lock.
                warn!(
                    device_id = %device_id,
                    error = %e,
                    event = "send_failure_teardown",
                    "Send failed; tearing the link down (stream framing undefined)"
                );
                let _ = self.disconnect(device_id, conn_handle.generation).await;
                Err(e)
            }
        }
    }

    /// Hold `packet` to the per-device plugin switches
    /// (src/plugins/switches.rs). Identity and pair packets are exempt,
    /// exactly as the capability gate exempts them. Under
    /// [`SendGate::ByType`] the type is refused when every plugin sending
    /// it is off for the device; under [`SendGate::ByPlugin`] only the
    /// named plugin's switch decides. A refusal is on record at debug and
    /// comes back as [`Error::PluginDisabled`] naming the plugin.
    fn plugin_gate(&self, gate: SendGate<'_>, device_id: &str, packet: &Packet) -> Result<()> {
        if packet.is_identity() || packet.is_pair() {
            return Ok(());
        }
        match gate {
            SendGate::OnLink(_) | SendGate::Farewell => Ok(()),
            SendGate::ByType => {
                let Some(plugin) = self.plugin_blocking(device_id, packet) else {
                    return Ok(());
                };
                Self::log_refusal(
                    device_id,
                    packet,
                    &plugin,
                    "Refusing to send a packet type sent only by plugins that are turned off for this device",
                );
                Err(Error::PluginDisabled {
                    device_id: device_id.to_string(),
                    plugin,
                })
            }
            SendGate::ByPlugin(plugin) => {
                if self.plugin_enabled(plugin, device_id) {
                    return Ok(());
                }
                let error = Error::PluginDisabled {
                    device_id: device_id.to_string(),
                    plugin: plugin.to_string(),
                };
                Self::log_refusal(device_id, packet, plugin, &error.to_string());
                Err(error)
            }
        }
    }

    /// Put one plugin-gate refusal on record. The line carries the plugin
    /// the switch refused; `message` says which way it was refused.
    fn log_refusal(device_id: &str, packet: &Packet, plugin: &str, message: &str) {
        debug!(
            device_id = %device_id,
            packet_type = %packet.packet_type,
            plugin = %plugin,
            event = "send_refused_plugin_disabled",
            "{message}"
        );
    }

    /// The plugin to name when `packet` is refused by its type: every
    /// plugin that sends its type is off for the device. `None` when the
    /// packet may go. Called from `plugin_gate` only, which has let
    /// identity and pair packets through already.
    fn plugin_blocking(&self, device_id: &str, packet: &Packet) -> Option<String> {
        self.plugin_switches
            .get()?
            .blocked_outgoing(device_id, &packet.packet_type)
    }

    /// Write one serialized packet and flush it. It may take as long as it
    /// needs while the peer keeps taking it; after [`WRITE_WAIT`] without
    /// any progress, or when the link is being closed, it gives up so the
    /// packets waiting behind the write lock are not stuck with it. Any
    /// error means the bytes on the wire are not a complete line — the
    /// caller tears the link down.
    async fn write_framed<W: tokio::io::AsyncWrite + Unpin>(
        write_stream: &mut W,
        bytes: &[u8],
        device_id: &DeviceId,
        link: &SendState,
    ) -> Result<()> {
        if link.broken.is_cancelled() {
            return Err(Error::ConnectionError(format!(
                "An earlier packet to {device_id} was cut off"
            )));
        }
        let mut half_sent = HalfSent { link, armed: false };
        let outcome = async {
            let mut rest = bytes;
            while !rest.is_empty() {
                let step = write_stream.write(rest);
                let written = Self::write_step(step, "send", device_id, &link.closing).await?;
                if written == 0 {
                    return Err(Error::ConnectionError(format!(
                        "Failed to send packet to {device_id}: the link takes no more data"
                    )));
                }
                rest = &rest[written..];
                half_sent.armed = true;
            }
            Self::write_step(write_stream.flush(), "flush", device_id, &link.closing).await
        }
        .await;
        half_sent.armed = outcome.is_err();
        outcome
    }

    /// One step of [`Self::write_framed`], under its time limit.
    async fn write_step<T>(
        step: impl std::future::Future<Output = std::io::Result<T>>,
        what: &str,
        device_id: &DeviceId,
        closing: &CancellationToken,
    ) -> Result<T> {
        let outcome = tokio::select! {
            biased;
            () = closing.cancelled() => {
                return Err(Error::ConnectionError(format!(
                    "The link to {device_id} was closed"
                )));
            }
            outcome = tokio::time::timeout(WRITE_WAIT, step) => outcome,
        };
        match outcome {
            Ok(Ok(done)) => Ok(done),
            Ok(Err(e)) => {
                error!(
                    device_id = %device_id,
                    error = %e,
                    step = what,
                    event = "packet_send_failed",
                    "Failed to send packet"
                );
                Err(Error::ConnectionError(format!(
                    "Failed to {what} packet to {device_id}: {e}"
                )))
            }
            Err(_) => {
                error!(
                    device_id = %device_id,
                    step = what,
                    event = "packet_send_timeout",
                    "The device stopped taking data in the middle of a packet"
                );
                Err(Error::ConnectionTimeout(format!(
                    "Timed out sending packet to {device_id}"
                )))
            }
        }
    }

    /// Unguarded read, for test harnesses that hold no loop generation.
    /// Production readers (packet loop, identity exchange) MUST use
    /// `recv_packet_current` — see its doc for the replacement race.
    #[cfg(any(test, feature = "test-helpers"))]
    pub async fn recv_packet(&self, device_id: &DeviceId) -> Result<Packet> {
        self.recv_packet_inner(device_id, None).await
    }

    /// Read the next packet for a SPECIFIC connection generation. After a
    /// same-cert replacement (accept_incoming / connect_to_device) the map
    /// slot holds the NEW connection; a stale task reading through the slot
    /// would consume the replacement's bytes off its TLS stream — two
    /// readers interleave packets, the replacement's own identity exchange
    /// then fails and tears down the good link. Failing fast on a
    /// generation mismatch confines a stale reader to its own dead stream.
    pub async fn recv_packet_current(
        &self,
        device_id: &DeviceId,
        generation: u64,
    ) -> Result<Packet> {
        self.recv_packet_inner(device_id, Some(generation)).await
    }

    async fn recv_packet_inner(
        &self,
        device_id: &DeviceId,
        generation: Option<u64>,
    ) -> Result<Packet> {
        let conn_handle = {
            let connections = self.connections.read().await;
            let handle = connections.get(device_id).cloned().ok_or_else(|| {
                Error::ConnectionError(format!("No connection for device: {}", device_id))
            })?;
            if let Some(generation) = generation {
                if handle.generation != generation {
                    return Err(Error::ConnectionError(format!(
                        "Stale generation {} for device {} (link replaced; current generation {})",
                        generation, device_id, handle.generation
                    )));
                }
            }
            handle
        };

        // Steady-state read loop: oversized lines are consumed and skipped
        // and blank lines are ignored — neither kills the link (the
        // references' behavior, parity-checklist gaps 2 and 4). A MALFORMED
        // packet line still fails the link (Android LanLink.java:92-103).
        let packet = loop {
            let mut line = Vec::new();
            let read = async {
                let mut read_stream = conn_handle.read_stream.lock().await;
                // The idle tick applies to the wait for a packet only: in
                // the middle of one it would throw the first part away and
                // take the rest for a packet of its own.
                match tokio::time::timeout(READ_WAIT, read_stream.fill_buf()).await {
                    Err(idle) => Err(idle),
                    Ok(Err(e)) => Ok(Err(e.into())),
                    Ok(Ok(_)) => {
                        conn_handle
                            .packets_begun
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        // Any device on the network can hold a link. One
                        // that is not paired has only small packets to send,
                        // and gets no more memory than those need.
                        let max = if self.is_paired(device_id).await {
                            MAX_STEADY_PACKET_SIZE
                        } else {
                            MAX_PACKET_SIZE
                        };
                        Ok(read_steady_line(&mut *read_stream, &mut line, max).await)
                    }
                }
            };
            let read_result = tokio::select! {
                biased;
                // Also in the middle of a packet: the link is over either way.
                () = conn_handle.sending.broken.cancelled() => {
                    return Err(Error::ConnectionError(format!(
                        "A packet to {device_id} was cut off"
                    )));
                }
                result = read => result,
            };

            match read_result {
                Err(_) => {
                    // Routine idle tick (30s read timeout drives the loop's
                    // liveness check), NOT an anomaly: two connected phones
                    // produce ~4 of these per minute, forever. debug!, not
                    // warn! — at WARN this was 20k journal lines in 4 days
                    // and drowned real disconnect signals.
                    debug!(
                        device_id = %device_id,
                        event = "packet_recv_timeout",
                        "Timed out receiving packet"
                    );
                    return Err(Error::ConnectionTimeout(format!(
                        "Timed out receiving packet from {}",
                        device_id
                    )));
                }
                Ok(Ok(SteadyLine::Eof)) => {
                    // EOF: the peer closed the link.
                    warn!(
                        device_id = %device_id,
                        event = "connection_closed",
                        "Connection closed by remote (read returned 0 bytes)"
                    );
                    return Err(Error::ConnectionError(format!(
                        "Connection closed by {}",
                        device_id
                    )));
                }
                Ok(Ok(SteadyLine::OversizeSkipped)) => {
                    warn!(
                        device_id = %device_id,
                        event = "packet_oversize_skipped",
                        "Skipped a packet larger than this device may send (link kept alive)"
                    );
                    continue;
                }
                Ok(Ok(SteadyLine::Line(n))) => {
                    if line.iter().all(|b| b.is_ascii_whitespace()) {
                        trace!(
                            device_id = %device_id,
                            event = "blank_line_skipped",
                            "Skipped a blank line"
                        );
                        continue;
                    }
                    trace!(
                        device_id = %device_id,
                        bytes_read = n,
                        event = "raw_bytes_received",
                        "Read {} bytes from TLS stream", n
                    );
                    conn_handle.info.lock().await.increment_received();
                    break PacketSerializer::deserialize(&line)?;
                }
                Ok(Err(e)) => {
                    debug!(
                        device_id = %device_id,
                        error = %e,
                        event = "packet_recv_failed",
                        "Failed to receive packet"
                    );
                    return Err(Error::ConnectionError(format!(
                        "Failed to receive packet from {}: {}",
                        device_id, e
                    )));
                }
            }
        };
        debug!(
            device_id = %device_id,
            packet_type = %packet.packet_type,
            event = "packet_received",
            "Received packet"
        );
        transcript::record(device_id, Direction::In, &packet);
        Ok(packet)
    }

    /// Disconnect, guarded by connection generation. Returns `true` when the
    /// caller's generation still owns the link state — it removed the
    /// connection, or the slot was already empty — and `false` when a NEWER
    /// generation has replaced it. On `false` the replacement owns the map
    /// slot, the cancel-token slot, and the lifecycle/plugin state, and the
    /// caller must not touch any of them.
    pub async fn disconnect(&self, device_id: &DeviceId, generation: u64) -> Result<bool> {
        let mut connections = self.connections.write().await;
        if let Some(handle) = connections.get(device_id) {
            if handle.generation != generation {
                info!(
                    device_id = %device_id,
                    stale_generation = generation,
                    current_generation = handle.generation,
                    event = "stale_disconnect",
                    "Ignoring disconnect from stale connection"
                );
                return Ok(false);
            }
        }
        self.remove_cancel_token(device_id).await;
        let conn_handle = connections.remove(device_id);
        // Test shadow (audit §C): the supersede guard's
        // `get_generation` reads this map under cfg(test), and a
        // successful disconnect must clear it so the next
        // `notify_disconnected` doesn't see a stale "live" entry.
        // Production builds compile the call out.
        #[cfg(any(test, feature = "test-helpers"))]
        {
            let mut shadow = self
                .test_generations
                .write()
                .unwrap_or_else(|e| e.into_inner());
            shadow.remove(device_id);
        }
        // B3 (2026-09-02 audit): release the connections lock BEFORE the
        // socket shutdown. On a stalled peer the shutdown blocks until
        // TCP_USER_TIMEOUT (30 s), and every lookup, send, accept and
        // connect for every other device waited behind this lock for it.
        let closing = conn_handle.is_some().then(|| self.closing.begin());
        drop(connections);

        if let Some(handle) = conn_handle {
            handle.close().await;
            drop(closing);
            info!(
                device_id = %device_id,
                event = "connection_disconnected",
                "Disconnected device"
            );
        }
        Ok(true)
    }

    pub async fn is_connected(&self, device_id: &DeviceId) -> bool {
        let connections = self.connections.read().await;
        if connections.contains_key(device_id) {
            return true;
        }
        // Test shadow (audit §C): the supersede guard and the
        // call-site audit tests need a "device is connected" answer
        // without standing up a real TLS pair. Empty in production —
        // the read is compiled out.
        #[cfg(any(test, feature = "test-helpers"))]
        {
            let shadow = self
                .test_generations
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if shadow.contains_key(device_id) {
                return true;
            }
        }
        false
    }

    pub(crate) fn uses_network(&self) -> bool {
        *self.network.borrow()
    }

    /// Once the network is turned on, or off.
    pub(crate) async fn network_turned(&self, on: bool) {
        let mut network = self.network.subscribe();
        // The sender is here as well, so it does not go away.
        let _ = network.wait_for(|now| *now == on).await;
    }

    /// The ones whose link goes over Bluetooth.
    pub(crate) async fn over_bluetooth(&self) -> Vec<(DeviceId, u64)> {
        let connections = self.connections.read().await;
        let over = connections.iter().filter(|(_, c)| c.channels.is_some());
        over.map(|(id, c)| (id.clone(), c.generation)).collect()
    }

    /// See [`Connection::network`]. None of a link over Bluetooth, and of one
    /// that is gone.
    pub(crate) async fn network_of(
        &self,
        device_id: &DeviceId,
        generation: u64,
    ) -> Option<tokio::sync::watch::Receiver<bool>> {
        let connections = self.connections.read().await;
        let link = connections.get(device_id)?;
        let is_it = link.generation == generation && link.channels.is_none();
        is_it.then(|| link.network.clone())
    }

    /// Whether the device has a link over a network, the one to keep.
    pub(crate) async fn is_on_network(&self, device_id: &DeviceId) -> bool {
        let is_over_bluetooth = {
            let connections = self.connections.read().await;
            let link = connections.get(device_id);
            link.is_some_and(|link| link.channels.is_some())
        };
        !is_over_bluetooth && self.is_connected(device_id).await
    }

    pub async fn get_generation(&self, device_id: &DeviceId) -> Option<u64> {
        let connections = self.connections.read().await;
        if let Some(handle) = connections.get(device_id) {
            return Some(handle.generation);
        }
        // Test shadow (audit §C): lets the registry-level supersede
        // guard be exercised in unit tests without a real TLS pair.
        // Production builds see the empty map and skip the read.
        #[cfg(any(test, feature = "test-helpers"))]
        {
            let shadow = self
                .test_generations
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(gen) = shadow.get(device_id) {
                return Some(*gen);
            }
        }
        None
    }

    /// True while the live connection for `device_id` is exactly
    /// `generation` — i.e. the caller has not been replaced by a same-cert
    /// redial.
    pub async fn is_current_generation(&self, device_id: &DeviceId, generation: u64) -> bool {
        let connections = self.connections.read().await;
        connections
            .get(device_id)
            .is_some_and(|handle| handle.generation == generation)
    }

    /// Unguarded token registration, for test harnesses that hold no loop
    /// generation. Production paths MUST use
    /// `register_cancel_token_if_current` — see its doc for the race.
    #[cfg(any(test, feature = "test-helpers"))]
    pub async fn register_cancel_token(&self, device_id: &DeviceId, token: CancellationToken) {
        let mut tokens = self.cancel_tokens.write().await;
        tokens.insert(device_id.clone(), token);
    }

    /// Cancel-token registration scoped to a connection generation:
    /// validates the generation and inserts atomically (connections →
    /// cancel_tokens, the established lock order). A same-cert replacement
    /// landing between the caller's last generation check and registration
    /// must not have its token slot overwritten by a stale handler — the
    /// replacement's loop would become uncancellable. Returns false,
    /// registering nothing, when the caller's generation is no longer live.
    pub async fn register_cancel_token_if_current(
        &self,
        device_id: &DeviceId,
        token: CancellationToken,
        generation: u64,
    ) -> bool {
        let connections = self.connections.read().await;
        let mut tokens = self.cancel_tokens.write().await;
        let current = connections
            .get(device_id)
            .is_some_and(|handle| handle.generation == generation);
        if current {
            tokens.insert(device_id.clone(), token);
        }
        current
    }

    /// Make `connection` the link to `device_id`, and let go of the one
    /// there was. The caller holds the lock of `connections`, so that the
    /// token taken away is the old link's, never that of a third one; and
    /// what still fails on the old link finds that it is not the device's
    /// any more.
    async fn put_in_place(
        &self,
        connections: &mut HashMap<DeviceId, Arc<Connection>>,
        connection: Connection,
        device_id: &DeviceId,
    ) {
        let connection = Arc::new(connection);
        let Some(old) = connections.insert(device_id.clone(), connection.clone()) else {
            return;
        };
        info!(device_id = %device_id, event = "link_replaced", "A new link replaces the one to this device");
        // Cancelled, not only forgotten: its loop would go on reading a
        // dead stream.
        if let Some(token) = self.cancel_tokens.write().await.remove(device_id) {
            token.cancel();
        }
        old.replaced(connection);
    }

    pub async fn cancel_loop(&self, device_id: &DeviceId) {
        let tokens = self.cancel_tokens.read().await;
        if let Some(token) = tokens.get(device_id) {
            token.cancel();
        }
    }

    pub async fn remove_cancel_token(&self, device_id: &DeviceId) {
        let mut tokens = self.cancel_tokens.write().await;
        tokens.remove(device_id);
    }

    /// Cancel-token removal scoped to a connection generation: a stale
    /// packet loop (replaced by a same-cert redial) must not strip the
    /// replacement's freshly-registered token, or the replacement's loop
    /// can never be cancelled. Returns whether the caller's generation is
    /// still the live one; the token is removed only when it is. Lock order
    /// is `connections` then `cancel_tokens` — the same order `disconnect`
    /// takes them, and no path takes them in reverse.
    pub async fn remove_cancel_token_if_current(
        &self,
        device_id: &DeviceId,
        generation: u64,
    ) -> bool {
        let connections = self.connections.read().await;
        let mut tokens = self.cancel_tokens.write().await;
        let current = connections
            .get(device_id)
            .is_some_and(|handle| handle.generation == generation);
        if current {
            tokens.remove(device_id);
        }
        current
    }

    pub async fn get_connection_info(&self, device_id: &DeviceId) -> Option<ConnectionInfo> {
        let connections = self.connections.read().await;
        let handle = connections.get(device_id)?;
        let info = handle.info.lock().await;
        Some(info.clone())
    }

    pub async fn get_peer_certificate(&self, device_id: &DeviceId) -> Option<Vec<u8>> {
        let connections = self.connections.read().await;
        if let Some(handle) = connections.get(device_id) {
            return handle.peer_cert.clone();
        }
        None
    }

    /// The remote address of the live link, if known. Fallback transfer
    /// address when a payloadTransferInfo arrives without an `ip` — the
    /// sender is necessarily the connected peer.
    /// Our own address on the device's live link (see `Connection::local_addr`).
    pub async fn get_local_addr(&self, device_id: &DeviceId) -> Option<std::net::SocketAddr> {
        let connections = self.connections.read().await;
        connections.get(device_id)?.local_addr
    }

    /// What carries a file to or from the device, over the way its link
    /// goes now.
    pub(crate) async fn transfer(&self, device_id: &str) -> PayloadTransfer {
        let transfer = PayloadTransfer::new(self.cert_manager.clone(), device_id.to_string());
        let connections = self.connections.read().await;
        let Some(link) = connections.get(device_id) else {
            return transfer;
        };
        match &link.channels {
            Some(channels) => transfer.over_bluetooth(channels.clone()),
            None => transfer
                .with_link_peer(link.peer_addr)
                .with_own_address(link.local_addr.map(|own| own.ip())),
        }
    }

    pub async fn get_peer_addr(&self, device_id: &DeviceId) -> Option<std::net::SocketAddr> {
        let connections = self.connections.read().await;
        connections.get(device_id)?.peer_addr
    }

    pub async fn connected_device_ids(&self) -> Vec<DeviceId> {
        let connections = self.connections.read().await;
        connections.keys().cloned().collect()
    }

    /// The connected, paired device IDs `plugin` is on for: the devices a
    /// plugin may send to. Any other device is left out, so
    /// a fan-out over this list never attempts it
    /// ([`Self::send_packet_from`] would refuse it).
    pub async fn connected_device_ids_with(&self, plugin: &str) -> Vec<DeviceId> {
        let mut ids = self.connected_device_ids().await;
        ids.retain(|device_id| self.plugin_enabled(plugin, device_id));
        match self.paired.get() {
            Some(paired) => {
                let paired = paired.read().await;
                ids.retain(|device_id| paired.contains_key(device_id));
            }
            None if PAIRING_UNCHECKED => {}
            None => ids.clear(),
        }
        ids
    }

    pub async fn cleanup_stale_generations(&self) {
        let connected = self.connected_device_ids().await;
        let mut generations = self.generations.write().await;
        generations.retain(|device_id, _| connected.contains(device_id));
    }

    /// Test-only observability: number of registered cancel tokens. The
    /// `cancel_tokens` map itself is `pub(crate)` (no production caller needs
    /// its size), but the fault suite's resource-count assertions (Task 2.4,
    /// vk #990 — no token/map growth across a duplicate-dial storm or a
    /// stale-loop replacement) need to observe it from an external
    /// integration test. Mirrors the existing test/debug-only pattern
    /// (`recv_packet`, `register_cancel_token`) rather than widening the
    /// field's own visibility.
    #[cfg(any(test, feature = "test-helpers"))]
    pub async fn cancel_token_count(&self) -> usize {
        self.cancel_tokens.read().await.len()
    }
}

#[cfg(test)]
mod tests;
