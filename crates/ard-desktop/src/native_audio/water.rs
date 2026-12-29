//! Optional QA writer aggregation. No extra work on the device thread.
use super::Row;
use serde_json::{Value, json};

const WIDTH_US: u64 = 2_000_000;
const MAX_BINS: usize = 4096;

#[derive(Default)]
struct Bucket {
    received: u64,
    lost: u64,
    max_gap_us: u64,
    max_pull_us: u64,
    observed: u64,
    consumed: u64,
    minimum: Option<u64>,
    sum: u64,
    maximum: u64,
    missing_clock: u64,
    abnormal: u64,
    generation_change: bool,
    restarted: bool,
}

#[derive(Default)]
struct Water {
    start: u64,
    last: u64,
    revision: u64,
    previous_padding: Option<u64>,
    previous_clock: Option<u64>,
    last_arrival: Option<i64>,
    buffer: u32,
    slots: Vec<Bucket>,
    overflow_rows: u64,
}

pub(super) struct Monitor(Option<Water>);

impl Default for Monitor {
    fn default() -> Self {
        Self((std::env::var("HU_QA_AUDIO_WATER").as_deref() == Ok("1")).then(Water::default))
    }
}

impl Monitor {
    pub(super) fn observe(&mut self, r: &Row, played: u64, rendered: u64) {
        if let Some(water) = self.0.as_mut() {
            water.observe(r, played, rendered);
        }
    }

    pub(super) fn summary(&self) -> Option<Value> {
        self.0.as_ref().map(Water::summary)
    }
}

impl Water {
    fn observe(&mut self, r: &Row, played: u64, rendered: u64) {
        if r.kind == 'V' {
            return;
        }
        let first = self.slots.is_empty();
        if first {
            // Exclude startup silences and pre-authorization observations.
            if r.kind == 'A' || r.played <= played {
                return;
            }
            self.start = r.at;
            self.revision = r.revision;
            self.buffer = r.buffer;
            self.previous_padding = Some(u64::from(r.buffer));
        }
        let reversed = self.last > r.at;
        self.last = self.last.max(r.at);
        let index = (self.last - self.start) / WIDTH_US;
        if index >= MAX_BINS as u64 {
            self.overflow_rows += 1;
            return;
        }
        let index = index as usize;
        while self.slots.len() <= index {
            self.slots.push(Bucket::default());
        }
        let bucket = &mut self.slots[index];
        let changed = self.revision != r.revision;
        let restarted = !first && r.startup.is_some();
        if changed || restarted {
            bucket.generation_change |= changed;
            bucket.restarted |= restarted;
            self.previous_padding = None;
            self.previous_clock = None;
            self.last_arrival = None;
            self.revision = r.revision;
        }
        bucket.abnormal += u64::from(reversed);
        if r.kind == 'A' {
            bucket.received += 1;
            bucket.lost += u64::from(r.lost);
            if let Some(prev) = self.last_arrival.replace(r.reference) {
                if r.reference >= prev {
                    bucket.max_gap_us = bucket.max_gap_us.max(r.reference.abs_diff(prev));
                } else {
                    bucket.abnormal += 1;
                }
            }
            return;
        }
        let padding = u64::from(r.padding);
        let written = r.rendered.saturating_sub(rendered);
        let effective = r.played.saturating_sub(played);
        let before = self.previous_padding.replace(padding + written);
        if r.buffer != self.buffer
            || r.buffer == 0
            || padding == 0
            || padding + written > u64::from(r.buffer)
            || before.is_none_or(|p| p < padding)
            || r.played < played
            || r.rendered < rendered
            || (written != effective && !first)
        {
            bucket.abnormal += 1;
        }
        // A control wake may service a pull before the next render signal.
        // Never count both wakes as separate mixer pulls.
        let Some(before) = before.filter(|&p| p > padding) else {
            return;
        };
        if r.clock == 0 || r.position == 0 || self.previous_clock.is_some_and(|t| r.clock <= t) {
            bucket.missing_clock += 1;
        }
        if let Some(prev) = self.previous_clock.replace(r.clock) {
            bucket.max_pull_us = bucket.max_pull_us.max(r.clock.saturating_sub(prev));
        }
        // Padding is recorded before writing, the software queue afterwards.
        // Add back only the PCM actually consumed by this release.
        let available = r.queued as u64 + effective + padding;
        bucket.observed += 1;
        bucket.consumed += before - padding;
        bucket.minimum = Some(bucket.minimum.map_or(available, |v| v.min(available)));
        bucket.maximum = bucket.maximum.max(available);
        bucket.sum += available;
    }

    fn summary(&self) -> Value {
        let last = (self.last - self.start) / WIDTH_US;
        let bins = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, b)| {
                json!({
                    "from_us": self.start + i as u64 * WIDTH_US,
                    "partial": i as u64 == last,
                    "arrivals": b.received,
                    "lost": b.lost,
                    "max_gap_us": b.max_gap_us,
                    "max_pull_us": b.max_pull_us,
                    "pulls": b.observed,
                    "consumed_pairs": b.consumed,
                    "min_pairs": b.minimum,
                    "max_pairs": b.minimum.map(|_| b.maximum),
                    "sum_pairs": b.sum,
                    "missing_clock": b.missing_clock,
                    "abnormal": b.abnormal,
                    "generation_change": b.generation_change,
                    "device_restart": b.restarted,
                })
            })
            .collect::<Vec<_>>();
        json!({
            "width_us": WIDTH_US,
            "capacity_pairs": self.buffer,
            "overflow_rows": self.overflow_rows,
            "overflow_bins": if self.overflow_rows > 0 { last + 1 - MAX_BINS as u64 } else { 0 },
            "last_at_us": (!bins.is_empty()).then_some(self.last),
            "partial_tail": !bins.is_empty(),
            "bins": bins,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Row {
        Row {
            kind: 'R',
            at: 100_000,
            revision: 1,
            buffer: 1056,
            padding: 576,
            played: 480,
            rendered: 480,
            queued: 2400,
            position: 960,
            clock: 21_000,
            ..Default::default()
        }
    }

    #[test]
    fn deferred_release_counts_each_physical_pull_once() {
        let mut w = Water::default();
        let mut r = sample();
        w.observe(&r, 0, 0);
        assert_eq!(w.slots[0].minimum, Some(3456));
        r.at += 10_000;
        r.clock += 10_000;
        r.queued = 0;
        w.observe(&r, 480, 480);
        r.at += 10_000;
        r.clock += 10_000;
        r.padding = 96;
        w.observe(&r, 480, 480);
        r.kind = 'D';
        r.at += 1_000;
        r.played += 960;
        r.rendered += 960;
        w.observe(&r, 480, 480);
        let b = &w.slots[0];
        assert_eq!((b.observed, b.minimum, b.maximum), (3, Some(96), 3456));
        assert_eq!(b.sum, 3456 + 576 + 96);
        assert_eq!(b.consumed, 3 * 480);
        assert_eq!((b.abnormal, b.missing_clock), (0, 0));
    }

    #[test]
    fn mark_empty_incomplete_reset_and_missing_clock_bins() {
        let mut w = Water::default();
        let mut r = sample();
        r.clock = 0;
        w.observe(&r, 0, 0);
        r.at += WIDTH_US * 2;
        r.revision += 1;
        r.kind = 'A';
        w.observe(&r, 480, 480);
        let summary = w.summary();
        let bins = summary["bins"].as_array().unwrap();
        assert_eq!(bins.len(), 3);
        assert_eq!(bins[0]["missing_clock"], 1);
        assert_eq!(bins[0]["partial"], false);
        assert!(bins[1]["min_pairs"].is_null());
        assert_eq!(bins[2]["generation_change"], true);
        assert_eq!(bins[2]["partial"], true);
        assert_eq!(summary["overflow_rows"], 0);
    }

    #[test]
    fn overflow_never_overwrites_or_grows_the_table() {
        let mut w = Water::default();
        let mut r = sample();
        w.observe(&r, 0, 0);
        r.kind = 'A';
        r.at += WIDTH_US * (MAX_BINS as u64 + 2);
        w.observe(&r, 480, 480);
        let summary = w.summary();
        assert_eq!(summary["overflow_rows"], 1);
        assert_eq!(summary["overflow_bins"], 3);
        assert_eq!(summary["bins"][0]["partial"], false);
        assert_eq!(summary["bins"][0]["min_pairs"], 3456);
        assert_eq!(summary["partial_tail"], true);
    }
}
