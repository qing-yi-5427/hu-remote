//! Android's existing window@auto policy, ported from android/viewer/media.js.
//! Manual display requests never call the controller. It consumes fresh,
//! generation-bound receiver intervals only when the activity is visible.

use ard_core::{hp_control::DisplayRequest, hp_media::MediaStats};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Copy)]
pub(super) struct Counts {
    pub submitted: u64,
    pub decoded: u64,
    pub references: u64,
    pub burst: u64,
}

#[derive(Clone, Copy)]
struct Sample {
    ms: u64,
    counts: Counts,
    stripes: u64,
    backlog: u64,
    received: u64,
    lost: u64,
}

#[derive(Default)]
pub(super) struct Adaptive {
    previous: Option<(u64, Instant, Counts)>,
    interval: Option<Sample>,
    sampled: Option<Instant>,
    changed: Option<Instant>,
    proposed: Option<(DisplayRequest, u8)>,
    level: u8,
    bad: u8,
    good: u8,
}

pub(in crate::native) fn adjusted(original: DisplayRequest, level: u8) -> Option<DisplayRequest> {
    let mode = original.mode().ok()?;
    let ratio = match (level, original.scale) {
        (0, _) => return Some(original),
        (1, 2) => 100,
        (1, 1) | (2, 2) => 80,
        (2, 1) => 65,
        _ => return None,
    };
    let scale = |size: u16| (u32::from(size) * ratio + 50) / 100;
    Some(DisplayRequest::new(
        scale(mode.width),
        scale(mode.height),
        1,
    ))
}

impl Adaptive {
    pub(super) fn begin(&mut self, generation: u64, now: Instant) {
        self.previous = Some((generation, now, Counts::default()));
        self.good = 0;
        self.bad = 0;
        self.interval = None;
        self.proposed = None;
    }

    pub(super) fn record(
        &mut self,
        network: &MediaStats,
        counts: Counts,
        backlog: usize,
        stripes: u8,
        now: Instant,
    ) {
        let generation = network.generation;
        let previous = self.previous.replace((generation, now, counts));
        let (ms, from) = match previous {
            Some((id, at, before)) if id == generation => (
                (now.saturating_duration_since(at).as_micros() as u64 + 500) / 1000,
                before,
            ),
            _ => {
                self.good = 0;
                self.bad = 0;
                // The first counters include the warm-up interval, whose
                // actual duration is unknown. Never infer pressure from it.
                self.interval = None;
                return;
            }
        };
        let streams = network.video_network.iter().flatten();
        self.interval = Some(Sample {
            ms,
            stripes: stripes.into(),
            backlog: backlog as u64,
            received: streams.clone().map(|s| s.received).sum(),
            lost: streams.map(|s| s.lost).sum(),
            counts: Counts {
                submitted: counts.submitted.saturating_sub(from.submitted),
                decoded: counts.decoded.saturating_sub(from.decoded),
                references: counts.references.saturating_sub(from.references),
                burst: counts.burst.saturating_sub(from.burst),
            },
        });
    }

    fn next(&mut self, s: Sample, now: Instant) -> u8 {
        let age = |at| now.saturating_duration_since(at);
        if self
            .sampled
            .is_some_and(|at| age(at) > Duration::from_millis(2500))
        {
            self.bad = 0;
            self.good = 0;
        }
        self.sampled = Some(now);
        let Counts {
            submitted,
            decoded,
            references,
            burst,
        } = s.counts;
        if !(500..=2000).contains(&s.ms) || submitted * 1000 < 12 * s.ms {
            self.bad = 0;
            self.good = 0;
            return self.level;
        }
        let stripes = s.stripes;
        let ordinary = if stripes == 1 && burst > 0 && burst <= references && burst <= decoded {
            references - burst
        } else {
            references
        };
        let pressure = s.backlog >= 5 * stripes
            || (s.backlog >= 2 * stripes && decoded * 100 < submitted * 85)
            || (ordinary >= 2 * stripes && ordinary * 100 > submitted * 15);
        let total = s.received + s.lost;
        let loss = total >= 80 && s.lost * 40 >= total;
        self.bad = if pressure || loss {
            self.bad.saturating_add(1)
        } else {
            0
        };
        self.good = if self.bad == 0 && s.backlog <= stripes && s.lost == 0 && ordinary == 0 {
            self.good.saturating_add(1)
        } else {
            0
        };
        let elapsed = self.changed.map_or(Duration::MAX, age);
        if self.level < 2 && self.bad >= 3 && elapsed >= Duration::from_secs(8) {
            self.level + 1
        } else if self.level > 0 && self.good >= 30 && elapsed >= Duration::from_secs(30) {
            self.level - 1
        } else {
            self.level
        }
    }

    pub(super) fn consider(
        &mut self,
        generation: u64,
        original: DisplayRequest,
        current: (u16, u16),
        now: Instant,
        resize: impl FnOnce(DisplayRequest) -> bool,
    ) -> u8 {
        if self.previous.is_none_or(|(id, at, _)| {
            generation != id || now.saturating_duration_since(at) > Duration::from_millis(2500)
        }) {
            return self.level;
        }
        let Some(sample) = self.interval.take() else {
            return self.level;
        };
        // An interval without a matching Resizing(true) did not commit the
        // previous proposal. Do not charge its cooldown or carry it forward.
        self.proposed = None;
        let proposed = self.next(sample, now);
        if proposed != self.level
            && let Some(request) = adjusted(original, proposed)
            && request.mode().is_ok_and(|mode| mode.pixels() != current)
            && resize(request)
        {
            self.proposed = Some((request, proposed));
        }
        self.level
    }

    pub(super) fn resize_started(&mut self, requested: Option<DisplayRequest>, now: Instant) -> u8 {
        if let Some((expected, proposed)) = self.proposed.take()
            && requested == Some(expected)
        {
            self.changed = Some(now);
            self.level = proposed;
            self.good = 0;
            self.bad = 0;
        }
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: DisplayRequest = DisplayRequest::new(1440, 900, 2);

    fn sample(references: u64, burst: u64) -> Sample {
        Sample {
            ms: 1000,
            stripes: 1,
            backlog: 0,
            received: 1000,
            lost: 0,
            counts: Counts {
                submitted: 30,
                decoded: 30,
                references,
                burst,
            },
        }
    }

    #[test]
    fn auto_preserves_retina_layout_first_and_clips_through_shared_mode() {
        assert_eq!(adjusted(DISPLAY, 0), Some(DISPLAY));
        let one = adjusted(DISPLAY, 1).unwrap();
        assert_eq!(one, DisplayRequest::new(1440, 900, 1));
        assert_eq!(adjusted(one, 1), adjusted(DISPLAY, 2));
        assert_eq!(adjusted(one, 1).unwrap().width, 1152);
        assert_eq!(adjusted(one, 2).unwrap().width, 936);
        assert_eq!(adjusted(DISPLAY, 3), None);
        let small = DisplayRequest::new(800, 480, 1);
        assert_eq!(
            adjusted(small, 2).unwrap().mode().unwrap().pixels(),
            (800, 480)
        );
    }

    #[test]
    fn ignore_short_bursts_only_when_confirmed_for_this_single_stream_interval() {
        let now = Instant::now();
        for (case, expected) in [
            (sample(6, 6), 0),
            (sample(6, 1), 1),
            (sample(6, 7), 1),
            (
                Sample {
                    stripes: 4,
                    ..sample(8, 8)
                },
                1,
            ),
            (
                Sample {
                    backlog: 5,
                    ..sample(6, 6)
                },
                1,
            ),
            (
                Sample {
                    lost: 25,
                    received: 975,
                    ..sample(6, 6)
                },
                1,
            ),
        ] {
            let mut auto = Adaptive::default();
            for i in 1..=3 {
                assert_eq!(
                    auto.next(case, now + Duration::from_secs(i)),
                    if i == 3 { expected } else { 0 }
                );
            }
        }
    }

    #[test]
    fn automatic_steps_only_on_fresh_reports_and_successful_resize() {
        let start = Instant::now();
        let mut auto = Adaptive::default();
        let network = MediaStats {
            generation: 4,
            ..Default::default()
        };
        for i in 0..=49 {
            let now = start + Duration::from_secs(i);
            let counts = Counts {
                submitted: i * 60,
                decoded: i * 60,
                ..Default::default()
            };
            let pressure = !(5..35).contains(&i);
            auto.record(&network, counts, if pressure { 5 } else { 0 }, 1, now);
            let current = if auto.level == 0 {
                (2880, 1800)
            } else {
                (1440, 900)
            };
            let old = auto.level;
            assert_eq!(auto.consider(3, DISPLAY, current, now, |_| panic!()), old);
            let mut sent = None;
            assert_eq!(
                auto.consider(4, DISPLAY, current, now, |request| {
                    sent = Some(request);
                    i != 3
                }),
                old
            );
            let level = auto.resize_started(sent, now);
            assert_eq!(
                level,
                match i {
                    4..=33 | 42.. => 1,
                    _ => 0,
                },
                "second {i}"
            );
            assert_eq!(auto.consider(4, DISPLAY, current, now, |_| panic!()), level);
        }
    }

    #[test]
    fn queue_admission_and_unrelated_reoffers_do_not_change_quality() {
        let start = Instant::now();
        let mut auto = Adaptive::default();
        auto.begin(5, start);
        let mut requested = None;
        for i in 1..=4 {
            let now = start + Duration::from_secs(i);
            auto.previous = Some((5, now, Counts::default()));
            auto.interval = Some(sample(9, 0));
            let level = auto.consider(5, DISPLAY, (2880, 1800), now, |r| {
                requested = Some(r);
                true
            });
            assert_eq!(level, 0);
            assert!(auto.changed.is_none());
            if i == 3 {
                assert!(requested.is_some());
                assert_eq!(auto.resize_started(Some(DISPLAY), now), 0);
                assert_eq!(auto.resize_started(requested, now), 0);
                requested = None;
            }
        }
        assert!(requested.is_some());
        auto.begin(6, start + Duration::from_secs(5));
        assert_eq!(auto.resize_started(requested, start), 0);
        assert!(auto.changed.is_none());
    }

    #[test]
    fn stale_or_quiet_windows_reset_the_pressure_streak() {
        let start = Instant::now();
        let mut auto = Adaptive::default();
        for i in [0, 1, 6, 7, 8, 9, 10, 11] {
            let mut s = sample(7, 0);
            if i == 8 {
                s.counts.submitted = 11;
            }
            assert_eq!(
                auto.next(s, start + Duration::from_secs(i)),
                u8::from(i == 11)
            );
        }
    }
}
