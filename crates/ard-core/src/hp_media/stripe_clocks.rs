//! QA-only clock observations on complete video units, before decode.
//!
//! A real Mac may send RTCP SRs for just one stripe. Measure whether distinct
//! video sources use stable RTP offsets on *the same capture*. This does not
//! make either clock authoritative for another SSRC. Never synthesize sender
//! timestamps in the direct clock field, change scheduling, or expose an
//! absolute clock or SSRC. Optional estimates have a separate field.

use super::rtp::extend;
use std::time::Instant;

#[path = "stripe_projection.rs"]
mod projection;
pub use projection::EstimateStats;
use projection::Projection;

const WINDOW: usize = 64;
const PAIRS: [(usize, usize); 6] = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct StripePair {
    pub overlap: u64,
    pub equal_rtp: u64,
    pub different_offset: u64,
    pub largest_shift_ticks: u32,
    pub one_mapped: u64,
    pub both_mapped: u64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct StripeClockStats {
    pub unique: [u64; 4],
    pub repeats: u64,
    pub changed_repeats: u64,
    pub too_old: u64,
    pub pairs: [StripePair; 6],
    pub estimate: Option<EstimateStats>,
}

impl StripeClockStats {
    pub fn by_source(&self) -> impl Iterator<Item = ((usize, usize), &StripePair)> {
        PAIRS.into_iter().zip(&self.pairs)
    }
}

#[derive(Clone, Copy, Default)]
struct Group {
    frame: i64,
    sources: [Option<(u32, bool)>; 4],
}

/// Bound memory and reject stale arrivals before touching the ring. Capture
/// order can differ from DON order. Keep only the first complete unit for
/// each stripe and count any conflicting repeats separately.
pub(super) struct StripeClocks {
    high: Option<i64>,
    groups: [Group; WINDOW],
    offsets: [Option<u32>; 6],
    projection: Option<Projection>,
    pub stats: StripeClockStats,
}

impl StripeClocks {
    pub fn new() -> Self {
        Self {
            high: None,
            groups: [Group::default(); WINDOW],
            offsets: [None; 6],
            projection: None,
            stats: StripeClockStats::default(),
        }
    }

    pub fn enable_estimates(&mut self) {
        self.projection = Some(Projection::default());
    }

    pub fn report(&mut self, source: usize, accepted: bool, ntp: u64, tick: u32, now: Instant) {
        if let Some(p) = &mut self.projection {
            p.report(source, accepted, ntp, tick, now);
        }
    }

    pub fn snapshot(&self) -> StripeClockStats {
        StripeClockStats {
            estimate: self.projection.as_ref().map(|p| p.stats),
            ..self.stats
        }
    }

    #[cfg(test)]
    fn record(&mut self, frame: u16, stripe: u8, tick: u32, mapped: bool) {
        self.observe(frame, stripe, tick, mapped, Instant::now());
    }

    pub fn observe(
        &mut self,
        frame: u16,
        stripe: u8,
        tick: u32,
        mapped: bool,
        now: Instant,
    ) -> Option<u64> {
        let high = self.high.get_or_insert(i64::from(frame));
        let frame = extend(*high, frame);
        *high = frame.max(*high);
        if *high - frame >= WINDOW as i64 {
            self.stats.too_old += 1;
            if let Some(p) = &mut self.projection {
                p.stats.contradicted = true;
            }
            return None;
        }
        let group = &mut self.groups[frame.rem_euclid(WINDOW as i64) as usize];
        if group.frame != frame {
            *group = Group {
                frame,
                ..Group::default()
            };
        }
        let source = usize::from(stripe);
        if let Some((first, _)) = group.sources[source] {
            self.stats.repeats += 1;
            self.stats.changed_repeats += u64::from(first != tick);
            if let Some(p) = &mut self.projection {
                p.stats.contradicted |= first != tick;
            }
            return None;
        }
        group.sources[source] = Some((tick, mapped));
        self.stats.unique[source] += 1;
        for (i, (a, b)) in PAIRS.into_iter().enumerate() {
            if a != source && b != source {
                continue;
            }
            let (Some((left, l)), Some((right, r))) = (group.sources[a], group.sources[b]) else {
                continue;
            };
            // Signed shortest distance on the wrapping 32-bit RTP clock.
            let delta = right.wrapping_sub(left);
            let start = self.offsets[i].get_or_insert(delta);
            let shift = (delta.wrapping_sub(*start) as i32).unsigned_abs();
            let stats = &mut self.stats.pairs[i];
            stats.overlap += 1;
            stats.equal_rtp += u64::from(delta == 0);
            stats.different_offset += u64::from(shift != 0);
            stats.largest_shift_ticks = stats.largest_shift_ticks.max(shift);
            stats.one_mapped += u64::from(l != r);
            stats.both_mapped += u64::from(l && r);
            if let Some(p) = &mut self.projection {
                p.stats.contradicted |= delta != 0;
                if a == 0 && l && !r && delta == 0 {
                    p.overlap(b, tick, now);
                }
            }
        }
        if mapped {
            return None;
        }
        self.projection.as_mut()?.estimate(source, tick, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_only_simultaneous_distinct_stripes_even_out_of_order() {
        let mut clocks = StripeClocks::new();
        clocks.record(0, 1, 100, false);
        clocks.record(2, 0, 200, true);
        clocks.record(1, 0, 150, true);
        clocks.record(1, 1, 150, false);
        clocks.record(2, 0, 201, true);
        clocks.record(2, 1, 200, true);
        clocks.record(2, 2, 200, false);
        clocks.record(2, 2, 200, false);
        let all = clocks.stats;
        assert_eq!(all.unique, [2, 3, 1, 0]);
        assert_eq!((all.repeats, all.changed_repeats), (2, 1));
        let ab = all.pairs[0];
        assert_eq!((ab.overlap, ab.equal_rtp, ab.different_offset), (2, 2, 0));
        assert_eq!((ab.one_mapped, ab.both_mapped), (1, 1));
        assert_eq!(all.pairs.map(|p| p.overlap), [2, 1, 0, 1, 0, 0]);
        assert_eq!(all.by_source().last().unwrap().0, (2, 3));
    }

    #[test]
    fn rtp_and_capture_wrap_do_not_change_a_constant_offset() {
        let mut clocks = StripeClocks::new();
        for (frame, tick, delta) in [(u16::MAX, u32::MAX - 20, 25), (0, 100, 25), (1, 500, 24)] {
            clocks.record(frame, 3, tick.wrapping_add(delta), false);
            clocks.record(frame, 2, tick, false);
        }
        let cd = clocks.stats.pairs[5];
        assert_eq!((cd.overlap, cd.equal_rtp), (3, 0));
        assert_eq!((cd.different_offset, cd.largest_shift_ticks), (1, 1));
        assert_eq!((cd.one_mapped, cd.both_mapped), (0, 0));
    }

    #[test]
    fn stale_frame_cannot_evict_the_current_capture_or_bridge_generations() {
        let mut clocks = StripeClocks::new();
        clocks.record(0, 0, 30, true);
        clocks.record(64, 0, 120, true);
        clocks.record(0, 1, 30, false);
        clocks.record(64, 1, 120, false);
        assert_eq!(clocks.stats.too_old, 1);
        assert_eq!(clocks.stats.pairs[0].overlap, 1);
        assert_eq!(clocks.stats.pairs[0].equal_rtp, 1);
        let mut next = StripeClocks::new();
        next.record(64, 1, 120, false);
        assert_eq!(next.stats.pairs[0].overlap, 0);
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use std::time::Duration;

    const TICK: u32 = u32::MAX - 6100;
    const NTP: u64 = u64::MAX - (1 << 30);

    fn ready(now: Instant) -> StripeClocks {
        let mut clocks = StripeClocks::new();
        assert!(clocks.snapshot().estimate.is_none());
        clocks.enable_estimates();
        clocks.report(1, true, NTP - (1 << 32), TICK - 24_000, now);
        clocks.report(1, true, NTP, TICK, now + Duration::from_secs(1));
        for i in 0..4u32 {
            let tick = TICK.wrapping_add(3000 * i);
            let at = now + Duration::from_millis(1000 + 125 * u64::from(i));
            // Target arrives first. No knowledge of the future sibling.
            assert_eq!(clocks.observe(i as u16, 2, tick, false, at), None);
            assert_eq!(clocks.observe(i as u16, 0, tick, true, at), None);
        }
        clocks
    }

    #[test]
    fn sparse_estimate_is_per_source_and_survives_wrap_only_after_live_overlaps() {
        let now = Instant::now();
        let mut c = ready(now);
        let at = now + Duration::from_millis(1500);
        let tick = TICK.wrapping_add(12_000);
        assert_eq!(c.observe(5, 3, tick, false, at), None);
        assert_eq!(
            c.observe(5, 2, tick, false, at),
            Some(NTP.wrapping_add(1 << 31))
        );
        assert_eq!(c.observe(5, 2, tick, false, at), None);
        assert_eq!(c.observe(6, 2, tick + 1000, true, at), None);
        let summary = c.snapshot().estimate.unwrap();
        assert_eq!(summary.units, [0, 0, 1, 0]);
        assert_eq!(summary.consistent_intervals, 1);
        assert_eq!(summary.suspect_intervals, 0);
        assert!(!summary.contradicted);
        assert_eq!(c.observe(7, 2, tick + 21_001, false, at), None);
        assert_eq!(
            c.observe(8, 2, tick + 2000, false, at + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn any_inconsistent_pair_or_ambiguous_repeat_invalidates_the_generation() {
        let now = Instant::now();
        let mut c = ready(now);
        let at = now + Duration::from_millis(1500);
        let tick = TICK.wrapping_add(12_000);
        assert!(c.observe(4, 2, tick, false, at).is_some());
        assert_eq!(c.observe(4, 1, tick + 1, false, at), None);
        assert!(c.snapshot().estimate.unwrap().contradicted);
        assert_eq!(c.observe(5, 2, tick + 100, false, at), None);
        let mut other = ready(now);
        other.record(3, 0, 0, true);
        assert!(other.snapshot().estimate.unwrap().contradicted);
        let mut old = ready(now);
        old.record(100, 3, 0, false);
        old.record(0, 3, 0, false);
        assert!(old.snapshot().estimate.unwrap().contradicted);
    }

    #[test]
    fn inconsistent_reference_or_a_targets_own_sr_prevents_extrapolation() {
        let now = Instant::now();
        let tick = TICK.wrapping_add(12_000);
        let at = now + Duration::from_millis(1500);
        let mut c = ready(now);
        c.report(3, false, 0, 0, at);
        assert_eq!(c.observe(4, 2, tick, false, at), None);
        for bad in [
            None,
            Some((NTP.wrapping_add(1 << 31), tick + 49)),
            Some((NTP, TICK)),
        ] {
            let mut c = ready(now);
            let (ntp, t) = bad.unwrap_or_default();
            c.report(1, bad.is_some(), ntp, t, at);
            assert_eq!(c.observe(5, 2, tick, false, at), None);
            assert_eq!(c.snapshot().estimate.unwrap().suspect_intervals, 1);
        }
    }

    #[test]
    fn duplicates_or_bunched_timestamps_cannot_fake_a_warm_clock() {
        let now = Instant::now();
        let mut c = ready(now);
        for i in 0..32 {
            let tick = TICK.wrapping_add(10_000 + u32::from(i / 2));
            let at = now + Duration::from_millis(1500);
            assert_eq!(c.observe(10 + i, 0, tick, true, at), None);
            assert_eq!(c.observe(10 + i, 1, tick, false, at), None);
        }
        assert_eq!(c.snapshot().estimate.unwrap().units[1], 0);
    }
}
