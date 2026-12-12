//! Which outputs of this computer are muted or unmuted for now.
//!
//! Single Responsibility: let a call mute the outputs and the
//! find-this-computer ring unmute them, also at the same time, and leave
//! each output as it was when both are over.

use std::collections::{BTreeMap, BTreeSet};

use tracing::{info, warn};

use super::systemvolume::backend::VolumeBackend;

/// One for the whole daemon: the outputs are shared.
#[derive(Default)]
pub struct OutputMutes {
    held: tokio::sync::Mutex<Held>,
}

#[derive(Default)]
struct Held {
    /// Whether an output was muted before a call or the ring changed it.
    before: BTreeMap<String, bool>,
    /// The devices with a call that mutes.
    calls: BTreeSet<String>,
    ringing: bool,
}

impl Held {
    /// Note how every output is, and mute or unmute them for what goes on:
    /// the ring is heard, also over a call.
    async fn begin(&mut self, volume: &dyn VolumeBackend) {
        let muted = !self.ringing;
        let sinks = match volume.list_sinks().await {
            Ok(sinks) => sinks,
            Err(error) => {
                warn!(
                    error = %error,
                    event = "output_mutes_list_failed",
                    "Could not read which outputs are muted; leaving them as they are"
                );
                return;
            }
        };
        for sink in sinks {
            let now = sink.muted == Some(true);
            let changed = if now == muted {
                // One that is right already is left alone for good, unless
                // a call waits for the ring to end and mutes it then.
                self.ringing && !self.calls.is_empty()
            } else {
                set(volume, &sink.name, muted).await
            };
            if changed {
                self.before.entry(sink.name).or_insert(now);
            }
        }
    }

    /// A call or the ring is over: the outputs are as what still goes on
    /// needs them, and as they were when nothing does.
    async fn settle(&mut self, volume: &dyn VolumeBackend) {
        let kept = match (self.ringing, self.calls.is_empty()) {
            (true, _) => Some(false),
            (false, false) => Some(true),
            (false, true) => None,
        };
        for (sink, before) in &self.before {
            set(volume, sink, kept.unwrap_or(*before)).await;
        }
        if kept.is_none() {
            self.before.clear();
        }
    }
}

async fn set(volume: &dyn VolumeBackend, sink: &str, muted: bool) -> bool {
    match volume.set_muted(sink, muted).await {
        Ok(()) => true,
        Err(error) => {
            warn!(
                sink = %sink,
                muted,
                error = %error,
                event = "output_mutes_set_failed",
                "Could not mute or unmute an output"
            );
            false
        }
    }
}

impl OutputMutes {
    /// A call of `device_id` began: mute every output
    /// (pausemusicplugin.cpp:48-57). A failure is logged; the call goes on.
    pub(crate) async fn begin_call(&self, volume: &dyn VolumeBackend, device_id: &str) {
        let mut held = self.held.lock().await;
        held.calls.insert(device_id.to_string());
        held.begin(volume).await;
        info!(
            device_id = %device_id,
            event = "pausemusic_muted",
            "Call started, muted this computer"
        );
    }

    /// The call of `device_id` is over: put back what was muted for it
    /// (pausemusicplugin.cpp:117-126), or leave it muted for good.
    pub(crate) async fn end_call(&self, volume: &dyn VolumeBackend, device_id: &str, undo: bool) {
        let mut held = self.held.lock().await;
        if !held.calls.remove(device_id) {
            return;
        }
        if !undo {
            held.before.values_mut().for_each(|muted| *muted = true);
        }
        held.settle(volume).await;
        info!(
            device_id = %device_id,
            undo,
            event = "pausemusic_unmuted",
            "Call ended"
        );
    }

    /// Unmute every output for the ring (findthisdeviceplugin.cpp:46-60).
    pub(crate) async fn begin_ring(&self, volume: &dyn VolumeBackend) {
        let mut held = self.held.lock().await;
        held.ringing = true;
        held.begin(volume).await;
    }

    pub(crate) async fn end_ring(&self, volume: &dyn VolumeBackend) {
        let mut held = self.held.lock().await;
        held.ringing = false;
        held.settle(volume).await;
    }

    /// The outputs muted for the call of `device_id`.
    #[cfg(test)]
    pub(crate) fn of_call(&self, device_id: &str) -> Vec<String> {
        let held = self.held.try_lock().expect("no mute is under way");
        let before = held.before.iter().filter(|(_, muted)| !**muted);
        before
            .filter(|_| held.calls.contains(device_id))
            .map(|(sink, _)| sink.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::systemvolume::backend::{LocalSinkState, MockBackend};
    use super::*;
    use std::sync::Arc;

    /// "tv" was muted by the user, "desk" was not.
    fn outputs() -> Arc<MockBackend> {
        let volume = MockBackend::new();
        volume.with_sinks(
            [("tv", true), ("desk", false)]
                .map(|(name, muted)| LocalSinkState {
                    name: name.to_string(),
                    muted: Some(muted),
                    ..Default::default()
                })
                .to_vec(),
        );
        volume
    }

    async fn muted(volume: &MockBackend) -> Vec<String> {
        let sinks = volume.list_sinks().await.unwrap();
        let muted = sinks.into_iter().filter(|s| s.muted == Some(true));
        muted.map(|s| s.name).collect()
    }

    #[tokio::test]
    async fn a_ring_is_heard_and_leaves_the_outputs_as_they_were() {
        let (mutes, volume) = (OutputMutes::default(), outputs());
        mutes.begin_ring(volume.as_ref()).await;
        assert!(muted(&volume).await.is_empty());
        mutes.end_ring(volume.as_ref()).await;
        assert_eq!(muted(&volume).await, ["tv"]);
        // Nothing is left for a later ring to mute.
        volume.set_muted("tv", false).await.unwrap();
        mutes.begin_ring(volume.as_ref()).await;
        mutes.end_ring(volume.as_ref()).await;
        assert!(muted(&volume).await.is_empty());
    }

    /// Every way calls of two phones (A, B) and a ring (R) can overlap;
    /// the small letter ends it.
    #[tokio::test]
    async fn calls_and_a_ring_together_leave_the_outputs_as_they_were() {
        fn orders(open: &str, left: &str, so_far: String, all: &mut Vec<String>) {
            if open.is_empty() && left.is_empty() {
                all.push(so_far);
                return;
            }
            for c in left.chars() {
                let began = format!("{open}{}", c.to_ascii_lowercase());
                orders(&began, &left.replace(c, ""), format!("{so_far}{c}"), all);
            }
            for c in open.chars() {
                orders(&open.replace(c, ""), left, format!("{so_far}{c}"), all);
            }
        }
        let mut all = Vec::new();
        orders("", "ABR", String::new(), &mut all);
        assert_eq!(all.len(), 90);
        for order in all {
            let (mutes, volume) = (OutputMutes::default(), outputs());
            let v: &dyn VolumeBackend = volume.as_ref();
            let (mut calls, mut ringing) = (0, false);
            for step in order.chars() {
                match step {
                    'A' | 'B' => mutes.begin_call(v, &step.to_string()).await,
                    'a' | 'b' => {
                        let phone = step.to_ascii_uppercase().to_string();
                        mutes.end_call(v, &phone, true).await;
                    }
                    'R' => mutes.begin_ring(v).await,
                    _ => mutes.end_ring(v).await,
                }
                match step {
                    'A' | 'B' => calls += 1,
                    'a' | 'b' => calls -= 1,
                    _ => ringing = step == 'R',
                }
                let now = muted(&volume).await;
                if calls == 0 && !ringing {
                    assert_eq!(now, ["tv"], "{order} at {step}");
                } else if !ringing {
                    assert_eq!(now, ["tv", "desk"], "{order} at {step}: a call goes on");
                } else {
                    assert!(now.is_empty(), "{order} at {step}: it rings");
                }
            }
        }
    }

    /// An output nothing had to change stays the user's to change.
    #[tokio::test]
    async fn an_output_that_was_right_already_is_left_alone() {
        let (mutes, volume) = (OutputMutes::default(), outputs());
        mutes.begin_call(volume.as_ref(), "phone").await;
        volume.set_muted("tv", false).await.unwrap();
        mutes.end_call(volume.as_ref(), "phone", true).await;
        assert!(muted(&volume).await.is_empty());
        mutes.begin_ring(volume.as_ref()).await;
        volume.set_muted("desk", true).await.unwrap();
        mutes.end_ring(volume.as_ref()).await;
        assert_eq!(muted(&volume).await, ["desk"]);
    }

    /// A call that is not to be undone stays muted, also when it ended
    /// during a ring. A device without a call ends nothing.
    #[tokio::test]
    async fn a_call_that_is_not_undone_stays_muted() {
        let (mutes, volume) = (OutputMutes::default(), outputs());
        mutes.begin_call(volume.as_ref(), "phone").await;
        mutes.begin_ring(volume.as_ref()).await;
        mutes.end_call(volume.as_ref(), "other", false).await;
        assert!(muted(&volume).await.is_empty());
        mutes.end_call(volume.as_ref(), "phone", false).await;
        mutes.end_ring(volume.as_ref()).await;
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
        mutes.end_call(volume.as_ref(), "phone", true).await;
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
    }
}
