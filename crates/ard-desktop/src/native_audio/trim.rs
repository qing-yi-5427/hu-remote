//! QA only. Keep WASAPI on its normal endpoint, cadence and format. Give
//! the interpolator the ordinary low-water protection, its lookahead and
//! a full additional AAC packet of headroom before engaging it.

use super::{AudioDiagnostics, Stereo, low_water::Meter};
use ard_core::hp_media::{AUDIO_SAMPLES, ClockTrim, PcmRing};
use std::time::Instant;

#[derive(Default, Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct Counts {
    pub extra: u64,
    integral: u64,
    phase: u32,
    active_frames: u64,
    rate_millihz: u32,
    peak_millihz: u32,
    minimum: Option<u32>,
    resets: u32,
    low_stops: u32,
    stopped: bool,
}

#[cfg(test)]
impl Counts {
    pub(super) fn verify_active(self) {
        assert!(!self.stopped);
        assert!(self.extra > 0 && self.active_frames >= 24 * 48_000);
        assert!(
            self.minimum
                .is_some_and(|n| n >= 1584 + ClockTrim::LOOKAHEAD as u32)
        );
        assert!(self.phase < 48_000_000);
        assert_eq!(
            self.integral,
            self.extra * 48_000_000 + u64::from(self.phase)
        );
    }
}

pub(super) struct Trial {
    trim: ClockTrim,
    pub meter: Meter,
    pulled: u64,
    pub counts: Counts,
}

impl Trial {
    pub fn new() -> Self {
        Self {
            trim: ClockTrim::default(),
            meter: Meter::with_margin(1056 + ClockTrim::LOOKAHEAD as u32, AUDIO_SAMPLES as u32),
            pulled: 0,
            counts: Counts::default(),
        }
    }

    pub fn stop(&mut self) {
        self.counts.stopped = true;
        self.counts.rate_millihz = 0;
        self.trim = ClockTrim::default();
    }

    pub fn observe(&mut self, now: Instant, stats: &AudioDiagnostics, queued: Option<usize>) {
        if stats.device_buffer_samples != 1056 || stats.device_starts != 1 {
            self.stop();
        }
        let total = (stats.rendered_samples + u64::from(stats.device_buffer_samples))
            .saturating_sub(u64::from(stats.device_padding_samples));
        if self.counts.stopped || total == self.pulled {
            return;
        }
        let low = queued
            .filter(|_| {
                total.checked_sub(self.pulled) == Some(AUDIO_SAMPLES as u64)
                    && stats.device_position_samples != 0
            })
            .map(|n| n as u32 + stats.device_padding_samples);
        self.pulled = total;
        self.meter.pull(now, stats.device_elapsed_us, low);
        self.counts.resets = self.meter.guard.resets;
        self.counts.low_stops = self.meter.guard.low_stops;
        if self.meter.guard.millihz() != 0
            && let Some(n) = low
        {
            self.counts.minimum = Some(n.min(self.counts.minimum.unwrap_or(n)));
        }
    }

    pub fn required(&mut self, count: usize) -> usize {
        if self.counts.stopped {
            return count;
        }
        self.trim.set_millihz(self.meter.guard.millihz());
        self.trim.required(count)
    }

    pub fn read(&mut self, ring: &mut PcmRing, output: &mut [Stereo]) -> bool {
        if self.counts.stopped {
            return ring.read(output);
        }
        let rate = self.meter.guard.millihz();
        self.trim.set_millihz(rate);
        let previous = ring.stats.played;
        if !self.trim.read(ring, output) {
            if previous != 0 {
                self.stop();
            }
            return false;
        }
        let c = &mut self.counts;
        c.rate_millihz = rate;
        c.peak_millihz = c.peak_millihz.max(rate);
        if rate != 0 {
            c.active_frames += output.len() as u64;
        }
        c.integral += u64::from(rate) * output.len() as u64;
        c.phase = self.trim.phase();
        c.extra += ring.stats.played - previous - output.len() as u64;
        true
    }
}
