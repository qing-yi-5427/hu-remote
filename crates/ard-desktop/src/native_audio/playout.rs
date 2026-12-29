//! Carry a timestamp through variable-sized device reads, concealment,
//! reserve rebuilds and latency-cap discards.

use super::{AudioDiagnostics, Stereo};
use ard_core::hp_media::{AUDIO_RATE, AUDIO_SAMPLES, AudioArrival, AvSync, MediaStamp, PcmRing};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(super) fn duration(samples: u64) -> Duration {
    Duration::from_nanos(samples.saturating_mul(1_000_000_000) / u64::from(AUDIO_RATE))
}

pub(super) fn gain(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[derive(Clone, Copy)]
struct Marker {
    first: u64,
    stamp: Option<MediaStamp>,
}

impl Marker {
    fn at(self, sample: u64) -> Option<MediaStamp> {
        let offset = sample.checked_sub(self.first)?;
        if offset >= AUDIO_SAMPLES as u64 {
            return None;
        }
        let mut stamp = self.stamp?;
        stamp.media_at = stamp.media_at.checked_add(duration(offset))?;
        stamp.sender_ntp = stamp
            .sender_ntp
            .map(|n| n.wrapping_add((offset << 32) / u64::from(AUDIO_RATE)));
        Some(stamp)
    }
}

pub(super) struct Playout {
    ring: PcmRing,
    #[cfg(feature = "qa")]
    cleared: u64,
    #[cfg(feature = "qa")]
    pub(super) trial: Option<super::trim::Trial>,
    marks: VecDeque<Marker>,
    device: VecDeque<Marker>,
    sync: AvSync,
    last_heard: Option<Instant>,
}

impl Default for Playout {
    fn default() -> Self {
        Self {
            ring: PcmRing::default(),
            #[cfg(feature = "qa")]
            cleared: 0,
            #[cfg(feature = "qa")]
            trial: None,
            marks: VecDeque::with_capacity(32),
            device: VecDeque::with_capacity(32),
            sync: AvSync::default(),
            last_heard: None,
        }
    }
}

impl Playout {
    #[cfg(feature = "qa")]
    pub(super) fn balance(&self) -> super::terminal::Pcm {
        super::terminal::Pcm::new(&self.ring, self.cleared)
    }

    pub fn reset(&mut self) {
        #[cfg(feature = "qa")]
        {
            self.cleared += self.ring.queued() as u64;
        }
        self.ring.reset();
        self.marks.clear();
        self.reset_clock();
    }

    pub(super) fn reset_clock(&mut self) {
        #[cfg(feature = "qa")]
        if self.ring.stats.written != 0
            && let Some(trial) = &mut self.trial
        {
            trial.discontinuity();
        }
        self.device.clear();
        self.sync = AvSync::default();
        self.last_heard = None;
    }

    pub fn shown(&mut self, stamp: MediaStamp, at: Instant) {
        self.sync.shown(stamp, at);
    }

    fn first(&self) -> u64 {
        self.ring.stats.written - self.ring.queued() as u64
    }

    fn trim(&mut self) {
        let first = self.first();
        while self
            .marks
            .front()
            .is_some_and(|m| m.first + AUDIO_SAMPLES as u64 <= first)
        {
            self.marks.pop_front();
        }
    }

    pub fn observe_arrival(&mut self, arrival: AudioArrival) {
        self.ring.observe_arrival(arrival);
    }

    pub fn write(&mut self, samples: &[Stereo; AUDIO_SAMPLES], stamp: Option<MediaStamp>) {
        self.marks.push_back(Marker {
            first: self.ring.stats.written,
            stamp,
        });
        #[cfg(feature = "qa")]
        let before = self.ring.stats.dropped;
        self.ring.write(samples);
        #[cfg(feature = "qa")]
        if self.ring.stats.dropped != before
            && let Some(t) = &mut self.trial
        {
            t.discontinuity();
        }
        self.trim();
    }

    pub fn conceal(&mut self, count: usize) {
        for _ in 0..count {
            self.write(&[[0.0; 2]; AUDIO_SAMPLES], None);
        }
    }

    #[cfg(feature = "qa")]
    pub(super) fn playing_queue(&self) -> Option<usize> {
        self.ring.is_playing().then(|| self.ring.queued())
    }

    pub fn short(&mut self, requested: usize) -> bool {
        #[cfg(feature = "qa")]
        let requested = self
            .trial
            .as_mut()
            .map_or(requested, |t| t.required(requested));
        self.ring.is_playing() && self.ring.queued() < requested
    }

    /// Output is always consumed at device speed, including when muted.
    /// Return false to submit AUDCLNT_BUFFERFLAGS_SILENT.
    pub fn read(&mut self, output: &mut [Stereo], volume: f32, position: u64) -> bool {
        let first = self.first();
        #[cfg(feature = "qa")]
        let ready = match self.trial.as_mut() {
            Some(t) => t.read(&mut self.ring, output),
            None => self.ring.read(output),
        };
        #[cfg(not(feature = "qa"))]
        let ready = self.ring.read(output);
        if !ready {
            return false;
        }
        if let Some(stamp) = self.marks.front().and_then(|mark| mark.at(first)) {
            if self.device.len() == 32 {
                self.device.pop_front();
            }
            self.device.push_back(Marker {
                first: position,
                stamp: Some(stamp),
            });
        }
        self.trim();
        if volume <= 0.0 {
            output.fill([0.0; 2]);
            return false;
        }
        for sample in output.iter_mut().flatten() {
            *sample = (*sample * volume).clamp(-1.0, 1.0);
        }
        true
    }

    /// Only correlate samples that have reached the WASAPI stream clock.
    /// Do not treat write time or bytes queued to the device as presentation.
    pub fn played(&mut self, position: u64, now: Instant) {
        while self.device.front().is_some_and(|m| m.first <= position) {
            let mark = self.device.pop_front().unwrap();
            let elapsed = position - mark.first;
            if elapsed <= u64::from(AUDIO_RATE)
                && let (Some(stamp), Some(at)) = (mark.stamp, now.checked_sub(duration(elapsed)))
            {
                self.sync.heard(stamp, at);
                self.last_heard = Some(at);
            }
        }
    }

    pub fn stats(&self, now: Instant, stats: &mut AudioDiagnostics) {
        stats.underflows = self.ring.stats.underruns;
        stats.dropped_samples = self.ring.stats.dropped;
        stats.played_samples = self.ring.stats.played;
        #[cfg(feature = "qa")]
        if let Some(t) = &self.trial {
            stats.trim = Some(t.counts);
            stats.played_samples -= t.counts.extra;
        }
        stats.queued_samples = self.ring.queued();
        stats.reserve_samples = self.ring.target();
        let recent = self
            .last_heard
            .filter(|&at| now.saturating_duration_since(at) <= Duration::from_secs(1));
        stats.av_skew_us = recent.and_then(|_| self.sync.skew_micros());
        #[cfg(feature = "qa")]
        {
            stats.estimated_video_skew_us = recent.and_then(|_| self.sync.estimated_skew_micros());
        }
    }
}
