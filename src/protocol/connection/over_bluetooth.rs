//! Links over Bluetooth
//!
//! Single Responsibility: introduce this computer and the device to each
//! other on a Bluetooth connection, and make a link of it. Bluetooth has
//! encrypted it, so there is no TLS: each side says what its certificate is
//! (bluetoothlinkproviderimpl.cpp, BluetoothLinkProvider.kt).

use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tracing::info;

use super::{
    halves, read_line_bounded, Connection, ConnectionInfo, ConnectionManager, Duplex, SendState,
    MAX_PACKET_SIZE,
};
use crate::device::types::DeviceId;
use crate::protocol::bluetooth::Channels;
use crate::protocol::crypto::{extract_cn_from_der, pem_to_der, validate_device_id};
use crate::protocol::packet::PacketSerializer;
use crate::protocol::types::{Identity, Packet};
use crate::utils::errors::{Error, Result};

const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const END: &str = "-----END CERTIFICATE-----";

/// How long the called side may take to introduce itself before the calling
/// one does. Two that call each other at once each take themselves for the
/// calling one, and would wait for good.
const BOTH_WAIT: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 5000 });

/// The side that was called introduces itself first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Calling,
    Called,
}

impl ConnectionManager {
    /// Like [`Self::accept_incoming_if`] and [`Self::connect_to_device`],
    /// with a device that `admits` lets in. One that has a link already
    /// keeps that one. Asked about nobody, `admits` says whether a device we
    /// called may learn who we are before it has said who it is.
    pub(crate) async fn greet_over_bluetooth<A: std::future::Future<Output = bool>>(
        &self,
        socket: impl Duplex + 'static,
        side: Side,
        admits: impl Fn(Option<Identity>) -> A,
    ) -> Result<(DeviceId, Identity, u64)> {
        let own = self.introduction()?;
        let (channels, packets) = Channels::over(socket);
        let (read_half, mut write_half) = halves(packets);
        let mut reader = BufReader::new(read_half);
        let mut is_introduced = side == Side::Called;
        if is_introduced {
            write_half.write_all(&own).await?;
            write_half.flush().await?;
        }

        let mut line = Vec::new();
        let heard = {
            let hearing = read_line_bounded(&mut reader, &mut line, MAX_PACKET_SIZE);
            tokio::pin!(hearing);
            tokio::select! {
                heard = &mut hearing => heard,
                () = tokio::time::sleep(BOTH_WAIT), if side == Side::Calling => {
                    if admits(None).await {
                        write_half.write_all(&own).await?;
                        write_half.flush().await?;
                        is_introduced = true;
                    }
                    hearing.await
                }
            }
        };
        if heard? == 0 {
            return Err(Error::ConnectionError("It said nothing".to_string()));
        }
        let packet = PacketSerializer::deserialize(&line)?;
        let certificate = certificate_in(&packet)?;
        let identity = Identity::from_packet(packet)?;
        let device_id = identity.device_id.clone();
        validate_device_id(&device_id)?;
        if self
            .get_identity()
            .is_some_and(|own| own.device_id == device_id)
        {
            return Err(Error::ConnectionError("It says it is us".to_string()));
        }
        if extract_cn_from_der(&certificate)? != device_id {
            return Err(Error::CertificateError(format!(
                "The certificate is not that of {device_id}"
            )));
        }
        self.cert_manager
            .verify_peer_certificate(&device_id, &certificate)?;
        if !admits(Some(identity.clone())).await {
            return Err(Error::ConnectionError(format!(
                "Not letting {device_id} in"
            )));
        }

        if !is_introduced {
            write_half.write_all(&own).await?;
            write_half.flush().await?;
        }

        let generation = {
            let mut connections = self.connections.write().await;
            if connections.contains_key(&device_id) {
                return Err(Error::ConnectionError(format!(
                    "{device_id} has a link already"
                )));
            }
            let generation = {
                let mut generations = self.generations.write().await;
                let last = generations.entry(device_id.clone()).or_default();
                *last += 1;
                *last
            };
            let connection = Connection {
                read_stream: Mutex::new(reader),
                packets_begun: AtomicU64::new(0),
                write_stream: Mutex::new(write_half),
                info: Mutex::new(ConnectionInfo::new(device_id.clone(), generation)),
                generation,
                peer_cert: Some(certificate),
                peer_addr: None,
                local_addr: None,
                channels: Some(channels),
                pinned: AtomicU64::new(0),
                greeted: AtomicBool::new(true),
                sending: SendState::default(),
                network: self.network.subscribe(),
            };
            self.record_peer_capabilities(
                &device_id,
                &identity.incoming_capabilities,
                &identity.outgoing_capabilities,
            )
            .await;
            // Last, and nothing to wait for after it: given up half way,
            // this would leave a link that nobody reads from.
            connections.insert(device_id.clone(), Arc::new(connection));
            generation
        };
        info!(device_id = %device_id, ?side, event = "bluetooth_link_made", "Connected over Bluetooth");
        Ok((device_id, identity, generation))
    }

    /// Who we are, with our certificate.
    fn introduction(&self) -> Result<Vec<u8>> {
        let own = self
            .get_identity()
            .ok_or_else(|| Error::Internal("no identity yet".to_string()))?;
        self.cert_manager
            .ensure_own_certificate(&own.device_id, "rust-connect")?;
        let (certificate, _) = self.cert_manager.load_own_certificate()?;
        let mut packet = own.to_tcp_packet()?;
        packet.body["certificate"] = String::from_utf8_lossy(&certificate).into();
        PacketSerializer::serialize(&packet)
    }
}

/// Some leave out the lines around it.
fn certificate_in(packet: &Packet) -> Result<Vec<u8>> {
    let text = packet.body["certificate"].as_str().unwrap_or_default();
    let content = text.trim().trim_start_matches(BEGIN).trim_end_matches(END);
    let pem = format!("{BEGIN}\n{}\n{END}\n", content.trim());
    pem_to_der(pem.as_bytes())
}

#[cfg(test)]
#[path = "over_bluetooth_tests.rs"]
mod tests;
