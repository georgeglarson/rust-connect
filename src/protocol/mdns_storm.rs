//! mDNS send-storm sensor
//!
//! Single Responsibility: measure the mdns-sd daemon's outbound-send rate
//! and say when it crosses the storm threshold. The browsing itself lives
//! in `protocol::mdns_discovery`; this file owns the measurement and the
//! verdict.

use std::sync::Arc;
use std::time::Duration;

use mdns_sd::ServiceDaemon;
use tracing::{debug, warn};

/// Per-minute outbound-send threshold at or above which the storm sensor logs
/// `event = "mdns_send_storm"` at WARN. Set to 600/min ≈ 10/s; steady
/// state on laptop measured 2026-09-06 is ≈0.8/s, so this is ~12× normal
/// headroom but well below the ~6000/min observed in the 2026-09-04 storm.
pub(crate) const MDNS_STORM_THRESHOLD_PER_MIN: i64 = 600;

/// How often the browse loop asks the mdns-sd daemon for a metrics
/// snapshot and runs `storm_verdict` against the previous one. The brief
/// specified 60 s; with `MissedTickBehavior::Skip` a tick that fires while
/// the loop is busy elsewhere just gets dropped, so we never queue up a
/// storm of our own.
pub(crate) const MDNS_METRICS_SAMPLE_PERIOD: Duration = Duration::from_secs(60);

/// Counters that increment when the mdns-sd daemon actually puts a packet
/// on the wire — the OUTBOUND-SEND aggregate for `storm_verdict`. Citations
/// are against vendored mdns-sd 0.20.3 (`service_daemon.rs`):
///
/// * `register-resend` — proactive announcement refresh (line 4023,
///   inside `register_resend_service_info`)
/// * `unregister-resend` — goodbye packet retransmit (line 3926, inside
///   `unregister_service_with_response`)
/// * `respond` — packet-sent counter for query responses (lines 3456,
///   3511 — `send_response` and `send_delayed_response`)
/// * `cache-refresh-ptr` / `cache-refresh-srv-txt` / `cache-refresh-addr`
///   — packets-sent counter for proactive cache refresh queries
///   (lines 4103-4105, inside the timer-driven refresh path)
///
/// Explicitly NOT in the aggregate:
/// * `register` / `unregister` — incremented in the command handler when
///   the daemon *receives* the command (lines 3586, 3882), not on a
///   packet-sent path. Counting them would mix command frequency with
///   packet frequency.
/// * `known-answer-suppression` — counts suppressed answers, not sent
///   packets (line 3461).
/// * `timer`, `cached-*`, `dns-registry-*` — state counts (pending
///   timers, cache size, registry state), not packet counts.
const SEND_COUNTERS: &[&str] = &[
    "cache-refresh-addr",
    "cache-refresh-ptr",
    "cache-refresh-srv-txt",
    "register-resend",
    "respond",
    "unregister-resend",
];

/// One sampling window's worth of mdns-sd metrics. Returned by
/// `storm_verdict` only when the outbound-send aggregate is at or above
/// the per-sample threshold — `None` otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StormReport {
    /// Sum of the moved `SEND_COUNTERS` deltas over the window. Used as
    /// the threshold check value.
    pub sends: i64,
    /// All counters that moved strictly up over the window, sorted by
    /// name. Counters that went down (daemon restart, internal reset)
    /// contribute 0 and are absent — never a negative, never a panic.
    pub deltas: Vec<(String, i64)>,
}

/// Pure: given two mdns-sd metrics snapshots, return a `StormReport` iff
/// the outbound-send aggregate over the window is at or above
/// `threshold_per_sample`. The first sample is always silent (no previous
/// snapshot) — the caller is responsible for skipping it. A counter that
/// went DOWN contributes 0, never a negative, and never panics.
pub(crate) fn storm_verdict(
    prev: &mdns_sd::Metrics,
    cur: &mdns_sd::Metrics,
    threshold_per_sample: i64,
) -> Option<StormReport> {
    // BTreeSet gives us a sorted iteration over the union of keys —
    // satisfies "deltas sorted by name".
    let mut all_keys: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    all_keys.extend(prev.keys().map(String::as_str));
    all_keys.extend(cur.keys().map(String::as_str));

    let mut deltas: Vec<(String, i64)> = Vec::new();
    let mut sends: i64 = 0;
    for key in all_keys {
        let prev_val = prev.get(key).copied().unwrap_or(0);
        let cur_val = cur.get(key).copied().unwrap_or(0);
        let delta = cur_val.saturating_sub(prev_val);
        if delta > 0 {
            deltas.push((key.to_string(), delta));
            if SEND_COUNTERS.contains(&key) {
                sends += delta;
            }
        }
    }

    if sends >= threshold_per_sample {
        Some(StormReport { sends, deltas })
    } else {
        None
    }
}

/// One tick of the storm sampler: ask the daemon for a metrics snapshot,
/// compare it against the previous one (if any), and log accordingly.
/// A DEBUG on a compared sample and a WARN on storm. Every failure path
/// logs once at DEBUG and drops the baseline, so the next snapshot only
/// becomes the new baseline (see `record_sample`).
pub(crate) async fn sample_metrics(
    daemon: &Arc<ServiceDaemon>,
    last_metrics: &mut Option<mdns_sd::Metrics>,
) {
    let receiver = match daemon.get_metrics() {
        Ok(rx) => rx,
        Err(e) => {
            debug!(
                error = %e,
                event = "mdns_metrics_get_failed",
                "mDNS get_metrics command failed; skipping sample"
            );
            report(record_sample(last_metrics, None));
            return;
        }
    };
    let cur = match tokio::time::timeout(Duration::from_secs(2), receiver.recv_async()).await {
        Ok(Ok(metrics)) => metrics,
        Ok(Err(_)) | Err(_) => {
            debug!(
                event = "mdns_metrics_recv_failed",
                "mDNS metrics snapshot unavailable; skipping sample"
            );
            report(record_sample(last_metrics, None));
            return;
        }
    };

    report(record_sample(last_metrics, Some(cur)));
}

/// What one sample did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SampleOutcome {
    /// The fetch failed.
    Skipped,
    /// No baseline to compare against: this sample is the baseline.
    Baseline,
    /// A send counter went down (the daemon restarted or reset it): this
    /// sample is the new baseline, and nothing is compared.
    Reset,
    /// Compared, under the threshold.
    Quiet { sends: i64 },
    /// Compared, at or above the threshold.
    Storm(StormReport),
}

/// Pure: fold one fetched snapshot (`None` when the fetch failed) into the
/// baseline, and say what the sample found.
pub(crate) fn record_sample(
    last_metrics: &mut Option<mdns_sd::Metrics>,
    fetched: Option<mdns_sd::Metrics>,
) -> SampleOutcome {
    // A failed fetch drops the baseline: the next delta would span two
    // periods, and the threshold is per period.
    let Some(cur) = fetched else {
        *last_metrics = None;
        return SampleOutcome::Skipped;
    };
    let outcome = match last_metrics.as_ref() {
        None => SampleOutcome::Baseline,
        Some(prev) if a_send_counter_went_down(prev, &cur) => SampleOutcome::Reset,
        Some(prev) => match storm_verdict(prev, &cur, MDNS_STORM_THRESHOLD_PER_MIN) {
            Some(report) => SampleOutcome::Storm(report),
            None => SampleOutcome::Quiet {
                sends: SEND_COUNTERS
                    .iter()
                    .map(|k| {
                        let p = prev.get(*k).copied().unwrap_or(0);
                        let c = cur.get(*k).copied().unwrap_or(0);
                        c.saturating_sub(p)
                    })
                    .sum(),
            },
        },
    };
    *last_metrics = Some(cur);
    outcome
}

/// Whether a send counter went down since `prev`: the daemon restarted or
/// reset its counters, so a delta means nothing. (State counts such as
/// timers and cache sizes go down normally and are not looked at.)
fn a_send_counter_went_down(prev: &mdns_sd::Metrics, cur: &mdns_sd::Metrics) -> bool {
    SEND_COUNTERS
        .iter()
        .any(|k| cur.get(*k).copied().unwrap_or(0) < prev.get(*k).copied().unwrap_or(0))
}

/// Log what a sample found.
fn report(outcome: SampleOutcome) {
    match outcome {
        SampleOutcome::Skipped | SampleOutcome::Baseline | SampleOutcome::Reset => {}
        SampleOutcome::Storm(report) => {
            let deltas = report
                .deltas
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",");
            warn!(
                sends_per_minute = report.sends,
                threshold = MDNS_STORM_THRESHOLD_PER_MIN,
                deltas = %deltas,
                event = "mdns_send_storm",
                "mDNS send rate exceeded storm threshold"
            );
        }
        SampleOutcome::Quiet { sends } => {
            debug!(
                sends_per_minute = sends,
                event = "mdns_metrics",
                "mDNS metrics sample"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    /// 2026-09-04 storm forensics: `storm_verdict` is the pure decision
    /// the sampler in `run` calls once per minute. The aggregate is the
    /// OUTBOUND-PACKET-SENT subset of mdns-sd counters (see `SEND_COUNTERS`
    /// for the citations); a counter that went DOWN (daemon restart,
    /// counter reset) contributes 0 — never a negative, never a panic.
    #[test]
    fn test_storm_verdict_register_resend_over_threshold() {
        let mut prev = mdns_sd::Metrics::new();
        prev.insert("register-resend".to_string(), 100);
        let mut cur = mdns_sd::Metrics::new();
        cur.insert("register-resend".to_string(), 800);

        let report = storm_verdict(&prev, &cur, 600)
            .expect("700 outbound sends per minute must exceed threshold 600");
        assert_eq!(report.sends, 700);
        assert!(
            report
                .deltas
                .contains(&("register-resend".to_string(), 700)),
            "deltas must contain the moved counter, got {:?}",
            report.deltas
        );

        assert!(
            storm_verdict(&prev, &cur, 800).is_none(),
            "700 sends must NOT exceed threshold 800"
        );
    }

    /// A counter that went DOWN (daemon restart, counter reset) must
    /// contribute 0, not a negative, and never produce a storm verdict by
    /// itself — `None` at any positive threshold.
    #[test]
    fn test_storm_verdict_counter_reset_contributes_zero() {
        let mut prev = mdns_sd::Metrics::new();
        prev.insert("register-resend".to_string(), 1000);
        prev.insert("respond".to_string(), 500);
        let mut cur = mdns_sd::Metrics::new();
        // register-resend DROPPED (counter reset / daemon restart).
        cur.insert("register-resend".to_string(), 0);
        // respond ALSO dropped (separate reset).
        cur.insert("respond".to_string(), 50);

        for threshold in [1, 100, 600, 100_000] {
            assert!(
                storm_verdict(&prev, &cur, threshold).is_none(),
                "counter-reset snapshot must not produce a storm at threshold {}",
                threshold
            );
        }
    }

    /// No entry in `StormReport::deltas` may be negative, even when a
    /// non-send counter resets during the sampling window. The brief's
    /// hard rule: a counter that went DOWN contributes 0, never a
    /// negative, never a panic. Mixed scenario: `register-resend` UP
    /// by 700 (real sends), `respond` DOWN by 450 (counter reset).
    /// Verdict must be Some, and the `deltas` field must contain ONLY
    /// `register-resend` (positive) — the reset counter is invisible.
    #[test]
    fn test_storm_verdict_deltas_never_negative() {
        let mut prev = mdns_sd::Metrics::new();
        prev.insert("register-resend".to_string(), 100);
        prev.insert("respond".to_string(), 500);
        let mut cur = mdns_sd::Metrics::new();
        cur.insert("register-resend".to_string(), 800); // +700
        cur.insert("respond".to_string(), 50); // -450 reset

        let report =
            storm_verdict(&prev, &cur, 600).expect("700 outbound sends must trigger the storm");
        assert_eq!(report.sends, 700);
        for (name, delta) in &report.deltas {
            assert!(
                *delta >= 0,
                "no delta may be negative, but {} = {}",
                name,
                delta
            );
        }
        assert!(
            !report.deltas.iter().any(|(n, _)| n == "respond"),
            "a reset counter must NOT appear in deltas (got {:?})",
            report.deltas
        );
        assert!(
            report
                .deltas
                .contains(&("register-resend".to_string(), 700)),
            "deltas must contain the moved register-resend, got {:?}",
            report.deltas
        );
    }

    /// Cache churn (`cached-ptr` bouncing) is NOT a send storm — it's a
    /// state counter, not an outbound-packet counter, and must never
    /// trigger the verdict regardless of how big the delta is.
    #[test]
    fn test_storm_verdict_cache_churn_is_not_a_storm() {
        let mut prev = mdns_sd::Metrics::new();
        prev.insert("cached-ptr".to_string(), 0);
        let mut cur = mdns_sd::Metrics::new();
        cur.insert("cached-ptr".to_string(), 10_000);

        for threshold in [1, 100, 600, 10_000_000] {
            assert!(
                storm_verdict(&prev, &cur, threshold).is_none(),
                "cached-ptr churn alone must not be a storm at threshold {}",
                threshold
            );
        }
    }

    fn metrics(pairs: &[(&str, i64)]) -> mdns_sd::Metrics {
        let mut m = mdns_sd::Metrics::new();
        for (k, v) in pairs {
            m.insert((*k).to_string(), *v);
        }
        m
    }

    /// After a failed fetch the baseline is dropped: the next snapshot only
    /// becomes the new baseline, so a delta spanning two periods is never
    /// compared with the per-minute threshold.
    #[test]
    fn test_a_failed_fetch_drops_the_baseline() {
        let mut last = Some(metrics(&[("register-resend", 0)]));
        assert_eq!(record_sample(&mut last, None), SampleOutcome::Skipped);
        assert_eq!(last, None);
        let cur = metrics(&[("register-resend", 5000)]);
        assert_eq!(
            record_sample(&mut last, Some(cur.clone())),
            SampleOutcome::Baseline
        );
        assert_eq!(last, Some(cur));
    }

    /// A send counter that went down is a reset: the snapshot becomes the
    /// new baseline, nothing is compared, and no rate (negative or not) is
    /// reported, even if another counter jumped.
    #[test]
    fn test_a_counter_that_went_down_rebaselines() {
        let mut last = Some(metrics(&[("register-resend", 1000), ("respond", 500)]));
        let cur = metrics(&[("register-resend", 0), ("respond", 50)]);
        assert_eq!(
            record_sample(&mut last, Some(cur.clone())),
            SampleOutcome::Reset
        );
        assert_eq!(last, Some(cur));

        let mut last = Some(metrics(&[("respond", 500), ("register-resend", 0)]));
        let cur = metrics(&[("respond", 0), ("register-resend", 5000)]);
        assert_eq!(record_sample(&mut last, Some(cur)), SampleOutcome::Reset);
    }

    /// A state count going down (timers, cache sizes) is not a reset.
    #[test]
    fn test_a_state_count_going_down_is_compared() {
        let mut last = Some(metrics(&[("timer", 40), ("respond", 10)]));
        let cur = metrics(&[("timer", 5), ("respond", 20)]);
        assert_eq!(
            record_sample(&mut last, Some(cur)),
            SampleOutcome::Quiet { sends: 10 }
        );
    }
}
