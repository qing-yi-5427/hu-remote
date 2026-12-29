//! QA only. Never infer a safe reserve from a mean or a single gap.
//! Evaluated on actual mixer pulls, before new PCM is released.
use std::time::{Duration, Instant};

const PERIOD: u32 = 480;
const SPARE: u32 = 48;
const LEARN: u32 = 30;
const RECENT: u32 = 12;
const PULLS: u32 = 200;
const STEP_MILLIHZ: u32 = 250;
const LEVELS: u32 = 7;
const MAX_PREFETCH: u32 = 32;
const MAX_DEBIT: u32 = STEP_MILLIHZ * LEVELS * RECENT * 2 / 1000;
const GAP: Duration = Duration::from_millis(100);

pub(super) struct Guard {
    floor: u32,
    activation_margin: u32,
    learned: u32,
    base_low: u32,
    base_sum: u32,
    recent: u32,
    recent_low: u32,
    recent_mean: u32,
    rate: u32,
    pub resets: u32,
    pub low_stops: u32,
}

impl Guard {
    pub(super) fn new(ordinary_capacity: u32) -> Self {
        Self {
            activation_margin: MAX_PREFETCH,
            floor: ordinary_capacity + PERIOD + SPARE + MAX_DEBIT,
            learned: 0,
            base_low: u32::MAX,
            base_sum: 0,
            recent: 0,
            recent_low: u32::MAX,
            recent_mean: u32::MAX,
            rate: 0,
            resets: 0,
            low_stops: 0,
        }
    }

    pub(super) fn millihz(&self) -> u32 {
        self.rate
    }

    pub(super) fn learned(&self) -> u32 {
        self.learned
    }

    fn clear_recent(&mut self) {
        self.recent = 0;
        self.recent_low = u32::MAX;
        self.recent_mean = u32::MAX;
    }

    fn reset(&mut self) {
        self.resets = self.resets.saturating_add(1);
        self.learned = 0;
        self.base_low = u32::MAX;
        self.base_sum = 0;
        self.rate = 0;
        self.clear_recent();
    }

    fn stop_if_low(&mut self, low: u32) -> bool {
        if self.learned < LEARN || low >= self.floor {
            return false;
        }
        if self.rate != 0 {
            self.low_stops = self.low_stops.saturating_add(1);
        }
        self.rate = 0;
        self.clear_recent();
        true
    }

    /// Admit only complete, regularly clocked two-second intervals.
    fn accept(&mut self, low: u32, mean: u32) {
        if self.learned < LEARN {
            self.learned += 1;
            self.base_low = self.base_low.min(low);
            self.base_sum += mean;
            return;
        }
        if self.stop_if_low(low) {
            return;
        }
        self.recent_low = self.recent_low.min(low);
        self.recent_mean = self.recent_mean.min(mean);
        self.recent += 1;
        if self.recent != RECENT {
            return;
        }

        let floor = (self.floor + self.activation_margin).max(self.base_low + PERIOD);
        let headroom = self.recent_low.saturating_sub(floor).min(
            self.recent_mean
                .saturating_sub(self.base_sum / LEARN + PERIOD),
        );
        // Quantize to exactly representable source rates. A complete
        // 24-second dwell adds six stereo pairs per 0.25 Hz step.
        let target = (headroom.min(PERIOD) * LEVELS / PERIOD) * STEP_MILLIHZ;
        self.rate = target.clamp(
            self.rate.saturating_sub(STEP_MILLIHZ),
            self.rate + STEP_MILLIHZ,
        );
        self.clear_recent();
    }
}

#[derive(Default)]
struct Window {
    arrivals: u32,
    pulls: u32,
    first_clock_us: u64,
    low: Option<u32>,
    sum: u32,
}

pub(super) struct Meter {
    pub guard: Guard,
    window: Window,
    last_arrival: Option<Instant>,
    last_clock: Option<u64>,
}

impl Meter {
    pub(super) fn new(size: u32) -> Self {
        Self {
            guard: Guard::new(size),
            window: Window::default(),
            last_arrival: None,
            last_clock: None,
        }
    }

    pub(super) fn with_margin(size: u32, activation_margin: u32) -> Self {
        let mut meter = Self::new(size);
        meter.guard.activation_margin = activation_margin;
        meter
    }

    fn reject(&mut self) {
        self.guard.reset();
        self.window = Window::default();
        self.last_clock = None;
    }

    pub(super) fn arrival(&mut self, at: Instant, good: bool) {
        if !good
            || self
                .last_arrival
                .replace(at)
                .is_some_and(|last| at < last || at - last > GAP)
        {
            self.reject();
        }
        self.window.arrivals = self.window.arrivals.saturating_add(1);
    }

    pub(super) fn pull(&mut self, now: Instant, clock_us: u64, available: Option<u32>) {
        let Some(low) = available.filter(|_| {
            self.last_arrival
                .is_some_and(|last| now.saturating_duration_since(last) <= GAP)
                && clock_us != 0
                && self
                    .last_clock
                    .is_none_or(|last| clock_us > last && clock_us - last <= 20_000)
        }) else {
            self.reject();
            return;
        };
        self.last_clock = Some(clock_us);
        self.guard.stop_if_low(low);
        let b = &mut self.window;
        if b.pulls == 0 {
            b.first_clock_us = clock_us;
        }
        b.pulls += 1;
        b.low = Some(b.low.map_or(low, |previous| previous.min(low)));
        b.sum += low;
        if b.pulls < PULLS {
            return;
        }
        let complete = std::mem::take(&mut self.window);
        if !(190..=210).contains(&complete.arrivals)
            || !(1_970_000..=2_010_000).contains(&(clock_us - complete.first_clock_us))
        {
            self.reject();
            return;
        }
        self.guard
            .accept(complete.low.unwrap(), complete.sum / PULLS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_of_one_statistic_or_an_incomplete_window_does_not_qualify() {
        let mut guard = Guard::new(1056);
        for _ in 0..30 {
            guard.accept(96, 3200);
        }
        for _ in 0..12 {
            guard.accept(2750, 3200);
        }
        assert_eq!(guard.millihz(), 0);
        for n in 0..7 {
            for _ in 0..11 {
                guard.accept(2750, 5200);
                assert_eq!(guard.millihz(), n * 250);
            }
            guard.accept(2750, 5200);
            assert_eq!(guard.millihz(), (n + 1) * 250);
        }
        assert!(guard.stop_if_low(1625));
        assert_eq!((guard.millihz(), guard.low_stops), (0, 1));
        assert_eq!(guard.learned(), LEARN);
    }

    #[test]
    fn stale_input_clock_discontinuity_and_invalidated_pcm_disarm_immediately() {
        let t = Instant::now();
        for kind in 0..6 {
            let mut meter = Meter::new(1056);
            for n in 1..=8400 {
                let at = t + Duration::from_millis(n * 10);
                meter.arrival(at, true);
                let available = if n <= 6000 { 2800 } else { 5000 };
                meter.pull(at, n * 10_000, Some(available));
                assert_eq!(meter.guard.millihz(), if n == 8400 { 250 } else { 0 });
            }
            let end = t + Duration::from_millis(84_000);
            match kind {
                0 => meter.arrival(end + Duration::from_millis(101), true),
                1 => meter.arrival(end, false),
                2 => meter.pull(end, 84_020_001, Some(5000)),
                3 => meter.pull(end, 0, Some(5000)),
                4 => meter.pull(end, 84_010_000, None),
                _ => meter.pull(end + Duration::from_millis(101), 84_010_000, Some(5000)),
            }
            assert_eq!(meter.guard.learned(), 0);
            assert_eq!(meter.guard.millihz(), 0);
            assert_eq!(meter.guard.resets, 1);
        }
    }

    #[test]
    fn quarter_hz_agrees_with_python_repeated_deidentified_envelope() {
        let data = include_str!("../../../../qa/native/audio/soak64.water.csv");
        let clean = data
            .lines()
            .skip(2)
            .take(30)
            .map(|line| {
                let fields: Vec<u32> = line.split(',').map(|s| s.parse().unwrap()).collect();
                (fields[12], fields[7] / fields[5])
            })
            .collect::<Vec<_>>();
        let mut guard = Guard::new(1056);
        let mut first = None;
        let mut minimum = u32::MAX;
        let mut total = 0_u64;
        let mut prefetch = 0;
        for (n, &(low, mean)) in clean.iter().cycle().take(2700).enumerate() {
            let growth = (n as u64 * 96_000 * 17_243 / (1_000_000_000 * 480)) as u32 * 480;
            let applied = guard.millihz();
            total += u64::from(applied) * 2;
            if applied != 0 {
                prefetch = 32;
                first.get_or_insert(n * 2);
            }
            let debit = total.div_ceil(1000) as u32 + prefetch;
            let current_low = low + growth - debit;
            if applied != 0 {
                minimum = minimum.min(current_low);
            }
            guard.accept(current_low, mean + growth - debit);
        }
        assert_eq!((first, total, minimum), (Some(2344), 2_298_000, 1731));
    }
}
