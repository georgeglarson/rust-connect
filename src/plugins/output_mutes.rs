//! Which outputs of this computer are muted or unmuted for now.
//!
//! Single Responsibility: let a call mute the outputs and the
//! find-this-computer ring unmute them, also at the same time, and leave
//! each output as it was when both are over.

use std::collections::HashMap;

use tracing::{info, warn};

use super::systemvolume::backend::VolumeBackend;

/// One for the whole daemon: the outputs are shared.
#[derive(Default)]
pub struct OutputMutes {
    held: tokio::sync::Mutex<Held>,
}

#[derive(Default)]
struct Held {
    /// device → the outputs muted for its call.
    calls: HashMap<String, Vec<String>>,
    /// The outputs the ring unmuted, to be muted again after it.
    ring: Vec<String>,
}

impl OutputMutes {
    /// A call of `device_id` began: mute what is not muted
    /// (pausemusicplugin.cpp:48-57). What cannot be muted is logged; a call
    /// goes on without.
    pub(crate) async fn begin_call(&self, volume: &dyn VolumeBackend, device_id: &str) {
        let mut held = self.held.lock().await;
        let sinks = match volume.list_sinks().await {
            Ok(sinks) => sinks,
            Err(error) => {
                warn!(
                    device_id = %device_id,
                    error = %error,
                    event = "pausemusic_list_sinks_failed",
                    "Cannot list sinks for mute"
                );
                return;
            }
        };
        let mut muted = Vec::new();
        for sink in sinks {
            if sink.muted == Some(true) {
                continue;
            }
            if let Err(error) = volume.set_muted(&sink.name, true).await {
                warn!(
                    device_id = %device_id,
                    sink = %sink.name,
                    error = %error,
                    event = "pausemusic_mute_failed",
                    "Could not mute an output for a call"
                );
            } else if !held.ring.contains(&sink.name) {
                // One the ring unmuted was muted before the call, or is
                // in `calls` already.
                muted.push(sink.name);
            }
        }
        if muted.is_empty() {
            return;
        }
        info!(
            device_id = %device_id,
            sinks = ?muted,
            event = "pausemusic_muted",
            "Call started, muted system audio sinks"
        );
        let recorded = held.calls.entry(device_id.to_string()).or_default();
        for name in muted {
            if !recorded.contains(&name) {
                recorded.push(name);
            }
        }
    }

    /// The call of `device_id` is over: unmute what was muted for it, or
    /// with no `volume` only forget it. Forgotten whether or not it could be
    /// unmuted (pausemusicplugin.cpp:117-126).
    pub(crate) async fn end_call(&self, volume: Option<&dyn VolumeBackend>, device_id: &str) {
        let mut held = self.held.lock().await;
        let sinks = held.calls.remove(device_id).unwrap_or_default();
        let Some(volume) = volume.filter(|_| !sinks.is_empty()) else {
            return;
        };
        info!(
            device_id = %device_id,
            sinks = ?sinks,
            event = "pausemusic_unmuted",
            "Call ended, unmuting sinks we muted"
        );
        // Only the call had these muted, so a ring does not mute them again.
        held.ring.retain(|sink| !sinks.contains(sink));
        for sink in &sinks {
            if let Err(error) = volume.set_muted(sink, false).await {
                warn!(
                    device_id = %device_id,
                    sink = %sink,
                    error = %error,
                    event = "pausemusic_unmute_failed",
                    "The call ended, but an output stayed muted"
                );
            }
        }
    }

    /// Unmute every muted output for the ring, as
    /// findthisdeviceplugin.cpp:46-60.
    pub(crate) async fn begin_ring(&self, volume: &dyn VolumeBackend) {
        let mut held = self.held.lock().await;
        let sinks = match volume.list_sinks().await {
            Ok(sinks) => sinks,
            Err(error) => {
                warn!(
                    error = %error,
                    event = "findthisdevice_get_mute_failed",
                    "Could not read which outputs are muted; ringing without unmuting"
                );
                return;
            }
        };
        for sink in sinks.into_iter().filter(|s| s.muted == Some(true)) {
            match volume.set_muted(&sink.name, false).await {
                Ok(()) => held.ring.push(sink.name),
                Err(error) => warn!(
                    sink = %sink.name,
                    error = %error,
                    event = "findthisdevice_unmute_failed",
                    "Could not unmute an output; the ring may be silent"
                ),
            }
        }
    }

    /// The ring is over: mute again what it unmuted.
    pub(crate) async fn end_ring(&self, volume: &dyn VolumeBackend) {
        let mut held = self.held.lock().await;
        for sink in std::mem::take(&mut held.ring) {
            if let Err(error) = volume.set_muted(&sink, true).await {
                warn!(
                    sink = %sink,
                    error = %error,
                    event = "findthisdevice_remute_failed",
                    "Could not mute an output again after ringing"
                );
            }
        }
    }

    /// The outputs muted for the call of `device_id`.
    #[cfg(test)]
    pub(crate) fn of_call(&self, device_id: &str) -> Vec<String> {
        let held = self.held.try_lock().expect("no mute is under way");
        held.calls.get(device_id).cloned().unwrap_or_default()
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

    /// Every order in which a call and a ring can overlap.
    #[tokio::test]
    async fn a_call_and_a_ring_together_leave_the_outputs_as_they_were() {
        for order in ["CRcr", "CRrc", "RCrc", "RCcr", "CRCcr", "RCCrc"] {
            let (mutes, volume) = (OutputMutes::default(), outputs());
            let v: &dyn VolumeBackend = volume.as_ref();
            for step in order.chars() {
                match step {
                    'C' => mutes.begin_call(v, "phone").await,
                    'c' => mutes.end_call(Some(v), "phone").await,
                    'R' => mutes.begin_ring(v).await,
                    _ => mutes.end_ring(v).await,
                }
            }
            assert_eq!(muted(&volume).await, ["tv"], "{order}");
        }
    }

    /// During a call that goes on, what it muted is muted again.
    #[tokio::test]
    async fn the_call_is_quiet_again_after_a_ring() {
        let (mutes, volume) = (OutputMutes::default(), outputs());
        mutes.begin_call(volume.as_ref(), "phone").await;
        mutes.begin_ring(volume.as_ref()).await;
        assert!(muted(&volume).await.is_empty());
        mutes.end_ring(volume.as_ref()).await;
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
    }

    /// A call that is not to be undone stays muted, also when it ended
    /// during a ring.
    #[tokio::test]
    async fn a_forgotten_call_stays_muted() {
        let (mutes, volume) = (OutputMutes::default(), outputs());
        mutes.begin_call(volume.as_ref(), "phone").await;
        mutes.begin_ring(volume.as_ref()).await;
        mutes.end_call(None, "phone").await;
        mutes.end_ring(volume.as_ref()).await;
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
        mutes.end_call(Some(volume.as_ref()), "phone").await;
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
    }
}
