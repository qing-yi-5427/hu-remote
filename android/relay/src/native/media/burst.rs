//! A short SurfaceView delivery burst can follow a stalled UI or transport.
//! Match the old Android decoder's conservative burst bounds. Never skip
//! compressed units and never omit a pair after either output has arrived.

use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Recovery {
    last: Option<Instant>,
    candidate: Option<Candidate>,
}

struct Candidate {
    start: Instant,
    placement: i32,
    source: u16,
    don: u64,
    tokens: [i32; 8],
    count: usize,
}

impl Recovery {
    pub(super) fn picture(
        &mut self,
        now: Instant,
        placement: Option<i32>,
        source: u16,
        don: u64,
        token: i32,
    ) -> Option<[i32; 2]> {
        let gap = now.checked_duration_since(self.last.replace(now)?)?;
        let candidate = self.candidate.take();
        let placement = placement?;
        if (Duration::from_millis(80)..Duration::from_millis(200)).contains(&gap) {
            let mut tokens = [0; 8];
            tokens[0] = token;
            self.candidate = Some(Candidate {
                start: now,
                placement,
                source,
                don,
                tokens,
                count: 1,
            });
            return None;
        }
        let mut burst = candidate?;
        if burst.placement != placement
            || gap > Duration::from_millis(12)
            || now.duration_since(burst.start) > Duration::from_millis(30)
            || source != burst.source.wrapping_add(burst.count as u16)
            || don <= burst.don
        {
            return None;
        }
        burst.don = don;
        burst.tokens[burst.count] = token;
        burst.count += 1;
        let n = burst.count;
        let pair = (n >= 4 && n % 2 == 0).then(|| [burst.tokens[n - 3], burst.tokens[n - 2]]);
        if n < burst.tokens.len() {
            self.candidate = Some(burst);
        }
        pair
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace(gap_ms: u64, delta_ms: u64, bad: Option<usize>, skip: bool) -> Vec<[i32; 2]> {
        let mut burst = Recovery::default();
        let t = Instant::now();
        burst.picture(t, Some(5), 65533, 88, 50);
        (0..10)
            .filter_map(|i| {
                burst.picture(
                    t + Duration::from_millis(gap_ms + i as u64 * delta_ms),
                    if bad == Some(i) { None } else { Some(5) },
                    65534u16.wrapping_add((i + usize::from(skip && i == 1)) as u16),
                    i as u64 + 89,
                    i as i32 + 51,
                )
            })
            .collect()
    }

    #[test]
    fn pairs_are_bounded_and_frame_numbers_wrap() {
        assert_eq!(trace(80, 3, None, false), [[52, 53], [54, 55], [56, 57]]);
        assert_eq!(trace(199, 10, None, false), [[52, 53]]);
        assert!(trace(80, 11, None, false).is_empty());
        assert!(trace(200, 3, None, false).is_empty());
        assert!(trace(79, 3, None, false).is_empty());
        assert!(trace(100, 3, Some(2), false).is_empty());
        assert!(trace(100, 3, None, true).is_empty());
    }

    #[test]
    fn changed_layout_and_repeated_don_cancel_a_burst() {
        for (placement, don) in [(4, 3), (3, 2)] {
            let mut r = Recovery::default();
            let now = Instant::now();
            for (i, (ms, id, d)) in [
                (0, 3, 1),
                (100, 3, 2),
                (103, placement, don),
                (105, 3, 4),
                (107, 3, 5),
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(
                    r.picture(
                        now + Duration::from_millis(ms),
                        Some(id),
                        i as u16,
                        d,
                        i as i32 + 1
                    ),
                    None
                );
            }
        }
    }
}
