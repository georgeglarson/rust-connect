//! TLS for the web
//!
//! Single Responsibility: say whom to trust when this program asks a web
//! server something. Devices are another matter: `protocol::connection::tls`.

use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};

/// Trusts whom the system trusts: its list is kept up to date also where this
/// program is not.
pub(crate) fn tls() -> TlsConfig {
    let trusted = rustls_native_certs::load_native_certs().certs;
    let trusted = trusted
        .iter()
        .map(|certificate| Certificate::from_der(certificate).to_owned());
    TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(crate::protocol::connection::tls::crypto_provider())
        .root_certs(RootCerts::from(trusted.collect::<Vec<_>>()))
        .build()
}
