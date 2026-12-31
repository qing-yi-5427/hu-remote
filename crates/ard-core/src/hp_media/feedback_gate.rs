//! Interlock for the TCP reader, control writer and UDP media owner.
//!
//! Buffer feedback briefly when requesting a different display geometry.
//! A slow Mac still gets the original stream's feedback. Once a complete
//! answer arrives, the reader's guard takes over until commit or rejection.
//! Neither gate blocks media reception or can recall a datagram in the OS.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};

#[derive(Clone)]
pub(crate) struct FeedbackGate(Arc<State>);

struct State {
    answers: AtomicUsize,
    origin: Instant,
    resize_until_us: AtomicU64,
}

impl Default for FeedbackGate {
    fn default() -> Self {
        Self(Arc::new(State {
            answers: AtomicUsize::new(0),
            origin: Instant::now(),
            resize_until_us: AtomicU64::new(0),
        }))
    }
}

/// One guard per bounded input-queue entry. It follows an accepted answer
/// into the worker command. An ignored or rejected answer drops its guard
/// in the writer instead. A later answer must survive either release.
#[must_use]
pub(crate) struct AnswerPending(Arc<State>);

impl FeedbackGate {
    pub(crate) fn answer(&self) -> AnswerPending {
        self.0.answers.fetch_add(1, Ordering::AcqRel);
        AnswerPending(self.0.clone())
    }

    /// Only the control writer starts and retires geometry requests. Keep
    /// at most two rate-report periods in the existing bounded UDP FIFO.
    pub(crate) fn begin_resize(&self, now: Instant) {
        let until = now + super::stream::RATE_INTERVAL * 2;
        let us = until.duration_since(self.0.origin).as_micros() as u64;
        self.0.resize_until_us.store(us, Ordering::Release);
    }

    pub(crate) fn end_resize(&self) {
        self.0.resize_until_us.store(0, Ordering::Release);
    }

    pub(super) fn resize_until(&self) -> Option<Instant> {
        let us = self.0.resize_until_us.load(Ordering::Acquire);
        (us != 0).then(|| self.0.origin + std::time::Duration::from_micros(us))
    }

    pub(super) fn pending(&self) -> bool {
        // Observe retirement before checking the guard that supersedes it.
        self.resize_until()
            .is_some_and(|until| Instant::now() < until)
            || self.0.answers.load(Ordering::Acquire) != 0
    }
}

impl Drop for AnswerPending {
    fn drop(&mut self) {
        self.0.answers.fetch_sub(1, Ordering::AcqRel);
    }
}
