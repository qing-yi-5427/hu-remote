// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! MVS has three different coefficient representations. Full updates
//! predict from 16-bit values, partial updates refine the last 8-bit full
//! baseline, and cache slots retain only part of each chroma plane.
use super::bits::Bits;
use std::io;

pub(super) struct Coefficients {
    pub y: [i16; 64],
    pub cb: [i16; 64],
    pub cr: [i16; 64],
}

#[derive(Clone, Copy)]
pub(super) struct Baseline {
    y: [i8; 64],
    cb: i8,
    cr: i8,
    threshold: u8,
}

pub(super) struct Entry {
    y: [i8; 64],
    cr: [i8; 15],
    cb: [i8; 20],
}

impl Entry {
    pub(super) fn expand(&self) -> Coefficients {
        let mut coeffs = Coefficients::zero();
        coeffs.y = self.y.map(i16::from);
        coeffs.cr[..15].copy_from_slice(&self.cr.map(i16::from));
        coeffs.cb[..20].copy_from_slice(&self.cb.map(i16::from));
        coeffs
    }
}

impl Coefficients {
    pub(super) fn zero() -> Self {
        Self {
            y: [0; 64],
            cb: [0; 64],
            cr: [0; 64],
        }
    }

    pub(super) fn predict(
        &mut self,
        bits: &mut Bits<'_>,
        thresholds: [u8; 2],
    ) -> io::Result<Baseline> {
        let reuse_chroma = bits.flag()?;
        let threshold = thresholds[bits.read(1)? as usize];
        if !reuse_chroma {
            for plane in [&mut self.cb, &mut self.cr] {
                plane[0] = ((i32::from(plane[0]) / 2 - bits.dc()?) * 2) as i16;
            }
        }
        self.y[0] = (i32::from(self.y[0]) - bits.dc()?) as i16;
        self.y[1..].fill(0);
        bits.luma_ac(&mut self.y, threshold)?;
        Ok(Baseline {
            y: self.y.map(|v| v as i8),
            cb: self.cb[0] as i8,
            cr: self.cr[0] as i8,
            threshold,
        })
    }
}

fn delta(bits: &mut Bits<'_>, previous: i8, width: u32) -> io::Result<i8> {
    if previous != 0 {
        let step = bits.read(width)? as i8;
        return Ok(previous.wrapping_add(previous.signum() * step));
    }
    if width != 1 {
        return Ok(bits.dc()? as i8);
    }
    Ok(if !bits.flag()? {
        0
    } else if bits.flag()? {
        -1
    } else {
        1
    })
}

impl Baseline {
    pub(super) fn refine(
        &self,
        bits: &mut Bits<'_>,
        [cr_limit, cb_limit]: [u8; 2],
    ) -> io::Result<(Coefficients, Entry)> {
        let mut coeffs = Coefficients::zero();
        let mut y = [0; 64];
        y[0] = self.y[0];
        coeffs.y[0] = i16::from(self.y[0]);
        let count = bits.read(6)? as usize;
        let threshold = usize::from(self.threshold);
        // A zero threshold starts writing at DC, but the predictor and the
        // cache still advance from AC position one as in the original viewer.
        let first = usize::from(threshold != 0);
        for pos in first..=count {
            let index = pos + 1 - first;
            let previous = self.y.get(index).copied().unwrap_or(0);
            let width = match (threshold < 15, pos < threshold) {
                (true, true) => 3,
                (true, false) => 4,
                (false, true) => 1,
                (false, false) => 3,
            };
            let value = delta(bits, previous, width)?;
            coeffs.y[pos] = i16::from(value);
            if let Some(out) = y.get_mut(index) {
                *out = value;
            }
        }

        // Chroma in partial updates is Cr then Cb (reversed from full).
        coeffs.cr[0] = i16::from(delta(bits, self.cr, 1)?);
        bits.chroma_ac(&mut coeffs.cr, cr_limit)?;
        coeffs.cb[0] = i16::from(delta(bits, self.cb, 1)?);
        bits.chroma_ac(&mut coeffs.cb, cb_limit)?;
        let entry = Entry {
            y,
            cr: std::array::from_fn(|i| coeffs.cr[i] as i8),
            cb: std::array::from_fn(|i| coeffs.cb[i] as i8),
        };
        Ok((coeffs, entry))
    }
}
