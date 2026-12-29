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
    retired_phase: u64,
    relearns: u32,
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
            self.extra * 48_000_000 + u64::from(self.phase) + self.retired_phase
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

    // No interpolation history, partial source time or queue baseline can
    // cross a break in the PCM stream. Keep the lifetime accounting intact.
    pub fn discontinuity(&mut self) {
        if self.counts.stopped {
            return;
        }
        self.counts.retired_phase += u64::from(self.counts.phase);
        self.counts.phase = 0;
        self.counts.rate_millihz = 0;
        self.counts.relearns += 1;
        self.trim = ClockTrim::default();
        self.pulled = 0;
        self.meter.discontinuity();
    }

    pub fn stop(&mut self) {
        if self.counts.stopped {
            return;
        }
        self.counts.stopped = true;
        self.counts.rate_millihz = 0;
        self.trim = ClockTrim::default();
    }

    pub fn observe(&mut self, now: Instant, stats: &AudioDiagnostics, queued: Option<usize>) {
        // A new generation may reopen the endpoint. Validate its actual
        // capacity again and never rearm after a device/decoder failure.
        if stats.device_buffer_samples != 1056 || stats.device_starts == 0 || stats.errors != 0 {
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
        let playing = ring.is_playing();
        if !self.trim.read(ring, output) {
            if playing {
                self.discontinuity();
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

#[test]
fn underrun_retires_only_the_fraction_and_relearns_from_fresh_pulls() {
    use std::time::Duration;
    let mut trial = Trial::new();
    let mut ring = PcmRing::new(4096, 480, 3840, 2880).unwrap();
    let mut output = [[0.0; 2]; AUDIO_SAMPLES];
    let mut at = Instant::now();
    for round in 1..=2 {
        for n in 1..=8400 {
            at += Duration::from_millis(10);
            trial.meter.arrival(at, true);
            trial
                .meter
                .pull(at, n * 10_000, Some(if n <= 6000 { 2800 } else { 5000 }));
            assert_eq!(trial.meter.guard.millihz(), if n == 8400 { 250 } else { 0 });
        }
        ring.write(&[[0.5, -0.25]; 1550]);
        for _ in 0..3 {
            assert!(trial.read(&mut ring, &mut output));
        }
        assert!(!trial.read(&mut ring, &mut output));
        assert_eq!(ring.stats.underruns, round);
        assert_eq!(trial.required(480), 480);
        let c = trial.counts;
        assert!(!c.stopped);
        assert_eq!((c.phase, c.extra, c.rate_millihz), (0, 0, 0));
        assert_eq!(
            (c.retired_phase, c.integral),
            (round * 360000, round * 360000)
        );
        assert!(!trial.read(&mut ring, &mut output));
        assert_eq!(u64::from(trial.counts.relearns), round);
    }
    trial.stop();
    trial.discontinuity();
    assert!(trial.counts.stopped);
}
