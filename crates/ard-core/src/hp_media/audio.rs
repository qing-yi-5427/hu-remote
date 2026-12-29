// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard/hp/{rtp-audio,audio,pcm-ring}.js.
// See vendor/viewer/LICENSE.

#[cfg(any(test, feature = "qa"))]
pub(super) mod trim;

use std::collections::VecDeque;
use std::time::Instant;

use super::{
    MediaStamp,
    rtp::{Rtp, extend},
};

pub const AUDIO_SPECIFIC_CONFIG: [u8; 4] = [0xf8, 0xe6, 0x50, 0x00];
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: usize = 2;
pub const AUDIO_SAMPLES: usize = 480;
pub const MAX_CONCEALED_FRAMES: u32 = 50;

/// Timing of authenticated, sequential audio packets in this generation.
/// Includes observations before the virtual-display gate opens. No media
/// bytes, sender address, packet IDs or absolute timestamps cross the gate.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioArrival {
    pub received: u64,
    pub max_gap_us: u32,
    pub variation_us: u32,
}

#[derive(Default)]
struct ArrivalTracker {
    high: AudioArrival,
    last: Option<(u16, u32, Instant)>,
    elapsed: i64,
    low: i64,
    high_water: i64,
}

impl ArrivalTracker {
    fn observe(&mut self, seq: u16, timestamp: u32, at: Instant) -> AudioArrival {
        self.high.received += 1;
        let previous = self.last.replace((seq, timestamp, at));
        let Some((prev, tick, time)) = previous else {
            return self.high;
        };
        let gap = at.saturating_duration_since(time).as_micros();
        if seq != prev.wrapping_add(1)
            || timestamp.wrapping_sub(tick) != AUDIO_SAMPLES as u32
            || at < time
            || gap > 250_000
        {
            // Discontinuities and reordering don't establish path latency.
            self.elapsed = 0;
            self.low = 0;
            self.high_water = 0;
            return self.high;
        }
        self.high.max_gap_us = self.high.max_gap_us.max(gap as u32);
        self.elapsed += gap as i64 - 10_000;
        self.low = self.low.min(self.elapsed);
        self.high_water = self.high_water.max(self.elapsed);
        self.high.variation_us = self
            .high
            .variation_us
            .max((self.high_water - self.low) as u32);
        // Keep oscillator drift out of the measured jitter. A new window
        // keeps the high-water statistics used for initial buffering.
        if self.high.received.is_multiple_of(100) {
            self.elapsed = 0;
            self.low = 0;
            self.high_water = 0;
        }
        self.high
    }
}

/// One raw 10 ms AAC-ELD access unit, never ADTS. Reset the decoder, output
/// reserve and any pending callbacks before playing a new generation.
pub struct AudioFrame {
    pub generation: u64,
    pub seq: u16,
    pub timestamp: u32,
    pub data: Vec<u8>,
    pub lost: u32,
    pub first_at: Instant,
    pub arrivals: AudioArrival,
    pub stamp: MediaStamp,
}

impl AudioFrame {
    /// At most half a second of silence before the next usable frame.
    pub fn conceal_samples(&self) -> usize {
        self.lost.min(MAX_CONCEALED_FRAMES) as usize * AUDIO_SAMPLES
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioStats {
    pub packets: u64,
    pub late: u64,
    pub duplicates: u64,
    pub lost: u64,
    pub frames: u64,
}

pub(super) struct AudioReorder {
    generation: u64,
    highest: Option<i64>,
    next: Option<i64>,
    depth: usize,
    arrivals: ArrivalTracker,
    waiting: Vec<(i64, AudioFrame)>,
    pub ready: VecDeque<AudioFrame>,
    pub stats: AudioStats,
}

impl AudioReorder {
    pub fn new(generation: u64, depth: usize) -> Self {
        Self {
            generation,
            highest: None,
            next: None,
            depth,
            arrivals: ArrivalTracker::default(),
            waiting: Vec::with_capacity(depth + 1),
            ready: VecDeque::with_capacity(depth + 1),
            stats: AudioStats::default(),
        }
    }

    pub fn push(&mut self, packet: &Rtp<'_>, now: Instant, stamp: MediaStamp) {
        self.stats.packets += 1;
        let highest = self.highest.get_or_insert(i64::from(packet.seq));
        let n = extend(*highest, packet.seq);
        *highest = n.max(*highest);
        let next = self.next.get_or_insert(n);
        if n < *next {
            self.stats.late += 1;
            return;
        }
        let Err(index) = self.waiting.binary_search_by_key(&n, |p| p.0) else {
            self.stats.duplicates += 1;
            return;
        };
        self.waiting.insert(
            index,
            (
                n,
                AudioFrame {
                    generation: self.generation,
                    seq: packet.seq,
                    timestamp: packet.timestamp,
                    first_at: now,
                    arrivals: self.arrivals.observe(packet.seq, packet.timestamp, now),
                    stamp,
                    data: packet.payload.to_vec(),
                    lost: 0,
                },
            ),
        );
        while let Some(&(first, _)) = self.waiting.first() {
            if first != *next && self.waiting.len() <= self.depth {
                break;
            }
            let (_, mut frame) = self.waiting.remove(0);
            frame.lost = (first - *next) as u32;
            self.stats.lost += u64::from(frame.lost);
            self.stats.frames += 1;
            *next = first + 1;
            self.ready.push_back(frame);
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct PlaybackStats {
    pub written: u64,
    pub played: u64,
    pub underruns: u64,
    pub dropped: u64,
}

/// Stereo PCM reserve for a pull-based audio device. The platform owns
/// synchronization. Neither callback path allocates. Mute only the output,
/// so a resume does not replay audio buffered before the mute.
pub struct PcmRing {
    samples: Vec<[f32; 2]>,
    start: usize,
    len: usize,
    playing: bool,
    initial: usize,
    target: usize,
    max_target: usize,
    limit: usize,
    pub stats: PlaybackStats,
}

impl Default for PcmRing {
    fn default() -> Self {
        // 60 ms startup, +20 ms on underrun up to 100 ms, 250 ms limit.
        Self::new(24_000, 2880, 12_000, 4800).unwrap()
    }
}

impl PcmRing {
    pub fn new(capacity: usize, target: usize, limit: usize, max_target: usize) -> Option<Self> {
        if target == 0 || target > limit || limit > capacity || capacity > 480_000 {
            return None;
        }
        Some(Self {
            samples: vec![[0.0; 2]; capacity],
            start: 0,
            len: 0,
            playing: false,
            initial: target,
            target,
            max_target: max_target.clamp(target, limit),
            limit,
            stats: PlaybackStats::default(),
        })
    }

    pub fn queued(&self) -> usize {
        self.len
    }
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn target(&self) -> usize {
        self.target
    }

    /// Select the smallest existing reserve covering the jitter observed
    /// before playback or while rebuilding. Six 10 ms access units span
    /// 50 ms between their first and last arrivals. During active playback
    /// there is no retiming, pause, or discard to raise the reserve.
    pub fn observe_arrival(&mut self, arrival: AudioArrival) {
        if self.playing {
            return;
        }
        let variation = arrival
            .variation_us
            .max(arrival.max_gap_us.saturating_sub(10_000));
        let blocks = match variation {
            0..=50_000 => 6,
            50_001..=70_000 => 8,
            _ => 10,
        };
        self.target = self.target.max(blocks * AUDIO_SAMPLES).min(self.max_target);
    }

    pub fn reset(&mut self) {
        self.start = 0;
        self.len = 0;
        self.playing = false;
        self.target = self.initial;
    }

    fn advance(&mut self, count: usize) {
        self.start = (self.start + count) % self.samples.len();
        self.len -= count;
    }

    fn discard(&mut self, count: usize) {
        self.advance(count);
        self.stats.dropped += count as u64;
    }

    pub fn write(&mut self, block: &[[f32; 2]]) {
        let cap = self.samples.len();
        let offset = block.len().saturating_sub(cap);
        self.stats.dropped += offset as u64;
        let block = &block[offset..];
        self.discard((self.len + block.len()).saturating_sub(cap));
        let start = (self.start + self.len) % cap;
        let first = block.len().min(cap - start);
        self.samples[start..start + first].copy_from_slice(&block[..first]);
        self.samples[..block.len() - first].copy_from_slice(&block[first..]);
        self.len += block.len();
        self.stats.written += block.len() as u64;
        if self.len > self.limit {
            self.discard(self.len - self.target);
        }
    }

    fn ready(&mut self, n: usize) -> bool {
        self.playing |= self.len >= self.target;
        if self.playing && self.len < n {
            self.playing = false;
            self.target = (self.target + AUDIO_SAMPLES * 2).min(self.max_target);
            self.stats.underruns += 1;
        }
        self.playing
    }

    fn peek(&self, output: &mut [[f32; 2]]) {
        let n = output.len();
        let first = n.min(self.samples.len() - self.start);
        output[..first].copy_from_slice(&self.samples[self.start..self.start + first]);
        output[first..].copy_from_slice(&self.samples[..n - first]);
    }

    fn consume(&mut self, n: usize) {
        self.advance(n);
        self.stats.played += n as u64;
    }

    pub fn read(&mut self, output: &mut [[f32; 2]]) -> bool {
        if !self.ready(output.len()) {
            output.fill([0.0; 2]);
            return false;
        }
        self.peek(output);
        self.consume(output.len());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_reserve_only_changes_at_a_playback_boundary() {
        for (gap, variation, expected) in [
            (0, 0, 6),
            (15_000, 8_000, 6),
            (60_000, 50_000, 6),
            (61_000, 51_000, 8),
            (69_000, 59_000, 8),
            (72_000, 62_000, 8),
            (80_000, 70_000, 8),
            (81_000, 71_000, 10),
            (95_000, 85_000, 10),
        ] {
            let arrival = AudioArrival {
                received: 32,
                max_gap_us: gap,
                variation_us: variation,
            };
            let mut ring = PcmRing::default();
            let mut block = [[0.0; 2]; AUDIO_SAMPLES];
            ring.observe_arrival(arrival);
            assert_eq!(ring.target(), expected * AUDIO_SAMPLES);
            for i in 0..expected {
                ring.write(&[[i as f32, -1.0]; AUDIO_SAMPLES]);
                assert_eq!(ring.read(&mut block), i + 1 == expected);
            }
            ring.observe_arrival(AudioArrival {
                variation_us: 200_000,
                ..arrival
            });
            assert_eq!(ring.target(), expected * AUDIO_SAMPLES);
            for i in 1..expected {
                assert!(ring.read(&mut block));
                assert!(block.iter().all(|&sample| sample == [i as f32, -1.0]));
            }
            assert_eq!(ring.stats.dropped, 0);
            assert_eq!(ring.stats.underruns, 0);
            assert!(!ring.read(&mut block));
            assert_eq!(ring.stats.underruns, 1);
            ring.reset();
            assert_eq!(ring.target(), 6 * AUDIO_SAMPLES);
        }
    }

    #[test]
    fn authenticated_arrival_variation_ignores_loss_discontinuities_and_wraps() {
        let start = Instant::now();
        let mut tracker = ArrivalTracker::default();
        let mut observe = |n: u16, ms| {
            tracker.observe(
                (u16::MAX - 4).wrapping_add(n),
                (u32::MAX - 1799).wrapping_add(u32::from(n) * 480),
                start + std::time::Duration::from_millis(ms),
            )
        };
        for n in 0..8 {
            assert_eq!(observe(n, u64::from(n) * 10).variation_us, 0);
        }
        let prior = observe(8, 142);
        assert_eq!(
            prior,
            AudioArrival {
                received: 9,
                max_gap_us: 72_000,
                variation_us: 62_000
            }
        );
        assert_eq!(observe(9, 143).variation_us, 62_000);
        // Loss, reordered delivery, and a device restart do not count as
        // evidence for a bigger network reserve.
        assert_eq!(observe(15, 350).max_gap_us, 72_000);
        assert_eq!(observe(14, 351).max_gap_us, 72_000);
        assert_eq!(observe(16, 352).max_gap_us, 72_000);
        assert_eq!(observe(17, 800).max_gap_us, 72_000);
        let mut burst = ArrivalTracker::default();
        for n in 0..7 {
            burst.observe(n, u32::from(n) * 480, start);
        }
        assert_eq!(burst.high.variation_us, 60_000);
    }

    #[test]
    fn pcm_underrun_rebuild_and_overflow_match_legacy() {
        let mut ring = PcmRing::default();
        let mut output = [[0.0; 2]; AUDIO_SAMPLES];
        let input = [[1.0, -0.5]; AUDIO_SAMPLES];
        for _ in 0..5 {
            ring.write(&input);
            assert!(!ring.read(&mut output));
        }
        ring.write(&input);
        for _ in 0..6 {
            assert!(ring.read(&mut output));
            assert_eq!(output, input);
        }
        assert!(!ring.read(&mut output));
        assert_eq!(ring.target(), 3840);
        assert_eq!(ring.stats.underruns, 1);
        assert_eq!(output, [[0.0; 2]; AUDIO_SAMPLES]);
        ring.reset();
        assert_eq!(ring.target(), 2880);
        ring.write(&vec![[0.8, 0.5]; 24_100]);
        assert_eq!(ring.queued(), 2880);
        assert_eq!(ring.stats.dropped, 24_100 - 2880);
        assert!(ring.read(&mut output));
        assert_eq!(output[0], [0.8, 0.5]);
    }

    #[test]
    fn pcm_wrap_and_burst_bounds() {
        let mut ring = PcmRing::new(300, 128, 290, 128).unwrap();
        let mut out = [[0.0; 2]; 128];
        for n in 0..1000 {
            let input: [[f32; 2]; 128] =
                std::array::from_fn(|i| [(n * 128 + i) as f32, -(i as f32)]);
            ring.write(&input);
            assert!(ring.read(&mut out));
            assert_eq!(out, input);
        }
        assert_eq!(ring.stats.dropped, 0);
        assert!(PcmRing::new(0, 0, 0, 0).is_none());
    }
}
