//! How loud this computer is for now.
//!
//! Single Responsibility: let a call mute the outputs, lower them or mute
//! the microphone, and the find-this-computer ring unmute them, also at the
//! same time, and leave each as it was when both are over. What they were is
//! also in a file, for the next start: this one may be killed before then.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::device_settings::CallVolume;
use super::systemvolume::backend::VolumeBackend;

/// What a lowered output is lowered to, in percent (GSConnect
/// pulseaudio.js:206).
const LOWERED: i64 = 15;

/// What an output is raised to for the ring, in percent (GSConnect
/// findmyphone.js:174).
const RAISED: i64 = 85;

/// Lowering takes this many steps, this far apart.
const FADE_STEPS: i64 = 6;
const FADE_STEP: std::time::Duration = std::time::Duration::from_millis(50);

/// An output that could not be put back after the ring is tried this many
/// times more, this far apart.
const TRIES: usize = 5;
const AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(200);

/// One for the whole daemon: the outputs are shared.
#[derive(Default)]
pub struct OutputMutes {
    held: tokio::sync::Mutex<Held>,
}

/// What is to be put back.
#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Changed {
    before: BTreeMap<String, bool>,
    raised: BTreeMap<String, [Vec<i64>; 2]>,
    lowered: BTreeMap<String, [Vec<i64>; 2]>,
    microphone: Option<String>,
}

#[derive(Default)]
struct Held {
    /// Where what is to be put back is written, and what is there.
    file: Option<PathBuf>,
    written: Changed,
    /// Whether an output was muted before a call or the ring changed it.
    before: BTreeMap<String, bool>,
    /// The devices with a call, and what it does to the outputs.
    calls: BTreeMap<String, CallVolume>,
    ringing: bool,
    /// The channels of an output that is raised for the ring: before, and
    /// since.
    raised: BTreeMap<String, [Vec<i64>; 2]>,
    /// The channels of an output that is lowered: before, and since.
    lowered: BTreeMap<String, [Vec<i64>; 2]>,
    /// A call that ended during the ring leaves them lowered after it.
    stays_low: bool,
    /// The devices with a call that mutes the microphone, and the one muted
    /// for them.
    silent: BTreeSet<String>,
    microphone: Option<String>,
    /// A call that ended while another needed it muted leaves it so.
    microphone_stays: bool,
}

/// An output, its channels before, and what they are lowered to.
type Fade = (String, Vec<i64>, Vec<i64>);

impl Held {
    /// What an earlier run that was killed has left to be put back.
    fn kept_in(file: PathBuf) -> Self {
        let left = match std::fs::read(&file) {
            Ok(left) => serde_json::from_slice(&left).map_err(std::io::Error::from),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Changed::default()),
            Err(e) => Err(e),
        };
        let left = left.unwrap_or_else(|error| {
            warn!(
                error = %error,
                event = "output_mutes_unread",
                "Could not read how loud the outputs were before the last run ended"
            );
            Changed::default()
        });
        Self {
            file: Some(file),
            written: left.clone(),
            before: left.before,
            raised: left.raised,
            lowered: left.lowered,
            microphone: left.microphone,
            ..Self::default()
        }
    }

    /// Write down what is to be put back. Done before a change, or a kill in
    /// between leaves it for good.
    async fn write_down(&mut self) {
        let Some(file) = &self.file else {
            return;
        };
        let now = Changed {
            before: self.before.clone(),
            raised: self.raised.clone(),
            lowered: self.lowered.clone(),
            // One that is to stay muted is not opened by the next start.
            microphone: self.microphone.clone().filter(|_| !self.microphone_stays),
        };
        if now == self.written {
            return;
        }
        let done = if now == Changed::default() {
            tokio::fs::remove_file(file).await.map_err(Into::into)
        } else {
            crate::utils::json_file::save(file, &now).await
        };
        match done {
            Ok(()) => self.written = now,
            Err(error) => warn!(
                error = %error,
                event = "output_mutes_unwritten",
                "Could not write down how loud the outputs were"
            ),
        }
    }

    fn any(&self, change: CallVolume) -> bool {
        self.calls.values().any(|call| *call == change)
    }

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
        // One that is right already is left alone for good, unless a call
        // waits for the ring to end and mutes it then.
        let waits = self.ringing && self.any(CallVolume::Mute);
        let mut to_set = Vec::new();
        for sink in sinks {
            let now = sink.muted == Some(true);
            if now == muted && !waits {
                continue;
            }
            let is_new = !self.before.contains_key(&sink.name);
            self.before.entry(sink.name.clone()).or_insert(now);
            if now != muted {
                to_set.push((sink.name, is_new));
            }
        }
        self.write_down().await;
        for (sink, is_new) in to_set {
            if !set(volume, &sink, muted).await && is_new {
                self.before.remove(&sink);
            }
        }
    }

    /// A call or the ring is over: the outputs are as what still goes on
    /// needs them, and as they were when nothing does. Whether all could be
    /// set.
    async fn settle(&mut self, volume: &dyn VolumeBackend) -> bool {
        let mut all_done = true;
        let kept = match (self.ringing, self.any(CallVolume::Mute)) {
            (true, _) => Some(false),
            (false, true) => Some(true),
            (false, false) => None,
        };
        for (sink, before) in std::mem::take(&mut self.before) {
            let done = set(volume, &sink, kept.unwrap_or(before)).await;
            all_done &= done;
            // One that could not be put back is tried again after the next.
            if kept.is_some() || !done {
                self.before.insert(sink, before);
            }
        }
        all_done
    }

    /// Lower the outputs while a call asks for it and nothing rings, and
    /// put them back after. One the user has set since stays as it is.
    async fn level(&mut self, volume: &dyn VolumeBackend) {
        let lower = !self.ringing && (self.stays_low || self.any(CallVolume::Lower));
        if !lower && self.lowered.is_empty() {
            return;
        }
        let sinks = match volume.list_sinks().await {
            Ok(sinks) => sinks,
            Err(error) => {
                warn!(
                    error = %error,
                    event = "output_levels_list_failed",
                    "Could not read how loud the outputs are; leaving them as they are"
                );
                return;
            }
        };
        if !lower {
            for (sink, [before, since]) in std::mem::take(&mut self.lowered) {
                if sinks.iter().any(|s| s.name == sink && s.channels == since)
                    && !set_channels(volume, &sink, &before).await
                {
                    // Tried again after the next call or ring.
                    self.lowered.insert(sink, [before, since]);
                }
            }
            return;
        }
        let mut fading: Vec<Fade> = Vec::new();
        for sink in sinks {
            let Some(loudest) = sink.volume.filter(|volume| *volume > 0) else {
                continue;
            };
            let low = sink.max_volume.unwrap_or(65_536) * LOWERED / 100;
            if loudest > low && !self.lowered.contains_key(&sink.name) {
                let target: Vec<i64> = sink.channels.iter().map(|c| c * low / loudest).collect();
                fading.push((sink.name, sink.channels, target));
            }
        }
        for step in 1..=FADE_STEPS {
            if step > 1 {
                self.leave_what_was_set(volume, &mut fading).await;
            }
            let so_far = self.lowered.clone();
            for (sink, before, target) in &fading {
                let now: Vec<i64> = std::iter::zip(before, target)
                    .map(|(from, to)| from + (to - from) * step / FADE_STEPS)
                    .collect();
                self.lowered.insert(sink.clone(), [before.clone(), now]);
            }
            self.write_down().await;
            for (sink, ..) in &fading {
                let now = self.lowered[sink][1].clone();
                // What was not carried out is not what it is put back from.
                if !set_channels(volume, sink, &now).await {
                    match so_far.get(sink) {
                        Some(both) => self.lowered.insert(sink.clone(), both.clone()),
                        None => self.lowered.remove(sink),
                    };
                }
            }
            if !fading.is_empty() && step < FADE_STEPS {
                tokio::time::sleep(FADE_STEP).await;
            }
        }
    }

    /// An output the user sets while it is faded is the user's: it stays in
    /// `lowered`, so that a second call does not lower it again.
    async fn leave_what_was_set(&self, volume: &dyn VolumeBackend, fading: &mut Vec<Fade>) {
        let Ok(sinks) = volume.list_sinks().await else {
            return;
        };
        fading.retain(|(name, before, _)| {
            let ours = self.lowered.get(name).map_or(before, |[_, since]| since);
            !sinks
                .iter()
                .any(|sink| sink.name == *name && sink.channels != *ours)
        });
    }

    /// How loud they are is how loud they stay.
    fn keep_low(&mut self) {
        self.stays_low = self.ringing;
        for [before, since] in self.lowered.values_mut() {
            before.clone_from(since);
        }
    }

    /// Make every output loud enough for the ring.
    async fn raise(&mut self, volume: &dyn VolumeBackend) {
        let Ok(sinks) = volume.list_sinks().await else {
            return;
        };
        let mut to_set = Vec::new();
        for sink in sinks {
            let Some(loudest) = sink.volume else {
                continue;
            };
            let high = sink.max_volume.unwrap_or(65_536) * RAISED / 100;
            if loudest >= high || self.raised.contains_key(&sink.name) {
                continue;
            }
            let louder = |channel: &i64| match loudest {
                ..=0 => high,
                loudest => channel * high / loudest,
            };
            let raised: Vec<i64> = sink.channels.iter().map(louder).collect();
            let both = [sink.channels, raised.clone()];
            self.raised.insert(sink.name.clone(), both);
            to_set.push((sink.name, raised));
        }
        self.write_down().await;
        for (sink, raised) in to_set {
            if !set_channels(volume, &sink, &raised).await {
                self.raised.remove(&sink);
            }
        }
    }

    /// The ring is over: what it changed is as it was, and as what still goes
    /// on needs it.
    async fn put_back(&mut self, volume: &dyn VolumeBackend) {
        self.unraise(volume).await;
        let mut settled = self.settle(volume).await;
        for _ in 0..TRIES {
            if self.raised.is_empty() && settled {
                break;
            }
            tokio::time::sleep(AGAIN_AFTER).await;
            self.unraise(volume).await;
            settled = self.settle(volume).await;
        }
        self.level(volume).await;
    }

    /// Put back what was raised. One the user has set since stays as it is.
    async fn unraise(&mut self, volume: &dyn VolumeBackend) {
        if self.raised.is_empty() {
            return;
        }
        let Ok(sinks) = volume.list_sinks().await else {
            return;
        };
        for (sink, [before, since]) in std::mem::take(&mut self.raised) {
            if sinks.iter().any(|s| s.name == sink && s.channels == since)
                && !set_channels(volume, &sink, &before).await
            {
                // Tried again after the next ring.
                self.raised.insert(sink, [before, since]);
            }
        }
    }

    /// Mute the microphone while a call asks for it, and unmute it after,
    /// unless it was muted before.
    async fn hush(&mut self, volume: &dyn VolumeBackend, undo: bool) {
        let done = match (self.silent.is_empty(), self.microphone.take()) {
            (false, None) => volume.mute_microphone().await.map(|muted| {
                self.microphone = muted;
            }),
            (true, Some(microphone)) if undo && !self.microphone_stays => {
                let done = volume.unmute_microphone(&microphone).await;
                if done.is_err() {
                    // Tried again after the next call.
                    self.microphone = Some(microphone);
                }
                done
            }
            (true, _) => Ok(()),
            (false, muted) => {
                self.microphone = muted;
                Ok(())
            }
        };
        self.microphone_stays = !self.silent.is_empty() && (self.microphone_stays || !undo);
        if let Err(error) = done {
            warn!(
                error = %error,
                event = "microphone_mute_failed",
                "Could not mute or unmute the microphone"
            );
        }
    }
}

async fn set_channels(volume: &dyn VolumeBackend, sink: &str, channels: &[i64]) -> bool {
    let set = volume.set_channels(sink, channels).await;
    if let Err(error) = &set {
        warn!(
            sink = %sink,
            error = %error,
            event = "output_levels_set_failed",
            "Could not change how loud an output is"
        );
    }
    set.is_ok()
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
    /// What is to be put back is kept in `file`, and what is there already is
    /// still to be put back.
    pub(crate) fn kept_in(file: PathBuf) -> Self {
        let held = tokio::sync::Mutex::new(Held::kept_in(file));
        Self { held }
    }

    /// Put back what the last run changed, if it was killed before it could.
    pub(crate) async fn put_back(&self, volume: &dyn VolumeBackend) {
        let mut held = self.held.lock().await;
        // Whatever goes on now puts it back at its end.
        if held.written == Changed::default() || held.ringing || !held.calls.is_empty() {
            return;
        }
        // One that is not there is not waited for: by the time it is, the user
        // may want it otherwise.
        let sinks = volume.list_sinks().await;
        if let Ok(sinks) = &sinks {
            held.before
                .retain(|name, _| sinks.iter().any(|sink| sink.name == *name));
        }
        held.put_back(volume).await;
        held.hush(volume, true).await;
        if sinks.is_ok() {
            // Or the one in its place is not muted for the next call.
            held.microphone = None;
        }
        held.write_down().await;
        info!(
            event = "volume_put_back_after_a_kill",
            "Put back how loud this computer was before the last run ended"
        );
    }

    /// A call of `device_id` began, or went from ringing to talking. A
    /// failure is logged; the call goes on.
    pub(crate) async fn call(
        &self,
        volume: &dyn VolumeBackend,
        device_id: &str,
        change: CallVolume,
        microphone: bool,
    ) {
        let mut held = self.held.lock().await;
        let muted = held.any(CallVolume::Mute);
        held.calls.insert(device_id.to_string(), change);
        match (muted, held.any(CallVolume::Mute)) {
            (_, true) => held.begin(volume).await,
            (true, false) => {
                held.settle(volume).await;
            }
            (false, false) => {}
        }
        held.level(volume).await;
        if microphone {
            held.silent.insert(device_id.to_string());
            held.hush(volume, true).await;
        }
        held.write_down().await;
        info!(
            device_id = %device_id,
            outputs = ?change,
            microphone,
            event = "call_volume_changed",
            "Changed this computer's volume for a call"
        );
    }

    /// The call of `device_id` is over: put back what was changed for it
    /// (pausemusicplugin.cpp:117-126), or leave it for good.
    pub(crate) async fn end_call(&self, volume: &dyn VolumeBackend, device_id: &str, undo: bool) {
        let mut held = self.held.lock().await;
        let Some(change) = held.calls.remove(device_id) else {
            return;
        };
        if !undo {
            if change == CallVolume::Mute {
                held.before.values_mut().for_each(|muted| *muted = true);
            }
            if change == CallVolume::Lower {
                held.keep_low();
            }
        }
        held.settle(volume).await;
        held.level(volume).await;
        if held.silent.remove(device_id) {
            held.hush(volume, undo).await;
        }
        held.write_down().await;
        info!(
            device_id = %device_id,
            undo,
            event = "call_volume_put_back",
            "Call ended"
        );
    }

    /// Unmute every output for the ring (findthisdeviceplugin.cpp:46-60),
    /// and turn up the quiet ones.
    pub(crate) async fn begin_ring(&self, volume: &dyn VolumeBackend) {
        let mut held = self.held.lock().await;
        held.ringing = true;
        held.begin(volume).await;
        held.level(volume).await;
        held.raise(volume).await;
        held.write_down().await;
    }

    pub(crate) async fn end_ring(&self, volume: &dyn VolumeBackend) {
        let mut held = self.held.lock().await;
        held.ringing = false;
        held.put_back(volume).await;
        if std::mem::take(&mut held.stays_low) {
            held.keep_low();
            held.level(volume).await;
        }
        held.write_down().await;
    }

    /// The outputs muted for the call of `device_id`.
    #[cfg(test)]
    pub(crate) fn of_call(&self, device_id: &str) -> Vec<String> {
        let held = self.held.try_lock().expect("no mute is under way");
        let before = held.before.iter().filter(|(_, muted)| !**muted);
        before
            .filter(|_| held.calls.get(device_id) == Some(&CallVolume::Mute))
            .map(|(sink, _)| sink.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::systemvolume::backend::{LocalSinkState, MockBackend, SubscribeEvent};
    use super::*;
    use crate::utils::errors::Result;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use tokio::sync::mpsc::UnboundedSender;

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
                    'A' | 'B' => {
                        mutes
                            .call(v, &step.to_string(), CallVolume::Mute, false)
                            .await
                    }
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
        mutes
            .call(volume.as_ref(), "phone", CallVolume::Mute, false)
            .await;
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
        mutes
            .call(volume.as_ref(), "phone", CallVolume::Mute, false)
            .await;
        mutes.begin_ring(volume.as_ref()).await;
        mutes.end_call(volume.as_ref(), "other", false).await;
        assert!(muted(&volume).await.is_empty());
        mutes.end_call(volume.as_ref(), "phone", false).await;
        mutes.end_ring(volume.as_ref()).await;
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
        mutes.end_call(volume.as_ref(), "phone", true).await;
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
    }

    /// One output at full volume with a balance, one that is quiet already.
    async fn levels() -> Arc<MockBackend> {
        let volume = outputs();
        volume
            .set_channels("desk", &[60_000, 30_000])
            .await
            .unwrap();
        volume.set_channels("tv", &[5_000, 5_000]).await.unwrap();
        volume
    }

    async fn channels(volume: &MockBackend) -> [Vec<i64>; 2] {
        let sinks = volume.list_sinks().await.unwrap();
        ["desk", "tv"].map(|name| {
            let sink = sinks.iter().find(|sink| sink.name == name).unwrap();
            sink.channels.clone()
        })
    }

    #[tokio::test]
    async fn a_lowered_output_keeps_its_balance_and_gets_its_volume_back() {
        let (mutes, volume) = (OutputMutes::default(), levels().await);
        let v: &dyn VolumeBackend = volume.as_ref();
        let quiet = [vec![9_830, 4_915], vec![5_000, 5_000]];
        let loud = channels(&volume).await;
        mutes.call(v, "a", CallVolume::Lower, false).await;
        assert_eq!(channels(&volume).await, quiet);
        // A second call that lowers holds it.
        mutes.call(v, "b", CallVolume::Lower, false).await;
        mutes.end_call(v, "a", true).await;
        assert_eq!(channels(&volume).await, quiet);
        // The ring is heard at the volume there was, or louder.
        mutes.begin_ring(v).await;
        let rings = [loud[0].clone(), vec![55_705, 55_705]];
        assert_eq!(channels(&volume).await, rings);
        mutes.end_ring(v).await;
        assert_eq!(channels(&volume).await, quiet);
        mutes.end_call(v, "b", true).await;
        assert_eq!(channels(&volume).await, loud);
    }

    #[tokio::test]
    async fn a_volume_the_user_sets_during_a_call_stays() {
        let (mutes, volume) = (OutputMutes::default(), levels().await);
        let v: &dyn VolumeBackend = volume.as_ref();
        mutes.call(v, "a", CallVolume::Lower, false).await;
        volume
            .set_channels("desk", &[20_000, 20_000])
            .await
            .unwrap();
        mutes.end_call(v, "a", true).await;
        assert_eq!(channels(&volume).await[0], [20_000, 20_000]);
        // Not to be put back: it stays low.
        mutes.call(v, "a", CallVolume::Lower, false).await;
        mutes.end_call(v, "a", false).await;
        assert_eq!(channels(&volume).await[0], [9_830, 9_830]);
    }

    #[tokio::test]
    async fn a_microphone_is_unmuted_after_the_last_call_if_a_call_muted_it() {
        use std::sync::atomic::Ordering::SeqCst;
        let (mutes, volume) = (OutputMutes::default(), outputs());
        let v: &dyn VolumeBackend = volume.as_ref();
        for muted_before in [false, true] {
            volume.microphone_muted.store(muted_before, SeqCst);
            for phone in ["a", "b"] {
                mutes.call(v, phone, CallVolume::Keep, true).await;
            }
            mutes.end_call(v, "a", true).await;
            assert!(volume.microphone_muted.load(SeqCst));
            mutes.end_call(v, "b", true).await;
            assert_eq!(volume.microphone_muted.load(SeqCst), muted_before);
        }
        volume.microphone_muted.store(false, SeqCst);
        mutes.call(v, "a", CallVolume::Keep, true).await;
        mutes.end_call(v, "a", false).await;
        assert!(volume.microphone_muted.load(SeqCst));
    }

    #[tokio::test]
    async fn a_microphone_one_call_leaves_muted_stays_so_after_the_others() {
        use std::sync::atomic::Ordering::SeqCst;
        let (mutes, volume) = (OutputMutes::default(), outputs());
        let v: &dyn VolumeBackend = volume.as_ref();
        for (undo_a, undo_b) in [(false, true), (true, false), (true, true)] {
            volume.microphone_muted.store(false, SeqCst);
            for phone in ["a", "b"] {
                mutes.call(v, phone, CallVolume::Keep, true).await;
            }
            mutes.end_call(v, "a", undo_a).await;
            mutes.end_call(v, "b", undo_b).await;
            let stays = !(undo_a && undo_b);
            assert_eq!(volume.microphone_muted.load(SeqCst), stays);
        }
    }

    #[tokio::test]
    async fn an_output_lowered_only_halfway_gets_its_volume_back_too() {
        use std::sync::atomic::Ordering::SeqCst;
        for steps in [0, 1, 3] {
            let (mutes, volume) = (OutputMutes::default(), levels().await);
            let v: &dyn VolumeBackend = volume.as_ref();
            let loud = channels(&volume).await;
            volume.channel_changes_left.store(steps, SeqCst);
            mutes.call(v, "a", CallVolume::Lower, false).await;
            assert_eq!(channels(&volume).await == loud, steps == 0);
            volume.channel_changes_left.store(usize::MAX, SeqCst);
            mutes.end_call(v, "a", true).await;
            assert_eq!(channels(&volume).await, loud, "after {steps} steps");
        }
    }

    #[tokio::test]
    async fn an_output_left_low_during_a_ring_is_low_after_it() {
        for undo in [false, true] {
            let (mutes, volume) = (OutputMutes::default(), levels().await);
            let v: &dyn VolumeBackend = volume.as_ref();
            let loud = channels(&volume).await;
            mutes.call(v, "a", CallVolume::Lower, false).await;
            let low = channels(&volume).await;
            mutes.begin_ring(v).await;
            mutes.end_call(v, "a", undo).await;
            assert_eq!(channels(&volume).await[0], loud[0], "the ring is heard");
            mutes.end_ring(v).await;
            let after = if undo { &loud } else { &low };
            assert_eq!(&channels(&volume).await, after);
            // It is over: the next ring and call start from there.
            mutes.begin_ring(v).await;
            mutes.end_ring(v).await;
            mutes.call(v, "b", CallVolume::Keep, false).await;
            mutes.end_call(v, "b", true).await;
            assert_eq!(&channels(&volume).await, after);
        }
    }

    #[tokio::test]
    async fn a_volume_the_user_sets_while_it_is_lowered_stays() {
        let (mutes, volume) = (OutputMutes::default(), levels().await);
        let v: &dyn VolumeBackend = volume.as_ref();
        let user = async {
            tokio::time::sleep(FADE_STEP * 5 / 2).await;
            volume.set_channels("desk", &[50_000, 1]).await.unwrap();
        };
        tokio::join!(mutes.call(v, "a", CallVolume::Lower, false), user);
        assert_eq!(channels(&volume).await[0], [50_000, 1]);
        mutes.call(v, "b", CallVolume::Lower, false).await;
        assert_eq!(channels(&volume).await[0], [50_000, 1]);
        mutes.end_call(v, "b", true).await;
        mutes.end_call(v, "a", true).await;
        assert_eq!(channels(&volume).await[0], [50_000, 1]);
    }

    #[tokio::test]
    async fn what_could_not_be_put_back_is_after_the_next_call() {
        use std::sync::atomic::Ordering::SeqCst;
        let (mutes, volume) = (OutputMutes::default(), levels().await);
        let v: &dyn VolumeBackend = volume.as_ref();
        let loud = channels(&volume).await;
        for change in [CallVolume::Lower, CallVolume::Mute] {
            mutes.call(v, "a", change, true).await;
            volume.channel_changes_left.store(0, SeqCst);
            volume.keeps_mutes.store(true, SeqCst);
            mutes.end_call(v, "a", true).await;
            assert!(volume.microphone_muted.load(SeqCst));
            match change {
                CallVolume::Lower => assert_ne!(channels(&volume).await, loud),
                _ => assert_eq!(muted(&volume).await, ["tv", "desk"]),
            }
            volume.channel_changes_left.store(usize::MAX, SeqCst);
            volume.keeps_mutes.store(false, SeqCst);
            mutes.call(v, "a", CallVolume::Keep, true).await;
            mutes.end_call(v, "a", true).await;
            assert!(!volume.microphone_muted.load(SeqCst));
            assert_eq!(channels(&volume).await, loud);
            assert_eq!(muted(&volume).await, ["tv"]);
        }
    }

    /// The daemon may be ending, so there is no later.
    #[tokio::test(start_paused = true)]
    async fn outputs_that_are_not_put_back_at_once_are_a_moment_later() {
        use std::sync::atomic::Ordering::SeqCst;
        let (mutes, volume) = (OutputMutes::default(), levels().await);
        let v: &dyn VolumeBackend = volume.as_ref();
        volume
            .set_channels("desk", &[20_000, 10_000])
            .await
            .unwrap();
        let before = (channels(&volume).await, muted(&volume).await);
        for fails in ["levels", "mutes", "all"] {
            mutes.begin_ring(v).await;
            assert_ne!(channels(&volume).await, before.0);
            match fails {
                "levels" => volume.channel_changes_left.store(0, SeqCst),
                "mutes" => volume.keeps_mutes.store(true, SeqCst),
                _ => volume.set_available(false),
            }
            let works_again = async {
                tokio::time::sleep(AGAIN_AFTER * 2).await;
                volume.channel_changes_left.store(usize::MAX, SeqCst);
                volume.keeps_mutes.store(false, SeqCst);
                volume.set_available(true);
            };
            tokio::join!(mutes.end_ring(v), works_again);
            let after = (channels(&volume).await, muted(&volume).await);
            assert_eq!(after, before, "{fails}");
        }
        // Also muted again for a call that goes on.
        mutes.call(v, "a", CallVolume::Mute, true).await;
        mutes.begin_ring(v).await;
        assert!(muted(&volume).await.is_empty());
        volume.keeps_mutes.store(true, SeqCst);
        let works_again = async {
            tokio::time::sleep(AGAIN_AFTER * 2).await;
            volume.keeps_mutes.store(false, SeqCst);
        };
        tokio::join!(mutes.end_ring(v), works_again);
        assert_eq!(muted(&volume).await, ["tv", "desk"]);
        mutes.end_call(v, "a", true).await;
        // It does not wait for one that never comes back.
        mutes.begin_ring(v).await;
        volume.set_available(false);
        mutes.end_ring(v).await;
    }

    #[tokio::test]
    async fn a_quiet_output_is_turned_up_for_the_ring() {
        let (mutes, volume) = (OutputMutes::default(), levels().await);
        let v: &dyn VolumeBackend = volume.as_ref();
        volume
            .set_channels("desk", &[20_000, 10_000])
            .await
            .unwrap();
        volume.set_channels("tv", &[0, 0]).await.unwrap();
        mutes.begin_ring(v).await;
        let loud = [vec![55_705, 27_852], vec![55_705, 55_705]];
        assert_eq!(channels(&volume).await, loud);
        // Turned down by the user while it rings.
        volume.set_channels("tv", &[9, 9]).await.unwrap();
        mutes.end_ring(v).await;
        assert_eq!(channels(&volume).await, [vec![20_000, 10_000], vec![9, 9]]);
        // One that is loud enough is left alone.
        volume.set_channels("desk", &[60_000, 1]).await.unwrap();
        mutes.begin_ring(v).await;
        assert_eq!(channels(&volume).await[0], [60_000, 1]);
        mutes.end_ring(v).await;

        // Lowered for a call, it rings, and is as low again after.
        mutes.call(v, "a", CallVolume::Lower, false).await;
        let low = channels(&volume).await;
        mutes.begin_ring(v).await;
        assert_eq!(channels(&volume).await[0], [60_000, 1]);
        mutes.end_ring(v).await;
        assert_eq!(channels(&volume).await, low);
    }

    /// The volumes before the daemon was killed while `goes_on`, and after the
    /// next start.
    async fn killed(goes_on: impl AsyncFn(&OutputMutes, &MockBackend)) {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("volumes.json");
        let volume = levels().await;
        volume.set_muted("tv", true).await.unwrap();
        let before = (muted(&volume).await, channels(&volume).await);

        let run = OutputMutes::kept_in(file.clone());
        goes_on(&run, &volume).await;
        let during = (muted(&volume).await, channels(&volume).await);
        assert_ne!(before, during);
        drop(run);
        OutputMutes::kept_in(file.clone()).put_back(&*volume).await;
        assert_eq!((muted(&volume).await, channels(&volume).await), before);
        assert!(!volume.microphone_muted.load(Ordering::SeqCst));
        assert!(!file.exists(), "nothing is left to do");

        // It is put back once: from here on it is the user's.
        volume.set_muted("tv", false).await.unwrap();
        OutputMutes::kept_in(file).put_back(&*volume).await;
        assert!(muted(&volume).await.is_empty());
    }

    #[tokio::test]
    async fn a_kill_during_a_ring_or_a_call_leaves_nothing_changed() {
        killed(async |run, volume| run.begin_ring(volume).await).await;
        for change in [CallVolume::Mute, CallVolume::Lower] {
            killed(async |run, volume| run.call(volume, "phone", change, true).await).await;
        }
        killed(async |run, volume| {
            run.call(volume, "phone", CallVolume::Mute, true).await;
            run.begin_ring(volume).await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_kill_halfway_down_leaves_nothing_changed() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("volumes.json");
        let volume = levels().await;
        let loud = channels(&volume).await;
        let run = OutputMutes::kept_in(file.clone());
        {
            let call = run.call(&*volume, "phone", CallVolume::Lower, false);
            let halfway = async {
                while channels(&volume).await == loud {
                    tokio::time::sleep(FADE_STEP / 10).await;
                }
            };
            tokio::select! {
                () = call => panic!("it was lowered before anybody looked"),
                () = halfway => {}
            }
        }
        OutputMutes::kept_in(file).put_back(&*volume).await;
        assert_eq!(channels(&volume).await, loud);
    }

    #[tokio::test]
    async fn a_microphone_is_opened_only_if_it_was_to_be() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("volumes.json");
        let is_muted = |volume: &MockBackend| volume.microphone_muted.load(Ordering::SeqCst);
        let volume = outputs();
        let run = OutputMutes::kept_in(file.clone());
        for phone in ["a", "b"] {
            run.call(&*volume, phone, CallVolume::Keep, true).await;
        }
        run.end_call(&*volume, "a", false).await;
        OutputMutes::kept_in(file.clone()).put_back(&*volume).await;
        assert!(is_muted(&volume), "the first call was not to be undone");

        // It was unplugged, and another one is there now.
        let volume = outputs();
        let run = OutputMutes::kept_in(file.clone());
        run.call(&*volume, "a", CallVolume::Keep, true).await;
        volume.keeps_mutes.store(true, Ordering::SeqCst);
        let run = OutputMutes::kept_in(file);
        run.put_back(&*volume).await;
        volume.microphone_muted.store(false, Ordering::SeqCst);
        run.call(&*volume, "a", CallVolume::Keep, true).await;
        assert!(is_muted(&volume));
    }

    /// Changes it only as long as it is written down how it was.
    struct Witness {
        volume: Arc<MockBackend>,
        file: PathBuf,
    }

    impl Witness {
        fn wrote_down(&self, what: &str, sink: &str) {
            let written = std::fs::read(&self.file).unwrap_or_default();
            let written: serde_json::Value = serde_json::from_slice(&written).unwrap_or_default();
            assert!(!written[what][sink].is_null(), "{what} of {sink}");
        }
    }

    #[async_trait::async_trait]
    impl VolumeBackend for Witness {
        fn name(&self) -> &str {
            "witness"
        }
        fn is_available(&self) -> bool {
            true
        }
        async fn list_sinks(&self) -> Result<Vec<LocalSinkState>> {
            self.volume.list_sinks().await
        }
        async fn set_volume(&self, name: &str, volume: i64) -> Result<()> {
            self.volume.set_volume(name, volume).await
        }
        async fn set_channels(&self, name: &str, channels: &[i64]) -> Result<()> {
            self.wrote_down("raised", name);
            self.volume.set_channels(name, channels).await
        }
        async fn mute_microphone(&self) -> Result<Option<String>> {
            self.volume.mute_microphone().await
        }
        async fn unmute_microphone(&self, name: &str) -> Result<()> {
            self.volume.unmute_microphone(name).await
        }
        async fn set_muted(&self, name: &str, muted: bool) -> Result<()> {
            self.wrote_down("before", name);
            self.volume.set_muted(name, muted).await
        }
        async fn set_default(&self, name: &str, enabled: bool) -> Result<()> {
            self.volume.set_default(name, enabled).await
        }
        async fn start_subscribe(&self, tx: UnboundedSender<SubscribeEvent>) -> Result<()> {
            self.volume.start_subscribe(tx).await
        }
    }

    #[tokio::test]
    async fn it_is_written_down_before_it_is_changed() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("volumes.json");
        let volume = levels().await;
        volume.set_muted("tv", true).await.unwrap();
        let witness = Witness {
            volume: volume.clone(),
            file: file.clone(),
        };
        let run = OutputMutes::kept_in(file);
        run.begin_ring(&witness).await;
        assert!(muted(&volume).await.is_empty());
    }

    /// An output that was unplugged, or a sound server that is not up yet.
    #[tokio::test]
    async fn what_cannot_be_put_back_at_the_start() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("volumes.json");
        let volume = outputs();
        let run = OutputMutes::kept_in(file.clone());
        run.begin_ring(&*volume).await;
        volume.set_available(false);
        volume.keeps_mutes.store(true, Ordering::SeqCst);
        let run = OutputMutes::kept_in(file.clone());
        run.put_back(&*volume).await;
        assert!(file.exists(), "not forgotten");
        volume.set_available(true);
        volume.keeps_mutes.store(false, Ordering::SeqCst);
        run.begin_ring(&*volume).await;
        run.end_ring(&*volume).await;
        assert_eq!(muted(&volume).await, ["tv"]);

        run.begin_ring(&*volume).await;
        let all = volume.sinks.lock().unwrap().clone();
        volume.with_sinks(vec![]);
        OutputMutes::kept_in(file.clone()).put_back(&*volume).await;
        assert!(!file.exists());
        volume.with_sinks(all);
        assert!(muted(&volume).await.is_empty());
    }

    /// What is not known is not guessed, and does not stop anything.
    #[tokio::test]
    async fn a_file_that_cannot_be_read_changes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("volumes.json");
        std::fs::write(&file, "{").unwrap();
        let volume = outputs();
        let run = OutputMutes::kept_in(file.clone());
        run.put_back(&*volume).await;
        assert_eq!(muted(&volume).await, ["tv"]);
        run.begin_ring(&*volume).await;
        run.end_ring(&*volume).await;
        assert_eq!(muted(&volume).await, ["tv"]);
        assert!(!file.exists());
    }
}
