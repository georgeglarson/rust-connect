//! The web page, opened signed in
//!
//! Single Responsibility: the page's address for a program that may open it,
//! with a code the page turns into the API key.
//!
//! The address ends up on a command line, which every user of this computer
//! can read. So it never holds the key itself, the code works once and not
//! for long, and only for a browser of the user this daemon runs as.

use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::settings::AppSettings;

/// A browser that is still to be started needs a while.
const VALID: Duration = Duration::from_secs(120);

/// More are not waited for at once.
const MAX_CODES: usize = 32;

pub struct WebPage {
    address: String,
    key: String,
    codes: Mutex<Vec<(String, Instant)>>,
}

impl WebPage {
    /// `None` while there is no page, or no key to sign in with.
    pub fn new(settings: &AppSettings) -> Option<Self> {
        let key = settings.api_keys.first()?.clone();
        let url = settings.local_url()?;
        (settings.api_enabled && settings.ui_enabled).then(|| Self {
            address: format!("{url}/ui/"),
            key,
            codes: Mutex::default(),
        })
    }

    /// The page's address, at `place` in it (`notification=...`) if that is
    /// not empty.
    pub fn address(&self, place: &str) -> String {
        let code = hex::encode(rand::random::<[u8; 16]>());
        let mut codes = self.codes.lock().unwrap_or_else(|e| e.into_inner());
        codes.retain(|(_, made)| made.elapsed() < VALID);
        if codes.len() >= MAX_CODES {
            codes.remove(0);
        }
        codes.push((code.clone(), Instant::now()));
        let and = if place.is_empty() { "" } else { "&" };
        format!("{}#{place}{and}signin={code}", self.address)
    }

    /// The API key for a code, which is used up by it.
    pub fn sign_in(&self, code: &str, from: SocketAddr) -> Option<&str> {
        let mut codes = self.codes.lock().unwrap_or_else(|e| e.into_inner());
        codes.retain(|(_, made)| made.elapsed() < VALID);
        let at = codes.iter().position(|(known, _)| known == code)?;
        if !is_own_user(from) {
            tracing::warn!(
                event = "web_page_sign_in_refused",
                "A sign-in code was used by another user or computer"
            );
            return None;
        }
        codes.remove(at);
        Some(&self.key)
    }
}

/// Whether the other end of a connection to us belongs to a program of the
/// user this daemon runs as.
fn is_own_user(peer: SocketAddr) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(own) = std::fs::metadata("/proc/self").map(|me| me.uid()) else {
        return false;
    };
    let tables = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|table| std::fs::read_to_string(table).ok());
    let users: Vec<u32> = tables.flat_map(|table| users_of(&table, peer)).collect();
    !users.is_empty() && users.iter().all(|user| *user == own)
}

/// Who has the connections that come from `peer`, by the kernel's table.
/// There can be several, to different places, and which one is ours is not
/// asked: one of another user is one too many, also if it is half closed.
fn users_of(table: &str, peer: SocketAddr) -> Vec<u32> {
    // Nobody reads from it any more, and it is nobody's.
    const TIME_WAIT: &str = "06";
    let peer = (peer.ip().to_canonical(), peer.port());
    let user = |line: &str| {
        let mut fields = line.split_whitespace().skip(1);
        let local = fields.next()?;
        let state = fields.nth(1)?;
        let user = fields.nth(3)?;
        let is_it = state != TIME_WAIT && address_of(local)? == peer;
        is_it.then(|| user.parse().ok())?
    };
    table.lines().skip(1).filter_map(user).collect()
}

/// `0100007F:1F90`: each 32 bits of the address in this computer's order.
fn address_of(field: &str) -> Option<(IpAddr, u16)> {
    let (ip, port) = field.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let mut bytes = Vec::with_capacity(16);
    for word in ip.as_bytes().chunks(8) {
        let word = u32::from_str_radix(std::str::from_utf8(word).ok()?, 16).ok()?;
        bytes.extend(word.to_ne_bytes());
    }
    let ip = match <[u8; 4]>::try_from(bytes.as_slice()) {
        Ok(v4) => IpAddr::from(v4),
        Err(_) => IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?).to_canonical(),
    };
    Some((ip, port))
}

#[cfg(test)]
pub(crate) fn for_tests() -> std::sync::Arc<WebPage> {
    let settings = AppSettings {
        api_keys: vec!["the key".to_string(), "another".to_string()],
        ..Default::default()
    };
    std::sync::Arc::new(WebPage::new(&settings).expect("a page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(address: &str) -> &str {
        address.rsplit_once("signin=").expect("a code").1
    }

    /// An open connection of ours, and where it comes from.
    fn connected(address: &str) -> ([std::net::TcpStream; 2], SocketAddr) {
        let listener = std::net::TcpListener::bind(address).expect("listens");
        let there = listener.local_addr().expect("an address");
        let ours = std::net::TcpStream::connect(there).expect("connects");
        let (theirs, peer) = listener.accept().expect("accepts");
        ([ours, theirs], peer)
    }

    #[test]
    fn a_code_signs_in_once() {
        let page = for_tests();
        let (_open, peer) = connected("127.0.0.1:0");
        let first = page.address("");
        let second = page.address("notification=a/b");
        assert!(first.starts_with("http://127.0.0.1:9090/ui/#signin="));
        assert!(second.contains("/ui/#notification=a/b&signin="));
        assert_eq!(page.sign_in("", peer), None);
        assert_eq!(page.sign_in(code(&first), peer), Some("the key"));
        assert_eq!(page.sign_in(code(&first), peer), None, "used up");
        assert_eq!(page.sign_in(code(&second), peer), Some("the key"));
    }

    #[test]
    fn a_code_is_no_use_late_or_from_elsewhere() {
        let page = for_tests();
        let (open, peer) = connected("[::1]:0");
        let address = page.address("");
        let elsewhere = "192.0.2.1:40000".parse().expect("an address");
        assert_eq!(page.sign_in(code(&address), elsewhere), None);
        assert_eq!(page.sign_in(code(&address), peer), Some("the key"));
        let late = page.address("");
        let before = Instant::now().checked_sub(VALID).expect("up that long");
        page.codes.lock().expect("lock")[0].1 = before;
        assert_eq!(page.sign_in(code(&late), peer), None);
        for _ in 0..100 {
            page.address("");
        }
        assert_eq!(page.codes.lock().expect("lock").len(), MAX_CODES);
        drop(open);
    }

    #[test]
    fn there_is_no_address_without_a_page() {
        let settings = AppSettings {
            api_keys: vec!["the key".to_string()],
            ui_enabled: false,
            ..Default::default()
        };
        assert!(WebPage::new(&settings).is_none());
        // Nor for one this computer does not serve: 192.0.2.0/24 is for
        // documentation (RFC 5737).
        let settings = AppSettings {
            api_keys: vec!["the key".to_string()],
            api_bind: "192.0.2.1".to_string(),
            ..Default::default()
        };
        assert!(WebPage::new(&settings).is_none());
    }

    #[test]
    #[cfg(target_endian = "little")]
    fn the_kernels_table_names_the_user() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
            0: 0100007F:2382 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1\n\
            1: 0100007F:A000 0100007F:2382 06 00000000:00000000 00:00000000 00000000     7        0 1 1\n\
            2: 0100007F:A000 0100007F:2382 01 00000000:00000000 00:00000000 00000000  1001        0 1 1\n\
            3: 0000000000000000FFFF00000100007F:A001 0000000000000000FFFF00000100007F:2382 01 00000000:00000000 00:00000000 00000000  1002        0 1 1\n\
            4: 0100007F:A001 0100007F:0050 04 00000000:00000000 00:00000000 00000000  1003        0 1 1\n";
        let users = |port| users_of(table, SocketAddr::from(([127, 0, 0, 1], port)));
        assert_eq!(users(0xA000), [1001], "not a connection that is over");
        assert_eq!(users(0xA001), [1002, 1003], "to two places");
        assert_eq!(users(0xA002), [0; 0]);
        let mapped = "[::ffff:127.0.0.1]:40960".parse().expect("an address");
        assert_eq!(users_of(table, mapped), [1001]);
    }
}
