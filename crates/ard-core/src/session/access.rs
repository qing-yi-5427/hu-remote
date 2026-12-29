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

/// Stored only inside the originating session. Callers crossing session
/// boundaries use a permit, which also checks the owner's identity.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct WriteGrant {
    view: u64,
    display: Option<u64>,
}

impl WriteGrant {
    pub(crate) fn capture(shared: &Shared) -> Self {
        let access = &shared.advanced;
        Self {
            view: access.view_only.revision(),
            display: access.route.as_ref().map(|r| r.exchange_revision()),
        }
    }

    pub(crate) fn valid(self, shared: &Shared) -> bool {
        !shared.closed.load(Ordering::Acquire)
            && shared.advanced.writable().is_ok()
            && self.view == shared.advanced.view_only.revision()
            && self.display
                == shared
                    .advanced
                    .route
                    .as_ref()
                    .map(|r| r.exchange_revision())
    }
}

/// A revocable snapshot of one authenticated, writable ARD session.
/// It does not extend the lifetime of that session. Recheck before publishing
/// a result, in addition to the platform's focus, file and clipboard checks.
#[derive(Clone)]
pub struct ExchangePermit {
    owner: Weak<Shared>,
    grant: WriteGrant,
}

impl ExchangePermit {
    /// Check the session identity as well as the lifetime of this grant.
    pub fn valid_for(&self, control: &SessionControl) -> bool {
        std::ptr::eq(self.owner.as_ptr(), std::sync::Arc::as_ptr(&control.shared)) && self.valid()
    }

    pub fn valid(&self) -> bool {
        self.owner.upgrade().is_some_and(|shared| {
            shared.native && shared.advanced.enabled && self.grant.valid(&shared)
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    viewport: u64,
    display: u64,
    video: u64,
    continuity: u64,
}

impl Target {
    fn capture(shared: &Shared) -> Self {
        let access = &shared.advanced;
        Self {
            viewport: shared.viewport.load(Ordering::Acquire),
            display: access.current.snapshot(),
            video: access
                .route
                .as_ref()
                .map_or(0, |route| route.progress.generation.load(Ordering::Acquire)),
            continuity: access
                .route
                .as_ref()
                .map_or(0, |route| route.uninterrupted.revision()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TypingGrant {
    write: WriteGrant,
    confirmed: Option<Target>,
}

impl TypingGrant {
    pub(super) fn ordinary(shared: &Shared) -> Self {
        Self {
            write: WriteGrant::capture(shared),
            confirmed: None,
        }
    }

    pub(crate) fn valid(self, shared: &Shared) -> bool {
        self.confirmed.is_none_or(|target| {
            shared.native
                && shared.input_geometry.load(Ordering::Acquire) == (target.viewport >> 32) as u32
                && shared
                    .advanced
                    .route
                    .as_ref()
                    .is_none_or(|r| r.confirmed_input(target.video))
                && target == Target::capture(shared)
        }) && self.write.valid(shared)
    }
}

/// A confirmation bound to a particular ARD screen. Works on a classic
/// shared desktop as well as Studio, without enabling file exchange.
#[derive(Clone)]
pub struct TypingPermit {
    owner: Weak<Shared>,
    pub(super) grant: TypingGrant,
}

impl TypingPermit {
    pub fn valid_for(&self, control: &SessionControl) -> bool {
        std::ptr::eq(self.owner.as_ptr(), std::sync::Arc::as_ptr(&control.shared))
            && self.grant.valid(&control.shared)
    }
}

impl SessionControl {
    /// Capture the visible target before showing a confirmation dialog.
    /// An ordinary input event does not need this extra geometry check.
    pub fn typing_permit(&self) -> Option<TypingPermit> {
        let permit = TypingPermit {
            owner: std::sync::Arc::downgrade(&self.shared),
            grant: TypingGrant {
                write: WriteGrant::capture(&self.shared),
                confirmed: Some(Target::capture(&self.shared)),
            },
        };
        permit.valid_for(self).then_some(permit)
    }

    /// Resizing a confirmed display suspends pointer coordinates, not exchange.
    /// A read-only transition or loss of display ownership, even a brief one,
    /// invalidates a permit permanently.
    pub fn exchange_permit(&self) -> Option<ExchangePermit> {
        let permit = ExchangePermit {
            owner: std::sync::Arc::downgrade(&self.shared),
            grant: WriteGrant::capture(&self.shared),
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
