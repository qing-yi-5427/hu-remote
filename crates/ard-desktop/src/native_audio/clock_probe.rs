//! Explicit offline QA only. No media connection or audio loopback.
//! Each measurement owns a separate, nonpersistent silent render stream.

use super::*;
use windows::{
    Win32::Media::Audio::{AUDCLNT_STREAMFLAGS_RATEADJUST, IAudioClockAdjustment},
    core::GUID,
};

const PROBE: GUID = GUID::from_u128(0x936eab03_4e9d_4bbb_b79c_2af59154297e);
const TICKS: u32 = 400;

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

fn run(ppm: Option<i32>) -> Result<()> {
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
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoint = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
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
        let size = client.GetBufferSize()?;
        let mut period = 0;
        client.GetDevicePeriod(Some(&mut period), None)?;
        assert!(hz > 0 && period > 0 && size > 0 && size < AUDIO_RATE);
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
            let count = size.checked_sub(padding).unwrap();
            if count == 0 {
                continue;
            }
            submit(count)?;
            ticks += 1;
            if ticks == 20 {
                baseline = Some((pos, qpc));
            } else if ticks > 20 {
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
        assert!(min_padding > 0 && periods > 0);
        Ok(())
    }
}
