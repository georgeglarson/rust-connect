//! The addresses devices are at
//!
//! Single Responsibility: say which addresses are ones to talk to, listen
//! on all of this computer's, and write one down for other programs.
//!
//! An address of the newer kind that is only good on one network
//! (`fe80::…`) names the network card it is behind as well, as a number
//! after it. Without it nothing can be sent there, so a device's address is
//! kept as a `SocketAddr`, which has room for that, wherever it is used to
//! reach the device again.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::net::{TcpListener, TcpStream};

/// How long an address that was asked to connect may do so. A set address is
/// asked again before that.
const TIME_TO_ANSWER: Duration = Duration::from_secs(90);

/// Android `isPrivateAddress` (NetworkHelper.kt): loopback, site-local,
/// link-local, CGNAT (100.64.0.0/10), or IPv6 ULA (fc00::/7). Android
/// refuses KDE Connect traffic from any other address, unless it was set by
/// hand (`isAllowedAddress`, LanLinkProvider.kt).
pub fn is_private_address(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                // CGNAT 100.64.0.0/10 — not covered by std's is_private.
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 0x40)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unicast_link_local()
                // Unique local fc00::/7.
                || (v6.octets()[0] & 0xFE) == 0xFC
        }
    }
}

/// Whether `ip` is one of THIS host's addresses: a UDP socket connected to
/// a local address reports that address as its own local end (the kernel
/// routes it over loopback). Any failure reads as "not local".
pub fn is_local_address(address: &SocketAddr) -> bool {
    let address = plain(*address);
    let ip = &address.ip();
    let behind = match address {
        SocketAddr::V6(v6) if v6.scope_id() != 0 => Some(v6.scope_id()),
        _ => None,
    };
    if ip.is_loopback() {
        return true;
    }
    let bind: SocketAddr = match ip {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        // Not reached without naming a card, and each of them has its own.
        IpAddr::V6(v6) if v6.is_unicast_link_local() => {
            return if_addrs::get_if_addrs().is_ok_and(|cards| {
                let is_it = |card: &if_addrs::Interface| {
                    card.ip() == *ip && (behind.is_none() || card.index == behind)
                };
                cards.iter().any(is_it)
            });
        }
        IpAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let Ok(socket) = std::net::UdpSocket::bind(bind) else {
        return false;
    };
    if socket.connect((*ip, 9)).is_err() {
        return false;
    }
    socket.local_addr().is_ok_and(|a| a.ip() == *ip)
}

/// The older kind written as the newer one (`::ffff:192.168.1.7`), as a
/// socket for both has it, is the older one. The card is named only where
/// the address is not good without it.
pub fn plain(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some() => {
            SocketAddr::new(v6.ip().to_canonical(), v6.port())
        }
        SocketAddr::V6(mut v6) if !v6.ip().is_unicast_link_local() => {
            v6.set_scope_id(0);
            v6.into()
        }
        other => other,
    }
}

/// Another port of the same device.
pub fn with_port(address: SocketAddr, port: u16) -> SocketAddr {
    let mut address = plain(address);
    address.set_port(port);
    if let SocketAddr::V6(v6) = &mut address {
        v6.set_flowinfo(0);
    }
    address
}

/// The address without its port, as other programs take it: with the card
/// it is behind, if it has to be named.
pub fn host(address: SocketAddr) -> String {
    match plain(address) {
        SocketAddr::V6(v6) if v6.scope_id() != 0 => {
            format!("{}%{}", v6.ip(), v6.scope_id())
        }
        other => other.ip().to_string(),
    }
}

/// Who is on the other end.
pub(crate) fn peer_of(stream: &TcpStream) -> io::Result<SocketAddr> {
    stream.peer_addr().map(plain)
}

/// Our own end.
pub(crate) fn own_of(stream: &TcpStream) -> io::Result<SocketAddr> {
    stream.local_addr().map(plain)
}

/// Listen on every address of this computer, of both kinds.
pub(crate) async fn listen(port: u16) -> io::Result<TcpListener> {
    match listen_on_both(port) {
        Err(e) if has_no_ipv6(&e) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await,
        listener => listener,
    }
}

fn listen_on_both(port: u16) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    // As tokio does for its own: a port we had a moment ago is ours again.
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0).into())?;
    socket.listen(1024)?;
    TcpListener::from_std(socket.into())
}

/// Whether this is how a computer without the newer addresses answers.
pub(crate) fn has_no_ipv6(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EAFNOSUPPORT | libc::EADDRNOTAVAIL | libc::EPROTONOSUPPORT)
    )
}

/// Where this computer asked for a connection, and when last. What answers
/// from there may connect while strangers cannot, and from an address that
/// is not of a home network.
#[derive(Default)]
pub struct Asked(Mutex<HashMap<IpAddr, Instant>>);

impl Asked {
    /// Remember it if it is still `wanted`.
    pub(crate) fn remember_if(&self, address: IpAddr, wanted: impl FnOnce() -> bool) {
        // Looked at under the lock: a change clears this after it is set.
        let mut asked = self.lock();
        if wanted() {
            asked.insert(address.to_canonical(), Instant::now());
        }
    }

    pub(crate) fn holds(&self, address: IpAddr) -> bool {
        let mut asked = self.lock();
        asked.retain(|_, since| since.elapsed() < TIME_TO_ANSWER);
        asked.contains_key(&address.to_canonical())
    }

    /// Whether KDE Connect is spoken with this address at all.
    pub(crate) fn admits(&self, address: IpAddr) -> bool {
        is_private_address(&address.to_canonical()) || self.holds(address)
    }

    pub(crate) fn forget_all(&self) {
        self.lock().clear();
    }

    /// As if it had been asked too long ago.
    #[cfg(test)]
    pub(crate) fn make_old(&self, address: IpAddr) {
        let then = Instant::now().checked_sub(TIME_TO_ANSWER);
        self.lock()
            .insert(address, then.expect("up for long enough"));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, Instant>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn at(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn another_port_is_behind_the_same_network_card() {
        assert_eq!(
            with_port(at("[fe80::1%3]:1716"), 1740),
            at("[fe80::1%3]:1740")
        );
        assert_eq!(with_port(at("[fd00::7]:1716"), 1740), at("[fd00::7]:1740"));
        // A card is only part of an address that is not good without it.
        assert_eq!(
            with_port(at("[fd00::7%3]:1716"), 1740),
            at("[fd00::7]:1740")
        );
        assert_eq!(
            with_port(at("[::ffff:10.0.0.7]:1716"), 1740),
            at("10.0.0.7:1740")
        );
    }

    #[test]
    fn an_address_is_written_with_its_card_only_where_one_is_needed() {
        assert_eq!(host(at("[fe80::1%3]:1716")), "fe80::1%3");
        assert_eq!(host(at("[fd00::7%3]:1716")), "fd00::7");
        assert_eq!(host(at("[::ffff:10.0.0.7]:1716")), "10.0.0.7");
        assert_eq!(host(at("10.0.0.7:1716")), "10.0.0.7");
    }

    #[test]
    fn a_public_address_is_talked_to_only_when_asked() {
        let asked = Asked::default();
        let public: IpAddr = "2001:db8::7".parse().unwrap();
        assert!(asked.admits("fe80::1".parse().unwrap()));
        assert!(asked.admits("::ffff:192.168.1.7".parse().unwrap()));
        assert!(!asked.admits(public));
        asked.remember_if(public, || false);
        assert!(!asked.admits(public));
        asked.remember_if(public, || true);
        assert!(asked.admits(public));
        asked.forget_all();
        assert!(!asked.admits(public));
    }

    #[test]
    fn our_own_link_local_addresses_are_ours() {
        let cards = if_addrs::get_if_addrs().unwrap();
        for card in cards.iter().filter(|card| card.is_oper_up()) {
            let (ip, index) = (card.ip(), card.index.unwrap_or(0));
            let on = |card| match ip {
                IpAddr::V6(v6) => SocketAddrV6::new(v6, 9, 0, card).into(),
                IpAddr::V4(_) => SocketAddr::new(ip, 9),
            };
            assert!(is_local_address(&on(index)), "{ip}");
            // Another computer may have the same one behind another card.
            let is_behind_a_card =
                matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()) && index != 0;
            if is_behind_a_card {
                assert!(!is_local_address(&on(index + 1000)), "{ip}");
            }
        }
        assert!(!is_local_address(&at("[fe80::dead:beef:0:1%2]:9")));
    }

    #[tokio::test]
    async fn one_port_answers_on_both_kinds() {
        let listener = listen(0).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (v4, accepted) = tokio::join!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
            listener.accept()
        );
        let accepted = accepted.unwrap().0;
        assert_eq!(
            peer_of(&accepted).unwrap(),
            v4.unwrap().local_addr().unwrap()
        );
        assert_eq!(own_of(&accepted).unwrap(), at(&format!("127.0.0.1:{port}")));
        if std::net::UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
            eprintln!("skipped: no IPv6");
            return;
        }
        let (v6, accepted) = tokio::join!(
            TcpStream::connect((Ipv6Addr::LOCALHOST, port)),
            listener.accept()
        );
        let accepted = accepted.unwrap().0;
        assert_eq!(
            peer_of(&accepted).unwrap(),
            v6.unwrap().local_addr().unwrap()
        );
    }
}
