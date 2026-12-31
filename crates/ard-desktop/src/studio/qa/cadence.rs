//! QA-only, fixed-memory timing of pictures actually passed to the Studio
//! observer. No pixels, packet contents, identities or absolute timestamps.
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_millis(50);
const BIN_US: u128 = 100;
const BINS: usize = 2001;

pub(in crate::studio) struct Captures {
    last: Option<(Instant, Instant)>,
    delays: Box<[u64]>,
    count: u64,
    overflow: u64,
    max_us: u128,
    reversed_arrivals: u64,
    long_arrival: u64,
    long_notice: u64,
    both: u64,
}

impl Default for Captures {
    fn default() -> Self {
        Self {
            last: None,
            delays: vec![0; BINS].into_boxed_slice(),
            count: 0,
            overflow: 0,
            max_us: 0,
            reversed_arrivals: 0,
            long_arrival: 0,
            long_notice: 0,
            both: 0,
        }
    }
}

impl Captures {
    pub(in crate::studio) fn reset(&mut self) {
        if self.count != 0 {
            *self = Self::default();
        }
    }

    pub(in crate::studio) fn record(&mut self, first: Instant, shown: Instant) {
        if let Some((prior, previous)) = self.last {
            // Arrival order may differ from presentation order. Preserve
            // reversals as a separate count rather than treating them as gaps.
            self.reversed_arrivals += u64::from(first < prior);
            let arrival = first.saturating_duration_since(prior) > INTERVAL;
            let notice = shown.saturating_duration_since(previous) > INTERVAL;
            self.long_arrival += u64::from(arrival);
            self.long_notice += u64::from(notice);
            self.both += u64::from(arrival && notice);
        }
        self.last = Some((first, shown));
        self.count += 1;
        let delay = shown.duration_since(first);
        let slot = delay.as_nanos().div_ceil(BIN_US * 1000);
        if slot < BINS as u128 {
            self.delays[slot as usize] += 1;
        } else {
            self.overflow += 1;
        }
        self.max_us = self.max_us.max(delay.as_micros());
    }

    fn upper_us(&self, percentile: u64) -> Option<u128> {
        let mut remaining = (self.count * percentile).div_ceil(100);
        if remaining == 0 {
            return None;
        }
        for (i, n) in self.delays.iter().enumerate() {
            if remaining <= *n {
                return Some(i as u128 * BIN_US);
            }
            remaining -= n;
        }
        None
    }

    pub(in crate::studio) fn report(&self) -> Value {
        json!({
            "observations":self.count,
            "arrival_reversals":self.reversed_arrivals,
            "first_packet_gaps_over_50_ms":self.long_arrival,
            "notice_gaps_over_50_ms":self.long_notice,
            "both_over_50_ms":self.both,
            "first_packet_to_notice_us":{
                "bin_us":BIN_US, "over_200_ms":self.overflow, "max":self.max_us,
                "p50_upper":self.upper_us(50), "p95_upper":self.upper_us(95), "p99_upper":self.upper_us(99),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_compare_the_same_successive_pictures() {
        let mut stats = Captures::default();
        let origin = Instant::now();
        for (a, b) in [
            (0, 2),
            (51, 55),
            (53, 111),
            (105, 112),
            (103, 113),
            (153, 163),
        ] {
            stats.record(
                origin + Duration::from_millis(a),
                origin + Duration::from_millis(b),
            );
        }
        assert_eq!(stats.count, 6);
        assert_eq!(stats.long_arrival, 2);
        assert_eq!(stats.long_notice, 2);
        assert_eq!(stats.both, 1);
        assert_eq!(stats.reversed_arrivals, 1);
    }

    #[test]
    fn upward_rounding_and_overflow_are_explicit() {
        let mut stats = Captures::default();
        let zero = Instant::now();
        assert_eq!(stats.upper_us(95), None);
        for ns in [0, 100_000, 100_001, 200_000_000, 200_000_001] {
            stats.record(zero, zero + Duration::from_nanos(ns));
        }
        assert_eq!(stats.upper_us(20), Some(0));
        assert_eq!(stats.upper_us(40), Some(100));
        assert_eq!(stats.upper_us(50), Some(200));
        assert_eq!(stats.upper_us(80), Some(200_000));
        assert_eq!(stats.upper_us(99), None);
        assert_eq!(stats.overflow, 1);
        stats.reset();
        assert_eq!(stats.count, 0);
        assert_eq!(stats.upper_us(50), None);
    }
}
