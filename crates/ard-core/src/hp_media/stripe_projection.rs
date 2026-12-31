//! Optional QA measurement for sparse captures with a single video SR clock.
//!
//! An estimate never changes scheduling or the per-SSRC RTCP mapping. Reject
//! an entire generation on any contradictory same-capture observation. The
//! exported totals allow the reader to discard estimates made before that
//! contradiction. No absolute RTP, NTP, SSRC or host clock leaves the client.

use std::time::{Duration, Instant};

const RATE: u32 = 24_000;
const SECOND: u64 = 1 << 32;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct EstimateStats {
    pub units: [u64; 4],
    pub consistent_intervals: u64,
    pub suspect_intervals: u64,
    pub contradicted: bool,
}

#[derive(Clone, Copy)]
struct Reference {
    ntp: u64,
    tick: u32,
    at: Instant,
}

impl Reference {
    // Use the announced NTP interval, never network arrival spacing. Allow
    // 2 ms for quantization/jitter between the two sender-reported clocks.
    fn consistent(self, prior: Self) -> bool {
        let interval = self.ntp.wrapping_sub(prior.ntp);
        if !(SECOND / 2..=2 * SECOND).contains(&interval) || self.at <= prior.at {
            return false;
        }
        let expected = ((interval * u64::from(RATE) + SECOND / 2) >> 32) as u32;
        self.tick.wrapping_sub(prior.tick).abs_diff(expected) <= RATE / 500
    }
}

#[derive(Clone, Copy)]
struct Overlap {
    at: Instant,
    first_tick: u32,
    tick: u32,
    count: u8,
    ready: bool,
}

impl Overlap {
    fn fresh(self, now: Instant, tick: u32) -> bool {
        now.checked_duration_since(self.at)
            .is_some_and(|d| d <= Duration::from_secs(1))
            && tick.wrapping_sub(self.tick) <= RATE
    }
}

#[derive(Default)]
pub(super) struct Projection {
    reference: Option<Reference>,
    consistent: bool,
    own: [bool; 4],
    matches: [Option<Overlap>; 4],
    pub stats: EstimateStats,
}

impl Projection {
    pub fn report(&mut self, source: usize, accepted: bool, ntp: u64, tick: u32, now: Instant) {
        // Index zero is audio. A non-reference stripe that has ever sent its
        // own SR is ineligible, even if that SR is unusable or has gone stale.
        if source != 1 {
            if source > 1 {
                self.own[source - 1] = true;
            }
            return;
        }
        let current = Reference { ntp, tick, at: now };
        self.consistent = accepted && self.reference.is_some_and(|p| current.consistent(p));
        if self.consistent {
            self.stats.consistent_intervals += 1;
        } else {
            self.stats.suspect_intervals += u64::from(self.reference.is_some() || !accepted);
            self.matches = [None; 4];
        }
        self.reference = accepted.then_some(current);
    }

    pub fn overlap(&mut self, stripe: usize, tick: u32, now: Instant) {
        if !self.consistent || self.own[stripe] {
            return;
        }
        let slot = &mut self.matches[stripe];
        if let Some(prior) = slot.as_mut().filter(|p| p.fresh(now, tick)) {
            // Repeated timestamps do not extend the observation interval.
            if tick != prior.tick {
                prior.at = now;
                prior.tick = tick;
                prior.count = prior.count.saturating_add(1);
                prior.ready |= prior.count >= 4 && tick.wrapping_sub(prior.first_tick) >= RATE / 4;
            }
        } else {
            *slot = Some(Overlap {
                at: now,
                tick,
                first_tick: tick,
                count: 1,
                ready: false,
            });
        }
    }

    pub fn estimate(&mut self, stripe: usize, tick: u32, now: Instant) -> Option<u64> {
        if !self.consistent || self.stats.contradicted || stripe == 0 || self.own[stripe] {
            return None;
        }
        let anchor = self.reference?;
        let recent = self.matches[stripe]?;
        let step = tick.wrapping_sub(anchor.tick) as i32;
        if !recent.ready
            || !recent.fresh(now, tick)
            || now.checked_duration_since(anchor.at)? > Duration::from_secs(2)
            || step.unsigned_abs() > 2 * RATE
        {
            return None;
        }
        let delta = (i64::from(step) << 32) / i64::from(RATE);
        self.stats.units[stripe] += 1;
        Some(anchor.ntp.wrapping_add_signed(delta))
    }
}
