//! Interlock for the TCP reader, control writer and UDP media owner.
//!
//! A resize must keep acknowledging the original stream while the Mac is
//! considering an offer. Once an answer has arrived, defer starting a new
//! feedback send until its disposition is known. A datagram already in the
//! OS is not recalled. No media thread waits for the reader or the writer.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Default)]
pub(crate) struct FeedbackGate(Arc<AtomicUsize>);

/// One guard per bounded input-queue entry. It follows an accepted answer
/// into the worker command. An ignored or rejected answer drops its guard
/// in the writer instead. A later answer must survive either release.
#[must_use]
pub(crate) struct AnswerPending(Arc<AtomicUsize>);

impl FeedbackGate {
    pub(crate) fn answer(&self) -> AnswerPending {
        self.0.fetch_add(1, Ordering::AcqRel);
        AnswerPending(self.0.clone())
    }

    pub(super) fn pending(&self) -> bool {
        self.0.load(Ordering::Acquire) != 0
    }
}

impl Drop for AnswerPending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
