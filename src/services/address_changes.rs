//! Changes of this computer's network addresses.
//!
//! Single Responsibility: say that an address was added or removed, not
//! which. `network_watcher` decides what follows from it.
//!
//! The kernel tells every listener on a netlink socket about address
//! changes (rtnetlink(7)). It reports a renewed address, which changes
//! nothing, as it does a new one, so for those the addresses are compared
//! with the ones before.

use std::collections::HashSet;
use std::io;
use std::net::IpAddr;
use std::os::fd::OwnedFd;

use rustix::io::Errno;
use rustix::net::netlink::SocketAddrNetlink;
use rustix::net::{bind, recv, socket_with, AddressFamily, RecvFlags, SocketFlags, SocketType};
use tokio::io::unix::AsyncFd;

type Addresses = HashSet<(String, IpAddr)>;

/// `struct nlmsghdr`: length (4 bytes), type (2), then flags, sequence
/// number and sender.
const HEADER: usize = 16;

pub struct AddressChanges {
    socket: AsyncFd<OwnedFd>,
    addresses: Option<Addresses>,
}

impl AddressChanges {
    /// Listens from here on. Needs no privileges.
    pub fn new() -> io::Result<Self> {
        let socket = socket_with(
            AddressFamily::NETLINK,
            SocketType::RAW,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            // Protocol 0, which is NETLINK_ROUTE.
            None,
        )?;
        let groups = libc::RTMGRP_IPV4_IFADDR | libc::RTMGRP_IPV6_IFADDR;
        bind(&socket, &SocketAddrNetlink::new(0, groups as u32))?;
        // SAFETY: the socket is open, and the `AsyncFd` owns it from here
        // on: an `OwnedFd` keeps the one descriptor until it is dropped.
        #[allow(unsafe_code)]
        let socket = unsafe { AsyncFd::register(socket) }?;
        Ok(Self {
            socket,
            // After the bind, so that no change falls between the two.
            addresses: current(),
        })
    }

    /// Waits for the next change. An error is final: the socket is of no
    /// use any more.
    pub async fn next(&mut self) -> io::Result<()> {
        let mut message = [0u8; 8192];
        loop {
            let mut ready = self.socket.readable().await?;
            let read = ready.try_io(|socket| {
                Ok(recv(socket.get_ref(), &mut message[..], RecvFlags::empty())?.0)
            });
            let removed = match read {
                Err(_would_block) => continue,
                Ok(Ok(length)) => tells_of_a_removal(&message[..length]),
                // More came than the socket could hold, and some is lost.
                Ok(Err(e)) if e.raw_os_error() == Some(Errno::NOBUFS.raw_os_error()) => true,
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => continue,
                Ok(Err(e)) => return Err(e),
            };
            let before = std::mem::replace(&mut self.addresses, current());
            // An address that went may be back by now, and the list the same.
            if removed || self.addresses.is_none() || self.addresses != before {
                return Ok(());
            }
        }
    }
}

/// `None` when they cannot be read, which then counts as a change.
fn current() -> Option<Addresses> {
    let interfaces = if_addrs::get_if_addrs().ok()?;
    Some(
        interfaces
            .into_iter()
            .map(|i| (i.name.clone(), i.ip()))
            .collect(),
    )
}

/// Whether one of the messages in `bytes` is about an address that went.
fn tells_of_a_removal(mut bytes: &[u8]) -> bool {
    while let Some(&[a, b, c, d, e, f]) = bytes.first_chunk() {
        if u16::from_ne_bytes([e, f]) == libc::RTM_DELADDR {
            return true;
        }
        let length = u32::from_ne_bytes([a, b, c, d]) as usize;
        // Each starts at a multiple of four.
        let Some(next) = length.checked_next_multiple_of(4) else {
            return false;
        };
        if length < HEADER || next >= bytes.len() {
            return false;
        }
        bytes = &bytes[next..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u16, body: usize) -> Vec<u8> {
        let length = HEADER + body;
        let mut bytes = (length as u32).to_ne_bytes().to_vec();
        bytes.extend(kind.to_ne_bytes());
        bytes.resize(length.next_multiple_of(4), 0);
        bytes
    }

    #[test]
    fn a_removal_is_found_wherever_it_stands() {
        let (new, gone) = (message(libc::RTM_NEWADDR, 9), message(libc::RTM_DELADDR, 9));
        assert!(tells_of_a_removal(&gone));
        assert!(tells_of_a_removal(&[new.clone(), gone].concat()));
        assert!(!tells_of_a_removal(&[new.clone(), new].concat()));
    }

    #[test]
    fn what_is_no_message_ends_the_search() {
        let gone = message(libc::RTM_DELADDR, 0);
        for length in [0u32, 1, 15, u32::MAX] {
            let mut wrong = message(libc::RTM_NEWADDR, 0);
            wrong[..4].copy_from_slice(&length.to_ne_bytes());
            assert!(!tells_of_a_removal(&[wrong, gone.clone()].concat()));
        }
        assert!(!tells_of_a_removal(&[]));
        assert!(!tells_of_a_removal(&gone[..5]));
    }
}
