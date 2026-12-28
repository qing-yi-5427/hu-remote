// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

use super::*;
use miniz_oxide::deflate::compress_to_vec_zlib;

fn rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn pack(bits: &str) -> Vec<u8> {
    let input: Vec<_> = bits.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut bytes = vec![0; input.len().div_ceil(8)];
    for (i, b) in input.into_iter().enumerate() {
        assert!(b == b'0' || b == b'1');
        if b == b'1' {
            bytes[i / 8] |= 128 >> (i % 8);
        }
    }
    bytes
}

fn full(header: &str, body: &str) -> Vec<u8> {
    let packed = pack(&format!("0 {header} 01101101"));
    let mut packet = vec![0, 15, 25, 0, 0, (6 + packed.len()) as u8];
    packet.extend(packed);
    packet.extend(pack(&format!("{body} 01101101")));
    packet
}

fn partial(body: &str) -> Vec<u8> {
    let mut packet = vec![1, 14, 19];
    packet.extend(pack(&format!("{body} 01101101 01110110 01110011")));
    packet
}

fn sample() -> Vec<u8> {
    full("101 1 0000", "0 0 0 00 00 1110 010 1 0010 1")
}

fn pixel(p: &Pixels, x: usize, y: usize) -> [u8; 4] {
    let offset = (y * usize::from(p.width) + x) * 4;
    p.data[offset..offset + 4].try_into().unwrap()
}

fn apply(d: &mut LegacyPixels, p: &mut Pixels, r: Rect, data: &[u8]) -> Update {
    d.decode(1011, data, r, p).unwrap()
}

#[test]
fn half_and_gray_respect_row_padding_and_bgra_stride() {
    let mut p = Pixels::new(13, 5).unwrap();
    let mut d = LegacyPixels::default();
    for (encoding, raw, expected) in [
        (
            1000,
            vec![0x81, 0xff, 0x7e, 0x7f],
            vec![
                255, 0, 0, 0, 0, 0, 0, 255, 255, 0, 255, 255, 255, 255, 255, 255, 0, 0,
            ],
        ),
        (
            1001,
            vec![0x01, 0x23, 0x45, 0x67, 0x8f, 0x9a, 0xbc, 0xde, 0xf0, 0x1f],
            (0..18).map(|v| (v % 16) * 17).collect(),
        ),
    ] {
        let data = compress_to_vec_zlib(&raw, 6);
        assert_eq!(
            d.decode(encoding, &data, rect(2, 1, 9, 2), &mut p).unwrap(),
            Update::Full
        );
        for y in 0..5 {
            for x in 0..13 {
                let v = if (2..11).contains(&x) && (1..3).contains(&y) {
                    expected[(y - 1) * 9 + x - 2]
                } else {
                    0
                };
                assert_eq!(pixel(&p, x, y), [v, v, v, 255]);
            }
        }
    }
}

#[test]
fn reject_gray_size_and_bounds_before_painting() {
    for enc in [1000, 1001] {
        for packet in [
            vec![],
            vec![1, 2, 3, 4],
            compress_to_vec_zlib(&[1], 6),
            compress_to_vec_zlib(&[0; 1024], 6),
        ] {
            let mut p = Pixels::new(16, 8).unwrap();
            let before = p.data.clone();
            let mut d = LegacyPixels::default();
            assert!(d.decode(enc, &packet, p.full(), &mut p).is_err());
            assert_eq!(p.data, before);
        }
    }
    for enc in [1000, 1001, 1011, 999] {
        let mut p = Pixels::new(16, 8).unwrap();
        let mut d = LegacyPixels::default();
        for r in [
            rect(0, 0, 0, 1),
            rect(0, 0, 1, 0),
            rect(1, 0, 16, 8),
            rect(0, 1, 16, 8),
            rect(u16::MAX, 0, 1, 1),
        ] {
            assert!(d.decode(enc, &sample(), r, &mut p).is_err());
        }
    }
}

#[test]
fn display_origin_partial_cache_and_quantization() {
    let mut d = LegacyPixels::default();
    let mut p = Pixels::new(32, 16).unwrap();
    let r = rect(16, 3, 16, 8);
    assert_eq!(apply(&mut d, &mut p, r, &sample()), Update::Full);
    assert_eq!(pixel(&p, 16, 2), [0, 0, 0, 255]);
    assert_eq!(pixel(&p, 15, 3), [0, 0, 0, 255]);
    assert_eq!(pixel(&p, 31, 10), [148, 148, 148, 255]);
    let load = partial("00 110 0000000000000001");
    assert_eq!(apply(&mut d, &mut p, r, &load), Update::None);
    let left = rect(16, 3, 8, 8);
    let right = rect(24, 3, 8, 8);
    assert_eq!(
        apply(&mut d, &mut p, r, &partial("01 000000 10 1010 0 1010 00")),
        Update::Partial(vec![left])
    );
    assert_eq!(pixel(&p, 16, 3), [148, 147, 151, 255]);
    assert_eq!(
        apply(&mut d, &mut p, r, &partial("01 000000 0 1010 0 1010 00")),
        Update::Partial(vec![left])
    );
    assert_eq!(pixel(&p, 16, 3), [148, 148, 148, 255]);
    assert_eq!(
        apply(&mut d, &mut p, r, &load),
        Update::Partial(vec![right])
    );
    assert_eq!(pixel(&p, 31, 10), [148, 147, 151, 255]);
    d.release_peak();
    assert_eq!(
        apply(&mut d, &mut p, r, &partial("00 111")),
        Update::Partial(vec![right])
    );
    assert_eq!(pixel(&p, 31, 10), [148, 148, 148, 255]);
    let mut quant = [8; 129];
    quant[0] = 2;
    assert_eq!(
        apply(&mut d, &mut p, rect(0, 0, 0, 0), &quant),
        Update::None
    );
    apply(&mut d, &mut p, r, &partial("00 110 0000000000000010"));
    assert_eq!(pixel(&p, 31, 10), [138, 138, 138, 255]);
    d.resized();
    assert_eq!(
        apply(&mut d, &mut p, r, &load),
        Update::Partial(vec![right])
    );
    assert!(
        d.decode(1011, &partial("01 000000 0 1010 0 1010 00"), r, &mut p)
            .is_err()
    );
}

#[test]
fn match_references_do_not_claim_missing_pixels_or_stale_sources() {
    let mut d = LegacyPixels::default();
    let mut p = Pixels::new(15, 9).unwrap();
    let r = p.full();
    let first = rect(0, 0, 8, 8);
    let second = rect(8, 0, 7, 8);
    let top = rect(0, 0, 15, 8);
    assert_eq!(
        apply(&mut d, &mut p, r, &full("010 1 0010", "")),
        Update::None
    );
    assert_eq!(
        apply(&mut d, &mut p, r, &full("000 0 001 0 010 1 0000", "")),
        Update::Full
    );
    assert_eq!(pixel(&p, 14, 8), [255; 4]);
    // Another encoding has overwritten the primary raster in between.
    p.data.fill(0);
    assert_eq!(
        apply(&mut d, &mut p, top, &partial("00 10")),
        Update::Partial(vec![second])
    );
    assert_eq!(pixel(&p, 14, 7), [255; 4]);
    assert_eq!(
        apply(&mut d, &mut p, first, &full("100 0", "01")),
        Update::Full
    );
    assert_eq!(apply(&mut d, &mut p, top, &partial("00 10")), Update::None);
    assert_eq!(pixel(&p, 14, 7), [255; 4]);
    assert_eq!(
        apply(
            &mut d,
            &mut p,
            r,
            &full(
                "000 0 110 0 000 0 110 0",
                "0000000000000000 1111111111111111"
            )
        ),
        Update::Partial(vec![first, rect(0, 8, 8, 1)])
    );
}

#[test]
fn failed_mvs_packets_never_publish_or_reuse_partial_results() {
    let mut p = Pixels::new(16, 8).unwrap();
    let r = p.full();
    let mut d = LegacyPixels::default();
    let base = sample();
    let delta = partial("01 000000 10 1010 0 1010 00");
    for packet in [&base, &delta] {
        for len in 0..packet.len() {
            apply(&mut d, &mut p, r, &base);
            let before = p.data.clone();
            assert!(
                d.decode(1011, &packet[..len], r, &mut p).is_err(),
                "len={len}"
            );
            assert_eq!(p.data, before);
        }
    }
    for data in [
        vec![3],
        vec![0, 0, 0, 0, 0, 5, 0],
        vec![0, 0, 0, 255, 255, 255],
        vec![2; 128],
        vec![2; 130],
        full("101 1 0000", "1 1"),
        full("011 1 0000", "00000000"),
        partial("01 000000 0 1111111111111111 0 1010 00"),
    ] {
        apply(&mut d, &mut p, r, &base);
        let before = p.data.clone();
        assert!(d.decode(1011, &data, r, &mut p).is_err());
        assert_eq!(p.data, before);
    }
    let mut damaged = delta.clone();
    damaged[delta.len() - 2] ^= 128;
    apply(&mut d, &mut p, r, &base);
    let before = p.data.clone();
    assert!(d.decode(1011, &damaged, r, &mut p).is_err());
    assert_eq!(p.data, before);
    assert_eq!(
        apply(&mut d, &mut p, r, &partial("00 110 0000000000000001")),
        Update::None
    );
    assert!(d.decode(1011, &delta, r, &mut p).is_err());
}

#[test]
fn bounded_bitstreams_and_malformed_packets() {
    let bytes = [255; 1025];
    let mut bits = bits::Bits::new(&bytes);
    assert!(bits.dc().is_err());
    let mut p = Pixels::new(25, 16).unwrap();
    let r = p.full();
    let mut d = LegacyPixels::default();
    let mut seed = 0x5eed42u32;
    for iteration in 0..10_000 {
        let mut data = vec![0; 8 + iteration % 177];
        for byte in &mut data {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (seed >> 24) as u8;
        }
        data[0] = (iteration % 2) as u8;
        data[3..6].copy_from_slice(&[0, 0, 7 + (iteration % 23) as u8]);
        let before = p.data.clone();
        if d.decode(1011, &data, r, &mut p).is_err() {
            assert_eq!(p.data, before);
        }
    }
}

#[test]
fn cache_wrap_replaces_the_rendered_slot() {
    let mut p = Pixels::new(1, 1).unwrap();
    let r = p.full();
    let mut d = LegacyPixels::default();
    apply(
        &mut d,
        &mut p,
        r,
        &full("101 0", "000 00 00 1110 010 1 0010"),
    );
    let neutral = partial("01 000000 0 1010 0 1010");
    let red = partial("01 000000 10 1010 0 1010");
    let first = partial("110 0000000000000001");
    apply(&mut d, &mut p, r, &red);
    apply(&mut d, &mut p, r, &first);
    for _ in 1..65_000 {
        apply(&mut d, &mut p, r, &neutral);
    }
    assert_eq!(apply(&mut d, &mut p, r, &first), Update::Full);
    assert_eq!(pixel(&p, 0, 0), [148, 148, 148, 255]);
    assert_eq!(
        apply(&mut d, &mut p, r, &partial("110 1111110111101000")),
        Update::None
    );
}

#[test]
fn flat_idct_matches_both_passes_for_signed_dc() {
    let mut block = [0; 64];
    for dc in -40_000..=40_000 {
        block[0] = dc;
        assert_eq!(color::idct(block), [color::flat(dc); 64]);
    }
}
