//! Timings only. Online estimates run on the QA file worker. Keeping a
//! fixed histogram and running moments avoids retaining one record per tick.
use super::Row;
use serde_json::{Value, json};

#[derive(Default)]
struct Trend {
    n: u64,
    first: f64,
    last: f64,
    mean_t: f64,
    mean_y: f64,
    tt: f64,
    ty: f64,
}

impl Trend {
    fn add(&mut self, time_us: f64, value_us: f64) {
        if self.n == 0 {
            self.first = time_us;
        }
        self.last = time_us;
        self.n += 1;
        let dt = time_us - self.mean_t;
        self.mean_t += dt / self.n as f64;
        self.mean_y += (value_us - self.mean_y) / self.n as f64;
        self.tt += dt * (time_us - self.mean_t);
        self.ty += dt * (value_us - self.mean_y);
    }

    fn ppm(&self, uninterrupted: bool) -> Option<f64> {
        // Short clips are useful for deterministic functional checks but
        // contain too few independent clock observations to infer drift.
        (uninterrupted && self.n >= 60 && self.last - self.first >= 60_000_000. && self.tt > 0.)
            .then(|| self.ty / self.tt * 1e6)
    }
}

const STEP_US: u64 = 100;
const LIMIT: usize = 10_000;

struct Distribution {
    bins: Box<[u32]>,
    total: u64,
    clipped: u64,
    max_abs: u64,
}

impl Default for Distribution {
    fn default() -> Self {
        Self {
            bins: vec![0; 2 * LIMIT + 1].into_boxed_slice(),
            total: 0,
            clipped: 0,
            max_abs: 0,
        }
    }
}

impl Distribution {
    fn add(&mut self, us: i64) {
        let magnitude = us.unsigned_abs();
        self.max_abs = self.max_abs.max(magnitude);
        self.total += 1;
        let index = (magnitude + STEP_US / 2) / STEP_US;
        self.clipped += u64::from(magnitude > LIMIT as u64 * STEP_US);
        let i = index.min(LIMIT as u64) as usize;
        let bin = if us >= 0 { LIMIT + i } else { LIMIT - i };
        self.bins[bin] = self.bins[bin].saturating_add(1);
    }

    fn rank(&self, percentile: u64, absolute: bool) -> Option<i64> {
        if self.total == 0 || self.clipped != 0 {
            return None;
        }
        let mut rank = (self.total * percentile).div_ceil(100);
        for i in 0..=if absolute { LIMIT } else { 2 * LIMIT } {
            let weight = if absolute {
                u64::from(self.bins[LIMIT + i])
                    + if i == 0 {
                        0
                    } else {
                        u64::from(self.bins[LIMIT - i])
                    }
            } else {
                u64::from(self.bins[i])
            };
            if rank <= weight {
                let index = i as i64 - if absolute { 0 } else { LIMIT as i64 };
                return Some(index * STEP_US as i64);
            }
            rank -= weight;
        }
        None
    }
}

#[derive(Default)]
pub(super) struct Clocks {
    revision: Option<u64>,
    changed: bool,
    audio: u64,
    mapped_audio: u64,
    video: u64,
    mapped_video: u64,
    input: Trend,
    endpoint: Trend,
    queue: Trend,
    video_skew: Trend,
    skew: Distribution,
}

impl Clocks {
    pub(super) fn observe(&mut self, r: &Row) {
        self.changed |= *self.revision.get_or_insert(r.revision) != r.revision;
        match r.kind {
            'A' => {
                // Access units are exactly 10 ms. Fit sample time against
                // authenticated arrival, not callback dispatch time.
                let time = r.reference as f64;
                self.input.add(time, self.audio as f64 * 10_000.0 - time);
                self.audio += 1;
                self.mapped_audio += u64::from(r.correlated);
            }
            'V' => {
                self.video += 1;
                self.mapped_video += u64::from(r.correlated);
                if r.correlated
                    && let Some(skew) = r.skew
                {
                    self.skew.add(skew);
                    self.video_skew.add(r.at as f64, skew as f64);
                }
            }
            'R' if r.clock != 0 && r.position != 0 => {
                let t = r.clock as f64;
                self.endpoint.add(t, r.position as f64 * 1e6 / 48_000. - t);
                self.queue.add(r.at as f64, r.queued as f64 * 1e6 / 48_000.);
            }
            _ => {}
        }
    }

    pub(super) fn summary(&self, clean: bool) -> Value {
        let continuous = clean && !self.changed;
        let absolute = [50, 95, 99].map(|q| self.skew.rank(q, true));
        let signed = [50, 95, 99].map(|q| self.skew.rank(q, false));
        json!({
            "single_revision": !self.changed,
            "continuous": continuous,
            "mapped_audio": self.mapped_audio,
            "video_observations": self.video,
            "mapped_video": self.mapped_video,
            "valid_video_skews": self.skew.total,
            "skew_histogram_step_us": STEP_US,
            "skew_outside_histogram": self.skew.clipped,
            "skew_signed_us": signed,
            "skew_abs_us": absolute,
            "max_abs_skew_us": (self.skew.total!=0).then_some(self.skew.max_abs),
            "input_ppm": self.input.ppm(continuous),
            "endpoint_ppm": self.endpoint.ppm(continuous),
            "queue_ppm": self.queue.ppm(continuous),
            "skew_ppm": self.video_skew.ppm(continuous),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_fit_independent_clocks_only_across_a_continuous_window() {
        let mut clocks = Clocks::default();
        for n in 0..=12_000u64 {
            let us = n * 10_000;
            let packet = Row {
                kind: 'A',
                at: us,
                reference: us as i64,
                revision: 1,
                correlated: n >= 100,
                ..Default::default()
            };
            clocks.observe(&packet);
            clocks.observe(&Row {
                kind: 'R',
                clock: us + n / 5,
                position: n * 480,
                queued: 2880,
                ..packet
            });
            clocks.observe(&Row {
                kind: 'V',
                skew: Some(-90_000 - (n / 5) as i64),
                ..packet
            });
        }
        let measured = clocks.summary(true);
        assert_eq!(measured["input_ppm"].as_f64(), Some(0.));
        assert!((measured["endpoint_ppm"].as_f64().unwrap() + 20.).abs() < 0.01);
        assert!((measured["skew_ppm"].as_f64().unwrap() + 20.).abs() < 0.01);
        assert_eq!(measured["queue_ppm"].as_f64(), Some(0.));
        assert_eq!(measured["mapped_audio"], 11_901);
        assert_eq!(measured["valid_video_skews"], 11_901);
        assert!(clocks.summary(false)["input_ppm"].is_null());
        clocks.observe(&Row {
            revision: 2,
            ..Default::default()
        });
        assert!(clocks.summary(true)["endpoint_ppm"].is_null());
    }

    #[test]
    fn absolute_and_signed_ranks_count_zero_once_and_refuse_overflow() {
        let mut distribution = Distribution::default();
        assert_eq!(distribution.rank(50, true), None);
        for n in [-1_000_000, -1200, -1, 50, 5000] {
            distribution.add(n);
        }
        assert_eq!(distribution.rank(50, false), Some(0));
        assert_eq!(distribution.rank(95, false), Some(5000));
        assert_eq!(distribution.rank(50, true), Some(1200));
        assert_eq!(distribution.rank(95, true), Some(1_000_000));
        distribution.add(-1_000_001);
        assert_eq!(distribution.rank(50, true), None);
        assert_eq!(distribution.clipped, 1);
        assert_eq!(distribution.max_abs, 1_000_001);
    }
}
