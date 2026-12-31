// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Integer inverse DCT and fixed-point YCbCr conversion for MVS.
use super::coefficients::Coefficients;
use crate::wire::invalid;
use std::io;

pub(super) type Pixel = [u8; 4];
pub(super) type Tile = [Pixel; 64];
pub(super) const WHITE: Pixel = [255; 4];
pub(super) const BLACK: Pixel = [0, 0, 0, 255];

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

pub(super) struct Quant {
    luma: [u8; 64],
    chroma: [u8; 64],
}

impl Default for Quant {
    fn default() -> Self {
        Self {
            luma: [
                16, 11, 11, 14, 24, 22, 24, 33, 11, 12, 11, 11, 26, 18, 19, 23, 13, 13, 14, 24, 20,
                21, 22, 28, 13, 17, 14, 21, 23, 25, 34, 34, 17, 22, 18, 25, 31, 32, 34, 44, 24, 20,
                17, 27, 35, 40, 44, 54, 30, 35, 28, 30, 34, 44, 54, 64, 35, 30, 33, 38, 45, 55, 65,
                75,
            ],
            chroma: [
                19, 19, 24, 47, 76, 99, 99, 99, 19, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99,
                99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 76, 99, 99, 99, 99, 99, 99, 99, 99, 99,
                99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
                99,
            ],
        }
    }
}

impl Quant {
    pub(super) fn update(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() != 128 {
            return Err(invalid("MVS 量化表长度错误。"));
        }
        self.luma.copy_from_slice(&data[..64]);
        self.chroma.copy_from_slice(&data[64..]);
        Ok(())
    }

    // Only partial updates and cache entries carry chroma AC. Full tiles
    // always have a single offset for the whole 8x8 block.
    pub(super) fn render_full(&self, coeffs: &Coefficients) -> Tile {
        let chroma = |dc: i16| flat(i32::from(dc) * i32::from(self.chroma[0]));
        plane(&coeffs.y, &self.luma).tint(chroma(coeffs.cb[0]), chroma(coeffs.cr[0]))
    }

    pub(super) fn render(&self, coeffs: &Coefficients) -> Tile {
        let y = plane(&coeffs.y, &self.luma);
        let cb = plane(&coeffs.cb, &self.chroma);
        let cr = plane(&coeffs.cr, &self.chroma);
        if let (Plane::Flat(cb), Plane::Flat(cr)) = (&cb, &cr) {
            return y.tint(*cb, *cr);
        }
        let (y, cb, cr) = (y.samples(), cb.samples(), cr.samples());
        std::array::from_fn(|i| from_ycbcr(y[i], cb[i], cr[i]))
    }
}

fn offsets(cb: u8, cr: u8) -> [i32; 3] {
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    [
        (116130 * cb + 32768) >> 16,
        (-22554 * cb - 46802 * cr + 32768) >> 16,
        (91881 * cr + 32768) >> 16,
    ]
}

fn pixel(y: u8, [b, g, r]: [i32; 3]) -> Pixel {
    let channel = |offset: i32| (i32::from(y) + offset).clamp(0, 255) as u8;
    [channel(b), channel(g), channel(r), 255]
}

pub(super) fn from_ycbcr(y: u8, cb: u8, cr: u8) -> Pixel {
    pixel(y, offsets(cb, cr))
}

enum Plane {
    Flat(u8),
    Block([u8; 64]),
}

impl Plane {
    fn tint(self, cb: u8, cr: u8) -> Tile {
        let offsets = offsets(cb, cr);
        match self {
            Plane::Flat(v) => [pixel(v, offsets); 64],
            Plane::Block(values) => values.map(|v| pixel(v, offsets)),
        }
    }

    fn samples(self) -> [u8; 64] {
        match self {
            Plane::Flat(v) => [v; 64],
            Plane::Block(values) => values,
        }
    }
}

fn plane(values: &[i16; 64], quant: &[u8; 64]) -> Plane {
    if values[1..].iter().all(|v| *v == 0) {
        return Plane::Flat(flat(i32::from(values[0]) * i32::from(quant[0])));
    }
    let mut block = [0; 64];
    for (i, &n) in ZIGZAG.iter().enumerate() {
        block[n] = i32::from(values[i]) * i32::from(quant[n]);
    }
    Plane::Block(idct(block))
}

fn limit(value: i32) -> u8 {
    match value & 1023 {
        v @ 0..=127 => (v + 128) as u8,
        128..=511 => 255,
        512..=895 => 0,
        v => (v - 896) as u8,
    }
}

pub(super) fn flat(dc: i32) -> u8 {
    limit((dc + 4) >> 3)
}

// ISLOW, as in mvs-idct.js. Keep the two passes identical except for
// scaling. The narrowed, signed right shift matches JS ToInt32 even for
// exceptionally large quantized coefficients, without debug overflow.
#[inline]
fn axis(input: [i32; 8], shift: u32) -> [i32; 8] {
    // Only additions and integer multiplications precede descaling, so
    // all intermediate values can use the same modulo-2^32 arithmetic.
    use std::num::Wrapping;
    let [a, b, c, d, e, f, g, h] = input.map(Wrapping);
    let z = (c + g) * Wrapping(4433);
    let t2 = z - g * Wrapping(15137);
    let t3 = z + c * Wrapping(6270);
    let t0 = (a + e) << 13;
    let t1 = (a - e) << 13;
    let (s0, s1, s2, s3) = (t0 + t3, t1 + t2, t1 - t2, t0 - t3);

    let z1 = (h + b) * Wrapping(-7373);
    let z2 = (f + d) * Wrapping(-20995);
    let z5 = (h + d + f + b) * Wrapping(9633);
    let z3 = (h + d) * Wrapping(-16069) + z5;
    let z4 = (f + b) * Wrapping(-3196) + z5;
    let o0 = h * Wrapping(2446) + z1 + z3;
    let o1 = f * Wrapping(16819) + z2 + z4;
    let o2 = d * Wrapping(25172) + z2 + z3;
    let o3 = b * Wrapping(12299) + z1 + z4;

    let round = 1 << (shift - 1);
    [
        s0 + o3,
        s1 + o2,
        s2 + o1,
        s3 + o0,
        s3 - o0,
        s2 - o1,
        s1 - o2,
        s0 - o3,
    ]
    .map(|value| (value + Wrapping(round)).0 >> shift)
}

pub(super) fn idct(mut block: [i32; 64]) -> [u8; 64] {
    if block[8..].iter().all(|&v| v == 0) {
        // With no vertical AC, the column pass makes eight identical rows.
        let line = std::array::from_fn(|i| block[i] << 2);
        let row = axis(line, 18).map(limit);
        return std::array::from_fn(|i| row[i % 8]);
    }
    for c in 0..8 {
        let column = std::array::from_fn(|r| block[8 * r + c]);
        let result = if column[1..].iter().all(|v| *v == 0) {
            [column[0] << 2; 8]
        } else {
            axis(column, 11)
        };
        for (r, value) in result.into_iter().enumerate() {
            block[8 * r + c] = value;
        }
    }
    let mut output = [0; 64];
    for (line, dest) in block
        .as_chunks::<8>()
        .0
        .iter()
        .zip(output.as_chunks_mut::<8>().0)
    {
        *dest = axis(*line, 18).map(limit);
    }
    output
}
