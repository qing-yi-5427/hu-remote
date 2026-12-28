//! Permission for operations which can finish after their initiating UI event.
//! A snapshot of "writable now" cannot distinguish a new grant from the old one.
use super::{SessionControl, Shared};
use std::sync::{
    Weak,
    atomic::{AtomicU64, Ordering},
};

/// Change the boolean and invalidate older readers in one atomic operation.
/// The low bit is the current value. A repeated report is not a revocation.
#[derive(Default)]
pub(crate) struct AccessFlag(AtomicU64);

impl AccessFlag {
    pub(crate) fn new(value: bool) -> Self {
        Self(AtomicU64::new(u64::from(value)))
    }

    pub(crate) fn revision(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) fn get(&self) -> bool {
        self.revision() & 1 != 0
    }

    pub(crate) fn set(&self, value: bool) {
        let mut current = self.revision();
        while (current & 1 != 0) != value {
            match self.0.compare_exchange_weak(
                current,
                current.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(latest) => current = latest,
            }
        }
    }
}

/// A revocable snapshot of one authenticated, writable ARD session.
/// It does not extend the lifetime of that session. Recheck before publishing
/// a result, in addition to the platform's focus, file and clipboard checks.
#[derive(Clone)]
pub struct ExchangePermit {
    owner: Weak<Shared>,
    view: u64,
    display: Option<u64>,
}

impl ExchangePermit {
    /// Check the session identity as well as the lifetime of this grant.
    pub fn valid_for(&self, control: &SessionControl) -> bool {
        std::ptr::eq(self.owner.as_ptr(), std::sync::Arc::as_ptr(&control.shared)) && self.valid()
    }

    pub fn valid(&self) -> bool {
        self.owner.upgrade().is_some_and(|shared| {
            !shared.closed.load(Ordering::Acquire)
                && shared.require_exchange().is_ok()
                && self.view == shared.advanced.view_only.revision()
                && self.display
                    == shared
                        .advanced
                        .route
                        .as_ref()
                        .map(|r| r.exchange_revision())
        })
    }
}

impl SessionControl {
    /// Resizing a confirmed display suspends pointer coordinates, not exchange.
    /// A read-only transition or loss of display ownership, even a brief one,
    /// invalidates a permit permanently.
    pub fn exchange_permit(&self) -> Option<ExchangePermit> {
        let access = &self.shared.advanced;
        let permit = ExchangePermit {
            owner: std::sync::Arc::downgrade(&self.shared),
            view: access.view_only.revision(),
            display: access.route.as_ref().map(|r| r.exchange_revision()),
        };
        permit.valid().then_some(permit)
    }
}

#[test]
fn repeated_reports_preserve_a_grant_and_round_trips_do_not() {
    for initial in [true, false] {
        let flag = AccessFlag::new(initial);
        let first = flag.revision();
        flag.set(initial);
        assert_eq!(flag.revision(), first);
        flag.set(!initial);
        assert_ne!(flag.get(), initial);
        flag.set(initial);
        assert_eq!(flag.get(), initial);
        assert_ne!(flag.revision(), first);
    }
}
