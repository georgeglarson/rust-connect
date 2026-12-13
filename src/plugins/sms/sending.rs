//! Sending a message
//!
//! Single Responsibility: the packet that has the phone send a text, with
//! or without files, to one or several people.

use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use super::SmsAddress;
use crate::protocol::types::Packet;
use crate::utils::errors::{Error, Result};

/// Android reads no packet above 32 MB, and a file grows by a third in it.
pub(crate) const MAX_FILES_BYTES: usize = 20 * 1024 * 1024;

/// A file to go with a message.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SmsFile {
    pub file_name: String,
    /// What it is, for example `image/jpeg`.
    pub mime_type: String,
    /// The content, base64 encoded.
    pub base64_encoded_file: String,
}

/// What to send.
#[derive(Debug, Default)]
pub(crate) struct Outgoing {
    pub(crate) addresses: Vec<String>,
    pub(crate) text: String,
    pub(crate) files: Vec<SmsFile>,
    /// The SIM to use, as the phone numbers them. None: the phone's choice.
    pub(crate) sim: Option<i32>,
}

impl Outgoing {
    /// `kdeconnect.sms.request`, version 2 (kdeconnect-kde smsplugin.cpp
    /// `sendSms`, read by kdeconnect-android SMSPlugin.kt).
    pub(crate) fn packet(&self) -> Result<Packet> {
        let bad = |why: &str| Err(Error::InvalidRequest(why.to_string()));
        let addresses: Vec<_> = self.addresses.iter().map(|a| a.trim()).collect();
        if addresses.is_empty() || addresses.contains(&"") {
            return bad("A message needs somebody to go to");
        }
        if self.text.is_empty() && self.files.is_empty() {
            return bad("A message needs a text or a file");
        }
        let mut bytes = self.text.len();
        for file in &self.files {
            let decoded =
                base64::engine::general_purpose::STANDARD.decode(&file.base64_encoded_file);
            match decoded {
                Ok(content) if !content.is_empty() => bytes += content.len(),
                Ok(_) => return bad("An attached file is empty"),
                Err(_) => return bad("An attached file is not base64 encoded"),
            }
        }
        if bytes > MAX_FILES_BYTES {
            return bad("The message and its files are larger than 20 MB together");
        }
        let addresses: Vec<_> = addresses.iter().map(|a| json!({ "address": a })).collect();
        let mut body = json!({ "version": 2, "addresses": addresses });
        // Android reads a missing text as an empty one.
        if !self.text.is_empty() {
            body["messageBody"] = self.text.as_str().into();
        }
        if let Some(sim) = self.sim {
            body["subID"] = sim.into();
        }
        if !self.files.is_empty() {
            let files = self.files.iter().map(|file| {
                json!({
                    "fileName": file.file_name,
                    "mimeType": file.mime_type,
                    "base64EncodedFile": file.base64_encoded_file,
                })
            });
            body["attachments"] = files.collect();
        }
        Ok(Packet::new("kdeconnect.sms.request".to_string(), body))
    }
}

impl super::SmsPlugin {
    /// Who a reply in the conversation goes to, and over which SIM.
    pub(crate) fn reply_to(
        &self,
        device_id: &str,
        thread_id: i64,
    ) -> Result<(Vec<String>, Option<i32>)> {
        let messages = self.get_thread(device_id, thread_id);
        // In a group the newest message names everybody: an incoming one
        // its sender and the others, an outgoing one all it went to. The
        // phone leaves out its own number.
        let named = |addresses: &[SmsAddress]| -> Vec<String> {
            let addresses = addresses.iter().filter_map(|a| a.address.clone());
            addresses.filter(|a| !a.trim().is_empty()).collect()
        };
        let mut addresses = messages.iter().rev().map(|m| named(&m.addresses));
        let addresses = addresses.find(|addresses| !addresses.is_empty());
        let unknown = || Error::not_found("conversation", Some(thread_id.to_string()));
        Ok((addresses.ok_or_else(unknown)?, super::sim_of(&messages)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn to(addresses: &[&str]) -> Outgoing {
        Outgoing {
            addresses: addresses.iter().map(|a| (*a).to_string()).collect(),
            ..Outgoing::default()
        }
    }

    fn file(content: &str) -> SmsFile {
        SmsFile {
            file_name: "a.jpg".to_string(),
            mime_type: "image/jpeg".to_string(),
            base64_encoded_file: content.to_string(),
        }
    }

    #[test]
    fn the_packet_is_what_android_reads() {
        let mut message = to(&[" +1555 "]);
        message.text = "Hi".to_string();
        let body = json!({
            "version": 2, "addresses": [{ "address": "+1555" }], "messageBody": "Hi",
        });
        let packet = message.packet().unwrap();
        assert_eq!(packet.packet_type, "kdeconnect.sms.request");
        assert_eq!(packet.body, body);

        let mut message = to(&["+1555", "+1556"]);
        message.sim = Some(2);
        message.files.push(file("aGk="));
        let body = json!({
            "version": 2,
            "addresses": [{ "address": "+1555" }, { "address": "+1556" }],
            "subID": 2,
            "attachments": [
                { "fileName": "a.jpg", "mimeType": "image/jpeg", "base64EncodedFile": "aGk=" }
            ],
        });
        assert_eq!(message.packet().unwrap().body, body);
    }

    #[test]
    fn what_the_phone_could_not_send_is_refused() {
        for (addresses, text, content, why) in [
            (&[][..], "Hi", None, "somebody"),
            (&["+1", " "], "Hi", None, "somebody"),
            (&["+1"], "", None, "a text or a file"),
            (&["+1"], "", Some("*"), "not base64"),
            (&["+1"], "", Some(""), "empty"),
        ] {
            let mut message = to(addresses);
            message.text = text.to_string();
            message.files.extend(content.map(file));
            let error = message.packet().unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
        }
        let mut message = to(&["+1"]);
        let half = "A".repeat(MAX_FILES_BYTES / 2 / 3 * 4 + 4);
        message.files = vec![file(&half)];
        message.packet().unwrap();
        message.files.push(file(&half));
        assert!(message.packet().unwrap_err().to_string().contains("20 MB"));
        message.files.pop();
        message.text = "a".repeat(MAX_FILES_BYTES / 2);
        assert!(message.packet().unwrap_err().to_string().contains("20 MB"));
    }
}
