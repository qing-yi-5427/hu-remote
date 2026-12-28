//! Demand accounting for one opt-in, silent shared render stream. Read
//! client padding before a write. The stream clock itself stays nominal.
use super::AUDIO_SAMPLES;

const PERIOD: u32 = AUDIO_SAMPLES as u32;
const PREFETCH: u32 = 32;
const SPARE: u32 = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pull {
    pub raw: u32,
    pub count: u32,
    pub nominal: u32,
    pub valid: bool,
}

pub(super) struct Demand {
    previous: u32,
    pub logical: u32,
    pub extra: i64,
    pub prefetch: u32,
    activation: Option<u32>,
}

impl Demand {
    pub(super) fn new(ordinary: u32) -> Self {
        Self {
            previous: ordinary,
            logical: ordinary,
            extra: 0,
            prefetch: 0,
            activation: None,
        }
    }

    /// Only the first transition from nominal to a fractional source rate
    /// initializes this device's mixer history. Never re-arm on a later step.
    pub(super) fn activating(&mut self) {
        self.activation.get_or_insert(0);
    }

    /// A zero-sized observation can be a control wake, including one that
    /// fills a previously deferred write. Never count it as another pull.
    pub(super) fn observe(&mut self, padding: u32) -> Option<Pull> {
        let previous = std::mem::replace(&mut self.previous, padding);
        if previous == padding {
            return None;
        }
        let raw = previous.saturating_sub(padding);
        let mut count = raw;
        if let Some(tick) = &mut self.activation {
            if *tick < 3
                && self.prefetch == 0
                && self.logical >= PERIOD * 2 + SPARE + PREFETCH + 2
                && raw == PERIOD + PREFETCH + 1
            {
                // This exact 513-pair demand was measured at initiation.
                // Retain all source data. Account for 32 pairs newly
                // resident in the mixer by reducing client fill once.
                self.logical -= PREFETCH;
                self.prefetch = PREFETCH;
                count -= PREFETCH;
            }
            *tick = tick.saturating_add(1);
        }
        let nominal = (count + PERIOD / 2) / PERIOD * PERIOD;
        let valid = nominal != 0 && count.abs_diff(nominal) <= 1 && padding != 0;
        if valid {
            self.extra += i64::from(count) - i64::from(nominal);
        }
        Some(Pull {
            raw,
            count,
            nominal,
            valid,
        })
    }

    pub(super) fn submitted(&mut self, count: u32) {
        self.previous = self.previous.saturating_add(count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_mixer_prefetch_cannot_change_ordinary_capacity_or_discard_samples() {
        let mut d = Demand::new(1056);
        assert_eq!(d.observe(1056), None);
        assert_eq!(d.observe(576).unwrap().count, 480);
        d.submitted(480);
        d.activating();
        let initial = d.observe(543).unwrap();
        assert_eq!(
            initial,
            Pull {
                raw: 513,
                count: 481,
                nominal: 480,
                valid: true
            }
        );
        assert_eq!((d.logical, d.prefetch, d.extra), (1024, 32, 1));
        assert_eq!(d.observe(543), None);
        let delayed = d.observe(64).unwrap();
        assert!(delayed.valid);
        assert_eq!(d.extra, 0);
        d.submitted(960);
        assert_eq!(d.observe(544).unwrap().raw, 480);
        d.submitted(480);
        d.activating();
        assert!(!d.observe(511).unwrap().valid);
        assert_eq!((d.logical, d.prefetch, d.extra), (1024, 32, 0));
    }

    #[test]
    fn refuse_unknown_pull_before_activation_or_outside_startup() {
        let mut d = Demand::new(1056);
        assert!(!d.observe(543).unwrap().valid);
        d.submitted(513);
        d.activating();
        for _ in 0..3 {
            assert!(d.observe(576).unwrap().valid);
            d.submitted(480);
        }
        assert!(!d.observe(543).unwrap().valid);
        assert_eq!((d.logical, d.prefetch, d.extra), (1056, 0, 0));
        assert!(!d.observe(544).unwrap().valid);
        assert!(!d.observe(0).unwrap().valid);
    }

    #[test]
    fn prohibit_prefetch_when_two_worst_case_mixer_periods_would_not_fit() {
        let mut d = Demand::new(1041);
        d.activating();
        assert!(!d.observe(528).unwrap().valid);
        assert_eq!((d.logical, d.prefetch), (1041, 0));
    }
}
