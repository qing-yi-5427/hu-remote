//! Only the first complete standard framebuffer is timed. Never poll an
//! already visible, static desktop. Reuse the RFB writer's existing wait.
use std::time::{Duration, Instant};

const INITIAL: Duration = Duration::from_secs(4);
const AFTER_REQUEST: Duration = Duration::from_secs(10);
const LIMIT: Duration = Duration::from_secs(60);

pub(super) struct FirstPicture {
    check: Instant,
    deadline: Instant,
    received: u64,
    requested: bool,
}

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Wait(Duration),
    Refresh,
    Timeout,
}

impl FirstPicture {
    pub fn new(now: Instant, received: u64) -> Self {
        Self {
            check: now + INITIAL,
            deadline: now + LIMIT,
            received,
            requested: false,
        }
    }

    pub fn poll(&mut self, now: Instant, received: u64) -> Step {
        if now >= self.deadline {
            return Step::Timeout;
        }
        if now >= self.check {
            // A large first rectangle can occupy many reads, particularly
            // through SSH. Small status and cursor messages alone should
            // not postpone recovery indefinitely.
            let progress = received.saturating_sub(self.received) >= 4096;
            self.received = received;
            if !progress {
                if self.requested {
                    return Step::Timeout;
                }
                self.requested = true;
                self.check = now + AFTER_REQUEST;
                return Step::Refresh;
            }
            self.check = now
                + if self.requested {
                    AFTER_REQUEST
                } else {
                    INITIAL
                };
        }
        Step::Wait(self.check.min(self.deadline) - now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_refresh_for_an_idle_login_and_time_for_a_slow_first_image() {
        let now = Instant::now();
        let mut wait = FirstPicture::new(now, 500);
        assert_eq!(wait.poll(now, 500), Step::Wait(INITIAL));
        assert_eq!(wait.poll(now + INITIAL, 700), Step::Refresh);
        let retry = now + INITIAL + AFTER_REQUEST;
        assert_eq!(wait.poll(retry, 65536), Step::Wait(AFTER_REQUEST));
        assert_eq!(wait.poll(retry + AFTER_REQUEST, 65536), Step::Timeout);
        let mut wait = FirstPicture::new(now, 0);
        assert_eq!(wait.poll(now + INITIAL, 32768), Step::Wait(INITIAL));
        assert_eq!(
            wait.poll(now + LIMIT - Duration::from_secs(1), 90000),
            Step::Wait(Duration::from_secs(1))
        );
        assert_eq!(wait.poll(now + LIMIT, 110000), Step::Timeout);
    }
}
