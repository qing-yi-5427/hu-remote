// SPDX-License-Identifier: MPL-2.0
// Derived from vendor/viewer/ard.html and ard/reconnect-delay.js.

//! Select a route for the next dial. Neither a visible desktop nor a past
//! login is authority for a *new* session. Every attempt authenticates again.
use super::{Failure, SessionControl, VideoOutcome};
use std::time::Duration;

pub const STABLE_PLAYBACK: Duration = Duration::from_secs(60);

/// Advisory only. The caller owns cancellation, retry limits, and backoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoRecovery {
    Same,
    Standard,
    TimedOut,
    Unconfirmed,
    RequireHevc,
    RequireHp,
    Decoder,
}

struct Loss {
    outcome: Option<VideoOutcome>,
    granted: bool,
    playback: Option<Duration>,
    explicit_hevc: bool,
    allow_standard: bool,
    retried: bool,
}

impl SessionControl {
    /// Return the terminal reason and redial decision from a single snapshot.
    /// An automatic HEVC selection is not an explicit user constraint.
    pub fn video_recovery(
        &self,
        explicit_hevc: bool,
        retried: bool,
    ) -> (Option<VideoOutcome>, VideoRecovery) {
        let Some(route) = self.shared.advanced.route.as_ref() else {
            return (None, VideoRecovery::Unconfirmed);
        };
        let Some(options) = route.options.as_ref() else {
            return (None, VideoRecovery::Unconfirmed);
        };
        let state = route.inner.lock().unwrap();
        let loss = Loss {
            outcome: state.outcome,
            granted: state.gate.virtual_login_granted(),
            playback: state.first_presented.map(|at| at.elapsed()),
            explicit_hevc,
            allow_standard: options.allow_standard_fallback,
            retried,
        };
        (loss.outcome, loss.next())
    }
}

impl Loss {
    fn next(&self) -> VideoRecovery {
        use VideoRecovery::*;
        if self.outcome == Some(VideoOutcome::StartupTimeout) {
            return if !self.retried && self.playback.is_none() {
                Same
            } else {
                TimedOut
            };
        }
        if self.outcome == Some(VideoOutcome::Failed(Failure::NoVirtualDisplay)) {
            return Unconfirmed;
        }
        let transport = self.outcome.is_none();
        let played = self.playback.is_some();
        let decoder = matches!(
            self.outcome,
            Some(VideoOutcome::Failed(
                Failure::Decoder | Failure::UnsupportedVideo
            ))
        );
        if decoder && (self.explicit_hevc || !self.granted || !self.allow_standard) {
            return Decoder;
        }
        if self.explicit_hevc {
            return if transport && played {
                Same
            } else {
                RequireHevc
            };
        }
        if !self.granted {
            // A confirmed HP picture on a shared login never permits RFB.
            return if transport && played {
                Same
            } else {
                Unconfirmed
            };
        }
        if !self.allow_standard {
            return if transport { Same } else { RequireHp };
        }
        // A short network interruption is not a codec failure. Keep audio
        // on the first redial after a confirmed picture, even in minute one.
        // A repeated early loss or an explicit media failure keeps the
        // existing fallback, including before the first usable picture.
        if transport
            && self
                .playback
                .is_some_and(|age| !self.retried || age >= STABLE_PLAYBACK)
        {
            Same
        } else {
            Standard
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use VideoOutcome::Failed;
    use VideoRecovery::*;
    const FIRST: Loss = Loss {
        outcome: None,
        granted: true,
        playback: None,
        explicit_hevc: false,
        allow_standard: true,
        retried: false,
    };

    #[test]
    fn preserve_working_media_on_first_interruption_and_bound_early_retries() {
        for retried in [false, true] {
            let mut loss = Loss { retried, ..FIRST };
            assert_eq!(loss.next(), Standard);
            for ms in [0, 1, 59_999, 60_000, 80_000] {
                loss.playback = Some(Duration::from_millis(ms));
                assert_eq!(
                    loss.next(),
                    if retried && ms < 60_000 {
                        Standard
                    } else {
                        Same
                    }
                );
            }
            for failure in [Failure::Decoder, Failure::BadAnswer, Failure::MediaStopped] {
                loss.outcome = Some(Failed(failure));
                assert_eq!(loss.next(), Standard);
            }
            loss.outcome = Some(VideoOutcome::Standard);
            assert_eq!(loss.next(), Standard);
        }
    }

    #[test]
    fn startup_grace_retries_once_in_the_same_mode() {
        for explicit_hevc in [true, false] {
            for granted in [true, false] {
                let mut loss = Loss {
                    explicit_hevc,
                    granted,
                    outcome: Some(VideoOutcome::StartupTimeout),
                    ..FIRST
                };
                assert_eq!(loss.next(), Same);
                loss.retried = true;
                assert_eq!(loss.next(), TimedOut);
                loss.retried = false;
                loss.playback = Some(Duration::ZERO);
                assert_eq!(loss.next(), TimedOut);
            }
        }
    }

    #[test]
    fn presentation_cannot_authorize_standard_or_relax_explicit_choices() {
        for playback in [None, Some(Duration::ZERO), Some(STABLE_PLAYBACK)] {
            for (granted, explicit_hevc, allow_standard, failure) in [
                (true, true, true, RequireHevc),
                (false, true, false, RequireHevc),
                (false, false, true, Unconfirmed),
                (false, false, false, Unconfirmed),
                (true, false, false, RequireHp),
            ] {
                let mut loss = Loss {
                    granted,
                    explicit_hevc,
                    allow_standard,
                    playback,
                    ..FIRST
                };
                assert_eq!(
                    loss.next(),
                    if playback.is_some() || granted && !explicit_hevc {
                        Same
                    } else {
                        failure
                    }
                );
                loss.outcome = Some(Failed(Failure::NoMessage1));
                assert_eq!(loss.next(), failure);
                loss.outcome = Some(Failed(Failure::UnsupportedVideo));
                assert_eq!(loss.next(), Decoder);
                loss.outcome = Some(Failed(Failure::NoVirtualDisplay));
                assert_eq!(loss.next(), Unconfirmed);
            }
        }
    }
}
