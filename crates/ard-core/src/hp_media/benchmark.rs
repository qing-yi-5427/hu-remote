//! Same packet arrays in Node and Rust. Timings exclude FFmpeg, parsing,
//! digest computation, SRTP and all OS/device/decoder operations.
use std::{
    path::Path,
    process::{Command, Output},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use super::{MediaStamp, StreamConfig, VideoCodec, rtp::Rtp, video::VideoAssembler};

const REPEATS: usize = 24;
const FRAMES: usize = 60;
const WARMUPS: usize = 4;

fn run(command: &mut Command) -> Output {
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("failed to launch {:?}: {e}", command.get_program()));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn reference(tools: &Path, path: &Path, codec: &str) -> (String, Vec<u64>) {
    let out = run(Command::new("node")
        .arg(tools.join("bench.mjs"))
        .arg(codec)
        .arg(path)
        .arg(REPEATS.to_string()));
    let result = String::from_utf8(out.stdout).unwrap();
    let mut values = result.split_whitespace();
    let hash = values.next().unwrap().to_owned();
    let samples = values.map(|s| s.parse().unwrap()).collect();
    (hash, samples)
}

fn packets(bytes: &[u8]) -> Vec<Vec<Rtp<'_>>> {
    let mut data = bytes;
    let mut groups: Vec<_> = (0..FRAMES).map(|_| Vec::new()).collect();
    while !data.is_empty() {
        let word = |i| u16::from_be_bytes([data[i], data[i + 1]]);
        let end = 13 + usize::from(word(11));
        groups[usize::from(word(9))].push(Rtp {
            seq: word(1),
            ssrc: 100 + u32::from(data[0]),
            timestamp: u32::from(word(9)) * 400,
            payload_type: 123,
            extension: &data[3..11],
            payload: &data[13..end],
        });
        data = &data[end..];
    }
    groups
}

fn measure(groups: &[Vec<Rtp<'_>>], codec: VideoCodec) -> (String, Vec<u64>) {
    let mut config = StreamConfig {
        generation: 1,
        codec,
        initial: true,
        ..Default::default()
    };
    config.answer.video.ssrc = 100;
    config.answer.video.stripes = 4;
    let mut hash = Sha256::new();
    let mut times = Vec::with_capacity(FRAMES * REPEATS);
    let start = Instant::now();
    for run in 0..REPEATS + WARMUPS {
        let mut assembler = VideoAssembler::new(config, start);
        let mut count = 0usize;
        for (i, packets) in groups.iter().enumerate() {
            let now = start + Duration::from_secs_f64(i as f64 / 60.0);
            let stamp = MediaStamp::arrival(now);
            let t = Instant::now();
            for packet in packets {
                assembler.push(packet, now, stamp);
                while let Some(pic) = assembler.ready.pop_front() {
                    if run == 0 {
                        hash.update(&pic.data);
                    }
                    std::hint::black_box(&pic);
                    count += 1;
                }
            }
            let nanos = t.elapsed().as_nanos() as u64;
            if run >= WARMUPS {
                times.push(nanos);
            }
        }
        assert_eq!(count, 240);
        assert_eq!(assembler.stats.malformed, 0);
        assert!(assembler.stall.is_none());
    }
    (format!("{:x}", hash.finalize()), times)
}

fn report(label: &str, mut samples: Vec<u64>) {
    assert_eq!(samples.len(), REPEATS * FRAMES);
    samples.sort_unstable();
    let p = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1] as f64 / 1000.0;
    eprintln!(
        "{label} {} captures p50={:.2} p95={:.2} p99={:.2} us",
        samples.len(),
        p(50),
        p(95),
        p(99)
    );
}

#[test]
#[ignore = "release benchmark requires Python, FFmpeg with libx264/libx265 and Node"]
fn same_input_4k_assembly() {
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qa/native/hp_media");
    for (name, codec) in [("h264", VideoCodec::H264), ("hevc", VideoCodec::Hevc)] {
        let fixture = tempfile::NamedTempFile::new().unwrap();
        run(
            Command::new(std::env::var_os("PYTHON").unwrap_or_else(|| "python".into()))
                .arg(tools.join("bench.py"))
                .arg(name)
                .arg(fixture.path()),
        );
        let bytes = std::fs::read(fixture.path()).unwrap();
        let input = packets(&bytes);
        let js = || reference(&tools, fixture.path(), name);
        let rust = || measure(&input, codec);
        let ((a, old), (b, new)) = if codec == VideoCodec::H264 {
            (js(), rust())
        } else {
            let result = rust();
            (js(), result)
        };
        assert_eq!(a, b, "{name} mismatched Annex B stream");
        eprintln!(
            "{name} {} packets, SHA256={a}",
            input.iter().map(Vec::len).sum::<usize>()
        );
        report("Node", old);
        report("Rust", new);
    }
}
