//! Explicit offline QA only. No media connection or audio loopback.
//! Each measurement owns a separate, nonpersistent silent render stream.

use super::*;
use windows::{
    Win32::Media::Audio::{AUDCLNT_STREAMFLAGS_RATEADJUST, IAudioClockAdjustment, IMMDevice},
    core::GUID,
};

const PROBE: GUID = GUID::from_u128(0x936eab03_4e9d_4bbb_b79c_2af59154297e);
const TICKS: u32 = 400;

#[path = "fixed_probe.rs"]
mod fixed_probe;

#[test]
#[ignore = "explicit HU_QA_CLOCK_PROBE=1 only, uses silent dedicated shared-mode streams"]
fn muted_rate_and_clock() {
    assert_eq!(std::env::var("HU_QA_CLOCK_PROBE").as_deref(), Ok("1"));
    let _apartment = Apartment::enter().unwrap();
    // This dedicated test thread has ordinary priority. Never call
    // SetSampleRate from a real-time callback or an MMCSS audio thread.
    run(None).expect("ordinary shared render stream");
    for ppm in [0, -100, 100, 20] {
        if let Err(e) = run(Some(ppm)) {
            eprintln!(
                "requested_ppm={ppm:?}, unsupported or unavailable {:?}",
                e.code()
            );
            run(None).expect("ordinary stream must still be usable");
            panic!("rate probe unavailable");
        }
    }
}

fn default_endpoint() -> Result<IMMDevice> {
    // SAFETY: the test thread owns an active COM apartment.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        enumerator.GetDefaultAudioEndpoint(eRender, eConsole)
    }
}

fn run(ppm: Option<i32>) -> Result<()> {
    probe(&default_endpoint()?, ppm, None, false)?;
    Ok(())
}

#[test]
#[ignore = "explicit HU_QA_CLOCK_PROBE=1 only, silent shared streams on a 10 ms endpoint"]
fn muted_logical_prefill() {
    assert_eq!(std::env::var("HU_QA_CLOCK_PROBE").as_deref(), Ok("1"));
    let _apartment = Apartment::enter().unwrap();
    let device = default_endpoint().unwrap();
    // Compare ordinary / capped / capped / ordinary, then the uncapped
    // control and a delayed write once per 53 pulls. Never increase the
    // ordinary stream's logical fill, even under fractional consumption.
    let size = probe(&device, None, None, false).unwrap();
    let trials = [
        (Some(0), Some(size), false),
        (Some(0), Some(size), false),
        (None, None, false),
        (Some(0), None, false),
        (None, None, true),
        (Some(0), Some(size), true),
        (Some(20), Some(size), true),
    ];
    for (ppm, cap, late) in trials {
        if let Err(reason) = probe(&device, ppm, cap, late) {
            eprintln!("logical cap unavailable: {:?}", reason.code());
            probe(&device, None, None, false).expect("plain render after unavailable service");
            panic!("logical cap unavailable");
        }
    }
    assert_eq!(probe(&device, None, None, false).unwrap(), size);
}

fn distribution(mut values: Vec<i64>) -> [i64; 3] {
    values.sort_unstable();
    [50_usize, 95, 99].map(|q| values[(values.len() * q).div_ceil(100) - 1])
}

fn probe(endpoint: &IMMDevice, ppm: Option<i32>, cap: Option<u32>, late: bool) -> Result<u32> {
    let signal = Signal::new()?;
    let rate = AUDIO_RATE as f64;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
        | AUDCLNT_STREAMFLAGS_NOPERSIST
        | if ppm.is_some() {
            AUDCLNT_STREAMFLAGS_RATEADJUST
        } else {
            0
        };
    // SAFETY: All COM objects stay on this one ordinary test thread and
    // expire before the MTA. Only GetDefaultAudioEndpoint is used. We
    // never request session volume, endpoint volume or format changes.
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
        client.SetEventHandle(signal.handle())?;
        let render: IAudioRenderClient = client.GetService()?;
        let clock: IAudioClock = client.GetService()?;
        let hz = clock.GetFrequency()?;
        let physical = client.GetBufferSize()?;
        let size = cap.unwrap_or(physical);
        assert!(size <= physical);
        let mut period = 0;
        client.GetDevicePeriod(Some(&mut period), None)?;
        assert!(hz > 0 && period > 0 && size > 0 && size < AUDIO_RATE);
        if cap.is_some() || late {
            assert_eq!(period, 100_000);
            assert!(size >= AUDIO_SAMPLES as u32 * 2 + 48);
        }
        let nominal = rate * period as f64 / 10_000_000.;
        let requested = (rate * (1. + f64::from(ppm.unwrap_or_default()) / 1e6)) as f32;
        if ppm.is_some() {
            // Apply to this unstarted, per-test stream only. Drop the
            // service on the thread which obtained it, before rendering.
            let adjust: IAudioClockAdjustment = client.GetService()?;
            adjust.SetSampleRate(requested)?;
        }
        let submit = |n| -> Result<()> {
            render.GetBuffer(n)?;
            render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
        };
        let mut lead = Vec::with_capacity(TICKS as usize);
        let mut tail = Vec::with_capacity(TICKS as usize);
        let mut previous = size;
        let mut written = u64::from(size);
        let mut holds = 0;
        let mut startup_empty = 0;
        let mut marker = None;
        let mut crossing_us = None;
        submit(size)?;
        client.Start()?;
        let mut baseline = None;
        let mut frames = 0u64;
        let mut periods = 0u64;
        let mut ticks = 0;
        let mut nonstandard = 0u64;
        let mut min_padding = size;
        let start = Instant::now();
        let (end, time) = loop {
            assert!(start.elapsed() < Duration::from_secs(20));
            let wake = WaitForMultipleObjects(&[signal.handle()], false, 1000);
            assert_eq!(wake, WAIT_OBJECT_0);
            let mut pos = 0;
            let mut qpc = 0;
            clock.GetPosition(&mut pos, Some(&mut qpc))?;
            let padding = client.GetCurrentPadding()?;
            let count = previous.checked_sub(padding).unwrap();
            if count == 0 {
                continue;
            }
            ticks += 1;
            if ticks <= 20 && padding == 0 {
                startup_empty += 1;
            }
            // Project the same stream's cumulative write position onto
            // the device clock. Its shared client padding omits the part
            // already taken by the mixer but not yet at that position.
            let rate_in = f64::from(requested);
            let head = pos as f64 / hz as f64 * rate_in;
            let to_us = |samples: f64| (samples * 1e6 / rate_in).round() as i64;
            if ticks == 20 {
                baseline = Some((pos, qpc));
                marker = Some((written, qpc));
            } else if ticks > 20 {
                let pending = written as f64 - head;
                lead.push(to_us(pending));
                tail.push(to_us(pending - f64::from(padding)));
                if let Some((first, when)) = marker
                    && head >= first as f64
                {
                    crossing_us = Some(((qpc - when) / 10) as i64 - to_us(head - first as f64));
                    marker = None;
                }
            }
            if late && ticks > 20 && ticks % 53 == 31 && padding >= AUDIO_SAMPLES as u32 + 49 {
                previous = padding;
                holds += 1;
            } else {
                let available = size.checked_sub(padding).unwrap();
                submit(available)?;
                previous = size;
                written += u64::from(available);
            }
            if ticks > 20 {
                min_padding = min_padding.min(padding);
                let span = (f64::from(count) / nominal).round() as u64;
                periods += span;
                frames += u64::from(count);
                nonstandard += u64::from(f64::from(count) != nominal * span as f64);
                if ticks == TICKS + 20 {
                    break (pos, qpc);
                }
            }
        };
        client.Stop()?;
        client.Reset()?;
        let (begin, qpc) = baseline.unwrap();
        assert!(end > begin && time > qpc);
        let elapsed = (time - qpc) as f64 / 1e7;
        let clock_rate = (end - begin) as f64 / hz as f64 / elapsed;
        let consumed = frames as f64 / (nominal * periods as f64);
        let cents = 1200.0 * consumed.log2();
        eprintln!(
            "probe_ppm={ppm:?} requested={requested} nominal={nominal} size={size} min_pad={min_padding} events={TICKS} periods={periods} nonstandard={nonstandard} frames={frames} mixer_ppm={:.3} projected_cents={cents:.6} position_ppm={:.3} duration={elapsed:.6}",
            (consumed - 1.) * 1e6,
            (clock_rate - 1.) * 1e6
        );
        eprintln!(
            "logical_cap={size} allocated={physical} requested_ppm={ppm:?} holds={holds} startup_empty={startup_empty} lead_us={:?} beyond_padding_us={:?} marker_us={crossing_us:?}",
            distribution(lead),
            distribution(tail)
        );
        if min_padding == 0
            || periods == 0
            || (late && holds == 0)
            || ((cap.is_some() || late)
                && (startup_empty != 0 || crossing_us.is_none() || min_padding < 48))
        {
            // Preserve the failed evidence above. The caller must try
            // the ordinary stream once more before reporting failure.
            return Err(Error::from_hresult(
                windows::Win32::Foundation::E_UNEXPECTED,
            ));
        }
        Ok(physical)
    }
}

#[test]
#[ignore = "explicit HU_QA_CLOCK_PROBE=1, run after verifying capped silent stream"]
fn muted_live_rate_changes() {
    assert_eq!(std::env::var("HU_QA_CLOCK_PROBE").as_deref(), Ok("1"));
    let _apartment = Apartment::enter().unwrap();
    let endpoint = default_endpoint().unwrap();
    let cap = probe(&endpoint, None, None, false).unwrap();
    let compensate = std::env::var("HU_QA_CLOCK_UNCORRECTED").as_deref() != Ok("1");
    let outcome = live_steps(&endpoint, cap, compensate);
    assert_eq!(probe(&endpoint, None, None, false).unwrap(), cap);
    assert!(outcome.unwrap(), "rate, demand, or continuity mismatch");
}

fn live_steps(endpoint: &IMMDevice, cap: u32, compensate: bool) -> Result<bool> {
    let signal = Signal::new()?;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
        | AUDCLNT_STREAMFLAGS_NOPERSIST
        | AUDCLNT_STREAMFLAGS_RATEADJUST;
    // SAFETY: Ordinary MTA QA thread, all services released by their
    // owner before the client. This private stream submits silence only.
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
        assert!(client.GetBufferSize()? >= cap && cap >= 1010);
        let mut period = 0;
        client.GetDevicePeriod(Some(&mut period), None)?;
        assert_eq!(period, 100_000);
        client.SetEventHandle(signal.handle())?;
        let render: IAudioRenderClient = client.GetService()?;
        let control = adjustment::Control::open(&client).expect("MTA stream-rate control");
        let submit = |n: u32| -> Result<()> {
            render.GetBuffer(n)?;
            render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
        };
        submit(cap)?;
        client.Start()?;
        let start = Instant::now();
        let mut min_padding = cap;
        let mut total_extra = 0_i64;
        let mut unexpected = Vec::with_capacity(16);
        let mut expected = 0.0;
        let mut worst_boundary = 0.0_f64;
        let ramp = std::env::var("HU_QA_CLOCK_RAMP").as_deref() == Ok("1");
        let steady = std::env::var("HU_QA_CLOCK_STEADY").as_deref() == Ok("1");
        let quarter = std::env::var("HU_QA_CLOCK_QUARTER").as_deref() == Ok("1");
        assert!([ramp, steady, quarter].into_iter().filter(|b| *b).count() <= 1);
        let steps = if steady {
            vec![0, 20 * 48, 0]
        } else if ramp {
            (0..=20_u32)
                .chain((0..20_u32).rev())
                .map(|n| n * 2 * 48)
                .collect()
        } else if quarter {
            (0..=7_u32)
                .chain((0..7_u32).rev())
                .map(|n| n * 250)
                .collect()
        } else {
            [0, 10, 20, 30, 40, 0, 20, 0].map(|ppm| ppm * 48).to_vec()
        };
        let mut demand = demand::Demand::new(cap);
        let mut holds = 0;
        let mut expected_holds = 0;
        let mut raw_pulls = 0_u64;
        let mut released = 0_u64;
        let mut prefetch = None;
        for (step, &millihz) in steps.iter().enumerate() {
            if compensate && millihz != 0 {
                demand.activating();
            }
            control.request_millihz(millihz);
            let mut samples = 0_u64;
            let mut ticks = 0;
            let mut nominal = 0_u64;
            let cycles = if steady && step == 1 {
                6000
            } else if quarter {
                2400
            } else {
                200
            };
            while ticks < cycles {
                let limit = if steady {
                    70
                } else if quarter {
                    steps.len() as u64 * 24 + 6
                } else {
                    steps.len() as u64 * 2 + 6
                };
                assert!(start.elapsed() < Duration::from_secs(limit));
                let wake = WaitForMultipleObjects(&[signal.handle()], false, 1000);
                assert_eq!(wake, WAIT_OBJECT_0);
                let padding = client.GetCurrentPadding()?;
                let Some(pull) = demand.observe(padding) else {
                    continue;
                };
                raw_pulls += u64::from(pull.raw);
                if pull.count != pull.raw {
                    prefetch = Some((step, ticks, pull.raw));
                }
                let late = (ramp || quarter) && ticks % 53 == 25;
                expected_holds += usize::from(late);
                if late && padding >= 529 {
                    holds += 1;
                } else {
                    let supply = demand.logical.checked_sub(padding).unwrap();
                    submit(supply)?;
                    demand.submitted(supply);
                    released += u64::from(supply);
                }
                if !pull.valid && unexpected.len() < 16 {
                    unexpected.push((step, ticks, pull.count, padding));
                }
                min_padding = min_padding.min(padding);
                samples += u64::from(pull.count);
                nominal += u64::from(pull.nominal);
                ticks += 1;
                assert!(!control.failed() && !control.reset_failed());
                if ticks > 2 {
                    assert_eq!(control.applied_millihz(), millihz);
                }
            }
            let extra = samples as i64 - nominal as i64;
            expected += nominal as f64 * f64::from(millihz) / f64::from(AUDIO_RATE) / 1000.;
            total_extra += extra;
            worst_boundary = worst_boundary.max((total_extra as f64 - expected).abs());
            eprintln!(
                "live_step={step} applied_millihz={millihz} samples={samples} nominal={nominal} extra={extra}"
            );
        }
        assert_eq!(control.changes(), (steps.len() - 1) as u32);
        drop(control);
        client.Stop()?;
        client.Reset()?;
        eprintln!(
            "live_cap={cap} min_padding={min_padding} observed_extra={total_extra} expected_extra={expected:.3} worst_boundary={worst_boundary:.3}"
        );
        let logical = demand.logical;
        eprintln!(
            "live_unexpected={unexpected:?} prefetch={prefetch:?} logical={logical} pulled={raw_pulls} released={released} holds={holds}"
        );
        Ok(min_padding >= 48
            && raw_pulls == released + u64::from(cap - logical)
            && holds == expected_holds
            && unexpected.is_empty()
            && demand.extra == total_extra
            && (!quarter || worst_boundary <= 1.0)
            && (total_extra as f64 - expected).abs() <= 1.0)
    }
}
