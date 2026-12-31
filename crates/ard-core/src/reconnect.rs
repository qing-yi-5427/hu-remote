// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard/reconnect-delay.js.

//! Retry budget for Windows Studio and native Android. The caller filters
//! user cancellation, identity and login failures, server termination,
//! guest logins and disabled reconnect before asking for a schedule.

use crate::STABLE_PLAYBACK;
use std::time::Duration;

pub const MAX_RETRIES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A dial may spend an existing budget but never open one.
    DialFailed,
    /// An authenticated session did not produce its first picture.
    FirstPicture,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Manual,
    Exhausted,
    Retry { attempt: usize, delay: Duration },
}

/// Times come from the local UI's monotonic clock. Commit the returned
/// attempt number only when scheduling the actual retry.
pub fn schedule(
    reason: Reason,
    virtual_display: bool,
    attempts: usize,
    since_previous: Option<Duration>,
    displayed_for: Option<Duration>,
) -> Decision {
    if (reason == Reason::DialFailed && attempts == 0)
        || (reason == Reason::FirstPicture && (attempts != 0 || displayed_for.is_some()))
    {
        return Decision::Manual;
    }
    let attempts = if displayed_for.is_some_and(|time| time >= STABLE_PLAYBACK) {
        0
    } else {
        attempts
    };
    if attempts >= MAX_RETRIES
        || (attempts > 0
            && reason != Reason::DialFailed
            && since_previous.is_some_and(|time| time < Duration::from_secs(2)))
    {
        return Decision::Exhausted;
    }
    let delay_ms = [500, 1000, 2000, 5000, 10000][attempts.min(4)];
    // Let WindowServer retire the old virtual screen before recreating it.
    Decision::Retry {
        attempt: attempts + 1,
        delay: Duration::from_millis(if virtual_display {
            delay_ms.max(6000)
        } else {
            delay_ms
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{Decision::*, Reason::*, *};

    fn after(ms: u64) -> Option<Duration> {
        Some(Duration::from_millis(ms))
    }

    fn wait(attempt: usize, ms: u64) -> Decision {
        Retry {
            attempt,
            delay: Duration::from_millis(ms),
        }
    }

    #[test]
    fn first_picture_can_retry_once_and_dials_only_continue_an_existing_chain() {
        assert_eq!(schedule(DialFailed, false, 0, None, None), Manual);
        for (remote, delay) in [(false, 500), (true, 6000)] {
            assert_eq!(
                schedule(FirstPicture, remote, 0, None, None),
                wait(1, delay)
            );
            assert_eq!(schedule(FirstPicture, remote, 1, after(8000), None), Manual);
            assert_eq!(schedule(FirstPicture, remote, 0, None, after(5)), Manual);
        }
        assert_eq!(
            schedule(Interrupted, false, 1, after(1999), after(300)),
            Exhausted
        );
        assert_eq!(
            schedule(Interrupted, false, 1, after(2000), after(300)),
            wait(2, 1000)
        );
        assert_eq!(
            schedule(DialFailed, false, 1, after(510), None),
            wait(2, 1000)
        );
    }

    #[test]
    fn virtual_retirement_budget_and_recovery_after_a_stable_minute() {
        for (i, direct) in [500, 1000, 2000, 5000]
            .into_iter()
            .chain([10000; 6])
            .enumerate()
        {
            for (remote, ms) in [(false, direct), (true, direct.max(6000))] {
                assert_eq!(
                    schedule(Interrupted, remote, i, after(8000), after(100)),
                    wait(i + 1, ms)
                );
            }
        }
        assert_eq!(
            schedule(DialFailed, true, 10, after(10000), None),
            Exhausted
        );
        assert_eq!(
            schedule(Interrupted, true, 10, after(80000), after(59999)),
            Exhausted
        );
        assert_eq!(
            schedule(Interrupted, true, 10, after(80000), after(60000)),
            wait(1, 6000)
        );
    }
}
