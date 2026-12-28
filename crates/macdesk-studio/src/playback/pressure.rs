//! Opt-in desktop catch-up experiment. Only track enqueue times while the
//! switch is set. The first fragment's timestamp would include reassembly
//! delay, not the time spent in the compressed decoder FIFO.

use super::*;

pub(super) struct Arrivals(Option<VecDeque<Instant>>);

impl Default for Arrivals {
    fn default() -> Self {
        Self(
            (std::env::var("HU_QA_VIDEO_CATCH_UP").as_deref() == Ok("1"))
                .then(|| VecDeque::with_capacity(MAX_INPUT)),
        )
    }
}

impl Arrivals {
    pub(super) fn clear(&mut self) {
        if let Some(times) = self.0.as_mut() {
            times.clear();
        }
    }

    pub(super) fn push(&mut self) {
        if let Some(times) = self.0.as_mut() {
            times.push_back(Instant::now());
        }
    }

    pub(super) fn pop(&mut self) {
        if let Some(times) = self.0.as_mut() {
            times.pop_front();
        }
    }

    pub(super) fn consider(
        &self,
        waiting: &VecDeque<VideoPicture>,
        queue: &mut CaptureQueue<Layer>,
        backend: &mut Backend,
    ) {
        let Some(times) = self.0.as_ref() else { return };
        let Some(&first) = times.front().filter(|_| times.len() == waiting.len()) else {
            return;
        };
        // While the inbox is locked, marking stores only two DONs on the
        // worker. No driver calls, payload copies or speculative submissions.
        let _ = queue.catch_up_waiting(waiting.iter(), first, Instant::now(), |range| {
            backend.mark_references(range)
        });
    }
}

#[cfg(test)]
#[path = "pressure_tests.rs"]
mod tests;
