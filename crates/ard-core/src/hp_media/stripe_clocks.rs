//! QA-only clock observations on complete video units, before decode.
//!
//! A real Mac may send RTCP SRs for just one stripe. Measure whether distinct
//! video sources use stable RTP offsets on *the same capture*. This does not
//! make either clock authoritative for another SSRC. Never synthesize sender
//! timestamps, change scheduling, or expose an absolute clock or SSRC.

use super::rtp::extend;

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
    pub stats: StripeClockStats,
}

impl StripeClocks {
    pub fn new() -> Self {
        Self {
            high: None,
            groups: [Group::default(); WINDOW],
            offsets: [None; 6],
            stats: StripeClockStats::default(),
        }
    }

    pub fn record(&mut self, frame: u16, stripe: u8, tick: u32, mapped: bool) {
        let high = self.high.get_or_insert(i64::from(frame));
        let frame = extend(*high, frame);
        *high = frame.max(*high);
        if *high - frame >= WINDOW as i64 {
            self.stats.too_old += 1;
            return;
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
            return;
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
        }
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
