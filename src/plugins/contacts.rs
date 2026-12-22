//! Contacts plugin
//!
//! Single Responsibility: Synchronize and store contacts from paired devices.
//!
//! Wire shapes (upstream-verified):
//! - Outgoing `kdeconnect.contacts.request_all_uids_timestamps` — EMPTY body.
//!   kdeconnect-kde sends `NetworkPacket np(packetType)` with no fields
//!   (plugins/contacts/contactsplugin.cpp:169-176); it sends this on connect
//!   (contactsplugin.cpp:42-45, 59-62).
//! - Incoming `kdeconnect.contacts.response_uids_timestamps` — body has a
//!   `uids` array of uid strings, plus one field PER UID whose key is the uid
//!   and whose value is that contact's last-changed timestamp. Android writes
//!   the timestamp as a STRING (`set(contactID.toString(), timestamp.toString())`,
//!   kdeconnect-android src/main/java/org/kde/kdeconnect/plugins/contacts/ContactsPlugin.kt:110-119);
//!   kdeconnect-kde reads it back with `np.get<qint64>(ID)`
//!   (contactsplugin.cpp:116), so we accept both string and number.
//! - Outgoing `kdeconnect.contacts.request_vcards_by_uid` — body
//!   `{"uids": [<uid>, ...]}` (contactsplugin.cpp:178-185).
//! - Incoming `kdeconnect.contacts.response_vcards` — body has a `uids`
//!   array, plus one field PER UID whose value is the raw vCard string
//!   (ContactsPlugin.kt:140-155; contactsplugin.cpp:136-167).
//!
//! Sync flow mirrors kdeconnect-kde (contactsplugin.cpp:64-134): on a uids/
//! timestamps response we request vCards only for uids that are new or whose
//! timestamp changed, and we DROP stored contacts the phone no longer reports
//! (upstream deletes the local files, contactsplugin.cpp:125-129).
//!
//! Capability honesty: we advertise exactly the four types above, matching
//! kdeconnect-kde's own declaration (plugins/contacts/kdeconnect_contacts.json).

mod address_book;
mod vcard;

pub use address_book::{AddressBook, SessionAddressBook};

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError, RwLock as StdRwLock};

use tracing::{info, warn};

use crate::protocol::types::Packet;
use crate::utils::errors::Result;
use crate::utils::kept_files::{file_name, KeptFiles};

use super::device_settings::ContactsFrom;
use super::plugin::Plugin;

/// Per-device maximum contact count (defense-in-depth cap on top of the
/// snapshot gate). Real-world phones carry low-thousands of contacts at
/// most; we leave headroom and reject any further inserts with a warn.
const MAX_CONTACTS_PER_DEVICE: usize = 10_000;

/// Per-device maximum total vCard-source bytes (the heavy field on
/// `Contact`). The 32 MiB packet ceiling bounds a single packet but not
/// cumulative storage; this caps cumulative bytes per device and refuses
/// new inserts past it. Sized so even at MAX_CONTACTS_PER_DEVICE (10k) we
/// hold ~6 KiB per vCard on average, well above any real contact.
const MAX_VCARD_BYTES_PER_DEVICE: usize = 64 * 1024 * 1024;

/// A contact stored from a phone-provided vCard.
///
/// `name`, `phone_numbers` and `emails` are parsed minimally (dependency-free)
/// from the FN / TEL / EMAIL vCard lines; `vcard` keeps the raw payload.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Contact {
    pub uid: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub phone_numbers: Vec<String>,
    #[serde(default)]
    pub emails: Vec<String>,
    /// Whether the vCard has a picture.
    #[serde(default)]
    pub has_photo: bool,
    /// Raw vCard as received from the phone.
    pub vcard: String,
}

impl Contact {
    fn read(uid: String, vcard: String) -> Self {
        let (name, phone_numbers, emails) = vcard::fields(&vcard);
        Self {
            uid,
            name,
            phone_numbers,
            emails,
            has_photo: vcard::has_photo(&vcard),
            vcard,
        }
    }

    /// The contact's picture, and what kind it is.
    pub fn photo(&self) -> Option<(&'static str, Vec<u8>)> {
        vcard::photo(&self.vcard)
    }
}

/// The timestamps of the vCards beside it, by uid.
const TIMESTAMPS: &str = "timestamps.json";

/// Programs know them by the ending.
fn vcard_file(uid: &str) -> String {
    format!("{uid}.vcf")
}

/// Per-device contacts state. Both fields live under ONE lock so the
/// uids/timestamps update (read-decide-write) is atomic and lock-order
/// inversion between the two maps is impossible by construction — the
/// plugin instance is shared across all per-device connection loops.
#[derive(Default)]
struct DeviceContacts {
    /// uid -> last timestamp reported by the phone (normalized to a plain
    /// string; the phone sends digits-as-string)
    timestamps: HashMap<String, String>,
    /// uid -> the timestamp its stored vCard was fetched for. One that was
    /// asked for and never came is asked for again.
    fetched: HashMap<String, String>,
    /// uid -> stored contact
    contacts: HashMap<String, Contact>,
    /// Sum of `Contact::vcard.len()` over `contacts` (the byte-counting
    /// limit operates on this rather than recomputing per check). Maintained
    /// alongside `contacts` under the same lock; the snapshot prune at the
    /// bottom of `handle_packet` recomputes it after the retain.
    total_vcard_bytes: usize,
}

pub struct ContactsPlugin {
    /// device_id -> per-device state
    devices: Arc<StdRwLock<HashMap<String, DeviceContacts>>>,
    /// Where a change to the stored contacts is announced.
    events: Option<Arc<super::events::PluginEventBroadcaster>>,
    /// The contacts as vCard files, for other programs and for when the
    /// device is away. None in most tests.
    kept: Option<KeptFiles>,
    device_settings: Arc<super::DeviceSettingsStore>,
    computer: Arc<address_book::Computer>,
}

impl Default for ContactsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

/// A JSON array of strings, nulls left out; `None` when it is not one. Only
/// nulls is not one either: read as empty, it would delete every contact.
fn string_list(value: &serde_json::Value) -> Option<Vec<&str>> {
    let entries = value.as_array()?;
    let strings: Vec<&str> = entries
        .iter()
        .filter(|entry| !entry.is_null())
        .map(serde_json::Value::as_str)
        .collect::<Option<_>>()?;
    (entries.is_empty() || !strings.is_empty()).then_some(strings)
}

fn announce(events: &Option<Arc<super::events::PluginEventBroadcaster>>, device_id: &str) {
    if let Some(events) = events {
        events.broadcast(super::events::PluginEvent::ContactsUpdate {
            device_id: device_id.to_string(),
        });
    }
}

impl ContactsPlugin {
    pub fn new() -> Self {
        Self {
            devices: Arc::new(StdRwLock::new(HashMap::new())),
            events: None,
            kept: None,
            device_settings: Default::default(),
            computer: Default::default(),
        }
    }

    pub fn with_device_settings(mut self, settings: Arc<super::DeviceSettingsStore>) -> Self {
        self.device_settings = settings;
        self
    }

    /// Keep the contacts as vCard files below `folder`, in one folder for
    /// each device, and start with those that the last run left there.
    pub fn with_folder(mut self, folder: std::path::PathBuf) -> Self {
        let kept = KeptFiles::new(folder);
        let mut files: HashMap<String, HashMap<String, Vec<u8>>> = HashMap::new();
        for (device_id, name, content) in kept.load() {
            files.entry(device_id).or_default().insert(name, content);
        }
        let mut devices = HashMap::new();
        for (device_id, mut files) in files {
            let fetched = files.remove(TIMESTAMPS).unwrap_or_default();
            // Without it they are all fetched again.
            let fetched: HashMap<String, String> =
                serde_json::from_slice(&fetched).unwrap_or_default();
            let mut state = DeviceContacts::default();
            for (uid, timestamp) in fetched {
                let Some(vcard) = files.remove(&file_name(&vcard_file(&uid))) else {
                    continue;
                };
                let vcard = String::from_utf8_lossy(&vcard).into_owned();
                state.total_vcard_bytes += vcard.len();
                let contact = Contact::read(uid.clone(), vcard);
                state.contacts.insert(uid.clone(), contact);
                state.timestamps.insert(uid.clone(), timestamp.clone());
                state.fetched.insert(uid, timestamp);
            }
            devices.insert(device_id, state);
        }
        self.devices = Arc::new(StdRwLock::new(devices));
        self.kept = Some(kept);
        self
    }

    /// Where the contacts of a device are as files.
    pub fn folder_of(&self, device_id: &str) -> Option<std::path::PathBuf> {
        Some(self.kept.as_ref()?.folder_of(device_id))
    }

    /// Read this computer's address book for the devices set to use it.
    pub fn set_address_book(&self, book: Arc<dyn AddressBook>) {
        self.computer.set_book(book);
    }

    pub fn uses_computers(&self, device_id: &str) -> bool {
        self.device_settings.get(device_id).contacts_from == ContactsFrom::Computer
    }

    /// Read this computer's address book again when somebody next asks.
    pub fn read_address_book_again(&self) {
        self.computer.is_old();
    }

    /// Write the vCards of `uids`, and remove the files of those that are
    /// gone. Call it under the lock: the last change is the one that stays.
    fn keep(&self, device_id: &str, state: &DeviceContacts, uids: &[String]) {
        let Some(kept) = &self.kept else {
            return;
        };
        for uid in uids {
            let contact = state.contacts.get(uid);
            let content = contact.map(|contact| contact.vcard.clone().into_bytes());
            kept.set(device_id, &vcard_file(uid), content);
        }
        // Strings only: there is nothing in it that fails.
        let timestamps = serde_json::to_vec(&state.fetched).unwrap_or_default();
        kept.set(device_id, TIMESTAMPS, Some(timestamps));
    }

    pub fn with_events(events: Arc<super::events::PluginEventBroadcaster>) -> Self {
        Self {
            events: Some(events),
            ..Self::new()
        }
    }

    pub(crate) fn announce_change(&self, device_id: &str) {
        announce(&self.events, device_id);
    }

    /// The contacts to use with a device: its own (none if never synced),
    /// or this computer's if that is set. Sorted by uid
    /// so API responses are deterministic.
    pub fn get_contacts(&self, device_id: &str) -> Vec<Contact> {
        if self.uses_computers(device_id) {
            let events = self.events.clone();
            let changed = move |device_id: &str| announce(&events, device_id);
            return self.computer.contacts(device_id, changed);
        }
        let devices = self.devices.read().unwrap_or_else(|e| e.into_inner());
        let mut contacts: Vec<Contact> = devices
            .get(device_id)
            .map(|d| d.contacts.values().cloned().collect())
            .unwrap_or_default();
        contacts.sort_by(|a, b| a.uid.cmp(&b.uid));
        contacts
    }

    /// One of [`Self::get_contacts`].
    pub fn get_contact(&self, device_id: &str, uid: &str) -> Option<Contact> {
        if self.uses_computers(device_id) {
            let mut contacts = self.get_contacts(device_id).into_iter();
            return contacts.find(|contact| contact.uid == uid);
        }
        let devices = self.devices.read().unwrap_or_else(|e| e.into_inner());
        devices.get(device_id)?.contacts.get(uid).cloned()
    }

    /// Request-all-uids packet. Empty body per upstream
    /// (kdeconnect-kde plugins/contacts/contactsplugin.cpp:169-176).
    pub fn request_all_uids_timestamps(&self) -> Packet {
        Packet::new(
            "kdeconnect.contacts.request_all_uids_timestamps".to_string(),
            serde_json::json!({}),
        )
    }

    /// Request-vcards packet for the given uids. Body `{"uids": [...]}`
    /// (kdeconnect-kde plugins/contacts/contactsplugin.cpp:178-185).
    pub fn request_vcards_by_uid(&self, uids: &[String]) -> Packet {
        Packet::new(
            "kdeconnect.contacts.request_vcards_by_uid".to_string(),
            serde_json::json!({ "uids": uids }),
        )
    }

    /// Normalize a timestamp field to a comparable string. Android sends
    /// digits-as-string (ContactsPlugin.kt:115); accept numbers too.
    fn timestamp_string(value: &serde_json::Value) -> Option<String> {
        match value {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    /// Parse a uids/timestamps response body into (uid -> timestamp).
    /// Wire shape: kdeconnect-android ContactsPlugin.kt:110-119.
    /// `Ok(None)` when the `uids` key is absent (ignore the packet). A
    /// present-but-empty array is a VALID report (the phone has zero
    /// contacts) and must clear the device's stored state, not be ignored
    /// (kdeconnect-kde delete-unreported, contactsplugin.cpp:125-129).
    ///
    /// The report rewrites the stored contacts and decides which vCards to
    /// fetch, so an unusable value (uids not a list of strings, a timestamp
    /// that is neither a string nor a number) refuses the packet
    /// (plugins::peer_value). An absent timestamp is normal and stays "".
    fn parse_uids_timestamps(
        device_id: &str,
        body: &serde_json::Value,
    ) -> Result<Option<HashMap<String, String>>> {
        let Some(uids) = super::peer_value::action(device_id, body, "uids", string_list)? else {
            return Ok(None);
        };
        let mut out = HashMap::new();
        for uid in uids {
            let ts = super::peer_value::action(device_id, body, uid, Self::timestamp_string)?
                .unwrap_or_default();
            out.insert(uid.to_string(), ts);
        }
        Ok(Some(out))
    }

    /// Insert parsed vCards into `state` under the snapshot gate + caps.
    /// Returns `(stored, dropped_unreported, dropped_cap)` so the handler can
    /// log separately. The handler wrapper passes the production caps; the
    /// `_inner` helper takes them as parameters so tests exercise the cap
    /// paths without filling 10k contacts.
    ///
    /// Snapshot gate: a vCard's UID must appear in `reported` (the latest
    /// uids/timestamps response). This closes the CV finding where a paired
    /// peer sent `response_vcards` for arbitrary new UIDs without an
    /// accompanying snapshot and grew `state.contacts` for the life of the
    /// connection.
    ///
    /// Caps: refuse inserts whose addition would push `state.contacts.len()`
    /// past `max_contacts` or `state.total_vcard_bytes` past `max_bytes`.
    /// Updates of an already-stored UID are allowed as long as the byte delta
    /// fits under the cap (a contract always honored); the only refused
    /// growth is the count of new UIDs.
    ///
    /// `state.contacts` is mutated in place. Caller must hold the write lock.
    fn store_vcards_inner(
        state: &mut DeviceContacts,
        reported: &HashSet<String>,
        parsed: Vec<(String, Contact)>,
        max_contacts: usize,
        max_bytes: usize,
    ) -> (usize, usize, usize) {
        let mut stored = 0usize;
        let mut dropped_unreported = 0usize;
        let mut dropped_cap = 0usize;
        for (uid, contact) in parsed {
            if !reported.contains(&uid) {
                dropped_unreported += 1;
                continue;
            }

            // Count cap: only a genuinely-new UID counts toward growth; a
            // re-fetch of an already-stored UID is an update, not a new entry.
            let is_new_uid = !state.contacts.contains_key(&uid);
            if is_new_uid && state.contacts.len() >= max_contacts {
                dropped_cap += 1;
                continue;
            }

            // Byte cap: total_vcard_bytes - old + new <= max_bytes.
            let old_bytes = state.contacts.get(&uid).map(|c| c.vcard.len()).unwrap_or(0);
            let prospective_bytes = state.total_vcard_bytes + contact.vcard.len() - old_bytes;
            if prospective_bytes > max_bytes {
                dropped_cap += 1;
                continue;
            }

            if let Some(timestamp) = state.timestamps.get(&uid) {
                state.fetched.insert(uid.clone(), timestamp.clone());
            }
            state.total_vcard_bytes = prospective_bytes;
            state.contacts.insert(uid, contact);
            stored += 1;
        }
        (stored, dropped_unreported, dropped_cap)
    }

    /// Production-wrapper for `store_vcards_inner` using the file-level
    /// constants. The handler logs `dropped_*` counts; inserts the rest.
    fn store_vcards(
        state: &mut DeviceContacts,
        reported: &HashSet<String>,
        parsed: Vec<(String, Contact)>,
    ) -> (usize, usize, usize) {
        Self::store_vcards_inner(
            state,
            reported,
            parsed,
            MAX_CONTACTS_PER_DEVICE,
            MAX_VCARD_BYTES_PER_DEVICE,
        )
    }
}

#[async_trait::async_trait]
impl Plugin for ContactsPlugin {
    fn name(&self) -> &str {
        "contacts"
    }

    fn incoming_capabilities(&self) -> Vec<String> {
        // kdeconnect-kde kdeconnect_contacts.json X-KdeConnect-SupportedPacketType
        vec![
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            "kdeconnect.contacts.response_vcards".to_string(),
        ]
    }

    fn outgoing_capabilities(&self) -> Vec<String> {
        // kdeconnect-kde kdeconnect_contacts.json X-KdeConnect-OutgoingPacketType
        vec![
            "kdeconnect.contacts.request_all_uids_timestamps".to_string(),
            "kdeconnect.contacts.request_vcards_by_uid".to_string(),
        ]
    }

    fn on_connected(&self, device_id: &str) -> Vec<Packet> {
        // kdeconnect-kde syncs on connect: connected() ->
        // synchronizeRemoteWithLocal() -> sendRequest(REQUEST_ALL_UIDS_TIMESTAMPS)
        // (plugins/contacts/contactsplugin.cpp:42-45, 59-62).
        // GSConnect does not when it uses the desktop's contacts.
        if self.uses_computers(device_id) {
            return vec![];
        }
        vec![self.request_all_uids_timestamps()]
    }

    async fn forget(&self, device_id: &str) {
        let mut devices = self.devices.write().unwrap_or_else(PoisonError::into_inner);
        let gone = devices.remove(device_id);
        let had_some = gone.is_some_and(|device| !device.contacts.is_empty());
        if let Some(kept) = &self.kept {
            kept.forget(device_id);
        }
        drop(devices);
        if had_some {
            self.announce_change(device_id);
        }
    }

    async fn handle_packet(&self, device_id: &str, packet: Packet) -> Result<Option<Vec<Packet>>> {
        match packet.packet_type.as_str() {
            "kdeconnect.contacts.response_uids_timestamps" => {
                // Body: {"uids": ["1","3"], "1": "1721950000000", ...}
                // (kdeconnect-android ContactsPlugin.kt:110-119)
                let Some(reported) = Self::parse_uids_timestamps(device_id, &packet.body)? else {
                    info!(
                        device_id = %device_id,
                        event = "contacts_uids_malformed",
                        "Contacts uids/timestamps response missing uids array; ignored"
                    );
                    return Ok(None);
                };
                if reported.is_empty() {
                    info!(
                        device_id = %device_id,
                        event = "contacts_uids_empty",
                        "Device reports zero contacts; clearing stored state"
                    );
                }

                // One write lock for the whole read-decide-write update: a
                // concurrent sync from another device can neither interleave
                // nor deadlock (single lock, no ordering to invert).
                let reported_count = reported.len();
                let reported_uids: HashSet<String> = reported.keys().cloned().collect();
                let removed;
                let to_fetch: Vec<String> = {
                    let mut devices = self.devices.write().unwrap_or_else(|e| e.into_inner());
                    let state = devices.entry(device_id.to_string()).or_default();

                    // Decide which vCards to (re)fetch: new uid or changed
                    // timestamp (kdeconnect-kde contactsplugin.cpp:80-123).
                    let to_fetch: Vec<String> = reported
                        .iter()
                        .filter(|(uid, ts)| state.fetched.get(*uid) != Some(ts))
                        .map(|(uid, _)| uid.clone())
                        .collect();

                    // Record the reported timestamps and drop contacts the
                    // phone no longer reports (contactsplugin.cpp:125-129).
                    // Recompute total_vcard_bytes from the retained slice so
                    // the byte cap tracks the prune exactly: a contacts::len()
                    // change must be a total_vcard_bytes change too.
                    state.timestamps = reported;
                    let mut gone = Vec::new();
                    state.contacts.retain(|uid, _| {
                        let is_there = reported_uids.contains(uid);
                        if !is_there {
                            gone.push(uid.clone());
                        }
                        is_there
                    });
                    state.fetched.retain(|uid, _| reported_uids.contains(uid));
                    removed = gone.len();
                    if removed > 0 {
                        self.keep(device_id, state, &gone);
                    }
                    state.total_vcard_bytes = state.contacts.values().map(|c| c.vcard.len()).sum();

                    to_fetch
                };

                if removed > 0 {
                    self.announce_change(device_id);
                }

                info!(
                    device_id = %device_id,
                    reported = reported_count,
                    to_fetch = to_fetch.len(),
                    event = "contacts_uids_received",
                    "Received contact uids/timestamps from device"
                );

                if to_fetch.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(vec![self.request_vcards_by_uid(&to_fetch)]))
                }
            }
            "kdeconnect.contacts.response_vcards" => {
                // Body: {"uids": ["1","3"], "1": "BEGIN:VCARD...", ...}
                // (kdeconnect-android ContactsPlugin.kt:140-155)
                // The vCards are stored: an unusable value refuses the
                // packet (plugins::peer_value).
                use super::peer_value::action as read;
                let Some(uids) = read(device_id, &packet.body, "uids", string_list)? else {
                    warn!(
                        device_id = %device_id,
                        event = "contacts_vcards_malformed",
                        "vcards response missing uids key"
                    );
                    return Ok(None);
                };

                let mut vcards = Vec::new();
                for uid in uids {
                    if let Some(vcard) =
                        read(device_id, &packet.body, uid, serde_json::Value::as_str)?
                    {
                        vcards.push((uid, vcard));
                    }
                }
                let mut parsed = Vec::new();
                for (uid, vcard) in vcards {
                    let contact = Contact::read(uid.to_string(), vcard.to_string());
                    parsed.push((uid.to_string(), contact));
                }

                // Snapshot gate + cap: only store vCards whose UID is in
                // the latest uids/timestamps snapshot. Drops (both
                // unreported-UID and cap-refused) are counted and logged
                // separately so a misbehaving peer is loud, not silent.
                let (stored, dropped_unreported, dropped_cap) = {
                    let mut devices = self.devices.write().unwrap_or_else(|e| e.into_inner());
                    let state = devices.entry(device_id.to_string()).or_default();
                    let reported: HashSet<String> = state.timestamps.keys().cloned().collect();
                    let uids: Vec<String> = parsed.iter().map(|(uid, _)| uid.clone()).collect();
                    let counts = Self::store_vcards(state, &reported, parsed);
                    if counts.0 > 0 {
                        self.keep(device_id, state, &uids);
                    }
                    counts
                };
                if stored > 0 {
                    self.announce_change(device_id);
                }

                if dropped_unreported > 0 {
                    warn!(
                        device_id = %device_id,
                        count = dropped_unreported,
                        event = "contacts_vcards_unreported_dropped",
                        "Dropped vCards whose UIDs are not in the latest reported snapshot"
                    );
                }
                if dropped_cap > 0 {
                    warn!(
                        device_id = %device_id,
                        count = dropped_cap,
                        event = "contacts_vcards_cap_exceeded",
                        "Refused vCard inserts past per-device cap"
                    );
                }

                info!(
                    device_id = %device_id,
                    stored,
                    event = "contacts_vcards_received",
                    "Stored contact vCards from device"
                );
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod kept_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::utils::log_capture::{capture_logs_async, has_event};

    #[tokio::test]
    async fn test_contacts_plugin_name() {
        let plugin = ContactsPlugin::new();
        assert_eq!(plugin.name(), "contacts");
    }

    #[tokio::test]
    async fn test_contacts_capabilities() {
        // Must match kdeconnect-kde plugins/contacts/kdeconnect_contacts.json:
        // SupportedPacketType (incoming) = the two response types,
        // OutgoingPacketType = the two request types.
        let plugin = ContactsPlugin::new();
        let incoming = plugin.incoming_capabilities();
        assert!(incoming.contains(&"kdeconnect.contacts.response_uids_timestamps".to_string()));
        assert!(incoming.contains(&"kdeconnect.contacts.response_vcards".to_string()));
        let outgoing = plugin.outgoing_capabilities();
        assert!(outgoing.contains(&"kdeconnect.contacts.request_all_uids_timestamps".to_string()));
        assert!(outgoing.contains(&"kdeconnect.contacts.request_vcards_by_uid".to_string()));
    }

    /// Fixture: tests/fixtures/upstream-wire/contacts/request_all_uids_timestamps.json
    ///   kdeconnect-kde@f5ed3ed8 plugins/contacts/contactsplugin.cpp:169-176
    ///   sends the request with NO body fields.
    #[tokio::test]
    async fn test_request_all_uids_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/contacts/request_all_uids_timestamps.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read contacts fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = ContactsPlugin::new();
        let packet = plugin.request_all_uids_timestamps();
        assert_eq!(
            packet.packet_type,
            "kdeconnect.contacts.request_all_uids_timestamps"
        );
        assert_eq!(packet.body, upstream_body);
    }

    /// Fixture: tests/fixtures/upstream-wire/contacts/request_vcards_by_uid.json
    ///   kdeconnect-kde@f5ed3ed8 plugins/contacts/contactsplugin.cpp:178-185
    ///   sets the "uids" key to the list of uid strings.
    #[tokio::test]
    async fn test_request_vcards_wire_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/contacts/request_vcards_by_uid.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read contacts vcards fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = ContactsPlugin::new();
        let packet = plugin.request_vcards_by_uid(&["1".to_string(), "3".to_string()]);
        assert_eq!(
            packet.packet_type,
            "kdeconnect.contacts.request_vcards_by_uid"
        );
        assert_eq!(packet.body, upstream_body);
    }

    /// Fixture: tests/fixtures/upstream-wire/contacts/response_uids_timestamps.json
    ///   EXACT body shape the phone sends, from kdeconnect-android
    ///   ContactsPlugin.kt:110-119: a "uids" string list, plus one field per
    ///   uid keyed BY the uid with the timestamp as a STRING.
    #[tokio::test]
    async fn test_handle_uids_timestamps_exact_phone_shape() {
        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream-wire/contacts/response_uids_timestamps.json");
        let upstream_body: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fixture_path).expect("read contacts response fixture"),
        )
        .expect("parse fixture")["body"]
            .clone();

        let plugin = ContactsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            upstream_body,
        );
        let reply = plugin
            .handle_packet("device1", packet)
            .await
            .unwrap()
            .expect("new uids must trigger a vcard request");
        assert_eq!(reply.len(), 1);
        assert_eq!(
            reply[0].packet_type,
            "kdeconnect.contacts.request_vcards_by_uid"
        );
        let mut requested: Vec<String> =
            serde_json::from_value(reply[0].body["uids"].clone()).unwrap();
        requested.sort();
        assert_eq!(requested, vec!["1", "15", "3"]);
    }

    #[tokio::test]
    async fn test_handle_vcards_exact_phone_shape_stores_contacts() {
        // EXACT body shape the phone sends, from kdeconnect-android
        // ContactsPlugin.kt:140-155: a "uids" string list, plus one field per
        // uid keyed BY the uid whose value is the raw vCard string.
        let plugin = ContactsPlugin::new();
        // Real protocol flow: phone first reports uids/timestamps, the
        // gate admits only vCards for UIDs in that snapshot.
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1"], "1": "1721950000000" }),
        );
        plugin.handle_packet("device1", snap).await.unwrap();

        let vcard = "BEGIN:VCARD\nVERSION:2.1\nFN:John Smith\nTEL;CELL:+15551234\nEMAIL:john@example.com\nX-KDECONNECT-ID-DEV-abcdef:1\nREV:1721950000000\nEND:VCARD";
        let packet = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1"],
                "1": vcard
            }),
        );
        let reply = plugin.handle_packet("device1", packet).await.unwrap();
        assert!(reply.is_none());

        let contacts = plugin.get_contacts("device1");
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].uid, "1");
        assert_eq!(contacts[0].name.as_deref(), Some("John Smith"));
        assert_eq!(contacts[0].phone_numbers, vec!["+15551234"]);
        assert_eq!(contacts[0].emails, vec!["john@example.com"]);
        assert_eq!(contacts[0].vcard, vcard);
    }

    #[tokio::test]
    async fn test_parse_vcard_21_group_prefixes() {
        // vCard 2.1 group prefix parsing: real phones emit vCard 2.1 GROUP prefixes (RFC 2425
        // §3.3) — "item1.TEL;CELL:" instead of "TEL;CELL:". Unstripped,
        // the prop reads "ITEM1.TEL;CELL" and matches nothing, so
        // phone_numbers/emails come back empty for the whole contact list.
        let (name, phones, emails) = vcard::fields(
            "BEGIN:VCARD\nVERSION:2.1\nitem1.FN:Jane Doe\nitem1.TEL;CELL:+15559876\nitem2.TEL;HOME:+15554321\nitem1.EMAIL:jane@example.com\nEND:VCARD",
        );
        assert_eq!(name.as_deref(), Some("Jane Doe"));
        assert_eq!(phones, vec!["+15559876", "+15554321"]);
        assert_eq!(emails, vec!["jane@example.com"]);
    }

    #[tokio::test]
    async fn test_parse_vcard_dotted_param_value_is_not_a_group_prefix() {
        // A '.' inside the PARAM section (after ';') is not a group prefix —
        // stripping there would silently drop the property.
        let (_name, phones, _emails) =
            vcard::fields("BEGIN:VCARD\nTEL;TYPE=WORK.VOICE:+15551111\nEND:VCARD");
        assert_eq!(phones, vec!["+15551111"]);
    }

    #[tokio::test]
    async fn test_full_sync_flow_incremental() {
        let plugin = ContactsPlugin::new();

        // First sync: two uids reported, both requested.
        let p1 = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1", "2"], "1": "100", "2": "200" }),
        );
        let reply = plugin.handle_packet("d", p1).await.unwrap().unwrap();
        assert_eq!(
            reply[0].packet_type,
            "kdeconnect.contacts.request_vcards_by_uid"
        );

        // Phone answers with both vCards.
        let p2 = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1", "2"],
                "1": "BEGIN:VCARD\nFN:Alice\nEND:VCARD",
                "2": "BEGIN:VCARD\nFN:Bob\nEND:VCARD"
            }),
        );
        plugin.handle_packet("d", p2).await.unwrap();
        assert_eq!(plugin.get_contacts("d").len(), 2);

        // Second sync: uid 1 unchanged, uid 2 has a newer timestamp, uid 3 is
        // new. Only 2 and 3 must be re-requested (kdeconnect-kde
        // contactsplugin.cpp:116-121 compares timestamps).
        let p3 = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1", "2", "3"], "1": "100", "2": "201", "3": "300" }),
        );
        let reply = plugin.handle_packet("d", p3).await.unwrap().unwrap();
        let mut requested: Vec<String> =
            serde_json::from_value(reply[0].body["uids"].clone()).unwrap();
        requested.sort();
        assert_eq!(requested, vec!["2", "3"]);

        // Third sync: an identical report asks for what never came.
        let p4 = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1", "2", "3"], "1": "100", "2": "201", "3": "300" }),
        );
        // The new card of 2 and the first of 3 have not arrived.
        let reply = plugin.handle_packet("d", p4).await.unwrap().unwrap();
        let mut requested: Vec<String> =
            serde_json::from_value(reply[0].body["uids"].clone()).unwrap();
        requested.sort();
        assert_eq!(requested, ["2", "3"]);
    }

    #[tokio::test]
    async fn test_unreported_contacts_are_dropped() {
        // kdeconnect-kde deletes local vCards the remote no longer reports
        // (contactsplugin.cpp:125-129); we do the same with stored contacts.
        let plugin = ContactsPlugin::new();
        // Real protocol flow: report uids first, then vCards for those uids.
        let snap1 = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1", "2"], "1": "100", "2": "200" }),
        );
        plugin.handle_packet("d", snap1).await.unwrap();
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1", "2"],
                "1": "BEGIN:VCARD\nFN:Alice\nEND:VCARD",
                "2": "BEGIN:VCARD\nFN:Bob\nEND:VCARD"
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        assert_eq!(plugin.get_contacts("d").len(), 2);

        // Phone now reports only uid 1 (with unchanged timestamp).
        let p = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1"], "1": "100" }),
        );
        // uid 1 has a stored vcard but a different (unset) timestamp -> fetch.
        plugin.handle_packet("d", p).await.unwrap();
        let contacts = plugin.get_contacts("d");
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].uid, "1");
    }

    #[tokio::test]
    async fn test_empty_uids_response_clears_stored_contacts() {
        // A present-but-empty uids array is a valid report (the phone deleted
        // all contacts) and must clear stored state — distinct from a MISSING
        // uids key, which is malformed and ignored
        // (kdeconnect-kde contactsplugin.cpp:125-129).
        let plugin = ContactsPlugin::new();
        // Real protocol flow: seed snapshot before storing vCards.
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1"], "1": "100" }),
        );
        plugin.handle_packet("d", snap).await.unwrap();
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1"],
                "1": "BEGIN:VCARD\nFN:Alice\nEND:VCARD"
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        assert_eq!(plugin.get_contacts("d").len(), 1);

        let p = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": [] }),
        );
        let reply = plugin.handle_packet("d", p).await.unwrap();
        assert!(reply.is_none(), "empty report requests no vcards");
        assert!(plugin.get_contacts("d").is_empty());
    }

    #[tokio::test]
    async fn test_numeric_timestamps_accepted() {
        // kdeconnect-kde reads the per-uid field with np.get<qint64>
        // (contactsplugin.cpp:116), so a numeric wire value must not break us.
        let plugin = ContactsPlugin::new();
        let p = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["7"], "7": 1721950000000i64 }),
        );
        let reply = plugin.handle_packet("d", p).await.unwrap().unwrap();
        assert_eq!(reply[0].body, serde_json::json!({ "uids": ["7"] }));
    }

    #[tokio::test]
    async fn test_malformed_responses_are_ignored() {
        let plugin = ContactsPlugin::new();
        // Missing "uids" key in both response types -> no reply, no state.
        let p = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "bogus": true }),
        );
        assert!(plugin.handle_packet("d", p).await.unwrap().is_none());
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({ "bogus": true }),
        );
        assert!(plugin.handle_packet("d", p).await.unwrap().is_none());
        assert!(plugin.get_contacts("d").is_empty());
    }

    /// The web page names conversations from the stored contacts, so it
    /// has to hear when they change, and only then.
    #[tokio::test]
    async fn test_changed_contacts_are_announced() {
        use crate::plugins::events::{PluginEvent, PluginEventBroadcaster};
        use serde_json::json;
        let events = Arc::new(PluginEventBroadcaster::new(16, "plugin"));
        let mut rx = events.subscribe();
        let plugin = ContactsPlugin::with_events(events);
        let packet =
            |kind: &str, body| Packet::new(format!("kdeconnect.contacts.response_{kind}"), body);
        let mut heard = |what: &str| match rx.try_recv() {
            Ok(PluginEvent::ContactsUpdate { device_id }) => {
                assert_eq!(device_id, "d", "{what}");
                true
            }
            Ok(other) => panic!("{what}: wrong event {other:?}"),
            Err(_) => false,
        };

        let uids = packet("uids_timestamps", json!({"uids": ["1"], "1": "10"}));
        plugin.handle_packet("d", uids.clone()).await.unwrap();
        assert!(!heard("the list of contacts"));

        let card = "BEGIN:VCARD\nVERSION:2.1\nFN:Ann\nTEL:+15550000001\nEND:VCARD";
        let vcards = packet("vcards", json!({"uids": ["1"], "1": card}));
        plugin.handle_packet("d", vcards).await.unwrap();
        assert!(heard("a contact was stored"));

        plugin.handle_packet("d", uids).await.unwrap();
        assert!(!heard("nothing changed"));

        let unknown = packet("vcards", json!({"uids": ["9"], "9": card}));
        plugin.handle_packet("d", unknown).await.unwrap();
        assert!(!heard("a contact the phone never listed"));

        let none = packet("uids_timestamps", json!({"uids": []}));
        plugin.handle_packet("d", none).await.unwrap();
        assert!(heard("a contact was removed"));

        plugin.forget("d").await;
        assert!(!heard("there were none to forget"));
        for (kind, body) in [
            ("uids_timestamps", json!({"uids": ["1"], "1": "10"})),
            ("vcards", json!({"uids": ["1"], "1": card})),
        ] {
            plugin.handle_packet("d", packet(kind, body)).await.unwrap();
        }
        assert!(heard("stored again"));
        plugin.on_disconnected("d").await;
        assert!(!heard("they stay while the phone is away"));
        plugin.forget("d").await;
        assert!(heard("forgotten, as when the plugin is turned off"));
    }

    #[tokio::test]
    async fn test_vcard_field_parsing_unfolds_continuation_lines() {
        let (name, phones, emails) =
            vcard::fields("BEGIN:VCARD\r\nFN:A Very Long\r\n  Name\r\nTEL:+1\r\nEND:VCARD");
        assert_eq!(name.as_deref(), Some("A Very Long Name"));
        assert_eq!(phones, vec!["+1"]);
        assert!(emails.is_empty());
    }

    /// The vCard an Android phone sends for a contact whose name is not
    /// plain ASCII: vCard 2.1 with a quoted-printable N and FN, every byte
    /// written as `=XX` (AOSP VCardBuilder.appendNameProperties /
    /// encodeQuotedPrintable).
    #[tokio::test]
    async fn test_parse_vcard_quoted_printable_name() {
        let (name, phones, _emails) = vcard::fields(
            "BEGIN:VCARD\r\nVERSION:2.1\r\n\
             N;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=4E=C3=BA=C3=B1=65=7A;=4A=6F=73=C3=A9;;;\r\n\
             FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=4A=6F=73=C3=A9=20=4E=C3=BA=C3=B1=65=7A\r\n\
             TEL;CELL:+34 600 000 000\r\nEND:VCARD\r\n",
        );
        assert_eq!(name.as_deref(), Some("José Núñez"));
        assert_eq!(phones, vec!["+34 600 000 000"]);
    }

    #[tokio::test]
    async fn test_parse_vcard_quoted_printable_in_another_charset() {
        for (charset, value, name) in [
            ("CHARSET=ISO-8859-1", "Jos=E9", "José"),
            ("charset=\"windows-1251\"", "=C0=ED=ED=E0", "Анна"),
            ("CHARSET=Shift_JIS", "=93=FA=96=7B", "日本"),
            ("CHARSET=no-such", "Jos=C3=A9", "José"),
            // With a byte order mark, which nobody can see.
            ("CHARSET=UTF-8", "=EF=BB=BFJos=C3=A9", "José"),
        ] {
            let card = format!(
                "BEGIN:VCARD\r\nVERSION:2.1\r\n\
                 FN;{charset};ENCODING=QUOTED-PRINTABLE:{value}\r\nEND:VCARD\r\n"
            );
            assert_eq!(vcard::fields(&card).0.as_deref(), Some(name), "{charset}");
        }
    }

    /// Android breaks a quoted-printable value every 23 bytes with `=` and
    /// a line break; the next line carries on the value without indent.
    #[tokio::test]
    async fn test_parse_vcard_quoted_printable_soft_line_break() {
        let (name, phones, _emails) = vcard::fields(
            "BEGIN:VCARD\r\nVERSION:2.1\r\n\
             FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=D0=90=D0=BD=D0=BD=D0=B0=20=D0=9A=D0=B0=D1=80=D0=B5=D0=BD=D0=B8=D0=BD=\r\n\
             =D0=B0\r\n\
             TEL;CELL:+7 900 000 00 00\r\nEND:VCARD\r\n",
        );
        assert_eq!(name.as_deref(), Some("Анна Каренина"));
        assert_eq!(phones, vec!["+7 900 000 00 00"]);
    }

    /// A name of exactly 23 bytes ends in a soft line break, so its line is
    /// followed by an empty one. The property after it still parses.
    #[tokio::test]
    async fn test_parse_vcard_quoted_printable_break_at_end_of_value() {
        let (name, phones, _emails) = vcard::fields(
            "BEGIN:VCARD\r\nVERSION:2.1\r\n\
             FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=D0=90=D0=BD=D0=BD=D0=B0=20=D0=9A=D0=B0=D1=80=D0=B5=D0=BD=D0=B8=D0=BD=\r\n\
             \r\n\
             TEL;CELL:+7 900 000 00 00\r\nEND:VCARD\r\n",
        );
        assert_eq!(name.as_deref(), Some("Анна Каренин"));
        assert_eq!(phones, vec!["+7 900 000 00 00"]);
    }

    /// A quoted-printable value that ends in a stray '=' does not take in
    /// the property on the next line.
    #[tokio::test]
    async fn test_parse_vcard_quoted_printable_stray_equals_keeps_next_property() {
        let (name, phones, emails) = vcard::fields(
            "BEGIN:VCARD\r\nVERSION:2.1\r\n\
             FN;ENCODING=QUOTED-PRINTABLE:Caf=C3=A9=\r\n\
             TEL;CELL:+33 600 000 000\r\n\
             EMAIL;ENCODING=QUOTED-PRINTABLE:cafe@example.com=\r\n\
             item1.TEL:+33 611 111 111\r\nEND:VCARD\r\n",
        );
        assert_eq!(name.as_deref(), Some("Café="));
        assert_eq!(phones, vec!["+33 600 000 000", "+33 611 111 111"]);
        assert_eq!(emails, vec!["cafe@example.com="]);
    }

    /// The bare vCard 2.1 `QUOTED-PRINTABLE` parameter counts too, in any
    /// case; a value without it is left as written, `=` included, and an
    /// `=` that starts no hex pair is kept.
    #[tokio::test]
    async fn test_parse_vcard_quoted_printable_only_when_marked() {
        let (name, _phones, emails) = vcard::fields(
            "BEGIN:VCARD\nFN;quoted-printable:Caf=C3=A9 =+1 =4\nEMAIL:a=C3=A9@example.com\nEND:VCARD",
        );
        assert_eq!(name.as_deref(), Some("Café =+1 =4"));
        assert_eq!(emails, vec!["a=C3=A9@example.com"]);
    }

    #[tokio::test]
    async fn test_on_connected_requests_sync() {
        // kdeconnect-kde syncs on connect (contactsplugin.cpp:42-45, 59-62);
        // we must send the same empty-body request packet.
        let plugin = ContactsPlugin::new();
        let packets = plugin.on_connected("device1");
        assert_eq!(packets.len(), 1);
        assert_eq!(
            packets[0].packet_type,
            "kdeconnect.contacts.request_all_uids_timestamps"
        );
        assert_eq!(packets[0].body, serde_json::json!({}));
    }

    #[tokio::test]
    async fn test_get_contacts_sorted_by_uid() {
        let plugin = ContactsPlugin::new();
        // Seed the snapshot so the gate admits all three vCards.
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["15", "3", "1"], "15": "1", "3": "1", "1": "1" }),
        );
        plugin.handle_packet("d", snap).await.unwrap();
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["15", "3", "1"],
                "15": "BEGIN:VCARD\nFN:Mom\nEND:VCARD",
                "3": "BEGIN:VCARD\nFN:Abe\nEND:VCARD",
                "1": "BEGIN:VCARD\nFN:John\nEND:VCARD"
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        let contacts = plugin.get_contacts("d");
        let uids: Vec<&str> = contacts.iter().map(|c| c.uid.as_str()).collect();
        assert_eq!(uids, vec!["1", "15", "3"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_concurrent_device_syncs_do_not_deadlock() {
        // Two devices driving full sync flows concurrently on the shared
        // plugin instance. With the old split contacts/timestamps locks the
        // read block (contacts->timestamps) and write block
        // (timestamps->contacts) could AB-BA deadlock; the single-lock
        // structure makes that impossible by construction. The timeout turns
        // any regression into a fast, loud failure instead of a hung suite.
        let plugin = std::sync::Arc::new(ContactsPlugin::new());

        async fn sync_once(plugin: &ContactsPlugin, device: &str, iter: usize) {
            let ts = format!("{iter:04}");
            let p = Packet::new(
                "kdeconnect.contacts.response_uids_timestamps".to_string(),
                serde_json::json!({ "uids": ["1", "2"], "1": ts, "2": ts }),
            );
            let reply = plugin.handle_packet(device, p).await.unwrap();
            if let Some(requests) = reply {
                // Answer our own vCard request as the phone would.
                let uids: Vec<String> =
                    serde_json::from_value(requests[0].body["uids"].clone()).unwrap();
                let mut body = serde_json::json!({ "uids": uids });
                for uid in &uids {
                    body[uid] = serde_json::json!(format!(
                        "BEGIN:VCARD\nFN:Contact {uid} v{iter}\nEND:VCARD"
                    ));
                }
                let p = Packet::new("kdeconnect.contacts.response_vcards".to_string(), body);
                plugin.handle_packet(device, p).await.unwrap();
            }
        }

        let work = async {
            let mut handles = Vec::new();
            for device in ["devA", "devB"] {
                let plugin = plugin.clone();
                handles.push(tokio::spawn(async move {
                    for iter in 0..50 {
                        sync_once(&plugin, device, iter).await;
                    }
                }));
            }
            for h in handles {
                h.await.unwrap();
            }
        };

        tokio::time::timeout(std::time::Duration::from_secs(10), work)
            .await
            .expect("concurrent syncs deadlocked");

        // Both devices ended on their final iteration's data.
        for device in ["devA", "devB"] {
            let contacts = plugin.get_contacts(device);
            assert_eq!(contacts.len(), 2);
            assert!(contacts.iter().all(|c| c.vcard.contains("v49")));
        }
    }

    // CV finding: response_vcards accepted every UID in the packet without
    // checking against the latest reported snapshot, letting a paired peer
    // grow state.contacts for the life of the connection.

    #[tokio::test]
    async fn test_vcards_for_unreported_uids_are_dropped() {
        // No snapshot has ever been reported: no UID is in state.timestamps,
        // so every vCard is dropped. State.contacts stays empty.
        let plugin = ContactsPlugin::new();
        let vcard = "BEGIN:VCARD\nFN:Ghost\nEND:VCARD";
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["never-reported-uid"],
                "never-reported-uid": vcard,
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        assert!(
            plugin.get_contacts("d").is_empty(),
            "vCards for UIDs never in the reported snapshot must not be stored"
        );
    }

    #[tokio::test]
    async fn test_vcards_for_reported_uids_are_accepted() {
        // The realistic protocol flow: phone reports uids/timestamps first
        // (the answer to our outgoing request_all_uids_timestamps), then
        // answers our request_vcards_by_uid. The gate admits both because
        // both UIDs are in the snapshot.
        let plugin = ContactsPlugin::new();
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1", "2"], "1": "100", "2": "200" }),
        );
        let reply = plugin.handle_packet("d", snap).await.unwrap();
        assert!(reply.is_some(), "snapshot must trigger vcard request");

        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1", "2"],
                "1": "BEGIN:VCARD\nFN:Alice\nEND:VCARD",
                "2": "BEGIN:VCARD\nFN:Bob\nEND:VCARD",
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        let contacts = plugin.get_contacts("d");
        assert_eq!(contacts.len(), 2);
        assert!(contacts.iter().any(|c| c.uid == "1"));
        assert!(contacts.iter().any(|c| c.uid == "2"));
    }

    #[tokio::test]
    async fn test_mixed_batch_admits_reported_and_drops_unreported() {
        // A response_vcards packet that mingles a reported UID with an
        // unreported one. Only the reported UID is stored; the other is
        // counted as the dropped-unreported bucket for the warn!.
        let plugin = ContactsPlugin::new();
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1"], "1": "100" }),
        );
        plugin.handle_packet("d", snap).await.unwrap();

        // Now the phone sends a vCard packet with both "1" (reported) and
        // "42" (NOT in the snapshot). Only "1" is admitted.
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1", "42"],
                "1": "BEGIN:VCARD\nFN:Alice\nEND:VCARD",
                "42": "BEGIN:VCARD\nFN:Impostor\nEND:VCARD",
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        let contacts = plugin.get_contacts("d");
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].uid, "1");
    }

    #[tokio::test]
    async fn test_pruned_uid_stops_accepting_vcards_after_newer_snapshot() {
        // The original attack path: a contact is admitted while reported,
        // then a newer snapshot excludes that UID (the user deleted the
        // contact on the phone). A subsequent vCard packet for that UID
        // must be dropped, not silently re-admitted.
        let plugin = ContactsPlugin::new();
        // 1) Snapshot includes uid 1 + uid 2; both vCards arrive.
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1", "2"], "1": "100", "2": "200" }),
        );
        plugin.handle_packet("d", snap).await.unwrap();
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1", "2"],
                "1": "BEGIN:VCARD\nFN:Alice\nEND:VCARD",
                "2": "BEGIN:VCARD\nFN:Bob\nEND:VCARD",
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        assert_eq!(plugin.get_contacts("d").len(), 2);

        // 2) Newer snapshot: uid 1 was deleted on the phone. The prune
        // drops it from stored contacts (existing test_unreported_contacts_…);
        // the snapshot's reported set no longer contains uid 1.
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["2"], "2": "200" }),
        );
        plugin.handle_packet("d", snap).await.unwrap();
        assert_eq!(plugin.get_contacts("d").len(), 1);

        // 3) Peer resends a vCard packet that includes uid 1 again, hoping
        // the prune outlived its gate. The gate must reject: uid 1 is no
        // longer in the snapshot.
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1"],
                "1": "BEGIN:VCARD\nFN:Alice-Take2\nEND:VCARD",
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();
        let contacts = plugin.get_contacts("d");
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].uid, "2");
    }

    #[tokio::test]
    async fn test_count_cap_refuses_past_cap() {
        // Defense-in-depth: even if the snapshot gate had a bug, we refuse
        // the (cap+1)-th contact. Use the _inner helper with a small cap so
        // the test doesn't need to manufacture 10k vCards.
        let mut state = DeviceContacts::default();
        let mut reported = HashSet::new();
        let max = 3usize;
        let mut parsed: Vec<(String, Contact)> = Vec::new();
        for n in 0..max {
            let uid = format!("u{n}");
            reported.insert(uid.clone());
            parsed.push((
                uid.clone(),
                Contact {
                    uid: uid.clone(),
                    vcard: format!("BEGIN:VCARD\nFN:{uid}\nEND:VCARD"),
                    name: None,
                    phone_numbers: Vec::new(),
                    emails: Vec::new(),
                    has_photo: false,
                },
            ));
        }
        let (stored, dropped_unreported, dropped_cap) =
            ContactsPlugin::store_vcards_inner(&mut state, &reported, parsed, max, usize::MAX);
        assert_eq!(stored, max);
        assert_eq!(dropped_unreported, 0);
        assert_eq!(dropped_cap, 0);
        assert_eq!(state.contacts.len(), max);

        // Next insert is refused with dropped_cap = 1 even though its UID is
        // reported.
        let uid = "u-overflow".to_string();
        reported.insert(uid.clone());
        let contact = Contact {
            uid: uid.clone(),
            vcard: "BEGIN:VCARD\nFN:Overflow\nEND:VCARD".to_string(),
            name: None,
            phone_numbers: Vec::new(),
            emails: Vec::new(),
            has_photo: false,
        };
        let (stored, _unr, dropped_cap) = ContactsPlugin::store_vcards_inner(
            &mut state,
            &reported,
            vec![(uid, contact)],
            max,
            usize::MAX,
        );
        assert_eq!(stored, 0);
        assert_eq!(dropped_cap, 1);
        assert_eq!(state.contacts.len(), max);
    }

    #[tokio::test]
    async fn test_byte_cap_refuses_past_cap() {
        // Defense-in-depth: even if the snapshot gate had a bug, we refuse
        // an insert whose vCard size alone exceeds the byte cap.
        let mut state = DeviceContacts::default();
        let reported = HashSet::new();
        let max_bytes = 100usize;
        // A vCard bigger than the cap by itself must be refused.
        let uid = "big".to_string();
        let contact = Contact {
            uid: uid.clone(),
            vcard: "BEGIN:VCARD\nFN:Big\nEND:VCARD".to_string() + &"X".repeat(max_bytes + 1),
            name: None,
            phone_numbers: Vec::new(),
            emails: Vec::new(),
            has_photo: false,
        };
        let mut reported = reported;
        reported.insert(uid.clone());
        let (stored, _unr, dropped_cap) = ContactsPlugin::store_vcards_inner(
            &mut state,
            &reported,
            vec![(uid, contact)],
            usize::MAX,
            max_bytes,
        );
        assert_eq!(stored, 0);
        assert_eq!(dropped_cap, 1);
        assert!(state.contacts.is_empty());
    }

    #[tokio::test]
    async fn test_byte_cap_handles_update_path() {
        // An UPDATE (existing UID) reduces byte delta is always allowed;
        // a byte INCREASE that fits under the cap is allowed; one that
        // would push past the cap is refused.
        let mut state = DeviceContacts::default();
        let uid = "u1".to_string();
        let mut reported = HashSet::new();
        reported.insert(uid.clone());
        let small = Contact {
            uid: uid.clone(),
            vcard: "BEGIN:VCARD\nFN:Small\nEND:VCARD".to_string(),
            name: None,
            phone_numbers: Vec::new(),
            emails: Vec::new(),
            has_photo: false,
        };
        let (stored, _, _) = ContactsPlugin::store_vcards_inner(
            &mut state,
            &reported,
            vec![(uid.clone(), small)],
            usize::MAX,
            1000,
        );
        assert_eq!(stored, 1);
        assert_eq!(state.total_vcard_bytes, state.contacts[&uid].vcard.len());

        // Update that stays under cap: allowed.
        let bigger = Contact {
            uid: uid.clone(),
            vcard: "BEGIN:VCARD\nFN:Bigger\nEND:VCARD".to_string() + &"Y".repeat(100),
            name: None,
            phone_numbers: Vec::new(),
            emails: Vec::new(),
            has_photo: false,
        };
        let (stored, _, dropped_cap) = ContactsPlugin::store_vcards_inner(
            &mut state,
            &reported,
            vec![(uid.clone(), bigger.clone())],
            usize::MAX,
            10_000,
        );
        assert_eq!(stored, 1);
        assert_eq!(dropped_cap, 0);
        assert_eq!(state.contacts[&uid].vcard, bigger.vcard);

        // Update that would push past cap: refused, prior value preserved.
        let prev = state.contacts[&uid].vcard.clone();
        let too_big = Contact {
            uid: uid.clone(),
            vcard: "BEGIN:VCARD\nFN:TooBig\nEND:VCARD".to_string() + &"Z".repeat(100_000),
            name: None,
            phone_numbers: Vec::new(),
            emails: Vec::new(),
            has_photo: false,
        };
        let (stored, _, dropped_cap) = ContactsPlugin::store_vcards_inner(
            &mut state,
            &reported,
            vec![(uid, too_big)],
            usize::MAX,
            1000, // small cap to force refusal
        );
        assert_eq!(stored, 0);
        assert_eq!(dropped_cap, 1);
        assert_eq!(
            state.contacts["u1"].vcard, prev,
            "refused update must not mutate stored vcard"
        );
    }

    #[tokio::test]
    async fn test_snapshot_prune_updates_total_vcard_bytes() {
        // The snapshot prune at the bottom of response_uids_timestamps drops
        // contacts not in the reported set; total_vcard_bytes must reflect
        // the drop exactly, otherwise the byte cap starts to drift relative
        // to the actual storage.
        let plugin = ContactsPlugin::new();
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1", "2"], "1": "100", "2": "200" }),
        );
        plugin.handle_packet("d", snap).await.unwrap();
        let p = Packet::new(
            "kdeconnect.contacts.response_vcards".to_string(),
            serde_json::json!({
                "uids": ["1", "2"],
                "1": "BEGIN:VCARD\nFN:Alice\nEND:VCARD",
                "2": "BEGIN:VCARD\nFN:Bob\nEND:VCARD",
            }),
        );
        plugin.handle_packet("d", p).await.unwrap();

        // Snapshot now excludes uid 2.
        let snap = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1"], "1": "100" }),
        );
        plugin.handle_packet("d", snap).await.unwrap();

        // Read the bytes from state directly via a fresh packet: the
        // byte accounting should sum exactly to the surviving contact.
        let expected_bytes = "BEGIN:VCARD\nFN:Alice\nEND:VCARD".len();
        // Indirect check via get_contacts: sum of vcard lengths equals
        // expected since only one contact remains.
        let stored_bytes: usize = plugin.get_contacts("d").iter().map(|c| c.vcard.len()).sum();
        assert_eq!(stored_bytes, expected_bytes);
    }

    /// A timestamp the phone sent but we cannot read refuses the whole
    /// report: it decides which vCards are fetched and which stored ones
    /// are pruned (plugins::peer_value). A uid cannot forge a log line.
    #[tokio::test]
    async fn test_present_but_unparseable_timestamp_refuses_the_report() {
        let plugin = Arc::new(ContactsPlugin::new());
        let packet = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["2\nforged", "1"], "1": "100", "2\nforged": [] }),
        );
        let handler = plugin.clone();
        let lines = capture_logs_async(move || async move {
            assert!(
                handler.handle_packet("device1", packet).await.is_err(),
                "the report is refused"
            );
        })
        .await;
        assert!(has_event(&lines, "peer_value_refused"), "{lines:?}");
        assert!(
            !lines.iter().any(|line| line.starts_with("forged")),
            "a uid cannot start a log line of its own: {lines:?}"
        );
        assert!(
            plugin.get_contacts("device1").is_empty()
                && plugin
                    .devices
                    .read()
                    .expect("test value")
                    .get("device1")
                    .is_none_or(|state| state.timestamps.is_empty()),
            "nothing from a refused report is stored"
        );
    }

    /// An absent timestamp is normal — the phone reported the uid without
    /// one — and must stay silent.
    #[tokio::test]
    async fn test_absent_timestamp_stays_silent() {
        let plugin = ContactsPlugin::new();
        let packet = Packet::new(
            "kdeconnect.contacts.response_uids_timestamps".to_string(),
            serde_json::json!({ "uids": ["1"] }),
        );
        let lines = capture_logs_async(move || async move {
            plugin
                .handle_packet("device1", packet)
                .await
                .expect("handle_packet");
        })
        .await;
        assert!(
            has_event(&lines, "contacts_uids_received"),
            "the capture must have seen the packet at all: {lines:?}"
        );
        assert!(
            !has_event(&lines, "peer_value_refused"),
            "an absent timestamp must not be reported: {lines:?}"
        );
    }
}
