// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Per-session ARD 1000 (halftone), 1001 (16 grays) and 1011 (MVS).
//! The RFB reader checks the length prefix before handing over this slice.
mod bits;
mod coefficients;
mod color;
mod mvs;

use crate::Rect;
use crate::frame::{Inflate, Pixels};
use crate::wire::invalid;
use std::io;

#[derive(Default)]
pub(crate) struct LegacyPixels {
    halftone: Option<Box<Inflate>>,
    gray: Option<Box<Inflate>>,
    mvs: Option<Box<mvs::Mvs>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Update {
    Full,
    Partial(Vec<Rect>),
    None,
}

impl LegacyPixels {
    pub(crate) fn release_peak(&mut self) {
        for inflater in [&mut self.halftone, &mut self.gray].into_iter().flatten() {
            inflater.release_peak();
        }
        if let Some(mvs) = &mut self.mvs {
            mvs.release_peak();
        }
    }

    pub(crate) fn resized(&mut self) {
        if let Some(mvs) = &mut self.mvs {
            mvs.resized();
        }
    }

    pub(crate) fn decode(
        &mut self,
        encoding: i32,
        payload: &[u8],
        rect: Rect,
        pixels: &mut Pixels,
    ) -> io::Result<Update> {
        // Quantization packets carry no raster and may have a zero rectangle.
        let quant = encoding == 1011 && payload.first() == Some(&2);
        if !quant
            && (rect.width == 0
                || rect.height == 0
                || usize::from(rect.x) + usize::from(rect.width) > usize::from(pixels.width)
                || usize::from(rect.y) + usize::from(rect.height) > usize::from(pixels.height))
        {
            return Err(invalid("ARD 图像超出屏幕边界。"));
        }
        match encoding {
            1000 => unpack(&mut self.halftone, payload, rect, pixels, &HALFTONE),
            1001 => unpack(&mut self.gray, payload, rect, pixels, &GRAY),
            1011 => self
                .mvs
                .get_or_insert_with(Box::default)
                .decode(payload, rect, pixels),
            _ => Err(invalid("不支持的 ARD 图像编码。")),
        }
    }
}

type Palette<const N: usize> = [[[u8; 4]; N]; 256];

const fn palette<const N: usize>() -> Palette<N> {
    let mut table = [[[0; 4]; N]; 256];
    let bits = 8 / N;
    let mask = (1 << bits) - 1;
    let mut byte = 0;
    while byte < 256 {
        let mut col = 0;
        while col < N {
            let shift = (N - col - 1) * bits;
            let value = (((byte >> shift) & mask) * (255 / mask)) as u8;
            table[byte][col] = [value, value, value, 255];
            col += 1;
        }
        byte += 1;
    }
    table
}

static HALFTONE: Palette<8> = palette();
static GRAY: Palette<2> = palette();

fn unpack<const N: usize>(
    stream: &mut Option<Box<Inflate>>,
    compressed: &[u8],
    rect: Rect,
    pixels: &mut Pixels,
    palette: &Palette<N>,
) -> io::Result<Update> {
    let width = usize::from(rect.width);
    let row_bytes = width.div_ceil(N);
    let expected = row_bytes * usize::from(rect.height);
    let inflater = stream.get_or_insert_with(|| Box::new(Inflate::new()));
    inflater.expand(compressed, expected)?;
    if inflater.output().len() != expected {
        return Err(invalid("ARD 灰度数据解压长度错误。"));
    }
    let stride = usize::from(pixels.width) * 4;
    let mut start = usize::from(rect.y) * stride + usize::from(rect.x) * 4;
    for row in inflater.output().chunks_exact(row_bytes) {
        let dst = &mut pixels.data[start..start + width * 4];
        let (groups, tail) = dst.as_chunks_mut::<4>().0.as_chunks_mut::<N>();
        for (group, &byte) in groups.iter_mut().zip(row) {
            *group = palette[byte as usize];
        }
        if !tail.is_empty() {
            tail.copy_from_slice(&palette[row[groups.len()] as usize][..tail.len()]);
        }
        start += stride;
    }
    Ok(Update::Full)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod differential;
