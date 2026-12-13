//! Which notification of this desktop is which on the devices.
//!
//! Single Responsibility: number what is sent, and remember where it is
//! shown here and which devices got it, so that it can be taken back on
//! either side.

use std::collections::{BTreeSet, VecDeque};

/// A notification on this desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OnDesktop {
    /// By the number its server gave it.
    Server(u32),
    /// By the application and the id that gave it.
    Gtk(String, String),
}

struct Entry {
    here: OnDesktop,
    number: u32,
    devices: BTreeSet<String>,
}

/// Servers do not say when a notification that went into their list is gone
/// from there. The oldest are forgotten.
const MOST: usize = 500;

pub(super) struct Sent {
    entries: VecDeque<Entry>,
    last: u32,
}

impl Sent {
    /// Numbers go on from `last`. A number that was used before replaces
    /// what a phone still shows under it.
    pub(super) fn after(last: u32) -> Self {
        Self {
            entries: VecDeque::new(),
            last,
        }
    }

    /// Like `after`, from a number no earlier run has reached: the seconds
    /// since 1970, while fewer than one a second are sent. Android wants an
    /// `i32`.
    pub(super) fn new() -> Self {
        let now = jiff::Timestamp::now().as_second();
        Self::after(u32::try_from(now.rem_euclid(i64::from(i32::MAX))).unwrap_or_default())
    }

    /// A number for a notification nothing more will be heard of.
    pub(super) fn next_number(&mut self) -> u32 {
        self.last = self.last % i32::MAX.unsigned_abs() + 1;
        self.last
    }

    /// The number of this one, and whether no device was sent it yet.
    pub(super) fn number(&mut self, here: &OnDesktop) -> (u32, bool) {
        if let Some(entry) = self.entries.iter().find(|entry| entry.here == *here) {
            return (entry.number, false);
        }
        (self.next_number(), true)
    }

    /// These devices are sent it under this number.
    pub(super) fn goes_to(
        &mut self,
        here: &OnDesktop,
        number: u32,
        devices: impl Iterator<Item = String>,
    ) {
        let mut devices = devices.peekable();
        if let Some(entry) = self.entries.iter_mut().find(|e| e.number == number) {
            entry.devices.extend(devices);
        } else if devices.peek().is_some() {
            if self.entries.len() == MOST {
                self.entries.pop_front();
            }
            self.entries.push_back(Entry {
                here: here.clone(),
                number,
                devices: devices.collect(),
            });
        }
    }

    /// It is gone here. Its number, and the devices that still have it.
    pub(super) fn gone(&mut self, here: &OnDesktop) -> Option<(u32, BTreeSet<String>)> {
        let at = self.entries.iter().position(|entry| entry.here == *here)?;
        let entry = self.entries.remove(at)?;
        Some((entry.number, entry.devices))
    }

    /// The device dismissed it. Where it is here, if that device had it.
    pub(super) fn dismissed_by(&mut self, device: &str, number: &str) -> Option<OnDesktop> {
        let number: u32 = number.parse().ok()?;
        let entry = self.entries.iter_mut().find(|e| e.number == number)?;
        entry.devices.remove(device).then(|| entry.here.clone())
    }

    /// Another server starts its numbers again.
    pub(super) fn server_left(&mut self) {
        self.entries
            .retain(|entry| !matches!(entry.here, OnDesktop::Server(_)));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn gtk(id: &str) -> OnDesktop {
        OnDesktop::Gtk("app".to_string(), id.to_string())
    }

    #[test]
    fn a_notification_keeps_its_number_until_it_is_gone() {
        let mut sent = Sent::after(10);
        let one = OnDesktop::Server(1);
        assert_eq!(sent.number(&one), (11, true));
        for devices in [["a", "b"], ["b", "c"]] {
            sent.goes_to(&one, 11, devices.map(str::to_string).into_iter());
            assert_eq!(sent.number(&one), (11, false));
        }
        assert_eq!(sent.number(&gtk("1")), (12, true));
        sent.goes_to(&gtk("1"), 12, ["b".to_string()].into_iter());
        assert_eq!(sent.dismissed_by("d", "11"), None, "it never had it");
        assert_eq!(sent.dismissed_by("a", "12"), None);
        assert_eq!(sent.dismissed_by("a", "x"), None);
        assert_eq!(sent.dismissed_by("a", "11"), Some(OnDesktop::Server(1)));
        assert_eq!(sent.dismissed_by("a", "11"), None, "once");
        let left = ["b", "c"].map(str::to_string).into();
        assert_eq!(sent.gone(&OnDesktop::Server(1)), Some((11, left)));
        assert_eq!(sent.gone(&OnDesktop::Server(1)), None);
        assert_eq!(sent.number(&one), (13, true));
        sent.goes_to(&one, 13, ["b".to_string()].into_iter());
        sent.server_left();
        assert_eq!(sent.number(&one), (14, true));
        assert_eq!(sent.number(&gtk("1")), (12, false));
    }

    #[test]
    fn numbers_fit_a_phone_and_the_oldest_is_forgotten() {
        let mut sent = Sent::after(i32::MAX as u32 - 1);
        assert_eq!(sent.next_number(), i32::MAX as u32);
        assert_eq!(sent.next_number(), 1);
        for n in 0..=MOST as u32 {
            let here = OnDesktop::Server(n);
            let (number, _) = sent.number(&here);
            sent.goes_to(&here, number, ["a".to_string()].into_iter());
        }
        // One that no device gets is not worth forgetting another for.
        let nobodys = OnDesktop::Server(9999);
        let (number, _) = sent.number(&nobodys);
        sent.goes_to(&nobodys, number, std::iter::empty());
        assert_eq!(sent.entries.len(), MOST);
        assert_eq!(sent.gone(&OnDesktop::Server(0)), None);
        assert!(sent.gone(&OnDesktop::Server(1)).is_some());
        assert!(Sent::new().next_number() > 1_700_000_000);
    }
}
