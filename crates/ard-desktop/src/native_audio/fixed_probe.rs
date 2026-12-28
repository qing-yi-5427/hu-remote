//! Single activation and withdrawal, entirely outside application playback.
//! Compare all 24-second boundaries, including both nominal-rate intervals.
//! Keep the raw padding and release ledger for the independent Python audit.

use super::*;
use std::fmt::Write as _;

const CYCLES: usize = 2400;
const NEUTRAL: usize = 2;
const LEVEL: u32 = 812;
const RATE: f32 = 48_000.0 + 13.0 / 16.0;
const DENOMINATOR: i64 = 1600;
const DEFAULT_HOLD: usize = 12;

#[test]
#[ignore = "explicit HU_QA_CLOCK_PROBE=1 and HU_QA_CLOCK_FIXED=1, silent shared streams"]
fn muted_single_hold() {
    assert_eq!(std::env::var("HU_QA_CLOCK_PROBE").as_deref(), Ok("1"));
    assert_eq!(std::env::var("HU_QA_CLOCK_FIXED").as_deref(), Ok("1"));
    let hold = std::env::var("HU_QA_CLOCK_HOLD_WINDOWS")
        .map(|s| s.parse::<usize>().expect("number of 24-second windows"))
        .unwrap_or(DEFAULT_HOLD);
    assert!((2..=150).contains(&hold));
    let _apartment = Apartment::enter().unwrap();
    let endpoint = default_endpoint().unwrap();
    let cap = probe(&endpoint, None, None, false).unwrap();
    let trial = exercise(&endpoint, cap, hold);
    assert_eq!(probe(&endpoint, None, None, false).unwrap(), cap);
    assert!(trial.unwrap(), "single-hold rate or continuity mismatch");
}

#[derive(Default)]
struct Checkpoint {
    acknowledged: usize,
    bits: u32,
    changes: u32,
    position: u64,
    elapsed: u64,
}

#[derive(Default)]
struct Timing {
    first_qpc: Option<u64>,
    last_qpc: u64,
    last_position: u64,
    initial_missing: usize,
    invalid: usize,
    largest_gap: u64,
}

impl Timing {
    fn observe(&mut self, index: usize, position: u64, qpc: u64) {
        if position == 0 || qpc == 0 {
            if index < 20 && self.first_qpc.is_none() {
                self.initial_missing += 1;
            } else {
                self.invalid += 1;
            }
            return;
        }
        if self.first_qpc.is_some() {
            if position <= self.last_position || qpc <= self.last_qpc {
                self.invalid += 1;
            }
            self.largest_gap = self.largest_gap.max(qpc.saturating_sub(self.last_qpc));
        } else {
            self.first_qpc = Some(qpc);
        }
        self.last_qpc = qpc;
        self.last_position = position;
    }
}

/// Run lengths of (pre-write padding, actually released count). Build
/// output only after Reset so logging cannot alter the next device event.
fn encode(history: &[(u16, u16)]) -> String {
    let mut text = String::new();
    for run in history.chunk_by(|a, b| a == b) {
        let (padding, released) = run[0];
        write!(text, "{}:{padding}:{released},", run.len()).unwrap();
    }
    text.pop();
    text
}

fn exercise(endpoint: &IMMDevice, cap: u32, hold: usize) -> Result<bool> {
    if cap != 1056 {
        return Ok(false);
    }
    let windows = hold + 2 * NEUTRAL;
    let mut records = Vec::with_capacity(windows * CYCLES);
    let mut checks = Vec::with_capacity(windows);
    let mut timing = Timing::default();
    let signal = Signal::new()?;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
        | AUDCLNT_STREAMFLAGS_NOPERSIST
        | AUDCLNT_STREAMFLAGS_RATEADJUST;
    // SAFETY: One private stream on the ordinary test MTA. All releases
    // are silent. Only the existing rate helper sets the stream rate.
    // No callback, loopback, system audio setting or volume change.
    unsafe {
        let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            0,
            0,
            &wave_format(),
            Some(&PROBE),
        )?;
        let mut period = 0;
        client.GetDevicePeriod(Some(&mut period), None)?;
        let physical = client.GetBufferSize()?;
        if period != 100_000 || physical != 2238 {
            return Ok(false);
        }
        client.SetEventHandle(signal.handle())?;
        let render: IAudioRenderClient = client.GetService()?;
        let clock: IAudioClock = client.GetService()?;
        let hz = clock.GetFrequency()?;
        let Some(mut control) = adjustment::Control::open(&client) else {
            return Ok(false);
        };
        let submit = |n: u32| -> Result<()> {
            render.GetBuffer(n)?;
            render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
        };
        let mut demand = demand::Demand::new(cap);
        let mut pulled = 0u64;
        let mut written = 0u64;
        let mut min_pad = cap;
        let mut holds = 0;
        let mut expected = 0_i64;
        let mut worst = 0;
        let mut worst_tick = 0;
        let mut ok = hz > 0;
        let limit = Duration::from_secs(windows as u64 * 24 + 6);
        submit(cap)?;
        client.Start()?;
        let start = Instant::now();
        for n in 0..windows {
            let active = (NEUTRAL..NEUTRAL + hold).contains(&n);
            let request = if active { LEVEL } else { 0 };
            // The mailbox carries integer millihertz. 48000.812 delivered
            // to SetSampleRate as f32 is exactly 48000 + 13/16. Verify the
            // actual successful API argument instead of trusting the code.
            let required = if active { RATE } else { 48_000.0 };
            if n == NEUTRAL {
                demand.activating();
            }
            control.request_millihz(request);
            let mut point = Checkpoint::default();
            let mut ticks = 0;
            while ticks < CYCLES {
                if start.elapsed() > limit
                    || WaitForMultipleObjects(&[signal.handle()], false, 1000) != WAIT_OBJECT_0
                {
                    return Ok(false);
                }
                let mut pos = 0;
                let mut qpc = 0;
                clock.GetPosition(&mut pos, Some(&mut qpc))?;
                let padding = client.GetCurrentPadding()?;
                let Some(pull) = demand.observe(padding) else {
                    continue;
                };
                timing.observe(records.len(), pos, qpc);
                if control.applied_millihz() == request {
                    if point.acknowledged == 0 {
                        point.acknowledged = ticks + 1;
                        point.bits = control.applied_bits();
                    }
                    ok &= point.bits == required.to_bits();
                } else if ticks >= 2 || point.acknowledged != 0 {
                    ok = false;
                }
                if control.failed() || control.reset_failed() || padding > demand.logical {
                    return Ok(false);
                }
                let late = ticks % 53 == 25;
                let release = if late && padding >= 529 {
                    holds += 1;
                    0
                } else {
                    let available = demand.logical - padding;
                    submit(available)?;
                    demand.submitted(available);
                    available
                };
                min_pad = min_pad.min(padding);
                records.push((padding as u16, release as u16));
                pulled += u64::from(pull.raw);
                written += u64::from(release);
                ok &= pull.valid
                    && pull.nominal == AUDIO_SAMPLES as u32
                    && ((n >= NEUTRAL && n + 1 < windows) || pull.raw == AUDIO_SAMPLES as u32);
                expected += if active { 13 } else { 0 };
                worst_tick = worst_tick.max((demand.extra * DENOMINATOR).abs_diff(expected));
                ticks += 1;
            }
            worst = worst.max((demand.extra * DENOMINATOR).abs_diff(expected));
            point.changes = control.changes();
            point.position = timing.last_position;
            point.elapsed = timing
                .last_qpc
                .saturating_sub(timing.first_qpc.unwrap_or(0));
            checks.push(point);
        }
        client.Stop()?;
        control.close();
        client.Reset()?;
        eprintln!(
            "fixed_schema=1 hold={hold} capacity={cap} allocated={physical} period={period} clock_hz={hz}"
        );
        let (histories, tail) = records.as_chunks::<CYCLES>();
        ok &= tail.is_empty() && histories.len() == checks.len();
        for (n, (c, history)) in checks.iter().zip(histories).enumerate() {
            eprintln!(
                "fixed_window={n} ack={} bits={} changes={} position={} elapsed={} ledger={}",
                c.acknowledged,
                c.bits,
                c.changes,
                c.position,
                c.elapsed,
                encode(history)
            );
        }
        let restored = !control.failed()
            && !control.reset_failed()
            && control.applied_millihz() == 0
            && control.changes() == 2;
        eprintln!(
            "fixed_pulled={pulled} written={written} logical={} prefetch={} holds={holds} min_pad={min_pad} boundary_1600={worst} tick_1600={worst_tick} startup_missing={} invalid={} gap={} restored={} valid={}",
            demand.logical,
            demand.prefetch,
            timing.initial_missing,
            timing.invalid,
            timing.largest_gap,
            u8::from(restored),
            u8::from(ok)
        );
        Ok(ok
            && restored
            && min_pad >= 48
            && timing.invalid == 0
            && timing.largest_gap <= 200_000
            && holds == windows * (25..CYCLES).step_by(53).count()
            && pulled == written + u64::from(cap - demand.logical)
            && worst <= DENOMINATOR as u64
            && worst_tick <= DENOMINATOR as u64)
    }
}
