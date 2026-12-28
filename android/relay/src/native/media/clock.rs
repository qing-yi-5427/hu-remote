//! Optional paired output timing, owned by a single presenter generation.
//! Token timestamps refer to original, unmodified access units. Match only
//! outputs with authenticated sender clocks. Never infer presentation from
//! packet arrival, decode completion, a release call or an audio write.

use ard_core::hp_media::{AvSync, MediaStamp};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const MAX_TOKENS: usize = 256;
const SAMPLES: usize = 600;
const MAX_PAIR: Duration = Duration::from_millis(200);
pub(super) const WORDS: usize = 13;

#[derive(Clone, Copy)]
struct Output {
    stamp: MediaStamp,
    at: Instant,
}

#[derive(Default)]
struct Matches {
    audio: Option<Output>,
    video: Option<Output>,
    count: i32,
    skew: VecDeque<i32>,
}

impl Matches {
    fn clear(&mut self) {
        self.audio = None;
        self.video = None;
    }

    fn add(&mut self, output: Output, video: bool) {
        if video {
            self.video = Some(output);
        } else {
            self.audio = Some(output);
        }
        let (Some(heard), Some(shown)) = (self.audio, self.video) else {
            return;
        };
        if heard.at.saturating_duration_since(shown.at) > MAX_PAIR
            || shown.at.saturating_duration_since(heard.at) > MAX_PAIR
        {
            return;
        }
        // Each output can contribute to at most one pair in this series.
        self.clear();
        let mut pair = AvSync::default();
        pair.heard(heard.stamp, heard.at);
        pair.shown(shown.stamp, shown.at);
        if let Some(us) = pair.skew_micros().and_then(|v| i32::try_from(v).ok()) {
            self.count = self.count.saturating_add(1);
            if self.skew.len() >= SAMPLES {
                self.skew.pop_front();
            }
            self.skew.push_back(us);
        }
    }

    fn report(&self) -> [i32; 5] {
        if self.skew.is_empty() {
            return [0; 5];
        }
        let mut values: Vec<_> = self.skew.iter().copied().collect();
        let rank = |p: usize| (self.skew.len() * p).div_ceil(100) - 1;
        values.sort_unstable();
        let signed = values[rank(50)];
        values.iter_mut().for_each(|v| *v = v.saturating_abs());
        values.sort_unstable();
        [
            self.count,
            signed,
            values[rank(50)],
            values[rank(95)],
            values[rank(99)],
        ]
    }
}

#[derive(Default)]
pub(super) struct Trace {
    units: VecDeque<(i32, MediaStamp)>,
    // AudioTrack and MediaCodec use Android's monotonic time base. Only
    // differences between them are needed, so never mix callback receipt
    // times, process uptime, system time or host clock synchronization.
    origin: Option<(u64, Instant)>,
    latest_ns: [u64; 3],
    counts: [i32; 3],
    timestamps: Matches,
    head_estimates: Matches,
}

impl Trace {
    pub(super) fn bind(&mut self, token: i32, stamp: MediaStamp) {
        if stamp.sender_ntp.is_some() {
            if self.units.len() >= MAX_TOKENS {
                self.units.pop_front();
            }
            self.units.push_back((token, stamp));
        }
    }

    pub(super) fn reset(&mut self) {
        self.units.clear();
        self.timestamps.clear();
        self.head_estimates.clear();
    }

    pub(super) fn observe(&mut self, token: i32, ns: u64, estimated: bool, now: Instant) {
        let source = match (token.signum(), estimated) {
            (1, false) => 0,
            (-1, false) => 1,
            (-1, true) => 2,
            _ => return,
        };
        if ns <= self.latest_ns[source] {
            return;
        }
        let Some(&(_, stamp)) = self.units.iter().rev().find(|(id, _)| *id == token) else {
            return;
        };
        let (base, at) = *self.origin.get_or_insert((ns, now));
        let delta = Duration::from_nanos(base.abs_diff(ns));
        let time = if ns >= base {
            at.checked_add(delta)
        } else {
            at.checked_sub(delta)
        };
        let Some(at) = time else {
            return;
        };
        self.latest_ns[source] = ns;
        self.counts[source] = self.counts[source].saturating_add(1);
        let output = Output { stamp, at };
        if !estimated {
            self.timestamps.add(output, source == 0);
        }
        if source != 1 {
            self.head_estimates.add(output, source == 0);
        }
    }

    pub(super) fn report(&self) -> [i32; WORDS] {
        let mut words = [0; WORDS];
        words[..3].copy_from_slice(&self.counts);
        words[3..8].copy_from_slice(&self.timestamps.report());
        words[8..].copy_from_slice(&self.head_estimates.report());
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(now: Instant, ntp: u64) -> MediaStamp {
        MediaStamp {
            media_at: now,
            sender_ntp: Some(ntp),
        }
    }

    #[test]
    fn presentation_delta_subtracts_sender_delta_with_separate_estimate_series() {
        let now = Instant::now();
        let mut trace = Trace::default();
        trace.bind(1, stamp(now, 17 << 28));
        trace.bind(-1, stamp(now, 16 << 28));
        trace.observe(1, 1_070_000_000, false, now);
        trace.observe(-1, 1_000_000_000, false, now);
        trace.observe(-1, 1_080_000_000, true, now);
        assert_eq!(
            trace.report(),
            [
                1, 1, 1, 1, 7500, 7500, 7500, 7500, 1, -72500, 72500, 72500, 72500
            ]
        );
        trace.observe(-1, 1_000_000_000, false, now);
        trace.observe(1, 1_070_000_000, false, now);
        assert_eq!(trace.report()[..4], [1, 1, 1, 1]);
    }

    #[test]
    fn missing_sender_time_reset_and_distant_outputs_are_not_samples() {
        let now = Instant::now();
        let mut trace = Trace::default();
        trace.bind(1, MediaStamp::arrival(now));
        trace.bind(-1, stamp(now, 1));
        trace.observe(1, 1, false, now);
        trace.observe(-1, 1, false, now);
        assert_eq!(trace.report()[..4], [0, 1, 0, 0]);
        trace.bind(2, stamp(now, 1));
        trace.observe(2, 250_000_000, false, now);
        trace.reset();
        trace.observe(-1, 250_000_000, false, now);
        trace.bind(-2, stamp(now, 1));
        trace.observe(-2, 250_000_000, false, now);
        assert_eq!(trace.report()[..4], [1, 2, 0, 0]);
    }

    #[test]
    fn long_runs_bound_history_and_expire_late_tokens() {
        let now = Instant::now();
        let mut trace = Trace::default();
        for id in 1..=1024 {
            trace.bind(id, stamp(now, 10));
            trace.bind(-id, stamp(now, 10));
            trace.observe(id, id as u64, false, now);
            trace.observe(-id, id as u64, false, now);
        }
        trace.observe(1, 1025, false, now);
        assert_eq!(trace.units.len(), MAX_TOKENS);
        assert_eq!(trace.timestamps.skew.len(), SAMPLES);
        assert_eq!(trace.report()[..4], [1024, 1024, 0, 1024]);
    }
}
