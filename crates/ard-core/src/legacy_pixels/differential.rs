// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Opt-in v0.3.5 comparison. See qa/native/legacy_pixels/compare.mjs.
use super::color;
use crate::Rect;
use crate::frame::{Codecs, Pixels};
use sha2::{Digest, Sha256};
use std::hint::black_box;
use std::time::Instant;

fn bytes(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn wire(hex: &str) -> Vec<u8> {
    let payload = bytes(hex);
    let mut wire = (payload.len() as u32).to_be_bytes().to_vec();
    wire.extend_from_slice(&payload);
    wire
}

fn digest(pixels: &Pixels) -> String {
    format!("{:x}", Sha256::digest(&pixels.data))
}

fn decode(p: &mut Pixels, c: &mut Codecs, r: Rect, enc: i32, message: &[u8], line: usize) {
    let mut input = message;
    p.decode(&mut input, r, enc, c)
        .unwrap_or_else(|e| panic!("legacy fixture row {line} failed: {e}"));
    assert!(input.is_empty(), "row {line} has leftover bytes");
}

#[test]
#[ignore = "node qa/native/legacy_pixels/compare.mjs supplies the reference"]
fn js_v035() {
    let file = std::env::var_os("HU_LEGACY_VECTORS").unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    let mut pixels = Pixels::new(0, 0).unwrap();
    let mut codecs = Codecs::new();
    let mut draws = 0;
    let mut transforms = 0;
    for (n, row) in text.lines().enumerate() {
        let fields: Vec<_> = row.split('\t').collect();
        let number = |index: usize| fields[index].parse::<u16>().unwrap();
        let line = n + 1;
        match fields[0] {
            "new" => {
                pixels = Pixels::new(number(1), number(2)).unwrap();
                codecs = Codecs::new();
            }
            "resize" => {
                assert!(pixels.resize(number(1), number(2)).unwrap());
                codecs.resized();
            }
            "release" => codecs.release_peak(),
            "draw" => {
                let rect = Rect {
                    x: number(2),
                    y: number(3),
                    width: number(4),
                    height: number(5),
                };
                decode(
                    &mut pixels,
                    &mut codecs,
                    rect,
                    i32::from(number(1)),
                    &wire(fields[6]),
                    line,
                );
                assert_eq!(
                    digest(&pixels),
                    fields[7],
                    "BGRA differs at row {line}, encoding {}, {rect:?}",
                    fields[1]
                );
                draws += 1;
            }
            "idct" => {
                let values: Vec<_> = fields[1]
                    .split(',')
                    .map(|v| v.parse::<i32>().unwrap())
                    .collect();
                let output = color::idct(values.try_into().unwrap());
                assert_eq!(
                    output.as_slice(),
                    bytes(fields[2]),
                    "IDCT differs at row {line}"
                );
                transforms += 1;
            }
            other => panic!("unsupported reference row {other}"),
        }
    }
    assert!(draws >= 2942 && transforms >= 2048);
    println!("{draws} complete BGRA digests and {transforms} IDCT blocks matched");
}

#[test]
#[ignore = "node qa/native/legacy_pixels/compare.mjs --bench runs release comparisons"]
fn cpu_ab() {
    let file = std::env::var_os("HU_LEGACY_VECTORS").unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    let mut cases = 0;
    for (n, row) in text.lines().enumerate() {
        let f: Vec<_> = row.split('\t').collect();
        let label = f[0];
        let encoding = f[1].parse::<i32>().unwrap();
        let mut p = Pixels::new(f[2].parse().unwrap(), f[3].parse().unwrap()).unwrap();
        let r = p.full();
        let mut c = Codecs::new();
        let initial = wire(f[4]);
        let message = wire(f[5]);
        let warmup = f[6].parse::<usize>().unwrap();
        let count = f[7].parse::<usize>().unwrap();
        let mut timings = Vec::with_capacity(count);
        decode(&mut p, &mut c, r, encoding, &initial, n + 1);
        for round in 0..warmup + count {
            let start = Instant::now();
            decode(&mut p, &mut c, r, encoding, &message, n + 1);
            let elapsed = start.elapsed();
            if round >= warmup {
                timings.push(elapsed);
            }
            black_box(&p.data);
        }
        assert_eq!(digest(&p), f[8], "final image mismatch for {label}");
        timings.sort_unstable();
        let ms = |q: usize| timings[(count * q).div_ceil(100) - 1].as_secs_f64() * 1000.0;
        println!(
            "Rust {label} {}x{} {} bytes {count} samples p50 {:.3} p95 {:.3} p99 {:.3} ms",
            r.width,
            r.height,
            message.len() - 4,
            ms(50),
            ms(95),
            ms(99)
        );
        cases += 1;
    }
    assert_eq!(cases, 6);
}
