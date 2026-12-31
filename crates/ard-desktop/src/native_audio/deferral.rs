//! Deliver late arrivals that can still be placed in an
//! already running shared WASAPI stream. No endpoint or system clock changes.
//! A short read that reaches its deadline goes through normal underrun handling.

use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HANDLE,
    Media::Audio::IAudioClient,
    System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
        TIMER_ALL_ACCESS,
    },
};

use super::{AUDIO_SAMPLES, device::Wake};

const PERIOD: u32 = AUDIO_SAMPLES as u32;
const MIN_SPARE: u32 = 48;
const RECOVERED_WAIT: Duration = Duration::from_micros(7_500);
const DEFAULT_WAIT: Duration = Duration::from_micros(16_500);
const STABLE_WAIT: Duration = Duration::from_micros(17_500);

#[derive(Debug, Default, Clone, Copy)]
pub struct WaitStats {
    pub attempts: u64,
    pub rescued: u64,
    pub expired: u64,
    pub empty: u64,
    pub over_budget: u64,
    pub max_wait_us: u64,
}

pub(super) struct Deferral {
    timer: OwnedHandle,
    state: State,
}

pub(super) struct Read {
    pub wake: Wake,
    pub now: Instant,
    pub padding: u32,
    pub available: u32,
    pub short: bool,
}

impl Deferral {
    pub fn open(client: &IAudioClient, size: u32) -> Option<Self> {
        #[cfg(feature = "qa")]
        if std::env::var("HU_QA_AUDIO_DEFER").as_deref() == Ok("0") {
            return None;
        }
        if size < PERIOD * 2 + MIN_SPARE {
            return None;
        }
        // SAFETY: Query the configured shared engine. This path is
        // limited to endpoints with an observed ten-millisecond cadence.
        let mut period = 0;
        unsafe { client.GetDevicePeriod(Some(&mut period), None) }.ok()?;
        if period != 100_000 {
            return None;
        }
        // SAFETY: A private unnamed one-shot timer with no callback. A
        // system without high resolution timers retains normal rendering.
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok()?;
        Some(Self {
            timer: unsafe { OwnedHandle::from_raw_handle(handle.0) },
            state: State::default(),
        })
    }

    pub fn timer(&self) -> Option<HANDLE> {
        self.state
            .pending
            .map(|_| HANDLE(self.timer.as_raw_handle()))
    }

    pub fn hold(&mut self, read: Read, stats: &mut WaitStats) -> bool {
        let handle = HANDLE(self.timer.as_raw_handle());
        self.state.hold(read, stats, |limit| {
            let delay = limit.saturating_duration_since(Instant::now());
            let due = -(delay.as_nanos() as i64 / 100);
            // SAFETY: handle remains open. A negative delay arms a relative
            // timer, without APC, periodic wakeups or resuming the computer.
            due < 0 && unsafe { SetWaitableTimer(handle, &due, 0, None, None, false) }.is_ok()
        })
    }
}

#[derive(Default)]
struct State {
    events: [Option<Instant>; 5],
    pending: Option<(Instant, Duration)>,
}

impl State {
    /// Project the last five pulls onto the current event. The earliest
    /// projection anchors the deadline even if a callback arrived late.
    fn phase(&mut self, read: &Read, stats: &WaitStats) -> Option<(Instant, Duration)> {
        let available = read.available;
        if available != PERIOD && !(self.pending.is_some() && available == PERIOD * 2) {
            self.events = [None; 5];
            return None;
        }
        self.events.rotate_right(1);
        self.events[0] = Some(read.now);
        let mut earliest = read.now;
        let mut latest = read.now;
        // Include the current pull unconditionally. Only a past callback
        // can be the single late one, never the callback about to wait.
        let mut without_late = read.now;
        for (n, &event) in self.events.iter().enumerate().skip(1) {
            let projected = event? + Duration::from_millis(10 * n as u64);
            earliest = earliest.min(projected);
            without_late = without_late.max(latest.min(projected));
            latest = latest.max(projected);
        }
        let spread = latest - earliest;
        let spare =
            read.padding >= PERIOD + 2 * MIN_SPARE && stats.empty == 0 && stats.over_budget == 0;
        let tight = Duration::from_micros(500);
        let budget = if spread <= tight && spare {
            STABLE_WAIT
        } else if spread <= Duration::from_millis(2) {
            DEFAULT_WAIT
        } else if self.pending.is_none()
            && spare
            && spread < Duration::from_millis(5)
            && without_late - earliest <= tight
        {
            // The mixer caught up. Wait only inside this period, leaving
            // 2.5 ms before the next pull instead of skipping a second one.
            RECOVERED_WAIT
        } else {
            return None;
        };
        Some((earliest, budget))
    }

    fn hold(
        &mut self,
        read: Read,
        stats: &mut WaitStats,
        arm: impl FnOnce(Instant) -> bool,
    ) -> bool {
        let phase = matches!(read.wake, Wake::Render)
            .then(|| self.phase(&read, stats))
            .flatten();
        let Read {
            wake,
            now,
            padding,
            available,
            short,
        } = read;
        if let Some((start, budget)) = self.pending {
            let waited = now.saturating_duration_since(start);
            // The first skipped write leaves at least one full mixer pull.
            // For the second event require the exact expected pull, fresh
            // timing and positive padding. Never skip a third event.
            if short
                && padding >= MIN_SPARE
                && waited < budget
                && (matches!(wake, Wake::Control)
                    || (budget != RECOVERED_WAIT && phase.is_some() && available == PERIOD * 2))
            {
                return true;
            }
            self.pending = None;
            stats.max_wait_us = stats.max_wait_us.max(waited.as_micros() as u64);
            stats.empty += u64::from(padding == 0);
            stats.over_budget += u64::from(waited >= Duration::from_millis(19));
            if short {
                stats.expired += 1;
            } else if padding != 0 {
                stats.rescued += 1;
            }
            return false;
        }
        if short
            && padding >= PERIOD + MIN_SPARE
            && let Some((origin, budget)) = phase
        {
            if !arm(origin + budget) {
                return false;
            }
            self.pending = Some((origin, budget));
            stats.attempts += 1;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regular_state(now: Instant) -> State {
        State {
            events: std::array::from_fn(|i| Some(now - Duration::from_millis((i + 1) as u64 * 10))),
            pending: None,
        }
    }

    fn read(now: Instant, tick: u32, wake: Wake) -> Read {
        Read {
            now,
            wake,
            available: tick * PERIOD,
            padding: 1056 - tick * PERIOD,
            short: true,
        }
    }

    #[test]
    fn a_recovered_phase_does_not_extend_the_deadline() {
        let t = Instant::now();
        let mut state = regular_state(t);
        state.events[0] = Some(t - Duration::from_micros(8_637));
        let mut stats = WaitStats::default();
        assert!(
            state.hold(read(t, 1, Wake::Render), &mut stats, |limit| limit
                == t + DEFAULT_WAIT)
        );
        let mut state = regular_state(t);
        assert!(state.hold(
            read(t + Duration::from_micros(1_387), 1, Wake::Render),
            &mut stats,
            |limit| limit == t + DEFAULT_WAIT
        ));
        let mut state = regular_state(t);
        assert!(!state.hold(
            read(t + Duration::from_micros(2_001), 1, Wake::Render),
            &mut stats,
            |_| panic!()
        ));
    }

    #[test]
    fn one_past_delayed_pull_only_allows_a_short_wait_on_a_recovered_device() {
        let t = Instant::now();
        // Projected offsets and packet arrival times from two LAN sessions.
        for (offsets, arrival) in [([3, 5, 14, 2861], 6423), ([3396, 17, 13, 13], 3331)] {
            let mut state = regular_state(t);
            for (event, delay) in state.events.iter_mut().zip(offsets) {
                *event = Some(event.unwrap() + Duration::from_micros(delay));
            }
            let mut stats = WaitStats::default();
            let start = read(t, 1, Wake::Render);
            assert!(state.hold(start, &mut stats, |end| end
                == t + Duration::from_micros(7500)));
            let mut packet = read(t + Duration::from_micros(arrival), 1, Wake::Control);
            packet.short = false;
            assert!(!state.hold(packet, &mut stats, |_| panic!()));
            assert_eq!((stats.attempts, stats.rescued), (1, 1));
        }

        let delayed = || {
            let mut state = regular_state(t);
            state.events[0] = Some(t - Duration::from_millis(7));
            state
        };
        let mut stats = WaitStats::default();
        let mut two = delayed();
        two.events[1] = Some(t - Duration::from_millis(17));
        assert!(!two.hold(read(t, 1, Wake::Render), &mut stats, |_| panic!()));
        let mut tight = read(t, 1, Wake::Render);
        tight.padding = PERIOD + MIN_SPARE;
        assert!(!delayed().hold(tight, &mut stats, |_| panic!()));
        let mut state = delayed();
        assert!(state.hold(read(t, 1, Wake::Render), &mut stats, |_| true));
        let next = read(t + Duration::from_millis(10), 2, Wake::Render);
        assert!(!state.hold(next, &mut stats, |_| panic!()));
        assert_eq!(stats.expired, 1);
    }

    #[test]
    fn next_mixer_tick_and_packet_keep_one_deadline() {
        let t = Instant::now();
        let mut state = regular_state(t);
        let mut stats = WaitStats::default();
        assert!(
            state.hold(read(t, 1, Wake::Render), &mut stats, |limit| limit
                == t + STABLE_WAIT)
        );
        let tick = t + Duration::from_millis(10);
        assert!(state.hold(read(tick, 2, Wake::Render), &mut stats, |_| panic!()));
        let mut arrived = read(t + Duration::from_millis(14), 2, Wake::Control);
        arrived.short = false;
        assert!(!state.hold(arrived, &mut stats, |_| panic!()));
        assert_eq!((stats.attempts, stats.rescued, stats.expired), (1, 1, 0));
        assert_eq!(stats.max_wait_us, 14_000);
        assert!(state.pending.is_none());
    }

    #[test]
    fn tight_cadence_can_cover_a_late_burst_without_renewing_the_timer() {
        let t = Instant::now();
        let mut stats = WaitStats::default();
        let mut state = regular_state(t);
        assert!(state.hold(read(t, 1, Wake::Render), &mut stats, |_| true));
        let late = read(t + Duration::from_millis(17), 2, Wake::Control);
        assert!(state.hold(late, &mut stats, |_| panic!()));
        let mut burst = read(t + Duration::from_micros(17_100), 2, Wake::Control);
        burst.short = false;
        assert!(!state.hold(burst, &mut stats, |_| panic!()));
        assert_eq!((stats.rescued, stats.expired), (1, 0));

        let mut small = read(t, 1, Wake::Render);
        small.padding = PERIOD + MIN_SPARE;
        assert!(regular_state(t).hold(small, &mut stats, |end| end == t + DEFAULT_WAIT));
        stats.over_budget = 1;
        assert!(
            regular_state(t).hold(read(t, 1, Wake::Render), &mut stats, |end| end
                == t + DEFAULT_WAIT)
        );
    }

    #[test]
    fn timer_failure_missing_packets_and_unstable_cadence_do_not_mask_underruns() {
        let t = Instant::now();
        let mut stats = WaitStats::default();
        let mut state = regular_state(t);
        assert!(!state.hold(read(t, 1, Wake::Render), &mut stats, |_| false));
        let mut state = regular_state(t);
        assert!(state.hold(read(t, 1, Wake::Render), &mut stats, |_| true));
        assert!(!state.hold(
            read(t + STABLE_WAIT, 2, Wake::Deadline),
            &mut stats,
            |_| panic!()
        ));
        assert_eq!((stats.attempts, stats.rescued, stats.expired), (1, 0, 1));
        let mut state = regular_state(t);
        assert!(!state.hold(
            read(t + STABLE_WAIT, 1, Wake::Render),
            &mut stats,
            |_| panic!()
        ));
        let mut state = regular_state(t);
        let mut low = read(t, 1, Wake::Render);
        low.padding = PERIOD - 1;
        assert!(!state.hold(low, &mut stats, |_| panic!()));
        let mut state = regular_state(t);
        assert!(state.hold(read(t, 1, Wake::Render), &mut stats, |_| true));
        let mut dry = read(t + Duration::from_millis(21), 2, Wake::Render);
        dry.padding = 0;
        assert!(!state.hold(dry, &mut stats, |_| panic!()));
        assert_eq!((stats.empty, stats.over_budget, stats.expired), (1, 1, 2));
    }
}
