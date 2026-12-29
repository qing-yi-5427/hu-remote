//! A complete desktop, then 13 queued captures. Another three captures
//! arrive during catch-up. Every compressed AU must feed the same decoder.
//! Compare all retained layers (including those following the omitted set)
//! against a reference that decoded the entire uninterrupted sequence.

use super::*;
use crate::avc_native::tests::Window;
use ard_core::hp_media::{AssemblyGate, VideoCodec};
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};

fn enabled(key: &str) -> bool {
    env::var(key).as_deref() == Ok("1")
}

fn picture(config: &StreamConfig, gate: &AssemblyGate, don: u64, data: Vec<u8>) -> VideoPicture {
    let now = Instant::now();
    VideoPicture {
        generation: config.generation,
        codec: config.codec,
        don,
        frame: (don / 4) as u16,
        stripe: (don % 4) as u8,
        timestamp: (don as u32 / 4) * 400,
        first_at: now,
        stamp: MediaStamp::arrival(now),
        assembly: gate.clone(),
        key: don == 0,
        random_access: don == 0,
        data,
    }
}

#[test]
fn enqueue_clock_matches_exact_generation_fifo_and_remains_bounded() {
    let mut pending = Pending {
        pressure: Arrivals(Some(VecDeque::new())),
        ..Default::default()
    };
    let gate = AssemblyGate::new(Instant::now());
    let mut config = StreamConfig {
        generation: 1,
        ..Default::default()
    };
    for n in 0..MAX_INPUT {
        pending.pressure.push();
        pending
            .pictures
            .push_back(picture(&config, &gate, n as u64, vec![1]));
        pending.bytes += 1;
    }
    let mut batch = Vec::new();
    pending.take_batch(&mut batch);
    assert_eq!(batch.len(), BATCH);
    assert_eq!(
        pending.pressure.0.as_ref().unwrap().len(),
        MAX_INPUT - BATCH
    );
    assert_eq!(pending.bytes, pending.pictures.len());
    let input = VideoInput::default();
    *input.0.pending.lock().unwrap() = pending;
    let deliver = input.delivery(Arc::new(|_| panic!()));
    config.generation += 1;
    deliver(MediaEvent::Video(picture(&config, &gate, 0, vec![2])));
    {
        let pending = input.0.pending.lock().unwrap();
        assert_eq!(pending.pressure.0.as_ref().unwrap().len(), 1);
        assert_eq!(pending.pictures.len(), 1);
    }
    for n in 1..=MAX_INPUT {
        deliver(MediaEvent::Video(picture(
            &config,
            &gate,
            n as u64,
            vec![3],
        )));
    }
    let pending = input.0.pending.lock().unwrap();
    assert_eq!(
        pending.overflow,
        Some(Overflow {
            generation: config.generation,
            refresh_until: None,
        })
    );
    assert!(pending.pictures.is_empty());
    assert!(pending.pressure.0.as_ref().unwrap().is_empty());
    assert_eq!(pending.bytes, 0);
}

#[test]
fn blocked_consumer_can_receive_one_refresh_but_cannot_loop_on_overflow() {
    let input = VideoInput::default();
    let send = input.delivery(Arc::new(|_| panic!()));
    let config = StreamConfig {
        generation: 9,
        ..Default::default()
    };
    let gate = AssemblyGate::new(Instant::now());
    input.0.pending.lock().unwrap().refreshable = Some(config.generation);
    let push = |n| {
        send(MediaEvent::Video(picture(
            &config,
            &gate,
            n as u64,
            vec![1],
        )))
    };
    for n in 0..=MAX_INPUT + 1 {
        push(n);
    }
    {
        let mut pending = input.0.pending.lock().unwrap();
        let mut batch = Vec::new();
        let loss = pending.collect(&mut batch, None).unwrap();
        assert!(loss.refresh_until.is_some() && batch.is_empty());
        assert_eq!(pending.pictures.len(), 1);
    }
    for n in 0..MAX_INPUT {
        push(n);
    }
    let pending = input.0.pending.lock().unwrap();
    assert!(pending.overflow.as_ref().unwrap().refresh_until.is_none());
    assert_eq!(pending.bytes, 0);
}

#[test]
#[ignore = "synthetic compressed FIFO on a private desktop, qa/native/avc/pressure.py"]
fn private_compressed_backlog() {
    let window = Window::new();
    let surface = VideoSurface::new(window.0 as isize).unwrap();
    let root = PathBuf::from(env::var_os("HU_QA_AVC_PATH").unwrap());
    let mode = env::var("HU_QA_AVC_MODE").unwrap();
    let readback = enabled("HU_QA_PRESSURE_READBACK");
    let active = enabled("HU_QA_VIDEO_CATCH_UP");
    let hevc = enabled("HU_QA_AVC_HEVC");
    let mut config = StreamConfig {
        generation: 22,
        codec: if hevc {
            VideoCodec::Hevc
        } else {
            VideoCodec::H264
        },
        ..Default::default()
    };
    config.answer.video.width = 3840;
    config.answer.video.height = 2160;
    config.answer.video.stripes = 4;
    let mut decoder = Backend::open(&surface, config, true, mode == "nvdec").unwrap();
    let backend = match mode.as_str() {
        "nvdec" => "nvdec-d3d11",
        "hevc-cpu" => "ffmpeg-hevc444-d3d11",
        "hardware" => "mf-d3d11",
        "software" => "openh264-d3d11",
        _ => panic!("invalid backend"),
    };
    let mut queue = CaptureQueue::new(config).unwrap();
    let gate = AssemblyGate::new(Instant::now());
    let mut file = fs::File::open(root.join("uhd.bin")).unwrap();
    let mut header = [0; 10];
    file.read_exact(&mut header).unwrap();
    for (pair, value) in header
        .as_chunks::<2>()
        .0
        .iter()
        .zip([3840, 544, 4, 2160, 17])
    {
        assert_eq!(u16::from_be_bytes(*pair), value);
    }
    let size = 3840 * 544 * 3 / if hevc { 1 } else { 2 };
    let mut expected = vec![0u8; size];
    file.read_exact(&mut expected).unwrap();
    let mut oracle = fs::File::open(root.join("uhd.yuv")).unwrap();
    let mut encoded = VecDeque::new();
    for don in 0..68 {
        let mut bytes = [0; 4];
        file.read_exact(&mut bytes).unwrap();
        let len = u32::from_be_bytes(bytes) as usize;
        assert!((1..=8 << 20).contains(&len));
        let mut data = vec![0; len];
        file.read_exact(&mut data).unwrap();
        encoded.push_back(picture(&config, &gate, don, data));
    }
    assert_eq!(file.read(&mut [0; 1]).unwrap(), 0);
    let input = VideoInput::default();
    let deliver = input.delivery(Arc::new(|_| panic!()));
    let mut batch = Vec::with_capacity(BATCH);
    let mut commits = Vec::new();
    let mut checked = 0;
    let mut outputs = 0;
    let mut start = Instant::now();
    let mut target_time = None;
    for n in 0..17 {
        let arrivals = match n {
            0 => 4,
            1 => 52,
            2 => 12,
            _ => 0,
        };
        for _ in 0..arrivals {
            deliver(MediaEvent::Video(encoded.pop_front().unwrap()));
        }
        if n == 1 {
            start = Instant::now();
        }
        batch.clear();
        {
            let mut pending = input.0.pending.lock().unwrap();
            assert!(pending.overflow.is_none());
            if n != 0 {
                pending
                    .pressure
                    .consider(&pending.pictures, &mut queue, &mut decoder);
            }
            pending.take_batch(&mut batch);
        }
        assert_eq!(batch.len(), 4);
        for unit in &batch {
            queue.submit(unit).unwrap();
        }
        decoder.decode(&batch).unwrap();
        assert_eq!(decoder.name(), backend);
        while let Some(output) = decoder.next_output() {
            let omit = active && (4..52).contains(&outputs);
            match output {
                Output::Reference { don } => {
                    assert_eq!(don, outputs);
                    assert!(omit);
                    assert!(queue.retire(don));
                }
                Output::Frame {
                    don,
                    width,
                    height,
                    layer,
                } => {
                    assert_eq!(don, outputs);
                    assert!(!omit);
                    assert_eq!((width, height), (3840, 544));
                    if readback {
                        let pixels = match &decoder {
                            Backend::Nvdec(d) => d.staged_pixels(layer.token),
                            Backend::Direct(d) => d.staged_pixels(layer.token),
                        };
                        oracle.seek(SeekFrom::Start(don * size as u64)).unwrap();
                        oracle.read_exact(&mut expected).unwrap();
                        assert!(pixels == expected, "changed reference chain at DON {don}");
                        checked += 1;
                    }
                    queue
                        .decoded(don, width, height, layer, Instant::now())
                        .unwrap();
                }
            }
            outputs += 1;
        }
        while let Some(mut capture) = queue.poll(Instant::now()) {
            assert!(capture.complete);
            assert_eq!(capture.stripes.len(), 4);
            decoder
                .commit(capture.stripe_height, &mut capture.stripes)
                .unwrap();
            if commits.is_empty() {
                assert!(decoder.place(Some(&Position::full(960, 540))).unwrap());
            }
            if capture.source == 13 {
                target_time = Some(start.elapsed().as_micros());
            }
            assert!(queue.acknowledge(capture.source, Instant::now()));
            commits.push(capture.source);
        }
    }
    assert_eq!(queue.backlog(), 0);
    assert!(!queue.catching_up());
    assert!(encoded.is_empty());
    assert_eq!(outputs, 68);
    assert_eq!(queue.stats.submitted, 68);
    assert_eq!(queue.stats.decoded, if active { 20 } else { 68 });
    assert_eq!(queue.stats.retired, if active { 48 } else { 0 });
    assert_eq!(queue.stats.catch_ups, u64::from(active));
    assert_eq!(queue.stats.presented, commits.len() as u64);
    assert_eq!(queue.stats.commits, commits.len() as u64);
    assert_eq!(checked, if readback { queue.stats.decoded } else { 0 });
    assert_eq!(
        commits,
        if active {
            vec![0, 13, 14, 15, 16]
        } else {
            (0..17).collect()
        }
    );
    eprintln!(
        "backend={backend} active={active} outputs={outputs} checked={checked} retired={} committed={} target_us={}",
        queue.stats.retired,
        commits.len(),
        target_time.unwrap()
    );
}
