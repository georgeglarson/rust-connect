//! Protocol types for KDE Connect
//!
//! Single Responsibility: Define protocol-level types

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::device::types::{DeviceId, DeviceType};

/// KDE Connect protocol version
pub const PROTOCOL_VERSION: u32 = 8;

/// Default TCP port for KDE Connect
pub const DEFAULT_TCP_PORT: u16 = 1716;

/// Default UDP port for discovery
pub const DEFAULT_UDP_PORT: u16 = 1716;

/// UDP port test builds use for anything a production daemon on the same
/// host could hear. Outside the KDE Connect range on purpose: a
/// production listener on 1716 never receives it, and the range check in
/// `DiscoveryService::listen` would drop an identity advertising it as a
/// tcpPort anyway. Same gate as the loopback scoping in `discovery.rs`
/// and the test-only mDNS service type (2026-09-06 audit A2: a
/// `cargo test` run on the daemon host reached the live daemon).
#[cfg(any(test, feature = "test-helpers"))]
pub const TEST_UDP_PORT: u16 = 41716;

/// The UDP ports we unicast our identity to a peer on.
///
/// The rule (2026-12-08): ALWAYS send to [`DEFAULT_UDP_PORT`], and when
/// our configured `udp_port` differs, ALSO send to it. 1716 first.
///
/// Why 1716 is always included: stock Android listens on UDP 1716 and
/// cannot be configured otherwise, so a node running on a custom
/// `udp_port` would otherwise be unable to reach a phone at all. The
/// handshake needs only ONE side's identity to land — the receiver dials
/// the `tcpPort` carried inside it — so aiming at both ports costs one
/// extra datagram and covers a peer on either port.
pub fn discovery_targets(configured: u16) -> Vec<u16> {
    if configured == DEFAULT_UDP_PORT {
        vec![DEFAULT_UDP_PORT]
    } else {
        vec![DEFAULT_UDP_PORT, configured]
    }
}

/// The ports the identity unicast actually goes to, in send order.
///
/// The same rule as [`discovery_targets`] (1716 always; the configured
/// port too when it differs; 1716 first) with the test-build remap
/// applied on top: every port inside the KDE Connect range
/// ([`MIN_PORT`]..=[`MAX_PORT`]) becomes [`TEST_UDP_PORT`], and a port
/// outside the range passes through unchanged. Duplicates are dropped,
/// first occurrence wins.
///
/// Why the remap: a `cargo test` run on the daemon host must never hand
/// a fixture identity to a live daemon listening on the same host — that
/// was the leg that put `svc-mgr-our-device-…` into the running
/// daemon's registry on 2026-09-06 (audit A2). The remap covers the
/// WHOLE KDE Connect range, not just the exact default: 1717-1764 are
/// ports a production daemon may hold, so a test that configured one
/// would otherwise aim straight at it.
pub fn peer_udp_ports(configured: u16) -> Vec<u16> {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        let mut ports: Vec<u16> = Vec::new();
        for port in discovery_targets(configured) {
            let port = if (MIN_PORT..=MAX_PORT).contains(&port) {
                TEST_UDP_PORT
            } else {
                port
            };
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
        ports
    }
    #[cfg(not(any(test, feature = "test-helpers")))]
    {
        discovery_targets(configured)
    }
}

/// Minimum port in the KDE Connect port range
pub const MIN_PORT: u16 = 1716;

/// Maximum port in the KDE Connect port range
pub const MAX_PORT: u16 = 1764;

/// Device identity information
///
/// This is broadcast during discovery and exchanged during pairing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub device_id: DeviceId,
    pub device_name: String,
    /// Empty when the device has not said: KDE Connect 27.04 does only once
    /// the link is encrypted (deviceinfo.h, toConnectionPacket).
    #[serde(default)]
    pub device_type: String,
    pub protocol_version: u32,
    #[serde(default)]
    pub incoming_capabilities: Vec<String>,
    #[serde(default)]
    pub outgoing_capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tcp_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_device_id: Option<String>,
    /// Android writes this as a string (LanLinkProvider.java:249 passes
    /// `getString("protocolVersion")`) but reads it back as an int
    /// (`getIntOrNull`, LanLinkProvider.java:170). Type it numeric per the
    /// wire meaning; accept both forms on deserialize, emit a number.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "deserialize_lenient_u32_opt"
    )]
    pub target_protocol_version: Option<u32>,
}

/// Lenient `Option<u32>` for `targetProtocolVersion`: a JSON number or a
/// numeric string, matching Android's `getIntOrNull` coercion.
fn deserialize_lenient_u32_opt<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    match Option::<serde_json::Value>::deserialize(deserializer)? {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| Error::custom("targetProtocolVersion must be a non-negative integer")),
        Some(serde_json::Value::String(s)) => s
            .parse::<u32>()
            .map(Some)
            .map_err(|_| Error::custom("targetProtocolVersion must be numeric")),
        Some(_) => Err(Error::custom(
            "targetProtocolVersion must be a number or numeric string",
        )),
    }
}

/// Lenient `i64` for the packet `id`: a JSON number or a numeric string.
/// Both references NEVER read the id (kde networkpacket.cpp:46 writes it,
/// nothing reads it; Android NetworkPacket.kt unserialize ignores it), so
/// its wire type is unconstrained — a string id must not kill the link
/// (parity-checklist gap 5).
fn deserialize_lenient_i64<'de, D>(deserializer: D) -> std::result::Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Number(n) => n
            .as_i64()
            .ok_or_else(|| Error::custom("id must be an integer")),
        serde_json::Value::String(s) => s
            .parse::<i64>()
            .map_err(|_| Error::custom("id must be numeric")),
        _ => Err(Error::custom("id must be a number or numeric string")),
    }
}

/// Android's device-name cap (DeviceHelper.kt:41, MAX_DEVICE_NAME_LENGTH).
/// Note: Android never REJECTS a name on length — it sanitizes received
/// names (see `sanitize_device_name`); the protocol doc's "max 32 chars" is
/// what Android emits for itself, not a receive-side rule.
pub const MAX_DEVICE_NAME_LENGTH: usize = 32;

/// Android `DeviceHelper.filterInvalidCharactersFromDeviceNameAndLimitLength`
/// (DeviceHelper.kt:40-41,159): strip `["',;:.!?()\[\]<>]`, trim, take the
/// first 32 chars. Applied to received names exactly as Android's
/// `DeviceInfo.fromIdentityPacketAndCert` does.
fn sanitize_device_name(name: &str) -> String {
    const INVALID_CHARS: &[char] = &[
        '"', '\'', ',', ';', ':', '.', '!', '?', '(', ')', '[', ']', '<', '>',
    ];
    name.chars()
        .filter(|c| !INVALID_CHARS.contains(c))
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_DEVICE_NAME_LENGTH)
        .collect()
}

/// kdeconnect-kde rewrites every received identity's `deviceId` through
/// `DBusHelper::filterNonExportableCharacters` (`[^A-Za-z0-9_]` -> `_`;
/// networkpacket.cpp:82-87 @ dcd6ded4) and echoes the REWRITTEN id back as
/// `targetDeviceId` when it dials us (lanlinkprovider.cpp:371). Our
/// device ids were dashed UUIDs, and those made then are still in use,
/// so a string-exact compare against a kdeconnectd echo can never match —
/// observed live by the Task 3.2 M1 harness (2026-08-14): every
/// kdeconnectd-initiated TCP connection was rejected pre-TLS with
/// "connection request for a device that isn't us". Compare under the same
/// normalization kde applies instead.
pub fn device_id_matches_kde_normalized(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect()
    }
    norm(a) == norm(b)
}

impl Identity {
    pub fn new(
        device_id: DeviceId,
        device_name: String,
        device_type: DeviceType,
        incoming_capabilities: Vec<String>,
        outgoing_capabilities: Vec<String>,
    ) -> Self {
        Self {
            device_id,
            device_name,
            device_type: device_type.as_str().to_string(),
            protocol_version: PROTOCOL_VERSION,
            tcp_port: Some(DEFAULT_TCP_PORT),
            incoming_capabilities,
            outgoing_capabilities,
            target_device_id: None,
            target_protocol_version: None,
        }
    }

    /// Without hyphens, as the ids of KDE and Android.
    pub fn generate_device_id() -> DeviceId {
        Uuid::new_v4().simple().to_string()
    }

    pub fn to_packet(&self) -> crate::utils::errors::Result<Packet> {
        Ok(Packet {
            id: Self::generate_packet_id(),
            packet_type: "kdeconnect.identity".to_string(),
            body: serde_json::to_value(self).map_err(|e| {
                crate::utils::errors::Error::SerializationError(format!(
                    "Failed to serialize identity: {}",
                    e
                ))
            })?,
            payload_size: None,
            payload_transfer_info: None,
        })
    }

    /// Identity packet for sending over a TCP connection (plaintext or the
    /// encrypted re-exchange). Per the protocol, `tcpPort` MUST be present in
    /// the UDP broadcast identity but MUST NOT appear in the TCP identity.
    pub fn to_tcp_packet(&self) -> crate::utils::errors::Result<Packet> {
        let mut tcp_identity = self.clone();
        tcp_identity.tcp_port = None;
        tcp_identity.to_packet()
    }

    /// For one device only. Any other that gets it hangs up.
    pub fn addressed_to(mut self, device_id: &str, protocol_version: u32) -> Self {
        self.target_device_id = Some(device_id.to_string());
        self.target_protocol_version = Some(protocol_version);
        self
    }

    pub fn from_packet(packet: Packet) -> crate::utils::errors::Result<Self> {
        if packet.packet_type != "kdeconnect.identity" {
            return Err(crate::utils::errors::Error::InvalidPacket(format!(
                "Expected kdeconnect.identity, got {}",
                packet.packet_type
            )));
        }

        let identity: Identity = packet.body_as("identity")?;

        if identity.device_id.is_empty() {
            return Err(crate::utils::errors::Error::validation(
                "device_id must not be empty".to_string(),
                Some("device_id".to_string()),
            ));
        }
        if identity.device_id.len() > 128 {
            return Err(crate::utils::errors::Error::validation(
                "device_id must not exceed 128 characters".to_string(),
                Some("device_id".to_string()),
            ));
        }
        // Android sanitizes received device names (filter invalid chars,
        // trim, cap at 32) instead of rejecting on length
        // (DeviceInfo.fromIdentityPacketAndCert); only a name that is blank
        // AFTER sanitizing fails isValidIdentityPacket.
        let identity = Identity {
            device_name: sanitize_device_name(&identity.device_name),
            ..identity
        };
        if identity.device_name.is_empty() {
            return Err(crate::utils::errors::Error::validation(
                "device_name must not be blank".to_string(),
                Some("device_name".to_string()),
            ));
        }
        if identity.protocol_version == 0 {
            return Err(crate::utils::errors::Error::validation(
                "protocol_version must not be 0".to_string(),
                Some("protocol_version".to_string()),
            ));
        }

        crate::protocol::crypto::validate_device_id(&identity.device_id)?;

        Ok(identity)
    }

    pub fn generate_packet_id() -> i64 {
        let uuid = uuid::Uuid::new_v4();
        let bytes = uuid.as_bytes();
        let mut id: i64 = 0;
        for &byte in bytes.iter().take(8) {
            id = (id << 8) | (byte as i64);
        }
        id
    }
}

/// Wire representation of `payloadSize`: a non-negative byte count, or the
/// kde-only `-1` "endless stream" sentinel (`core/networkpacket.h:85`,
/// `qint64 payloadSize`, `-1` means the sender doesn't know how much it
/// will send; `filetransferjob.cpp:108-110` receives it by streaming to a
/// clean EOF instead of checking a declared count). Before this type
/// existed `Packet.payload_size` was `Option<u64>`, so a kdeconnect-kde
/// peer sending the sentinel failed deserialization of the WHOLE packet,
/// not just the transfer (parity-checklist.md gap 7's live defect). Any
/// value other than a non-negative integer or exactly `-1` is rejected —
/// same lenient-but-bounded posture as `deserialize_lenient_i64` above for
/// `id`. We never SEND `-1` (no producer; `with_payload_size` stays `u64`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadSize {
    Known(u64),
    /// `payloadSize: -1` — endless stream, no declared byte count.
    Stream,
}

impl PayloadSize {
    /// The declared byte count, or `None` for the endless-stream sentinel.
    /// Callers with no streaming support (e.g. the notification plugin's
    /// bounded icon transfer) use this to decline exactly as they would a
    /// missing `payloadSize`.
    pub fn known(self) -> Option<u64> {
        match self {
            Self::Known(n) => Some(n),
            Self::Stream => None,
        }
    }
}

impl std::fmt::Display for PayloadSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Known(n) => write!(f, "{n}"),
            Self::Stream => write!(f, "-1 (stream)"),
        }
    }
}

impl Serialize for PayloadSize {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            // -1 must round-trip: a kde peer re-reads what we relay.
            Self::Known(n) => serializer.serialize_u64(*n),
            Self::Stream => serializer.serialize_i64(-1),
        }
    }
}

impl<'de> Deserialize<'de> for PayloadSize {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        // Route through i64 FIRST (as the property test caught): a `Known`
        // value near u64::MAX is a legal payload size but doesn't fit in
        // i64, so it must fall through to the u64 parse below rather than
        // erroring — this is exactly the class of bug
        // `deserialize_lenient_i64` (this file, `id`) exists to avoid by
        // going through `serde_json::Value` instead of a single fixed
        // numeric type.
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if i == -1 {
                        return Ok(Self::Stream);
                    }
                    if i >= 0 {
                        return Ok(Self::Known(i as u64));
                    }
                    return Err(Error::custom(format!(
                        "payloadSize must be a non-negative integer or -1 (endless stream), got {i}"
                    )));
                }
                if let Some(u) = n.as_u64() {
                    return Ok(Self::Known(u));
                }
                Err(Error::custom(format!(
                    "payloadSize must be an integer, got {n}"
                )))
            }
            other => Err(Error::custom(format!(
                "payloadSize must be a number, got {other}"
            ))),
        }
    }
}

/// KDE Connect packet
///
/// All communication uses this packet format.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Packet {
    #[serde(deserialize_with = "deserialize_lenient_i64")]
    pub id: i64,

    #[serde(rename = "type")]
    pub packet_type: String,

    pub body: serde_json::Value,

    #[serde(skip_serializing_if = "Option::is_none", rename = "payloadSize")]
    pub payload_size: Option<PayloadSize>,

    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "payloadTransferInfo"
    )]
    pub payload_transfer_info: Option<serde_json::Value>,
}

impl Packet {
    pub fn new(packet_type: String, body: serde_json::Value) -> Self {
        Self {
            id: Identity::generate_packet_id(),
            packet_type,
            body,
            payload_size: None,
            payload_transfer_info: None,
        }
    }

    pub fn with_payload_size(mut self, size: u64) -> Self {
        self.payload_size = Some(PayloadSize::Known(size));
        self
    }

    pub fn with_payload_transfer_info(mut self, info: serde_json::Value) -> Self {
        self.payload_transfer_info = Some(info);
        self
    }

    pub fn ping() -> Self {
        Self::new("kdeconnect.ping".to_string(), serde_json::json!({}))
    }

    /// Deserialize the packet body into a typed struct.
    ///
    /// This is a convenience method that replaces the common pattern of
    /// `serde_json::from_value(packet.body).map_err(...)`.
    pub fn body_as<T: serde::de::DeserializeOwned>(
        &self,
        context: &str,
    ) -> crate::utils::errors::Result<T> {
        serde_json::from_value(self.body.clone()).map_err(|e| {
            crate::utils::errors::Error::DeserializationError(format!(
                "Failed to parse {}: {}",
                context, e
            ))
        })
    }

    pub fn pair_request() -> Self {
        Self::pair_request_with_timestamp(Timestamp::now().as_second())
    }

    /// Pair request carrying a specific v8 timestamp. The pairing handler
    /// records this exact timestamp so both sides compute the same SAS
    /// (Android: getVerificationKey uses the REQUEST's timestamp).
    pub fn pair_request_with_timestamp(timestamp: i64) -> Self {
        Self::new(
            "kdeconnect.pair".to_string(),
            serde_json::json!({
                "pair": true,
                "timestamp": timestamp
            }),
        )
    }

    pub fn pair_response(accepted: bool) -> Self {
        Self::new(
            "kdeconnect.pair".to_string(),
            serde_json::json!({
                "pair": accepted,
                "timestamp": Timestamp::now().as_second()
            }),
        )
    }

    pub fn is_identity(&self) -> bool {
        self.packet_type == "kdeconnect.identity"
    }

    pub fn is_pair(&self) -> bool {
        self.packet_type == "kdeconnect.pair"
    }

    pub fn is_ping(&self) -> bool {
        self.packet_type == "kdeconnect.ping"
    }
}

/// Pairing request information
#[derive(Debug, Clone)]
pub struct PairingRequest {
    pub device_id: DeviceId,
    pub created_at: Timestamp,
    pub timeout: jiff::SignedDuration,
    /// The v8 pair-packet timestamp. Both sides must compute the SAS over
    /// this exact value (Android PairingHandler.pairingTimestamp), so the
    /// timestamp from the pair packet is recorded here, not re-sampled.
    pub pair_timestamp: i64,
    /// Which request this is, among all the requests one pairing handler
    /// has created. A staged peer cert carries the generation of the
    /// request it was staged for, so expiring one request never drops a
    /// cert staged for a newer request from the same device. 0 for a
    /// request built outside a handler.
    pub generation: u64,
}

impl PairingRequest {
    pub fn new(device_id: DeviceId) -> Self {
        Self {
            device_id,
            created_at: Timestamp::now(),
            timeout: jiff::SignedDuration::from_mins(30),
            pair_timestamp: Timestamp::now().as_second(),
            generation: 0,
        }
    }

    pub fn with_pair_timestamp(mut self, pair_timestamp: i64) -> Self {
        self.pair_timestamp = pair_timestamp;
        self
    }

    pub fn is_expired(&self) -> bool {
        Timestamp::now() > self.created_at + self.timeout
    }

    pub fn time_remaining(&self) -> jiff::SignedDuration {
        let expires_at = self.created_at + self.timeout;
        expires_at - Timestamp::now()
    }
}

/// Connection information
#[derive(Debug, Clone)]
pub struct ConnectionInfo {
    pub device_id: DeviceId,
    pub connected_at: Timestamp,
    pub last_activity: Timestamp,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub generation: u64,
}

impl ConnectionInfo {
    pub fn new(device_id: DeviceId, generation: u64) -> Self {
        let now = Timestamp::now();
        Self {
            device_id,
            connected_at: now,
            last_activity: now,
            packets_sent: 0,
            packets_received: 0,
            generation,
        }
    }

    pub fn update_activity(&mut self) {
        self.last_activity = Timestamp::now();
    }

    pub fn increment_sent(&mut self) {
        self.packets_sent += 1;
        self.update_activity();
    }

    pub fn increment_received(&mut self) {
        self.packets_received += 1;
        self.update_activity();
    }

    pub fn duration(&self) -> jiff::SignedDuration {
        Timestamp::now() - self.connected_at
    }

    pub fn is_idle(&self, threshold: jiff::SignedDuration) -> bool {
        Timestamp::now() - self.last_activity > threshold
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    /// 2026-09-06 audit A2: the identity unicast in test builds must
    /// target a port no production daemon listens on. Fails before the
    /// fix (`peer_udp_ports` did not exist; `outbound.rs` passed
    /// `DEFAULT_UDP_PORT` unconditionally).
    /// KDE reads `_` for `-` in a packet but not in the name of an mDNS
    /// announcement, and takes the two for different devices.
    #[test]
    fn an_id_is_the_same_to_every_peer() {
        let id = Identity::generate_device_id();
        assert!(id.bytes().all(|b| b.is_ascii_alphanumeric()), "{id}");
        assert_eq!(id.len(), 32);
    }

    #[test]
    fn test_peer_udp_ports_never_target_the_production_port_in_test_builds() {
        assert_eq!(peer_udp_ports(DEFAULT_UDP_PORT), vec![TEST_UDP_PORT]);
        assert_ne!(peer_udp_ports(DEFAULT_UDP_PORT), vec![DEFAULT_UDP_PORT]);
        assert!(
            !(MIN_PORT..=MAX_PORT).contains(&TEST_UDP_PORT),
            "the test port must sit outside the KDE Connect range so a \
             production listener would drop it even if it heard it"
        );
    }

    /// The configured port IS the default: one target, 1716.
    #[test]
    fn test_discovery_targets_carry_the_default_alone_when_it_is_configured() {
        assert_eq!(discovery_targets(DEFAULT_UDP_PORT), vec![1716]);
    }

    /// A configured port is targeted IN ADDITION to 1716, and 1716 comes
    /// first: stock Android listens on 1716 only, so it must always be
    /// tried, and the configured port is tried after it.
    #[test]
    fn test_discovery_targets_add_the_configured_port_after_the_default() {
        assert_eq!(discovery_targets(50123), vec![1716, 50123]);
    }

    /// Every port inside the KDE Connect range is remapped in test
    /// builds — not just the exact default: 1717-1764 are ports a live
    /// daemon may hold, and a test that configured one would aim
    /// straight at it (2026-09-06 audit A2, same class).
    #[test]
    fn test_peer_udp_ports_remap_every_in_range_port_onto_the_test_port() {
        assert_eq!(peer_udp_ports(1720), vec![TEST_UDP_PORT]);
        // Both ends of the inclusive range, and the first port past it.
        assert_eq!(peer_udp_ports(MIN_PORT), vec![TEST_UDP_PORT]);
        assert_eq!(peer_udp_ports(MAX_PORT), vec![TEST_UDP_PORT]);
        assert_eq!(
            peer_udp_ports(MAX_PORT + 1),
            vec![TEST_UDP_PORT, MAX_PORT + 1]
        );
    }

    /// A configured port OUTSIDE the KDE Connect range passes through
    /// unchanged — it is the only port a configured deployment's peer
    /// hears us on, and no production daemon listens there.
    #[test]
    fn test_peer_udp_ports_keep_a_configured_port_outside_the_range() {
        assert_eq!(peer_udp_ports(50123), vec![TEST_UDP_PORT, 50123]);
    }

    #[test]
    fn test_identity_creation() {
        let identity = Identity::new(
            "test-id".to_string(),
            "Test Device".to_string(),
            DeviceType::Phone,
            vec!["kdeconnect.ping".to_string()],
            vec!["kdeconnect.ping".to_string()],
        );

        assert_eq!(identity.device_id, "test-id");
        assert_eq!(identity.device_name, "Test Device");
        assert_eq!(identity.device_type, "phone");
        assert_eq!(identity.protocol_version, PROTOCOL_VERSION);
        assert_eq!(identity.tcp_port, Some(DEFAULT_TCP_PORT));
    }

    /// kdeconnect-kde deviceinfo.h, toUdpDiscoveryPacket.
    #[test]
    fn test_a_short_announcement_is_an_identity() {
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "test-idaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "deviceName": "Desk",
                "protocolVersion": 8,
                "tcpPort": 1716,
            }),
        );
        let identity = Identity::from_packet(packet).expect("enough to connect");
        assert_eq!(
            DeviceType::parse_device_type(&identity.device_type),
            DeviceType::Unknown
        );
    }

    #[test]
    fn test_identity_packet_conversion() {
        let identity = Identity::new(
            "test-idaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            "Test Device".to_string(),
            DeviceType::Phone,
            vec![],
            vec![],
        );

        let packet = identity.to_packet().expect("Value expected to be present");
        assert_eq!(packet.packet_type, "kdeconnect.identity");
        assert!(packet.is_identity());

        let recovered = Identity::from_packet(packet).expect("Value expected to be present");
        assert_eq!(recovered.device_id, identity.device_id);
        assert_eq!(recovered.device_name, identity.device_name);
    }

    #[test]
    fn test_device_id_matches_kde_normalized() {
        // The live M1 case: our dashed UUID vs kdeconnectd's underscored echo.
        assert!(device_id_matches_kde_normalized(
            "f667cf94-8ea4-4437-8cb7-65891ff1855c",
            "f667cf94_8ea4_4437_8cb7_65891ff1855c"
        ));
        // Identical ids still match; genuinely different ids still don't.
        assert!(device_id_matches_kde_normalized("abc", "abc"));
        assert!(!device_id_matches_kde_normalized(
            "f667cf94-8ea4-4437-8cb7-65891ff1855c",
            "f667cf94_8ea4_4437_8cb7_65891ff1855d"
        ));
    }

    #[test]
    fn test_identity_deserialize_with_target_fields() {
        let json = serde_json::json!({
            "deviceId": "phone-id",
            "deviceName": "Phone",
            "deviceType": "phone",
            "protocolVersion": 8,
            "targetDeviceId": "fedora-id",
            "targetProtocolVersion": "8"
        });

        let identity: Identity =
            serde_json::from_value(json).expect("Value expected to be present");
        assert_eq!(identity.device_id, "phone-id");
        assert_eq!(identity.target_device_id, Some("fedora-id".to_string()));
        // Android writes targetProtocolVersion as a string but reads it as an
        // int — accept the string form, type it numeric.
        assert_eq!(identity.target_protocol_version, Some(8));
        assert_eq!(identity.tcp_port, None);

        // The numeric wire form parses identically.
        let json_numeric = serde_json::json!({
            "deviceId": "phone-id",
            "deviceName": "Phone",
            "deviceType": "phone",
            "protocolVersion": 8,
            "targetProtocolVersion": 8
        });
        let identity: Identity =
            serde_json::from_value(json_numeric).expect("Value expected to be present");
        assert_eq!(identity.target_protocol_version, Some(8));
    }

    #[test]
    fn test_identity_serialize_skips_none_fields() {
        let identity = Identity::new(
            "test-id".to_string(),
            "Test".to_string(),
            DeviceType::Desktop,
            vec![],
            vec![],
        );
        let json =
            serde_json::to_string(&identity).expect("Serialization of known types cannot fail");
        assert!(!json.contains("targetDeviceId"));
        assert!(!json.contains("targetProtocolVersion"));
        assert!(json.contains("tcpPort"));
    }

    #[test]
    fn test_packet_creation() {
        let packet = Packet::ping();
        assert_eq!(packet.packet_type, "kdeconnect.ping");
        assert!(packet.is_ping());

        let pair_req = Packet::pair_request();
        assert_eq!(pair_req.packet_type, "kdeconnect.pair");
        assert!(pair_req.is_pair());
    }

    #[test]
    fn test_pairing_request_expiration() {
        let mut request = PairingRequest::new("test-id".to_string());
        assert!(!request.is_expired());

        request.created_at = Timestamp::now() - jiff::SignedDuration::from_hours(1);
        assert!(request.is_expired());
    }

    #[test]
    fn test_connection_info() {
        let mut info = ConnectionInfo::new("test-id".to_string(), 1);
        assert_eq!(info.packets_sent, 0);
        assert_eq!(info.packets_received, 0);

        info.increment_sent();
        assert_eq!(info.packets_sent, 1);

        info.increment_received();
        assert_eq!(info.packets_received, 1);

        assert!(!info.is_idle(jiff::SignedDuration::from_secs(1)));
    }

    #[test]
    fn test_packet_serialization() {
        let packet = Packet::new(
            "kdeconnect.test".to_string(),
            serde_json::json!({"key": "value"}),
        );

        let json =
            serde_json::to_string(&packet).expect("Serialization of known types cannot fail");
        let deserialized: Packet =
            serde_json::from_str(&json).expect("Value expected to be present");

        assert_eq!(packet, deserialized);
    }

    // Conformance: Android's NetworkPacket.kt uses camelCase for the payload
    // fields (`payloadSize`, `payloadTransferInfo`). Emitting snake_case means
    // Android silently drops them and payload transfers never happen.
    #[test]
    fn test_packet_payload_fields_serialize_camel_case() {
        let packet = Packet::new(
            "kdeconnect.share.request".to_string(),
            serde_json::json!({}),
        )
        .with_payload_size(1024)
        .with_payload_transfer_info(serde_json::json!({"port": 1739}));
        let json = serde_json::to_string(&packet).expect("serialize");
        assert!(json.contains("\"payloadSize\":1024"), "wire json: {json}");
        assert!(
            json.contains("\"payloadTransferInfo\""),
            "wire json: {json}"
        );
        assert!(!json.contains("payload_size"), "wire json: {json}");
        assert!(!json.contains("payload_transfer_info"), "wire json: {json}");
    }

    #[test]
    fn test_packet_payload_fields_deserialize_android_wire_format() {
        let wire = r#"{"id":1,"type":"kdeconnect.share.request","body":{},"payloadSize":1024,"payloadTransferInfo":{"port":1739}}"#;
        let packet: Packet = serde_json::from_str(wire).expect("deserialize android wire format");
        assert_eq!(packet.payload_size, Some(PayloadSize::Known(1024)));
        assert_eq!(
            packet.payload_transfer_info,
            Some(serde_json::json!({"port": 1739}))
        );
    }

    // Gap 7 (parity-checklist.md § Payload transfers, vk #998 Task 2.3):
    // kdeconnect-kde's payloadSize=-1 endless-stream sentinel
    // (core/networkpacket.h:85) used to fail deserialization of the WHOLE
    // packet, not just the transfer, because `payload_size` was
    // `Option<u64>`. Fixture: tests/fixtures/upstream-wire/share/
    // payload_size_endless_stream.json (hand-authored from source; see
    // provenance.yaml).
    #[test]
    fn test_payload_size_deserializes_endless_stream_sentinel() {
        let fixture = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/upstream-wire/share/payload_size_endless_stream.json"
        ))
        .expect("fixture must be readable");
        let packet: Packet =
            serde_json::from_str(&fixture).expect("payloadSize: -1 must deserialize the packet");
        assert_eq!(packet.payload_size, Some(PayloadSize::Stream));
    }

    #[test]
    fn test_payload_size_stream_round_trips_back_to_negative_one() {
        // KDE peers re-read what we relay: -1 in, -1 out.
        let packet = Packet::new(
            "kdeconnect.share.request".to_string(),
            serde_json::json!({}),
        );
        let mut packet = packet;
        packet.payload_size = Some(PayloadSize::Stream);
        let json = serde_json::to_string(&packet).expect("serialize");
        assert!(
            json.contains("\"payloadSize\":-1"),
            "wire json must carry -1, got: {json}"
        );
        let round_tripped: Packet = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(round_tripped.payload_size, Some(PayloadSize::Stream));
    }

    #[test]
    fn test_payload_size_negative_two_rejected() {
        let wire = r#"{"id":1,"type":"kdeconnect.share.request","body":{},"payloadSize":-2}"#;
        let result: std::result::Result<Packet, _> = serde_json::from_str(wire);
        assert!(
            result.is_err(),
            "payloadSize values other than -1 must be rejected, not silently accepted"
        );
    }

    /// Non-integer wire values for `payloadSize` (a JSON string, a float)
    /// are hostile or broken input, not a lenient-coercion case — no
    /// reference implementation ever emits them (qint64 on the wire in
    /// kde, long in Android). Both must reject. An explicit `null` is the
    /// one lenient case: serde's `Option` semantics read it as the field
    /// being absent, which is safe ("no payload") and pinned here so a
    /// future deserializer change doesn't flip it silently. (Bot round,
    /// PR #14.)
    #[test]
    fn test_payload_size_non_integer_values_rejected() {
        for (wire, what) in [
            (
                r#"{"id":1,"type":"kdeconnect.share.request","body":{},"payloadSize":"1024"}"#,
                "a JSON string",
            ),
            (
                r#"{"id":1,"type":"kdeconnect.share.request","body":{},"payloadSize":3.5}"#,
                "a float",
            ),
        ] {
            let result: std::result::Result<Packet, _> = serde_json::from_str(wire);
            assert!(
                result.is_err(),
                "payloadSize as {what} must be rejected, got {result:?}"
            );
        }

        let null_wire =
            r#"{"id":1,"type":"kdeconnect.share.request","body":{},"payloadSize":null}"#;
        let packet: Packet = serde_json::from_str(null_wire)
            .expect("explicit null payloadSize must parse (absent-field semantics)");
        assert_eq!(
            packet.payload_size, None,
            "explicit null payloadSize reads as absent, never as a transfer"
        );
    }

    // Regression: the property test (tests/property_tests.rs) caught this
    // dead — a Known value above i64::MAX (still a perfectly legal u64
    // payload size) failed to round-trip because the first deserialize
    // implementation routed every value through i64 first. Fixed by
    // parsing via serde_json::Value and falling back to as_u64().
    #[test]
    fn test_payload_size_known_value_above_i64_max_round_trips() {
        let packet = Packet::new("kdeconnect.ping".to_string(), serde_json::json!({}))
            .with_payload_size(9_223_372_036_854_775_808u64); // i64::MAX + 1
        let json = serde_json::to_string(&packet).expect("serialize");
        let round_tripped: Packet = serde_json::from_str(&json).expect("must deserialize");
        assert_eq!(
            round_tripped.payload_size,
            Some(PayloadSize::Known(9_223_372_036_854_775_808u64))
        );
    }

    #[test]
    fn test_payload_size_known_value_unaffected() {
        let packet = Packet::new("kdeconnect.ping".to_string(), serde_json::json!({}))
            .with_payload_size(4096);
        assert_eq!(packet.payload_size, Some(PayloadSize::Known(4096)));
        assert_eq!(packet.payload_size.and_then(PayloadSize::known), Some(4096));
        assert_eq!(PayloadSize::Stream.known(), None);
    }

    #[test]
    fn test_packet_with_no_payload_size_field_deserializes_as_none() {
        // A missing `payloadSize` key (e.g. kdeconnect.ping) must still
        // deserialize to `None`, same as before this type existed — the
        // custom `Deserialize for PayloadSize` only runs when the field is
        // PRESENT; serde's field-level `Option<T>` handling (recognizing
        // the field type syntactically) still supplies `None` on absence.
        let wire = r#"{"id":1,"type":"kdeconnect.ping","body":{}}"#;
        let packet: Packet = serde_json::from_str(wire).expect("deserialize");
        assert_eq!(packet.payload_size, None);
    }

    // Conformance: tcpPort MUST be present in the UDP broadcast identity but
    // MUST NOT be present in the TCP identity packet (konnect packet.py:62,
    // Android LanLinkProvider).
    #[test]
    fn test_tcp_identity_packet_omits_tcp_port() {
        let identity = Identity::new(
            "a".repeat(32),
            "Test".to_string(),
            DeviceType::Laptop,
            vec![],
            vec![],
        );
        let udp_body = identity
            .to_packet()
            .expect("Value expected to be present")
            .body;
        assert!(
            udp_body.get("tcpPort").is_some(),
            "UDP broadcast identity must carry tcpPort"
        );
        let tcp_body = identity
            .to_tcp_packet()
            .expect("Value expected to be present")
            .body;
        assert!(
            tcp_body.get("tcpPort").is_none(),
            "TCP identity must NOT carry tcpPort: {tcp_body}"
        );
    }

    // Conformance: protocol v8 pair packets carry a timestamp (Android
    // PairingHandler.kt rejects pairs whose timestamp is off by >1800s) —
    // that includes the response, not just the request.
    #[test]
    fn test_pair_response_includes_timestamp() {
        let before = Timestamp::now().as_second() - 1;
        for accepted in [true, false] {
            let packet = Packet::pair_response(accepted);
            let ts = packet.body["timestamp"]
                .as_i64()
                .expect("pair_response must include a timestamp (protocol v8)");
            assert!(ts >= before, "timestamp must be current");
        }
    }

    #[test]
    fn test_identity_from_packet_empty_device_id_rejected() {
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "",
                "deviceName": "Test",
                "deviceType": "phone",
                "protocolVersion": 8
            }),
        );
        assert!(Identity::from_packet(packet).is_err());
    }

    #[test]
    fn test_identity_from_packet_long_device_id_rejected() {
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "x".repeat(129),
                "deviceName": "Test",
                "deviceType": "phone",
                "protocolVersion": 8
            }),
        );
        assert!(Identity::from_packet(packet).is_err());
    }

    #[test]
    fn test_identity_from_packet_long_device_name_sanitized_not_rejected() {
        // Android never rejects on name length — it truncates to 32
        // (DeviceHelper.kt:159). The doc's "max 32" is what Android emits,
        // not a receive-side rule.
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "test-id-aaaaaaaaaaaaaaaaaaaaaaaaa",
                "deviceName": "x".repeat(257),
                "deviceType": "phone",
                "protocolVersion": 8
            }),
        );
        let identity = Identity::from_packet(packet).expect("Value expected to be present");
        assert_eq!(identity.device_name.len(), 32);
    }

    #[test]
    fn test_identity_from_packet_device_name_invalid_chars_filtered() {
        // Android's NAME_INVALID_CHARACTERS_REGEX: ["',;:.!?()\[\]<>]
        // (DeviceHelper.kt:40).
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "test-id-aaaaaaaaaaaaaaaaaaaaaaaaa",
                "deviceName": "  George's (Pixel) <9>!  ",
                "deviceType": "phone",
                "protocolVersion": 8
            }),
        );
        let identity = Identity::from_packet(packet).expect("Value expected to be present");
        assert_eq!(identity.device_name, "Georges Pixel 9");
    }

    #[test]
    fn test_identity_from_packet_blank_device_name_rejected() {
        // isValidIdentityPacket: the name must be non-blank AFTER filtering.
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "test-id",
                "deviceName": "  <>!!  ",
                "deviceType": "phone",
                "protocolVersion": 8
            }),
        );
        assert!(Identity::from_packet(packet).is_err());
    }

    #[test]
    fn test_identity_from_packet_zero_protocol_version_rejected() {
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "test-id",
                "deviceName": "Test",
                "deviceType": "phone",
                "protocolVersion": 0
            }),
        );
        assert!(Identity::from_packet(packet).is_err());
    }

    #[test]
    fn test_identity_from_packet_path_traversal_device_id_rejected() {
        let packet = Packet::new(
            "kdeconnect.identity".to_string(),
            serde_json::json!({
                "deviceId": "../etc/passwd",
                "deviceName": "Test",
                "deviceType": "phone",
                "protocolVersion": 8
            }),
        );
        assert!(Identity::from_packet(packet).is_err());
    }

    #[test]
    fn test_pair_response_accepted() {
        let packet = Packet::pair_response(true);
        assert_eq!(packet.packet_type, "kdeconnect.pair");
        assert!(packet.is_pair());
        assert_eq!(packet.body["pair"], true);
        assert!(packet.body["timestamp"].is_i64());
    }

    #[test]
    fn test_pair_response_rejected() {
        let packet = Packet::pair_response(false);
        assert_eq!(packet.packet_type, "kdeconnect.pair");
        assert!(packet.is_pair());
        assert_eq!(packet.body["pair"], false);
        assert!(packet.body["timestamp"].is_i64());
    }

    #[test]
    fn test_pairing_request_time_remaining_positive() {
        let request = PairingRequest::new("test-id".to_string());
        let remaining = request.time_remaining();
        assert!(remaining.as_secs() > 0);
        assert!(remaining.as_secs() <= 1800);
    }

    #[test]
    fn test_pairing_request_time_remaining_negative_when_expired() {
        let mut request = PairingRequest::new("test-id".to_string());
        request.created_at = Timestamp::now() - jiff::SignedDuration::from_hours(1);
        let remaining = request.time_remaining();
        assert!(remaining.as_secs() < 0);
    }

    #[test]
    fn test_connection_info_duration() {
        let info = ConnectionInfo::new("test-id".to_string(), 0);
        let duration = info.duration();
        assert!(duration.as_secs() >= 0);
        assert!(duration.as_secs() < 2);
    }

    #[test]
    fn test_connection_info_duration_increases() {
        let info = ConnectionInfo::new("test-id".to_string(), 0);
        let d1 = info.duration().as_millis();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let d2 = info.duration().as_millis();
        assert!(d2 >= d1);
    }
}
