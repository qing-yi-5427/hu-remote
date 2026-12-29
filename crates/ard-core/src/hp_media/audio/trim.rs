//! A small, positive clock trim for streams which run ahead of the device.
//! Operates on the existing stereo reserve. Device writes are unchanged.
//! The phase accumulator uses units of 1 / 48,000,000 of an input frame.

use super::{AUDIO_RATE, AUDIO_SAMPLES, PcmRing};
use std::{f64::consts::PI, sync::OnceLock};

type Pair = [f32; 2];
const UNIT: u32 = AUDIO_RATE * 1000;
const HALF: usize = 56;
const TAPS: usize = HALF * 2;
const PHASES: usize = 1024;
type Kernel = [f64; TAPS];

fn kernels() -> &'static [Kernel] {
    static BANK: OnceLock<Vec<Kernel>> = OnceLock::new();
    BANK.get_or_init(|| {
        (0..=PHASES)
            .map(|p| {
                // Blackman-Harris window, centered on the fractional input time.
                let mut w: Kernel = std::array::from_fn(|i| {
                    let x = (i as f64 + 1.0 - HALF as f64 - p as f64 / PHASES as f64) * PI;
                    if x == 0.0 {
                        return 1.0;
                    }
                    let a = x / HALF as f64;
                    (x.sin() / x)
                        * (0.35875
                            + 0.48829 * a.cos()
                            + 0.14128 * (2.0 * a).cos()
                            + 0.01168 * (3.0 * a).cos())
                });
                let sum: f64 = w.iter().sum();
                for k in &mut w {
                    *k /= sum;
                }
                w
            })
            .collect()
    })
}

/// The clock must be reset whenever the ring is reset. The platform decides
/// whether to trim. Never infer an input rate from a single packet interval.
pub struct ClockTrim {
    bank: &'static [Kernel],
    history: [Pair; HALF - 1],
    phase: u32,
    rate: u32,
}

impl Default for ClockTrim {
    fn default() -> Self {
        // Prepare before starting the device. No initialization in read().
        Self {
            bank: kernels(),
            history: [[0.0; 2]; HALF - 1],
            phase: 0,
            rate: 0,
        }
    }
}

impl ClockTrim {
    pub const LOOKAHEAD: usize = HALF + 1;
    pub fn set_millihz(&mut self, rate: u32) {
        self.rate = rate.min(1750);
    }

    pub fn phase(&self) -> u32 {
        self.phase
    }

    pub fn required(&self, frames: usize) -> usize {
        frames.saturating_add(if self.rate == 0 && self.phase == 0 {
            0
        } else {
            Self::LOOKAHEAD
        })
    }

    fn interpolate(&self, samples: &[Pair]) -> Pair {
        if self.phase == 0 {
            return samples[HALF - 1];
        }
        debug_assert!(samples.len() >= TAPS);
        let pos = f64::from(self.phase) * (PHASES as f64 / f64::from(UNIT));
        let index = pos as usize;
        let f = pos - index as f64;
        let a = &self.bank[index];
        let b = &self.bank[index + 1];
        let mut sum = [0.0; 2];
        for ((&ka, &kb), sample) in a.iter().zip(b).zip(samples) {
            let k = ka + (kb - ka) * f;
            sum[0] += k * f64::from(sample[0]);
            sum[1] += k * f64::from(sample[1]);
        }
        sum.map(|x| x as f32)
    }

    /// Returns false on a short read with the same reserve rebuild and
    /// underrun accounting as unadjusted playback. The lookahead stays in
    /// the ring, so there is no speculative dequeue or unreported tail.
    pub fn read(&mut self, ring: &mut PcmRing, output: &mut [Pair]) -> bool {
        let count = output.len();
        assert!(count <= AUDIO_SAMPLES);
        let need = self.required(count);
        if !ring.ready(need) {
            self.history.fill([0.0; 2]);
            self.phase = 0;
            self.rate = 0;
            output.fill([0.0; 2]);
            return false;
        }
        let mut block = [[0.0; 2]; AUDIO_SAMPLES + TAPS];
        block[..HALF - 1].copy_from_slice(&self.history);
        ring.peek(&mut block[HALF - 1..][..need]);
        let mut used = 0;
        for pair in output {
            *pair = self.interpolate(&block[used..]);
            self.phase += self.rate;
            used += 1;
            if self.phase >= UNIT {
                self.phase -= UNIT;
                used += 1;
            }
        }
        self.history.copy_from_slice(&block[used..used + HALF - 1]);
        ring.consume(used);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn irregular_pulls_preserve_pitch_reference_isolation_and_exact_input_budget() {
        let mut trim = ClockTrim::default();
        let mut ring = PcmRing::new(4096, 1440, 3900, 2880).unwrap();
        let reference = |t: f64| {
            let cycles = 2.0 * PI * t / f64::from(AUDIO_RATE);
            [
                0.5 * (20000.0 * cycles).sin() + 0.2 * (997.0 * cycles).cos(),
                0.0,
            ]
        };
        let mut units = 0_u64;
        let mut output = [[0.0; 2]; AUDIO_SAMPLES];
        let mut peak = 0.0_f64;
        for pull in 0..660 {
            let rate = match pull {
                0..8 | 210..270 => 0,
                8..95 => 250,
                95..210 => 1750,
                270..382 => 1000,
                _ => 750,
            };
            trim.set_millihz(rate);
            while ring.queued() < 1440 {
                let first = ring.stats.written;
                let source: [Pair; AUDIO_SAMPLES] =
                    std::array::from_fn(|i| reference((first + i as u64) as f64).map(|x| x as f32));
                ring.write(&source);
            }
            let n = [480, 1, 326, 154, 479][pull % 5];
            assert!(trim.read(&mut ring, &mut output[..n]));
            for pair in &output[..n] {
                let expected = reference(units as f64 / f64::from(UNIT));
                assert_eq!(pair[1], 0.0);
                if units.is_multiple_of(u64::from(UNIT)) {
                    assert_eq!(pair[0], expected[0] as f32);
                }
                peak = peak.max((f64::from(pair[0]) - expected[0]).abs());
                units += u64::from(UNIT + rate);
            }
            assert_eq!(
                ring.stats.played * u64::from(UNIT) + u64::from(trim.phase()),
                units
            );
            assert_eq!(ring.stats.written, ring.stats.played + ring.queued() as u64);
        }
        eprintln!(
            "peak={peak:.9} consumed={} phase={}",
            ring.stats.played,
            trim.phase()
        );
        assert!(peak < 0.00001);
        assert_eq!(ring.stats.underruns + ring.stats.dropped, 0);
    }

    #[test]
    fn lookahead_failure_keeps_the_tail_and_clears_phase_and_history() {
        let mut trim = ClockTrim::default();
        let mut ring = PcmRing::new(4096, 960, 3840, 2880).unwrap();
        let mut out = [[0.0; 2]; AUDIO_SAMPLES];
        ring.write(&[[0.5, -0.25]; 960]);
        trim.set_millihz(1750);
        assert!(trim.read(&mut ring, &mut out));
        assert!(!trim.read(&mut ring, &mut out));
        assert_eq!(out, [[0.0; 2]; AUDIO_SAMPLES]);
        assert_eq!(ring.stats.underruns, 1);
        assert_eq!((ring.queued(), trim.phase(), trim.rate), (480, 0, 0));
        assert_eq!(trim.history, [[0.0; 2]; HALF - 1]);
        ring.write(&[[0.0; 2]; 1440]);
        assert!(trim.read(&mut ring, &mut out));
        assert_eq!(out, [[0.5, -0.25]; AUDIO_SAMPLES]);
    }
}
