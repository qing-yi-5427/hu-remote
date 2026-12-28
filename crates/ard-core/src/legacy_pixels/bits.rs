// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! MSB-first readers for the independent MVS tile header and data streams.
use crate::wire::invalid;
use std::io;

pub(super) struct Bits<'a> {
    rest: &'a [u8],
    buffer: u32,
    available: u32,
}

impl<'a> Bits<'a> {
    pub(super) fn new(rest: &'a [u8]) -> Self {
        Self {
            rest,
            buffer: 0,
            available: 0,
        }
    }

    #[inline]
    pub(super) fn read(&mut self, n: u32) -> io::Result<u32> {
        // All widths are chosen by the decoder. Refill leaves <8 spare bits.
        debug_assert!((1..=24).contains(&n));
        while self.available < n {
            let Some((&next, rest)) = self.rest.split_first() else {
                return Err(invalid("MVS 位流提前结束。"));
            };
            self.rest = rest;
            self.buffer = (self.buffer << 8) | u32::from(next);
            self.available += 8;
        }
        self.available -= n;
        Ok((self.buffer >> self.available) & ((1 << n) - 1))
    }

    #[inline]
    pub(super) fn flag(&mut self) -> io::Result<bool> {
        Ok(self.read(1)? != 0)
    }

    pub(super) fn marker(&mut self, expected: &[u8]) -> io::Result<()> {
        for &byte in expected {
            if self.read(8)? != u32::from(byte) {
                return Err(invalid("MVS 位流结束标记错误。"));
            }
        }
        Ok(())
    }

    pub(super) fn run(&mut self) -> io::Result<usize> {
        if !self.flag()? {
            return Ok(1);
        }
        let n = self.read(4)? as usize;
        if n < 15 {
            return Ok(n + 2);
        }
        let a = self.read(8)? as usize;
        if a < 128 {
            return Ok(a + 17);
        }
        let b = self.read(8)? as usize;
        let value = (a & 127) | ((b & 127) << 7);
        Ok(17
            + if b < 128 {
                value
            } else {
                value | ((self.read(8)? as usize) << 14)
            })
    }

    fn unary(&mut self) -> io::Result<i32> {
        // A delta spanning both endpoints of i16 fits in 8193 one bits.
        for count in 0..=8193 {
            if !self.flag()? {
                return Ok(count);
            }
        }
        Err(invalid("MVS Rice 系数超出范围。"))
    }

    pub(super) fn dc(&mut self) -> io::Result<i32> {
        let n = self.unary()?;
        self.rice(n)
    }

    fn rice(&mut self, n: i32) -> io::Result<i32> {
        let magnitude = match n {
            0 => {
                if self.flag()? {
                    1
                } else {
                    return Ok(0);
                }
            }
            1 => 2 + self.read(1)? as i32,
            2 => 4 + self.read(2)? as i32,
            _ => (n << 3) - 16 + self.read(3)? as i32,
        };
        self.signed(magnitude)
    }

    fn signed(&mut self, magnitude: i32) -> io::Result<i32> {
        Ok(if self.flag()? { -magnitude } else { magnitude })
    }

    pub(super) fn luma_ac(&mut self, y: &mut [i16; 64], threshold: u8) -> io::Result<()> {
        let mut pos = 1;
        while pos < 64 {
            let step = match (threshold > 14, pos < threshold as usize) {
                (true, true) => 2,
                (false, false) => 16,
                _ => 8,
            };
            let raw = if self.flag()? {
                let n = self.unary()?;
                if pos <= 5 {
                    let magnitude = if n <= 3 {
                        2 + 4 * n + self.read(2)? as i32
                    } else {
                        18 + (n - 4) * 8 + self.read(3)? as i32
                    };
                    self.signed(magnitude)?
                } else {
                    self.rice(n + 1)?
                }
            } else {
                match self.read(2)? {
                    0 => 0,
                    1 => {
                        if !self.flag()? {
                            break;
                        }
                        let ext = self.read(2)? as usize;
                        pos += 3 + ext;
                        if ext == 3 {
                            loop {
                                let part = self.read(3)? as usize;
                                pos += part;
                                if part != 7 || pos >= 64 {
                                    break;
                                }
                            }
                        }
                        continue;
                    }
                    2 => 1,
                    _ => -1,
                }
            };
            y[pos] = (raw * step) as i16;
            pos += 1;
        }
        Ok(())
    }

    fn symbol(&mut self) -> io::Result<u8> {
        // Canonical JPEG AC luminance codes, ITU-T T.81 K.5.
        let mut code = 0;
        let mut first = 0;
        let mut base = 0;
        for count in [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125] {
            code = (code << 1) | self.read(1)?;
            if code < first + count {
                return Ok(AC_VALUES[(base + code - first) as usize]);
            }
            first = (first + count) << 1;
            base += count;
        }
        Err(invalid("MVS 色度系数的 Huffman 编码无效。"))
    }

    pub(super) fn chroma_ac(&mut self, coeffs: &mut [i16; 64], limit: u8) -> io::Result<()> {
        let mut k = 0;
        while k < limit.min(64) as usize {
            let code = self.symbol()?;
            let run = usize::from(code >> 4);
            let bits = u32::from(code & 15);
            if bits == 0 {
                if run != 15 {
                    break;
                }
                k += 16;
                continue;
            }
            // A run crossing the requested limit still consumes its value.
            // The padded JPEG natural-order table maps excess positions to 63.
            k += run;
            let raw = self.read(bits)? as i16;
            coeffs[(k + 1).min(63)] = if raw < (1 << (bits - 1)) {
                raw - (1 << bits) + 1
            } else {
                raw
            };
            k += 1;
        }
        Ok(())
    }
}

const AC_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
