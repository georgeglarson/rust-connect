//! Calls on this computer's own modem, as a device hears of them
//!
//! Single Responsibility: the packets about such a call, and a device asking
//! for quiet. Upstream's name, plugins/mmtelephony. Noticing the calls is
//! `services::own_calls`.
//!
//! Only other computers show these: KDE Connect's phone application takes no
//! `kdeconnect.telephony`.

use serde_json::json;
use tokio::sync::Notify;

use super::plugin::Plugin;
use super::telephony::MUTE_REQUEST_PACKET_TYPE;
use crate::protocol::types::Packet;
use crate::utils::errors::Result;

pub const PLUGIN_NAME: &str = "mmtelephony";
pub const CALL: &str = "kdeconnect.telephony";

#[derive(Default)]
pub struct MmTelephonyPlugin {
    quiet: Notify,
    /// Held by what notices the calls, for as long as it does.
    pub(crate) watched: tokio::sync::Mutex<()>,
}

impl MmTelephonyPlugin {
    /// mmtelephonyplugin.cpp:100-124. ModemManager knows no names.
    pub(crate) fn packet(event: &str, number: &str, is_over: bool) -> Packet {
        let mut body = json!({ "event": event, "phoneNumber": number, "contactName": number });
        if is_over {
            body["isCancel"] = true.into();
        }
        Packet::new(CALL.to_string(), body)
    }

    /// Once a device asks this computer to ring silently.
    pub(crate) async fn quiet_wanted(&self) {
        self.quiet.notified().await;
    }
}

#[async_trait::async_trait]
impl Plugin for MmTelephonyPlugin {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        vec![MUTE_REQUEST_PACKET_TYPE.to_string()]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        vec![CALL.to_string()]
    }

    /// Upstream left this to do. There is only one thing to ask for.
    async fn handle_packet(&self, _: &str, _: Packet) -> Result<Option<Vec<Packet>>> {
        self.quiet.notify_one();
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn upstream(name: &str) -> serde_json::Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/mmtelephony")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// What this says of a call on this computer's own modem is the packet
    /// upstream sends, for one that rings and for one that is over.
    #[test]
    fn the_calls_it_tells_of_are_the_upstream_ones() {
        for (is_over, name) in [(false, "ringing.json"), (true, "over.json")] {
            let wire = upstream(name);
            let packet = MmTelephonyPlugin::packet("ringing", "+15550100", is_over);
            assert_eq!(packet.packet_type, wire["type"], "{name}");
            assert_eq!(packet.body, wire["body"], "{name}");
        }
    }
}
