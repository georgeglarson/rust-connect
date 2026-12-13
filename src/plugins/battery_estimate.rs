//! How long a battery lasts
//!
//! Single Responsibility: tell from the levels a device reports how long it
//! takes until it is empty, or full.

use std::time::{Duration, Instant};

/// One device's. The pace of charging and of use are measured apart, and
/// each change of level counts for more than what was before
/// (battery.js:190-233).
#[derive(Debug, Clone, Default)]
pub struct Estimate {
    /// Seconds for one percent.
    charging: Option<f64>,
    in_use: Option<f64>,
    last: Option<Reading>,
}

#[derive(Debug, Clone, Copy)]
struct Reading {
    level: i32,
    charging: bool,
    /// When the level became this.
    since: Instant,
    /// The first one was this already for an unknown time.
    exact: bool,
}

impl Estimate {
    /// The device has this level now. A level lasts until another one is
    /// reported; the same one again says nothing new.
    pub fn read(&mut self, level: i32, charging: bool, now: Instant) {
        let last = match self.last {
            Some(last) if last.charging == charging => last,
            _ => {
                return self.last = Some(Reading {
                    level,
                    charging,
                    since: now,
                    exact: false,
                })
            }
        };
        if last.level == level {
            return;
        }
        let gone = if charging {
            level - last.level
        } else {
            last.level - level
        };
        if last.exact && gone > 0 {
            let pace = if charging {
                &mut self.charging
            } else {
                &mut self.in_use
            };
            let seen = now.duration_since(last.since).as_secs_f64() / f64::from(gone);
            *pace = Some(pace.map_or(seen, |before| before * 0.4 + seen * 0.6));
        }
        self.last = Some(Reading {
            level,
            charging,
            since: now,
            exact: true,
        });
    }

    /// Until it is full if it charges, and empty if not. `None` until one
    /// percent was seen to pass, and when it is full.
    pub fn left(&self) -> Option<Duration> {
        let last = self.last?;
        let (pace, percent) = if last.charging {
            (self.charging?, 100 - last.level)
        } else {
            (self.in_use?, last.level)
        };
        (percent > 0).then(|| Duration::from_secs_f64(pace * f64::from(percent)))
    }

    /// It went out of reach: how long the level it had lasted is not known.
    pub fn pause(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    fn after(readings: &[(i32, bool, u64)]) -> Estimate {
        let start = Instant::now();
        let mut estimate = Estimate::default();
        for (level, charging, minute) in readings {
            let at = start + Duration::from_secs(minute * 60);
            estimate.read(*level, *charging, at);
        }
        estimate
    }

    fn minutes(estimate: &Estimate) -> Option<u64> {
        estimate.left().map(|left| left.as_secs() / 60)
    }

    #[test]
    fn one_percent_has_to_pass_first() {
        assert_eq!(minutes(&after(&[(50, false, 0)])), None);
        // The first level was there before it was reported.
        assert_eq!(minutes(&after(&[(50, false, 0), (49, false, 1)])), None);
        let seen = [(50, false, 0), (49, false, 1), (48, false, 11)];
        assert_eq!(minutes(&after(&seen)), Some(480));
    }

    #[test]
    fn charging_counts_up_to_full_and_at_its_own_pace() {
        let mut readings = vec![(50, false, 0), (49, false, 1), (48, false, 11)];
        readings.extend([(48, true, 12), (50, true, 13), (52, true, 17)]);
        assert_eq!(minutes(&after(&readings)), Some(96));
        readings.extend([(100, true, 113)]);
        assert_eq!(minutes(&after(&readings)), None);
        // Unplugged: what was measured in use still holds.
        readings.extend([(100, false, 120)]);
        assert_eq!(minutes(&after(&readings)), Some(1000));
    }

    #[test]
    fn the_latest_change_counts_for_more() {
        let seen = [
            (90, false, 0),
            (89, false, 1),
            (88, false, 11),
            (87, false, 31),
        ];
        // 10 minutes, then 20: 16 for each percent.
        assert_eq!(minutes(&after(&seen)), Some(87 * 16));
        // The same level again changes nothing.
        let again = [&seen[..], &[(87, false, 60)]].concat();
        assert_eq!(minutes(&after(&again)), Some(87 * 16));
    }

    #[test]
    fn time_out_of_reach_is_not_measured() {
        let mut estimate = after(&[(50, false, 0), (49, false, 1), (48, false, 11)]);
        estimate.pause();
        assert_eq!(estimate.left(), None);
        let later = Instant::now() + Duration::from_secs(900_000);
        estimate.read(20, false, later);
        assert_eq!(minutes(&estimate), Some(200));
    }
}
