//! Replay unmodified legacy assembly tests against Rust, operation by operation.
//! No dependencies on a Mac, device, network or browser.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::Command;
use std::time::{Duration, Instant};

use super::{
    MediaStamp, StreamConfig, VideoCodec, audio::AudioReorder, rtp::Rtp, video::VideoAssembler,
};

fn unhex(input: &str) -> Vec<u8> {
    if input == "-" {
        return Vec::new();
    }
    assert!(input.len().is_multiple_of(2));
    input
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|d| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap())
        .collect()
}

#[test]
#[ignore = "requires Node and vendor/viewer test sources"]
fn legacy_rtp_oracle() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../qa/native/hp_media/oracle.mjs");
    let trace = tempfile::NamedTempFile::new().unwrap();
    let node = Command::new("node")
        .arg(path)
        .arg(trace.path())
        .output()
        .unwrap();
    assert!(
        node.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node.stdout),
        String::from_utf8_lossy(&node.stderr)
    );
    let now = Instant::now();
    let mut video = HashMap::<usize, VideoAssembler>::new();
    let mut audio = HashMap::<usize, AudioReorder>::new();
    let mut excluded = HashMap::<usize, [u64; 2]>::new();
    let (mut pictures, mut frames, mut stalls, mut packets, mut blocks, mut nonwire, mut checks) =
        (0, 0, 0, 0, 0, 0, 0);
    let mut pending = None;
    for (i, line) in BufReader::new(trace.reopen().unwrap()).lines().enumerate() {
        let line = line.unwrap();
        let f: Vec<_> = line.split_whitespace().collect();
        let id: usize = f[1].parse().unwrap();
        let n = |j: usize| f[j].parse::<u64>().unwrap();
        let at = |j| now + Duration::from_millis(n(j));
        if let Some(prev) = pending
            && !matches!(f[0], "picture" | "frame" | "stall")
        {
            if let Some(v) = video.get(&prev) {
                assert!(
                    v.ready.is_empty() && v.stall.is_none(),
                    "extra output for video {prev} at line {i}"
                );
            }
            if let Some(a) = audio.get(&prev) {
                assert!(
                    a.ready.is_empty(),
                    "extra output for audio {prev} at line {i}"
                );
            }
        }
        pending = Some(id);
        match f[0] {
            "video" => {
                let mut config = StreamConfig {
                    generation: (id + 1) as u64,
                    codec: match f[2] {
                        "h264" => VideoCodec::H264,
                        "hevc" => VideoCodec::Hevc,
                        _ => unreachable!(),
                    },
                    initial: n(6) != 0,
                    ..Default::default()
                };
                config.answer.video.ssrc = n(3) as u32;
                config.answer.video.stripes = n(4) as u8;
                let mut assembler = VideoAssembler::new(config, now);
                assembler.allow_resync = n(5) != 0;
                assembler.stall_after = Duration::from_millis(n(7));
                assert!(video.insert(id, assembler).is_none());
            }
            "audio" => {
                assert!(
                    audio
                        .insert(id, AudioReorder::new((id + 1) as u64, n(2) as usize))
                        .is_none()
                );
            }
            "push" => {
                let packet = Rtp {
                    ssrc: n(3) as u32,
                    seq: n(4) as u16,
                    timestamp: 0,
                    payload_type: 0,
                    extension: &unhex(f[5]),
                    payload: &unhex(f[6]),
                };
                video
                    .get_mut(&id)
                    .unwrap()
                    .push(&packet, at(2), MediaStamp::arrival(at(2)));
                packets += 1;
            }
            "nonwire" => {
                nonwire += 1;
                excluded.entry(id).or_default()[usize::from(f[2] == "malformed")] += 1;
            }
            "audio_push" => {
                let packet = Rtp {
                    ssrc: 0,
                    seq: n(2) as u16,
                    timestamp: n(3) as u32,
                    payload_type: 0,
                    extension: &[],
                    payload: &unhex(f[4]),
                };
                audio
                    .get_mut(&id)
                    .unwrap()
                    .push(&packet, now, MediaStamp::arrival(now));
                packets += 1;
            }
            "tick" => video.get_mut(&id).unwrap().tick(at(2)),
            "reset" => {
                let a = audio.get_mut(&id).unwrap();
                let stats = a.stats;
                *a = AudioReorder::new((id + 1) as u64, 4);
                a.stats = stats;
            }
            "picture" => {
                let p = video
                    .get_mut(&id)
                    .unwrap()
                    .ready
                    .pop_front()
                    .unwrap_or_else(|| panic!("missing picture at {i}"));
                assert_eq!(
                    (p.don, p.stripe, p.frame, p.key),
                    (n(2), n(3) as u8, n(4) as u16, n(5) != 0),
                    "line {i}"
                );
                assert_eq!(p.data, unhex(f[6]), "line {i}");
                if f[7] != "-" {
                    assert_eq!(p.first_at, at(7));
                }
                pictures += 1;
            }
            "blocks" => {
                assert_eq!(
                    video[&id].gate.blocks(n(2) as u16, n(3) != 0),
                    n(4) != 0,
                    "line {i}"
                );
                blocks += 1;
            }
            "stall" => {
                let s = video.get_mut(&id).unwrap().stall.take().unwrap();
                assert_eq!(s.expected_don, (f[2] != "-").then(|| n(2)));
                assert_eq!(s.buffered, n(3) as usize);
                stalls += 1;
            }
            "frame" => {
                let p = audio.get_mut(&id).unwrap().ready.pop_front().unwrap();
                assert_eq!(
                    (p.seq, p.timestamp, p.lost),
                    (n(2) as u16, n(3) as u32, n(4) as u32)
                );
                assert_eq!(p.data, unhex(f[5]));
                frames += 1;
            }
            "video_stats" => {
                let s = video[&id].stats;
                let [ignored, malformed] = excluded.get(&id).copied().unwrap_or_default();
                assert_eq!(
                    [
                        s.packets,
                        s.ignored,
                        s.malformed,
                        s.duplicates,
                        s.pictures,
                        s.discarded,
                        s.skipped,
                        s.buffered as u64
                    ],
                    [
                        n(2) - ignored - malformed,
                        n(3) - ignored,
                        n(4) - malformed,
                        n(5),
                        n(6),
                        n(7),
                        n(8),
                        n(9)
                    ],
                    "video {id} at {i}"
                );
                checks += 1;
            }
            "audio_stats" => {
                let s = audio[&id].stats;
                assert_eq!(
                    [s.packets, s.late, s.duplicates, s.lost],
                    [n(2), n(3), n(4), n(5)]
                );
                checks += 1;
            }
            other => panic!("unexpected record at {i}: {other}"),
        }
    }
    assert!(pictures >= 140000 && frames >= 40 && stalls > 0 && blocks >= 8);
    assert_eq!(video.len() + audio.len(), checks);
    println!(
        "{} video and {} audio streams, {packets} packet inputs, {pictures} matching Annex B pictures, {frames} matching AAC frames, {stalls} stalls, {blocks} sparse checks, {nonwire} JS-only fields excluded",
        video.len(),
        audio.len()
    );
}

#[test]
#[ignore = "requires Node and vendor/viewer test sources"]
fn legacy_avc_color_oracle() {
    use super::{AvcColor, VideoColor};
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qa/native/hp_media/color.mjs");
    let trace = tempfile::NamedTempFile::new().unwrap();
    let node = Command::new("node")
        .arg(path)
        .arg(trace.path())
        .output()
        .unwrap();
    assert!(
        node.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node.stdout),
        String::from_utf8_lossy(&node.stderr)
    );
    let mut trackers = HashMap::<usize, AvcColor>::new();
    let mut checks = 0;
    for line in BufReader::new(trace.reopen().unwrap()).lines() {
        let line = line.unwrap();
        let f: Vec<_> = line.split_whitespace().collect();
        let n = |i: usize| f[i].parse::<u8>().unwrap();
        let color = (f.len() > 3).then(|| VideoColor {
            full_range: n(3) != 0,
            primaries: n(4),
            transfer: n(5),
            matrix: n(6),
        });
        let expected = (f[2] != "-").then(|| (color, n(2) != 0));
        let tracker = trackers.entry(f[0].parse().unwrap()).or_default();
        assert_eq!(
            tracker
                .metadata_for_picture(&unhex(f[1]))
                .map(|m| (m.color, m.can_release_first)),
            expected,
            "{line}"
        );
        checks += 1;
    }
    assert!(checks > 400);
    eprintln!("{checks} active AVC bitstream color and reorder checks");
}

#[test]
fn avc_geometry_uses_active_conformance_crop_for_nv12() {
    // Baseline libx264 SPS/PPS from three independent generated black frames.
    let mut tracker = super::AvcColor::default();
    for (sps, coded, visible) in [
        (
            "6742c028da01e0089f97011000000300100000030328f1832a",
            [1920, 1088],
            [1920, 1080],
        ),
        (
            "6742c028da00f0045b011000000300100000030328f1832a",
            [3840, 544],
            [3840, 544],
        ),
        (
            "6742c020da01581879bc0440000003004000000ca3c60ca8",
            [1376, 768],
            [1366, 768],
        ),
    ] {
        let bytes = unhex(&format!("000001{sps}00000168ce0fc8000001658884"));
        let g = tracker
            .metadata_for_picture(&bytes)
            .unwrap()
            .geometry
            .unwrap();
        assert_eq!([g.coded_width, g.coded_height], coded);
        assert_eq!([g.width, g.height], visible);
        assert_eq!([g.left, g.top], [0, 0]);
        assert_eq!(
            tracker
                .metadata_for_picture(&unhex("000001418884"))
                .unwrap()
                .geometry,
            Some(g)
        );
    }
}

#[test]
#[ignore = "requires Node and the v0.3.5 PCM ring"]
fn legacy_pcm_oracle() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qa/native/hp_media/pcm.mjs");
    let node = Command::new("node").arg(path).output().unwrap();
    assert!(
        node.status.success(),
        "{}",
        String::from_utf8_lossy(&node.stderr)
    );
    let mut fifo = super::PcmRing::default();
    let mut data = node.stdout.as_slice();
    let mut operations = [0; 4];
    let mut checked = 0;
    while !data.is_empty() {
        let (header, rest) = data.split_at(32);
        let [
            op,
            count,
            queued,
            target,
            written,
            played,
            underruns,
            dropped,
        ] = std::array::from_fn(|i| u32::from_le_bytes(header[4 * i..][..4].try_into().unwrap()));
        let count = count as usize;
        let (payload, tail) = rest.split_at(count * 8);
        data = tail;
        let samples = payload.as_chunks::<8>().0.iter().map(|p| {
            [
                u32::from_le_bytes(p[..4].try_into().unwrap()),
                u32::from_le_bytes(p[4..].try_into().unwrap()),
            ]
        });
        match op {
            0 => fifo.reset(),
            1 => fifo.write(&samples.map(|p| p.map(f32::from_bits)).collect::<Vec<_>>()),
            2 | 3 => {
                let mut output = vec![[f32::NAN; 2]; count];
                assert_eq!(fifo.read(&mut output), op == 2);
                for (pair, reference) in output.into_iter().zip(samples) {
                    assert_eq!(pair.map(f32::to_bits), reference, "stereo pair {checked}");
                    checked += 1;
                }
            }
            _ => panic!("unknown PCM oracle operation"),
        }
        operations[op as usize] += 1;
        assert_eq!(fifo.queued(), queued as usize);
        assert_eq!(fifo.target(), target as usize);
        assert_eq!(
            fifo.stats,
            super::PlaybackStats {
                written: written.into(),
                played: played.into(),
                underruns: underruns.into(),
                dropped: dropped.into(),
            }
        );
    }
    assert_eq!(operations, [6, 512, 921, 62]);
    assert_eq!(checked, 343_746);
}
