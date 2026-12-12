//! Protocol layer for KDE Connect
//!
//! This module implements the KDE Connect protocol with strict SRP:
//! - Discovery: UDP broadcast/listen
//! - Connection: TCP/TLS connections
//! - Pairing: Device pairing logic
//! - Packet: Serialization/deserialization
//! - Router: Packet routing to plugins
//! - Crypto: Certificate management

pub mod connection;
pub mod connection_loop;
pub mod crypto;
pub mod discovery;
pub mod keepalive;
pub mod listener;
pub mod mdns_discovery;
pub(crate) mod mdns_storm;
pub mod own_identity;
pub mod packet;
pub mod pairing;
pub mod payload_transfer;
pub(crate) mod quiet_link;
#[cfg(any(test, feature = "test-helpers"))]
pub mod replay;
pub mod router;
pub mod transcript;
pub mod types;
pub mod udp_unicast;

// Re-export commonly used types
pub use connection::ConnectionManager;
pub use crypto::CertificateManager;
pub use discovery::DiscoveryService;
pub use packet::PacketSerializer;
pub use pairing::{PairState, PairingHandler};
pub use router::PacketRouter;
pub use types::{
    ConnectionInfo, Identity, Packet, PairingRequest, PayloadSize, DEFAULT_TCP_PORT,
    DEFAULT_UDP_PORT, PROTOCOL_VERSION,
};

/// Android `isPrivateAddress` (NetworkHelper.kt): loopback, site-local,
/// link-local, CGNAT (100.64.0.0/10), or IPv6 ULA (fc00::/7). Android
/// refuses KDE Connect traffic from any other address — it is a LAN
/// protocol (LanLinkProvider.java:138-141, 215-218).
/// Whether `ip` is one of THIS host's addresses. No interface enumeration:
/// a UDP socket connected to a local address reports that address as its
/// own local end (the kernel routes it over loopback). Any failure reads
/// as "not local".
pub fn is_local_address(ip: &std::net::IpAddr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    let bind = if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let Ok(socket) = std::net::UdpSocket::bind(bind) else {
        return false;
    };
    if socket.connect((*ip, 9)).is_err() {
        return false;
    }
    socket.local_addr().map(|a| a.ip() == *ip).unwrap_or(false)
}

/// Split-brain signature (2026-09-02 audit): an identity from one of our
/// own addresses under a device id that is not ours means another KDE
/// Connect implementation is running on this host. Seen three times in a
/// month (stock kdeconnectd twice, the GDM greeter's rust-connect once);
/// each time it competed for the paired phones and took hours to find.
pub fn is_split_brain(source: &std::net::IpAddr, our_id: &str, their_id: &str) -> bool {
    their_id != our_id && is_local_address(source)
}

/// What a discovery path does with an identity `is_split_brain` flags.
/// Both variants log `split_brain_suspected` (the soak oracle); only
/// `Refuse` stops the identity from entering the registry and being
/// dialed. Until 2026-09-06 the detector was warn-only, so the daemon
/// named the condition and then registered and dialed the other daemon
/// anyway (audit A2).
///
/// On the mDNS leg (vk #1101) neither variant writes the registry or
/// dials — that leg only ever unicasts our identity — so `Refuse` there
/// means "withhold the unicast" and `WarnOnly` means "send it anyway".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitBrainPolicy {
    /// Warn and drop the identity: no registry record, no dial.
    Refuse,
    /// Warn and carry on. The pre-2026-09-06 behaviour.
    WarnOnly,
}

impl SplitBrainPolicy {
    /// Production refuses. Test builds warn only, because under the
    /// test gate every peer IS on loopback (the loopback scoping of
    /// 2026-09-04), so a refusing default would reject every simulated
    /// peer in the suite; the tests that pin the refusal opt in with
    /// `DiscoveryService::with_split_brain_policy` /
    /// `ConnectionManager::set_split_brain_policy`. Same gate as
    /// `peer_udp_ports` and the loopback bind.
    pub fn default_for_build() -> Self {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            Self::WarnOnly
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        {
            Self::Refuse
        }
    }
}

pub fn is_private_address(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                // CGNAT 100.64.0.0/10 — not covered by std's is_private.
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 0x40)
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                // Link-local fe80::/10.
                || (v6.octets()[0] == 0xFE && (v6.octets()[1] & 0xC0) == 0x80)
                // Unique local fc00::/7.
                || (v6.octets()[0] & 0xFE) == 0xFC
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::is_private_address;
    use std::net::IpAddr;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("Value expected to be present")
    }

    #[test]
    fn test_is_private_address_matches_android_rules() {
        // Allowed: loopback, site-local, link-local, CGNAT, ULA.
        for allowed in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
        ] {
            assert!(
                is_private_address(&ip(allowed)),
                "{allowed} must be allowed"
            );
        }
        // Refused: public addresses.
        for refused in [
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "11.0.0.1",
            "2001:4860:4860::8888",
            "fe40::1",
        ] {
            assert!(
                !is_private_address(&ip(refused)),
                "{refused} must be refused"
            );
        }
    }
}

#[cfg(test)]
mod split_brain_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Split-brain detector (2026-09-02 audit, opportunity): three
    /// incidents this month shared one signature — an identity arriving
    /// from one of OUR OWN addresses under a foreign device id (stock
    /// kdeconnectd twice, the GDM greeter's rust-connect once). The
    /// classifier answers "is this source address ours" without
    /// enumerating interfaces: a UDP socket connected to a local address
    /// reports that same address as its local end.
    #[test]
    fn test_loopback_is_a_local_address() {
        assert!(is_local_address(&"127.0.0.1".parse().unwrap()));
    }

    #[test]
    fn test_test_net_is_not_a_local_address() {
        // 192.0.2.1 (TEST-NET-1) is never assigned to a real interface.
        assert!(!is_local_address(&"192.0.2.1".parse().unwrap()));
    }

    #[test]
    fn test_foreign_id_from_a_local_address_is_a_split_brain() {
        let ours = "our-device-aaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(is_split_brain(
            &"127.0.0.1".parse().unwrap(),
            ours,
            "other-device-aaaaaaaaaaaaaaaaaaaa"
        ));
        assert!(!is_split_brain(&"127.0.0.1".parse().unwrap(), ours, ours));
        assert!(!is_split_brain(
            &"192.0.2.1".parse().unwrap(),
            ours,
            "other-device-aaaaaaaaaaaaaaaaaaaa"
        ));
    }
}
