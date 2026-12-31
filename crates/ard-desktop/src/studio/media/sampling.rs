//! Keep the last complete media sampling interval, independent of panel refresh.
//! A coded picture is one stripe, a commit updates the displayed desktop.

use super::{Duration, Instant, MediaStats, Player, Presented};
use ard_core::hp_media::{AssemblyStats, CaptureStats};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::studio) struct Pipeline {
    pub ms: u64,
    pub packets: u64,
    pub malformed: u64,
    pub assembled: u64,
    pub before_key: u64,
    pub resync_drops: u64,
    pub submitted: u64,
    pub decoded: u64,
    // v0.3.5's decoder skip counter has no equivalent on this path.
    pub dropped: Option<u64>,
    pub late_stripes: u64,
    pub superseded_stripes: u64,
    pub commits: u64,
    pub reference_only: u64,
    pub buffered: usize,
    pub backlog: u16,
}

#[derive(Clone, Copy)]
struct Sample {
    generation: u64,
    at: Instant,
    assembly: AssemblyStats,
    queue: CaptureStats,
}

#[derive(Default)]
pub(super) struct Sampling {
    last: Option<Sample>,
    interval: Option<Pipeline>,
}

impl Sampling {
    pub(super) fn record(
        &mut self,
        at: Instant,
        net: &MediaStats,
        frame: Option<(u64, CaptureStats, u16)>,
    ) {
        let Some((_, queue, backlog)) = frame.filter(|(g, _, _)| *g == net.generation) else {
            *self = Self::default();
            return;
        };
        let sample = Sample {
            generation: net.generation,
            at,
            assembly: net.assembly,
            queue,
        };
        self.interval = self
            .last
            .replace(sample)
            .and_then(|first| sample.since(first, backlog));
    }
}

impl Sample {
    fn since(self, first: Self, backlog: u16) -> Option<Pipeline> {
        let ms = self.at.checked_duration_since(first.at)?.as_millis();
        if self.generation != first.generation || ms == 0 {
            return None;
        }
        let (a, b) = (self.assembly, first.assembly);
        let (p, q) = (self.queue, first.queue);
        Some(Pipeline {
            ms: ms.try_into().ok()?,
            packets: a.packets.checked_sub(b.packets)?,
            malformed: a.malformed.checked_sub(b.malformed)?,
            assembled: a.pictures.checked_sub(b.pictures)?,
            before_key: a.discarded.checked_sub(b.discarded)?,
            resync_drops: a.skipped.checked_sub(b.skipped)?,
            submitted: p.submitted.checked_sub(q.submitted)?,
            decoded: p.decoded.checked_sub(q.decoded)?,
            dropped: None,
            late_stripes: p.late.checked_sub(q.late)?,
            superseded_stripes: p.superseded.checked_sub(q.superseded)?,
            commits: p.commits.checked_sub(q.commits)?,
            reference_only: p.retired.checked_sub(q.retired)?,
            buffered: a.buffered,
            backlog,
        })
    }
}

pub(in crate::studio) struct Snapshot {
    pub last: Option<Presented>,
    pub network: Option<Box<MediaStats>>,
    pub pipeline: Option<Pipeline>,
    pub failed: Option<&'static str>,
    pub intervals: Option<[f64; 3]>,
}

impl Player {
    pub(in crate::studio) fn snapshot(&self) -> Snapshot {
        // The GPU callback takes this lock. No percentile sorting, serialization,
        // file I/O, font work or user interaction may take place while held.
        let (mut last, mut network, mut pipeline, failed, times) = {
            let s = self.status.lock().unwrap();
            (
                s.last,
                s.network.clone(),
                s.sampling.interval,
                s.failed,
                s.times.clone(),
            )
        };
        if let (Some(p), Some(n)) = (last, network.as_ref()) {
            match p.stream.generation.cmp(&n.generation) {
                std::cmp::Ordering::Less => {
                    last = None;
                    pipeline = None;
                }
                std::cmp::Ordering::Greater => {
                    network = None;
                    pipeline = None;
                }
                std::cmp::Ordering::Equal => {}
            }
        }
        let now = Instant::now();
        let intervals = last.and_then(|_| {
            quantiles(
                times
                    .into_iter()
                    .filter(|&t| now.saturating_duration_since(t) <= Duration::from_secs(10)),
            )
        });
        Snapshot {
            last,
            network,
            pipeline: last.and(pipeline),
            failed,
            intervals,
        }
    }
}

pub(super) fn quantiles(mut times: impl Iterator<Item = Instant>) -> Option<[f64; 3]> {
    let mut prev = times.next()?;
    let mut gaps = Vec::with_capacity(times.size_hint().1.unwrap_or(0));
    for time in times {
        gaps.push(time.saturating_duration_since(prev).as_secs_f64() * 1000.);
        prev = time;
    }
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_unstable_by(f64::total_cmp);
    Some([50, 95, 99].map(|n| gaps[(gaps.len() * n).div_ceil(100) - 1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_does_not_splice_different_generations_or_fill_counter_resets() {
        let mut s = Sampling::default();
        let at = Instant::now();
        let mut n = MediaStats {
            generation: 1,
            ..Default::default()
        };
        let mut q = CaptureStats {
            commits: 3,
            ..Default::default()
        };
        let step = Duration::from_millis(1009);
        s.record(at, &n, Some((1, q, 9)));
        assert!(s.interval.is_none());
        n.assembly.packets = 519;
        n.assembly.pictures = 185;
        n.assembly.buffered = 4;
        q.commits = 63;
        q.retired = 1;
        q.late = 1;
        q.superseded = 2;
        s.record(at + step, &n, Some((1, q, 2)));
        let p = s.interval.unwrap();
        assert_eq!(
            (p.ms, p.packets, p.assembled, p.commits),
            (1009, 519, 185, 60)
        );
        assert_eq!(
            (
                p.dropped,
                p.late_stripes,
                p.superseded_stripes,
                p.reference_only,
                p.buffered,
                p.backlog
            ),
            (None, 1, 2, 1, 4, 2)
        );
        s.record(at + step * 2, &n, Some((1, q, 0)));
        assert_eq!(s.interval.unwrap().commits, 0);
        n.generation = 2;
        s.record(at + step * 3, &n, Some((2, q, 0)));
        assert!(s.interval.is_none());
        q.commits = 0;
        s.record(at + step * 4, &n, Some((2, q, 0)));
        assert!(s.interval.is_none());
        s.record(at + step * 5, &n, Some((1, q, 0)));
        assert!(s.last.is_none());
        s.record(at + step * 6, &n, Some((2, q, 0)));
        assert!(s.interval.is_none());
        s.record(at + step * 7, &n, None);
        assert!(s.last.is_none());
    }

    #[test]
    fn exact_nearest_rank_percentiles_distinguish_tails_and_unknown() {
        let now = Instant::now();
        let points = (0..=100u64).map(|n| now + Duration::from_millis(n * (n + 1) / 2));
        assert_eq!(quantiles(points), Some([50., 95., 99.]));
        assert_eq!(quantiles([now].into_iter()), None);
    }
}
