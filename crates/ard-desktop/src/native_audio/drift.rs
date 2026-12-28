//! An explicitly authorized, muted QA stream. The default shared client is
//! initialized first so an unrecognized endpoint can always keep its
//! original format, logical capacity, timer policy and rate.
use super::{
    AUDCLNT_SHAREMODE_SHARED, AUDIO_SAMPLES, CLSCTX_ALL, IAudioClient, adjustment::Control,
    demand::Demand, wave_format,
};
use std::time::Instant;
use windows::{
    Win32::Media::Audio::{AUDCLNT_STREAMFLAGS_RATEADJUST, IMMDevice},
    core::GUID,
};

#[path = "low_water.rs"]
mod low_water;
use low_water::Meter;

const PRIVATE_SESSION: GUID = GUID::from_u128(0xc072ac8e_97c1_491b_ba9f_e30a651f8aa9);
const PERIOD: u32 = AUDIO_SAMPLES as u32;
const PHASE: u32 = 2400;
const PAIR: i64 = 100_000;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stats {
    pub allocated: u32,
    pub logical: u32,
    pub requested_millihz: u32,
    pub applied_millihz: u32,
    pub changes: u32,
    pub learned: u32,
    pub resets: u32,
    pub low_stops: u32,
    pub prefetch: u32,
    pub extra: i64,
    // Expected consumption in units of 1/100,000 of one stereo pair.
    pub expected: u64,
    pub max_residual: u64,
    pub pulls: u64,
    pub active_ticks: u64,
    pub active_minimum: Option<u32>,
    pub disarmed: u32,
}

const UNAVAILABLE: u32 = 1;
const UNEXPECTED_DEMAND: u32 = 2;
const SERVICE_FAILED: u32 = 4;
const RESIDUAL: u32 = 8;
const CANCELLED: u32 = 16;
const NO_ACK: u32 = 32;
const SKEW_AMBIGUOUS: u32 = 64;

impl Stats {
    pub(crate) fn unavailable() -> Self {
        Self {
            disarmed: UNAVAILABLE,
            ..Self::default()
        }
    }
}

/// Demand is observed at the mixer, ahead of the device clock. Apply each
/// measured extra sample at the end of that nominal mixer quantum. Never
/// project a requested rate onto an unobserved sample position.
#[derive(Default)]
struct Head {
    nominal: u64,
    reached: i64,
    next: Option<(u64, i64)>,
}

impl Head {
    fn position(&mut self, raw: u64) -> u64 {
        if let Some((at, extra)) = self.next
            && raw >= at
        {
            self.reached = extra;
            self.next = None;
        }
        raw.saturating_add_signed(self.reached)
    }

    fn consumed(&mut self, count: u32, nominal: u32, extra: i64) -> bool {
        self.nominal += u64::from(nominal);
        if count == nominal {
            return true;
        }
        self.next.replace((self.nominal, extra)).is_none()
    }
}

pub(super) struct Rate {
    control: Control,
    meter: Meter,
    demand: Demand,
    head: Head,
    state: Stats,
    ticks: u32,
    pending: u32,
}

impl Rate {
    pub(super) fn prepare(
        device: &IMMDevice,
        ordinary: &IAudioClient,
        size: u32,
        flags: u32,
    ) -> Option<(IAudioClient, Self)> {
        // SAFETY: Both clients belong to the current MTA worker and use
        // the same default device, stream format and shared mixer mode.
        unsafe {
            let mut period = 0;
            ordinary.GetDevicePeriod(Some(&mut period), None).ok()?;
            if period != 100_000 || size != 1056 {
                return None;
            }
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags | AUDCLNT_STREAMFLAGS_RATEADJUST,
                    0,
                    0,
                    &wave_format(),
                    Some(&PRIVATE_SESSION),
                )
                .ok()?;
            let allocated = client.GetBufferSize().ok()?;
            client.GetDevicePeriod(Some(&mut period), None).ok()?;
            if period != 100_000 || allocated != 2238 {
                return None;
            }
            let control = Control::open(&client)?;
            let state = Stats {
                allocated,
                logical: size,
                ..Stats::default()
            };
            Some((
                client,
                Self {
                    control,
                    state,
                    meter: Meter::new(size),
                    demand: Demand::new(size),
                    head: Head::default(),
                    ticks: 0,
                    pending: 0,
                },
            ))
        }
    }

    fn command(&mut self) {
        let request = if self.state.disarmed == 0 {
            self.meter.guard.millihz()
        } else {
            0
        };
        if request != self.state.requested_millihz {
            if request != 0 {
                self.demand.activating();
            }
            self.state.requested_millihz = request;
            self.control.request_millihz(request);
            self.pending = 0;
        }
    }

    pub(super) fn arrival(&mut self, at: Instant, good: bool) {
        self.meter.arrival(at, good);
        self.command();
    }

    /// If QA logging ends or the session is unmuted, join the helper and
    /// restore nominal demand before any further PCM can be released.
    pub(super) fn cancel(&mut self) -> bool {
        self.state.disarmed |= CANCELLED;
        self.command();
        self.control.close();
        !self.control.reset_failed() && self.control.applied_millihz() == 0
    }

    pub(super) fn snapshot(&self) -> Stats {
        Stats {
            logical: self.demand.logical,
            applied_millihz: self.control.applied_millihz(),
            changes: self.control.changes(),
            learned: self.meter.guard.learned(),
            resets: self.meter.guard.resets,
            low_stops: self.meter.guard.low_stops,
            extra: self.demand.extra,
            prefetch: self.demand.prefetch,
            ..self.state
        }
    }

    pub(super) fn observe(
        &mut self,
        now: Instant,
        clock_us: u64,
        position: u64,
        padding: u32,
        queued: Option<usize>,
    ) -> Option<(u64, u32)> {
        let head = self.head.position(position);
        if self.control.reset_failed() {
            return None;
        }
        if self.control.failed() {
            self.state.disarmed |= SERVICE_FAILED;
        }
        if let Some(pull) = self.demand.observe(padding) {
            let nominal = pull.nominal;
            self.state.pulls += u64::from(pull.raw);
            if !pull.valid {
                self.state.disarmed |= UNEXPECTED_DEMAND;
            } else if !self.head.consumed(pull.count, nominal, self.demand.extra) {
                self.state.disarmed |= SKEW_AMBIGUOUS;
            }
            if self.control.applied_millihz() != self.state.requested_millihz {
                self.pending = self.pending.saturating_add(1);
                if self.pending > 2 {
                    self.state.disarmed |= NO_ACK;
                }
            }
            let periods = nominal / PERIOD;
            self.state.expected += u64::from(self.state.requested_millihz) * u64::from(periods);
            if self.state.requested_millihz != 0 {
                self.ticks += periods;
                self.state.active_ticks += u64::from(periods);
                let observed = queued.unwrap_or_default() as u32 + padding;
                self.state.active_minimum = Some(
                    self.state
                        .active_minimum
                        .map_or(observed, |old| old.min(observed)),
                );
                if self.ticks >= PHASE {
                    let residual = (self.demand.extra * PAIR).abs_diff(self.state.expected as i64);
                    self.state.max_residual = self.state.max_residual.max(residual);
                    if residual > PAIR as u64 {
                        self.state.disarmed |= RESIDUAL;
                    }
                    self.ticks = 0;
                }
            } else {
                self.ticks = 0;
            }
            let available = queued
                .filter(|_| pull.valid && periods == 1 && position != 0)
                .map(|n| n as u32 + padding);
            self.meter.pull(now, clock_us, available);
        }
        self.command();
        Some((head, self.demand.logical))
    }

    pub(super) fn submitted(&mut self, count: u32) {
        self.demand.submitted(count);
    }
}

// The deferral guard alone sees an integer mixer cadence. The ring, write
// buffer, safety padding and playout cursor always use the real count.
pub(super) fn cadence(available: u32, padding: u32) -> u32 {
    if available.abs_diff(PERIOD) <= 1 && padding < PERIOD + 1 + 48 {
        // Force immediate service. A delayed write must survive the largest
        // measured pull while retaining the original one-millisecond spare.
        return 0;
    }
    for expected in [PERIOD, 2 * PERIOD] {
        if available.abs_diff(expected) <= 1 {
            return expected;
        }
    }
    available
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_moves_only_after_the_device_reaches_the_changed_quantum() {
        let mut h = Head::default();
        assert!(h.consumed(480, 480, 0));
        assert!(h.consumed(481, 480, 1));
        assert_eq!(h.position(959), 959);
        assert_eq!(h.position(960), 961);
        assert_eq!(h.position(1420), 1421);
        assert!(h.consumed(479, 480, 0));
        assert_eq!(h.position(1439), 1440);
        assert_eq!(h.position(1440), 1440);
    }

    #[test]
    fn normalize_only_the_measured_fractional_pull_for_event_phase() {
        for n in [480, 960] {
            assert_eq!(cadence(n - 1, 529), n);
            assert_eq!(cadence(n, 529), n);
            assert_eq!(cadence(n + 1, 529), n);
            assert_eq!(cadence(n + 2, 529), n + 2);
        }
        assert_eq!(cadence(481, 528), 0);
        assert_eq!(cadence(961, 48), 960);
        for raw in [0, 1, 512, 513, 1056] {
            assert_eq!(cadence(raw, 0), raw);
        }
    }
}
