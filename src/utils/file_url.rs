//! `file://` URLs
//!
//! Single Responsibility: paths as URLs, as desktops pass them, and back.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// The URL of an absolute path.
pub(crate) fn of(path: &Path) -> String {
    let parts = path.as_os_str().as_bytes().split(|byte| *byte == b'/');
    let parts: Vec<String> = parts.map(encode).collect();
    format!("file://{}", parts.join("/"))
}

/// A part of any URL.
pub(crate) fn encode(part: &[u8]) -> String {
    let mut url = String::with_capacity(part.len());
    for &byte in part {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                url.push(char::from(byte));
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// The path a URL stands for, or `None` when it is not that of a file here.
/// A `%` that encodes nothing is one.
pub(crate) fn path(url: &[u8]) -> Option<PathBuf> {
    let rest = url.strip_prefix(b"file://")?;
    let rest = rest.strip_prefix(b"localhost").unwrap_or(rest);
    if !rest.starts_with(b"/") {
        return None;
    }
    let hex = |at: usize| {
        let digits = rest.get(at + 1..at + 3)?;
        let digit = |d: u8| char::from(d).to_digit(16);
        u8::try_from(digit(digits[0])? * 16 + digit(digits[1])?).ok()
    };
    let mut path = Vec::with_capacity(rest.len());
    let mut at = 0;
    while at < rest.len() {
        match hex(at).filter(|_| rest[at] == b'%') {
            Some(byte) => {
                path.push(byte);
                at += 3;
            }
            None => {
                path.push(rest[at]);
                at += 1;
            }
        }
    }
    Some(OsString::from_vec(path).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_a_url_and_back() {
        let file = Path::new("/home/a b/100% ü#1.txt");
        let url = of(file);
        assert_eq!(url, "file:///home/a%20b/100%25%20%C3%BC%231.txt");
        assert_eq!(path(url.as_bytes()).as_deref(), Some(file));
    }

    #[test]
    fn other_urls_have_no_path() {
        for (url, expected) in [
            ("file://localhost/tmp/x", Some("/tmp/x")),
            ("file:///tmp/100%", Some("/tmp/100%")),
            ("file:///tmp/%+1", Some("/tmp/%+1")),
            ("file://elsewhere/tmp/x", None),
            ("https://kde.org/x", None),
            ("/tmp/x", None),
        ] {
            assert_eq!(path(url.as_bytes()).as_deref(), expected.map(Path::new));
        }
    }
}
