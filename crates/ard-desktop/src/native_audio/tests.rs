use super::*;
use ard_core::hp_media::AUDIO_RATE;
use std::path::Path;

/// The 48 kHz stereo silent AAC-ELD access unit from android/tests/hp_fixture.py.
const SILENCE: [u8; 4] = [0, 0x68, 0x34, 0];

fn stamp(time: Instant, index: u32) -> MediaStamp {
    MediaStamp {
        sender_ntp: Some((10 << 32) + ((u64::from(index) << 32) / 100)),
        ..MediaStamp::arrival(time + Duration::from_millis(u64::from(index) * 10))
    }
}

fn silent(time: Instant, generation: u64, index: u32) -> AudioFrame {
    AudioFrame {
        generation,
        seq: index as u16,
        timestamp: index * AUDIO_SAMPLES as u32,
        data: SILENCE.to_vec(),
        lost: 0,
        first_at: Instant::now(),
        arrivals: Default::default(),
        stamp: stamp(time, index),
    }
}

#[test]
fn volume_is_local_and_muted_data_is_consumed() {
    assert_eq!(gain(f32::NAN), 0.0);
    assert_eq!(gain(-0.5), 0.0);
    assert_eq!(gain(2.0), 1.0);
    let mut playback = Playout::default();
    for _ in 0..6 {
        playback.write(&[[0.5, -0.25]; AUDIO_SAMPLES], None);
    }
    let mut data = [[1.0; 2]; AUDIO_SAMPLES];
    assert!(!playback.read(&mut data, 0.0, 0));
    assert_eq!(data, [[0.0; 2]; AUDIO_SAMPLES]);
    assert!(playback.read(&mut data, 0.25, 480));
    assert_eq!(data, [[0.125, -0.0625]; AUDIO_SAMPLES]);
    let mut stats = AudioDiagnostics::default();
    playback.stats(Instant::now(), &mut stats);
    assert_eq!(stats.queued_samples, 4 * AUDIO_SAMPLES);
    assert_eq!(stats.played_samples, 2 * AUDIO_SAMPLES as u64);
    playback.reset();
    assert!(!playback.read(&mut data, 1.0, 0));
    assert_eq!(data, [[0.0; 2]; AUDIO_SAMPLES]);
}

#[test]
fn correlate_only_presented_audio_and_split_sample_boundaries() {
    let mut p = Playout::default();
    let now = Instant::now();
    let mut stats = AudioDiagnostics::default();
    let shown = now + Duration::from_millis(68);
    for i in 0..7 {
        p.write(&[[0.0; 2]; AUDIO_SAMPLES], Some(stamp(now, i)));
    }
    p.shown(stamp(now, 0), shown);
    let mut data = [[0.0; 2]; 240];
    assert!(p.read(&mut data, 1.0, 480));
    assert!(p.read(&mut data, 1.0, 720));
    p.played(479, now + Duration::from_millis(60));
    p.stats(shown, &mut stats);
    assert!(stats.av_skew_us.is_none());
    p.played(960, now + Duration::from_millis(70));
    p.stats(now + Duration::from_millis(71), &mut stats);
    assert!(matches!(stats.av_skew_us, Some(8_000..=8_001)));
    #[cfg(feature = "qa")]
    {
        assert!(stats.estimated_video_skew_us.is_none());
        let mut projection = stamp(now, 0);
        projection.estimated_video_ntp = projection.sender_ntp.take();
        p.shown(projection, shown);
        p.stats(now + Duration::from_millis(71), &mut stats);
        assert!(stats.av_skew_us.is_none());
        assert!(matches!(stats.estimated_video_skew_us, Some(8_000..=8_001)));
        p.stats(now + Duration::from_secs(2), &mut stats);
        assert!(stats.estimated_video_skew_us.is_none());
        p.shown(stamp(now, 0), shown);
    }
    p.stats(now + Duration::from_secs(2), &mut stats);
    assert!(stats.av_skew_us.is_none());
    assert!(p.read(&mut data, 1.0, 960));
    p.reset_clock();
    p.played(1200, shown);
    p.shown(stamp(now, 1), shown);
    p.stats(shown, &mut stats);
    assert!(stats.av_skew_us.is_none());
    assert_eq!(stats.queued_samples, 6 * AUDIO_SAMPLES - 240);
    p.reset();
    p.conceal(50);
    p.stats(now, &mut stats);
    assert!(stats.dropped_samples > 0);
    assert!(stats.queued_samples <= AUDIO_RATE as usize / 4);
    assert!(stats.av_skew_us.is_none());
}

#[test]
fn settings_and_generation_changes_do_not_open_an_idle_device() {
    let now = Instant::now();
    let audio = WindowsAudio::new(true, 0.4).unwrap();
    fn shareable<T: Send + Sync>(_: &T) {}
    shareable(&audio);
    audio.shown(17, stamp(now, 3), now, true);
    assert!(audio.submit(silent(now, 17, 3)));
    assert_eq!(audio.stats().received, 0);
    assert!(!audio.shared.inbox.lock().unwrap().warm_output);
    assert!(!audio.submit(silent(now, 16, 2)));
    assert_eq!(audio.stats().rejected, 1);
    audio.set_volume(0.3);
    assert_eq!(audio.stats().volume, 0.3);
    audio.set_muted(false);
    assert!(!audio.stats().muted);
    audio.set_muted(true);
    assert!(audio.stats().muted);
    assert_eq!(audio.stats().generation, Some(17));
    audio.reset();
    assert!(audio.stats().generation.is_none());
    assert!(!audio.stats().active);
    assert_eq!(audio.stats().device_starts, 0);
}

#[test]
fn concurrent_shutdown_does_not_reopen_a_retained_session() {
    let now = Instant::now();
    let audio = Arc::new(WindowsAudio::new(true, 1.0).unwrap());
    audio.shown(15, stamp(now, 1), now, false);
    let held = audio.clone();
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| audio.shutdown());
        }
    });
    drop(audio);
    held.shown(16, stamp(now, 2), now, false);
    assert!(!held.submit(silent(now, 16, 1)));
    assert!(held.join.lock().unwrap().is_none());
    assert!(held.stats().generation.is_none());
    assert_eq!(held.stats().errors, 0);
    assert!(!held.stats().active);
}

#[test]
#[ignore = "run qa/native/audio/run.py to compare spectral fixtures against the v0.3.5 decoder"]
fn native_decoder_matches_legacy_spectral_pulses() {
    let path = std::env::current_exe()
        .unwrap()
        .with_file_name("spectral.bin");
    let bytes = std::fs::read(path).unwrap();
    let mut data = bytes.strip_prefix(b"HUE1").unwrap();
    let mut decoder = Decoder::open().unwrap();
    let mut pcm = [[f32::NAN; 2]; AUDIO_SAMPLES];
    let mut nonzero = 0usize;
    for index in 0..80 {
        let (&length, rest) = data.split_first().unwrap();
        let (unit, rest) = rest.split_at(usize::from(length));
        let (reference, rest) = rest.split_at(AUDIO_SAMPLES * 8);
        data = rest;
        assert!(decoder.decode(unit, &mut pcm));
        for (i, (actual, expected)) in pcm
            .as_flattened()
            .iter()
            .zip(reference.as_chunks::<4>().0)
            .enumerate()
        {
            let expected = f32::from_le_bytes(*expected);
            assert!(expected.is_finite());
            assert_eq!(*actual, expected, "AAC frame {index}, scalar sample {i}");
            nonzero += usize::from(*actual != 0.0);
        }
    }
    assert!(data.is_empty());
    assert!(nonzero > 16 * AUDIO_SAMPLES);
    eprintln!("ELD spectral pulses, 80 frames, {nonzero} non-zero samples");
}

#[test]
#[ignore = "run qa/native/audio/run.py to stage the native DLL"]
fn native_decoder_recovers_and_matches_legacy_silence() {
    let mut d = Decoder::open().unwrap();
    let mut pcm = [[123.5, -1.0]; AUDIO_SAMPLES];
    assert!(!d.decode(&[], &mut pcm));
    assert!(!d.decode(&vec![0; 65536], &mut pcm));
    for _ in 0..10 {
        assert!(d.decode(&SILENCE, &mut pcm));
        assert_eq!(pcm, [[0.0; 2]; AUDIO_SAMPLES]);
    }
    let junk: Vec<_> = (0..300).map(|i| (i * 37 + 11) as u8).collect();
    assert!(!d.decode(&junk, &mut pcm));
    for _ in 0..2 {
        assert!(d.decode(&SILENCE, &mut pcm));
        assert_eq!(pcm, [[0.0; 2]; AUDIO_SAMPLES]);
    }

    let mut samples = Vec::with_capacity(4096);
    for i in 0..4352 {
        let t = Instant::now();
        let success = d.decode(&SILENCE, &mut pcm);
        let elapsed = t.elapsed().as_nanos();
        assert!(success);
        assert_eq!(pcm, [[0.0; 2]; AUDIO_SAMPLES]);
        if i >= 256 {
            samples.push(elapsed);
        }
    }
    samples.sort_unstable();
    let p = |q: usize| samples[(samples.len() * q).div_ceil(100) - 1] as f64 / 1000.0;
    eprintln!(
        "Native DLL 4096 silent frames p50={:.2} p95={:.2} p99={:.2} us",
        p(50),
        p(95),
        p(99)
    );
}

#[test]
#[ignore = "requires Windows render endpoint, uses silent media with mute enabled"]
fn muted_wasapi_output_reset_and_clock() {
    let audio = WindowsAudio::open(false, 1.0, true).unwrap();
    let reveal = Instant::now();
    audio.shown(30, stamp(reveal, 0), reveal, true);
    thread::sleep(Duration::from_millis(75));
    let idle = audio.stats();
    assert!(!idle.active);
    assert_eq!(idle.device_starts, 0);
    let time = Instant::now();
    for i in 0..150 {
        let mut frame = silent(time, 30, i);
        if i == 25 {
            frame.lost = 2;
        }
        assert!(audio.submit(frame));
        if i % 2 == 0 {
            audio.shown(30, stamp(time, i), Instant::now(), false);
        }
        if i == 100 {
            audio.set_volume(0.25);
        }
        let next = time + Duration::from_millis(u64::from(i + 1) * 10);
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let first = audio.stats();
    eprintln!("Muted WASAPI {first:?}");
    assert!(first.active);
    assert!(first.muted);
    assert_eq!(first.volume, 0.25);
    assert!(first.decoded >= 145 && first.concealed == 2);
    assert!(first.device_position_samples > 0);
    assert!(first.played_samples > 48_000);
    assert_eq!(first.silent_samples, first.rendered_samples);
    assert_eq!(first.errors + first.queue_drops + first.decode_errors, 0);
    assert!(first.av_skew_us.is_some());
    audio.reset();
    let next = Instant::now();
    for i in 0..40 {
        assert!(audio.submit(silent(next, 31, i)));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!audio.submit(silent(next, 30, 41)));
    let second = audio.stats();
    eprintln!("Muted WASAPI after replacement {second:?}");
    assert_eq!(second.generation, Some(31));
    assert_eq!(second.device_starts, 2);
    assert_eq!(second.rejected, 1);
    assert!(second.av_skew_us.is_none());
    assert_eq!(second.silent_samples, second.rendered_samples);
    assert_eq!(second.errors, 0);
    audio.set_muted(true);
    assert!(audio.submit(silent(next, 31, 40)));
    assert_eq!(audio.stats().received, second.received);
    assert!(!audio.stats().active);
    assert_eq!(audio.stats().queued_samples, 0);
    // A static picture may not supply another shown() after unmute.
    audio.set_muted(false);
    let resume = Instant::now();
    for i in 0..30 {
        assert!(audio.submit(silent(resume, 31, i + 41)));
        thread::sleep(Duration::from_millis(10));
    }
    let resumed = audio.stats();
    assert!(resumed.active && resumed.played_samples > second.played_samples);
    assert_eq!(resumed.device_starts, second.device_starts + 1);
    assert_eq!(resumed.silent_samples, resumed.rendered_samples);
    assert_eq!(resumed.errors, 0);
    audio.reset();
    assert!(!audio.stats().active);
    assert_eq!(audio.stats().queued_samples, 0);
    // Close an initialized standby even when no new audio follows.
    let reveal = Instant::now();
    audio.shown(32, stamp(reveal, 0), reveal, true);
    thread::sleep(Duration::from_millis(75));
    assert_eq!(audio.stats().device_starts, resumed.device_starts);
    let stop = Instant::now();
    audio.shutdown();
    audio.shutdown();
    assert_eq!(audio.stats().last_error, None);
    assert!(!audio.submit(silent(next, 32, 42)));
    drop(audio);
    assert!(stop.elapsed() < Duration::from_millis(500));
}

#[test]
#[ignore = "uses a muted real endpoint with an injected device-invalidated result"]
fn muted_wasapi_device_invalidation_and_reopen() {
    use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED;

    let _apartment = Apartment::enter().unwrap();
    let time = Instant::now();
    let mut playback = Playback {
        decoder: None,
        device: None,
        standby: None,
        pcm: Playout::default(),
        stats: AudioDiagnostics::default(),
        retry: time,
        last_input: time,
    };
    let standby = Standby::prepare(
        #[cfg(feature = "qa")]
        &mut playback.stats.startup,
    )
    .unwrap();
    assert!(standby.current());
    standby.output.as_ref().unwrap().notify(eRender, eConsole);
    assert!(!standby.current());
    assert_eq!(playback.stats.device_starts, 0);
    playback.standby = Some(standby);
    playback.input(silent(time, 1, 0));
    assert!(playback.standby.is_none());
    assert!(playback.stats.active && playback.device.is_some());
    // Exercise the same failure path as a failed WASAPI write. Do not
    // unplug, disable or change anything on the user's output endpoint.
    let invalid = AudioError::Device(AUDCLNT_E_DEVICE_INVALIDATED.0);
    playback.fail(invalid);
    assert_eq!(playback.stats.last_error, Some(invalid));
    assert!(playback.device.is_none() && playback.decoder.is_none());
    assert!(!playback.stats.active);
    playback.pcm.stats(Instant::now(), &mut playback.stats);
    assert_eq!(playback.stats.queued_samples, 0);
    playback.input(silent(time, 1, 1));
    assert_eq!(playback.stats.unavailable, 1);
    assert!(playback.device.is_none());
    thread::sleep(
        playback.retry.saturating_duration_since(Instant::now()) + Duration::from_millis(2),
    );
    playback.input(silent(time, 1, 52));
    assert!(playback.stats.active && playback.device.is_some());
    assert_eq!(playback.stats.device_starts, 2);
    assert_eq!(playback.stats.last_error, None);
    assert_eq!(playback.stats.errors, 1);
    playback.pcm.stats(Instant::now(), &mut playback.stats);
    assert_eq!(playback.stats.queued_samples, AUDIO_SAMPLES);

    // A default change does not necessarily invalidate the old device.
    // Simulate a driver notifying several roles, without changing them.
    use windows::Win32::Media::Audio::{eCapture, eCommunications, eConsole, eRender};
    let watch = |p: &Playback, flow, role| {
        p.device
            .as_ref()
            .unwrap()
            .output
            .as_ref()
            .unwrap()
            .notify(flow, role);
    };
    watch(&playback, eCapture, eConsole);
    watch(&playback, eRender, eCommunications);
    assert!(matches!(playback.follow_output(Wake::Render), Wake::Render));
    assert_eq!(playback.stats.device_starts, 2);
    watch(&playback, eRender, eConsole);
    watch(&playback, eRender, eConsole);
    assert!(matches!(
        playback.follow_output(Wake::Render),
        Wake::Control
    ));
    assert!(matches!(playback.follow_output(Wake::Render), Wake::Render));
    assert_eq!(playback.stats.device_starts, 3);
    assert_eq!(playback.stats.errors, 1);
    assert!(playback.stats.active && playback.decoder.is_some());
    playback.input(silent(time, 1, 53));
    playback.pcm.stats(Instant::now(), &mut playback.stats);
    assert_eq!(playback.stats.queued_samples, 2 * AUDIO_SAMPLES);
    playback.reset();
}

#[cfg(feature = "qa")]
#[test]
#[ignore = "requires HU_QA_AUDIO_DEFER and a 10 ms Windows endpoint, always muted"]
fn muted_wasapi_late_packet_then_expiry() {
    let audio = WindowsAudio::open(false, 0.0, true).unwrap();
    let time = Instant::now();
    let until = |predicate: fn(AudioDiagnostics) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let stats = audio.stats();
            if predicate(stats) {
                break stats;
            }
            assert!(Instant::now() < deadline, "missing timing event {stats:?}");
            thread::sleep(Duration::from_micros(250));
        }
    };
    for i in 0..14 {
        assert!(audio.submit(silent(time, 1, i)));
    }
    let held = until(|s| s.wait.attempts != 0);
    assert_eq!(held.underflows, 0);
    // Wait for a further full mixer pull before the first burst. There
    // must still be unused endpoint headroom when the write succeeds.
    let next = until(|s| s.device_padding_samples < 480);
    assert!(next.device_padding_samples > 0);
    for i in 14..28 {
        assert!(audio.submit(silent(time, 1, i)));
    }
    let recovered = until(|s| s.wait.rescued > 0 || s.underflows > 0);
    assert_eq!((recovered.wait.rescued, recovered.underflows), (1, 0));
    let expired = until(|s| s.underflows != 0);
    eprintln!("Muted WASAPI late and missing bursts {expired:?}");
    assert_eq!(expired.wait.attempts, 2);
    assert_eq!(expired.wait.expired, 1);
    assert_eq!(expired.wait.empty + expired.wait.over_budget, 0);
    assert_eq!(
        expired.errors + expired.queue_drops + expired.decode_errors,
        0
    );
    assert_eq!(expired.played_samples, 28 * 480);
    assert_eq!(expired.silent_samples, expired.rendered_samples);
    // Reset with a live timer, then stop during another outstanding wait.
    for generation in 2..=3 {
        audio.reset();
        let start = Instant::now();
        for i in 0..14 {
            assert!(audio.submit(silent(start, generation, i)));
        }
        if generation == 2 {
            until(|s| s.wait.attempts >= 3);
        } else {
            until(|s| s.wait.attempts >= 4);
        }
    }
    audio.shutdown();
    let final_stats = audio.stats();
    assert_eq!(final_stats.last_error, None);
    assert_eq!(final_stats.underflows, 1);
    assert_eq!(final_stats.silent_samples, final_stats.rendered_samples);
    assert!(!final_stats.active);
    assert_eq!(final_stats.queued_samples, 0);
}

#[test]
#[ignore = "run separately with qa/native/audio/run.py, without sidecar DLL"]
fn does_not_search_current_working_directory() {
    assert!(Path::new(decoder::LIBRARY_NAME).is_file());
    assert!(matches!(Decoder::open(), Err(AudioError::Library)));
}

#[cfg(feature = "qa")]
#[test]
#[ignore = "dedicated 122 s silent endpoint test, run qa/native/audio/rate_trial.py"]
fn muted_rate_ledger() {
    for name in [
        "HU_QA_CLOCK_PROBE",
        "HU_QA_AUDIO_TIMING",
        "HU_QA_AUDIO_WATER",
        "HU_QA_AUDIO_TRIM",
    ] {
        assert_eq!(std::env::var(name).as_deref(), Ok("1"));
    }
    assert!(std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some());
    let audio = WindowsAudio::open(false, 0.0, true).unwrap();
    let start = Instant::now();
    let mut next = 0;
    // Ordinary silent AAC-ELD from the existing local fixture. At 59 s
    // introduce four more whole frames, then continue 100 per second.
    // This synthetic growth exercise is not a network clock measurement.
    for n in 0..12_200_u32 {
        let at = start + Duration::from_millis(u64::from(n) * 10);
        thread::sleep(at.saturating_duration_since(Instant::now()));
        let burst = match n {
            0 => 10,
            5900 => 5,
            _ => 1,
        };
        for _ in 0..burst {
            assert!(audio.submit(silent(start, 1, next)));
            next += 1;
        }
        if n.is_multiple_of(50) {
            audio.shown(1, stamp(start, next - 1), Instant::now(), false);
        }
        if n.is_multiple_of(100) && n > 0 {
            let stats = audio.stats();
            assert!(stats.trim.is_some());
            assert_eq!(stats.errors + stats.underflows + stats.dropped_samples, 0);
            assert!(stats.muted && stats.silent_samples == stats.rendered_samples);
        }
    }
    // Retain the endpoint for a full observation after the final accepted
    // unit has been decoded. Shutdown intentionally discards the reserve,
    // so its last observed balance must include every unit.
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut after_decode = None;
    let stats = loop {
        let current = audio.stats();
        if current.decoded == u64::from(next)
            && current.rendered_samples > *after_decode.get_or_insert(current.rendered_samples)
        {
            break current;
        }
        assert!(
            Instant::now() < deadline,
            "final PCM not observed {current:?}"
        );
        thread::sleep(Duration::from_millis(1));
    };
    eprintln!("rate_final={stats:?}");
    audio.shutdown();
    let end = audio.stats();
    assert_eq!(end.errors + end.queue_drops + end.underflows, 0);
    assert!(!end.active);
    assert!(stats.muted && stats.silent_samples == stats.rendered_samples);
    assert_eq!(
        stats.decoded * 480,
        stats.played_samples + stats.queued_samples as u64 + stats.trim.map_or(0, |c| c.extra)
    );
    stats.trim.unwrap().verify_active();
}

#[test]
fn fractional_consumption_preserves_every_pair_and_an_exact_source_clock() {
    let start = Instant::now();
    let pair = |index| {
        let value = f32::from_bits(0x3e80_0000 + index);
        [value, -value]
    };
    let mut audio = Playout::default();
    let mut enqueued = 0;
    let mut delivered = 0;
    let mut stats = AudioDiagnostics::default();
    for tick in 0_u32..1000 {
        let burst = if tick == 0 { 10 } else { 1 };
        for _ in 0..burst {
            let block = std::array::from_fn(|i| pair(enqueued + i as u32));
            audio.write(&block, Some(stamp(start, enqueued / 480)));
            enqueued += 480;
        }
        let count =
            480 + usize::from(tick.is_multiple_of(53)) - usize::from(tick.is_multiple_of(79));
        let mut requested = count;
        while requested != 0 {
            let mut out = [[0.0; 2]; AUDIO_SAMPLES];
            let chunk = &mut out[..requested.min(AUDIO_SAMPLES)];
            assert!(audio.read(chunk, 1.0, u64::from(delivered)));
            for frame in &*chunk {
                assert_eq!(*frame, pair(delivered));
                delivered += 1;
            }
            requested -= chunk.len();
        }
        let now = start + playout::duration(u64::from(delivered));
        audio.shown(
            stamp(start, tick),
            start + Duration::from_millis(u64::from(tick) * 10),
        );
        audio.played(u64::from(delivered), now);
        audio.stats(now, &mut stats);
        assert!(matches!(stats.av_skew_us, Some(-1..=1)));
        assert_eq!(
            stats.played_samples + stats.queued_samples as u64,
            u64::from(enqueued)
        );
        assert_eq!(stats.dropped_samples + stats.underflows, 0);
    }
    assert_eq!(stats.played_samples, u64::from(delivered));
}
