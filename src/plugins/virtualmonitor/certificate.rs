//! The certificate of the monitors made here
//!
//! Single Responsibility: keep one for KRDP, which needs it and makes none
//! of its own. It stays the same, as who looks at the monitor can have it
//! remembered.

use std::io::{Error, Result};
use std::path::{Path, PathBuf};

use crate::utils::kept_files::write_private;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Certificate {
    pub(super) file: PathBuf,
    pub(super) key: PathBuf,
}

/// The one in this folder, made the first time.
pub(super) async fn of(folder: PathBuf) -> Result<Certificate> {
    let made = tokio::task::spawn_blocking(move || kept_in(&folder)).await;
    made.map_err(Error::other)?
}

fn kept_in(folder: &Path) -> Result<Certificate> {
    let kept = Certificate {
        file: folder.join("certificate.pem"),
        key: folder.join("key.pem"),
    };
    if !kept.file.is_file() || !kept.key.is_file() {
        let (certificate, key) = new().map_err(Error::other)?;
        write_private(&kept.key, key.as_bytes())?;
        write_private(&kept.file, certificate.as_bytes())?;
    }
    Ok(kept)
}

fn new() -> std::result::Result<(String, String), rcgen::Error> {
    // Every RDP program can deal with this kind.
    let key = rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)?;
    let mut about = rcgen::CertificateParams::default();
    about.distinguished_name = rcgen::DistinguishedName::new();
    about
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Rust Connect");
    Ok((about.self_signed(&key)?.pem(), key.serialize_pem()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[tokio::test]
    async fn there_is_one_and_it_stays_the_same() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().join("monitor");
        let made = of(folder.clone()).await.unwrap();
        let read = || [&made.file, &made.key].map(|f| std::fs::read_to_string(f).unwrap());
        let first = read();
        assert!(first[0].starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(first[1].starts_with("-----BEGIN PRIVATE KEY-----"));
        let mode = std::fs::metadata(&made.key).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(of(folder.clone()).await.unwrap(), made);
        assert_eq!(read(), first);
        // One without its key is of no use.
        std::fs::remove_file(&made.key).unwrap();
        of(folder).await.unwrap();
        assert_ne!(read(), first);
    }
}
