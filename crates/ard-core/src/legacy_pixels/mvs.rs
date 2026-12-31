// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

use super::Update;
use super::bits::Bits;
use super::coefficients::{Baseline, Coefficients, Entry};
use super::color::{BLACK, Pixel, Quant, Tile, WHITE, from_ycbcr};
use crate::Rect;
use crate::frame::Pixels;
use crate::wire::invalid;
use std::io;

// Slots are one-based. The sender wraps 64,999 back to one. Keep the
// coefficients for every live slot, but only a bounded set of rendered tiles.
const SLOTS: usize = 64_999;
const RENDERED: usize = 1024;

#[derive(Default)]
struct Cache {
    entries: Vec<Entry>,
    write: usize,
    last: u16,
    rendered: Vec<(u16, Tile)>,
}

impl Cache {
    fn insert(&mut self, entry: Entry) -> io::Result<()> {
        if self.write == self.entries.len() {
            if self.entries.len() == self.entries.capacity() {
                let grow = (SLOTS - self.write).min(self.write.max(32));
                self.entries
                    .try_reserve_exact(grow)
                    .map_err(io::Error::other)?;
            }
            self.entries.push(entry);
        } else {
            self.entries[self.write] = entry;
        }
        if let Some((slot, _)) = self.rendered.get_mut(self.write % RENDERED)
            && *slot as usize == self.write + 1
        {
            *slot = 0;
        }
        self.write = (self.write + 1) % SLOTS;
        Ok(())
    }

    fn load(&mut self, slot: u16, quant: &Quant) -> Option<&Tile> {
        let index = usize::from(slot).checked_sub(1)?;
        let entry = self.entries.get(index)?;
        if self.rendered.is_empty() {
            self.rendered.resize(RENDERED, (0, [BLACK; 64]));
        }
        let (id, pixels) = &mut self.rendered[index % RENDERED];
        if *id != slot {
            *pixels = quant.render(&entry.expand());
            *id = slot;
        }
        self.last = slot;
        Some(pixels)
    }
}

#[derive(Clone, Copy)]
struct Source {
    index: usize,
    x: u16,
    y: u16,
}

#[derive(Default, Clone, Copy)]
struct Descriptor {
    baseline: Option<Baseline>,
    source: Option<Source>,
    sequence: u32,
}

// Match tiles must refer to the last MVS image, even after another RFB
// encoding has painted into the shared framebuffer. Alpha zero means an
// unknown source. No tile becomes visible until the end markers validate.
#[derive(Default)]
struct Screen {
    width: u16,
    height: u16,
    cols: usize,
    sequence: u32,
    descriptors: Vec<Descriptor>,
    image: Vec<u8>,
}

impl Screen {
    fn prepare(&mut self, pixels: &Pixels) -> io::Result<()> {
        if (self.width, self.height) == (pixels.width, pixels.height) {
            return Ok(());
        }
        *self = Self::default();
        let cols = usize::from(pixels.width).div_ceil(8);
        let count = cols * usize::from(pixels.height).div_ceil(8);
        self.descriptors
            .try_reserve_exact(count)
            .map_err(io::Error::other)?;
        self.descriptors.resize(count, Descriptor::default());
        self.image
            .try_reserve_exact(pixels.data.len())
            .map_err(io::Error::other)?;
        self.image.resize(pixels.data.len(), 0);
        self.cols = cols;
        self.width = pixels.width;
        self.height = pixels.height;
        Ok(())
    }

    fn index(&self, tile: Rect) -> usize {
        usize::from(tile.y / 8) * self.cols + usize::from(tile.x / 8)
    }

    fn at(&self, x: u16, y: u16) -> usize {
        (usize::from(y) * usize::from(self.width) + usize::from(x)) * 4
    }

    fn put(&mut self, tile: Rect, data: &Tile, changed: &mut Changes) {
        let mut start = self.at(tile.x, tile.y);
        let size = usize::from(tile.width) * 4;
        for row in data.as_chunks::<8>().0.iter().take(tile.height as usize) {
            self.image[start..start + size].copy_from_slice(&row.as_flattened()[..size]);
            start += usize::from(self.width) * 4;
        }
        changed.add(tile);
    }

    fn copy(&mut self, x: u16, y: u16, mut tile: Rect, changed: &mut Changes) {
        // At a row wrap the previous tile may be narrower than this tile.
        tile.width = tile.width.min(self.width.saturating_sub(x));
        tile.height = tile.height.min(self.height.saturating_sub(y));
        if tile.width == 0 || tile.height == 0 {
            return;
        }
        let stride = usize::from(self.width) * 4;
        let bytes = usize::from(tile.width) * 4;
        let mut src = self.at(x, y);
        let mut dst = self.at(tile.x, tile.y);
        for r in 0..usize::from(tile.height) {
            let start = src + r * stride;
            if self.image[start + 3..start + bytes]
                .iter()
                .step_by(4)
                .any(|&a| a == 0)
            {
                return;
            }
        }
        for _ in 0..tile.height {
            self.image.copy_within(src..src + bytes, dst);
            src += stride;
            dst += stride;
        }
        changed.add(tile);
    }

    fn publish(&self, pixels: &mut Pixels, rect: Rect) {
        let mut start = self.at(rect.x, rect.y);
        let stride = usize::from(self.width) * 4;
        let size = usize::from(rect.width) * 4;
        if size == stride {
            let end = start + size * usize::from(rect.height);
            pixels.data[start..end].copy_from_slice(&self.image[start..end]);
            return;
        }
        for _ in 0..rect.height {
            pixels.data[start..start + size].copy_from_slice(&self.image[start..start + size]);
            start += stride;
        }
    }
}

#[derive(Default)]
struct Changes {
    runs: Vec<Rect>,
    area: usize,
}

impl Changes {
    fn add(&mut self, tile: Rect) {
        self.area += tile.area();
        if let Some(last) = self.runs.last_mut()
            && last.y == tile.y
            && last.height == tile.height
            && last.x + last.width == tile.x
        {
            last.width += tile.width;
        } else {
            self.runs.push(tile);
        }
    }

    fn publish(self, screen: &Screen, rect: Rect, pixels: &mut Pixels) -> Update {
        if self.area == 0 {
            return Update::None;
        }
        if self.area == rect.area() {
            screen.publish(pixels, rect);
            return Update::Full;
        }
        for &run in &self.runs {
            screen.publish(pixels, run);
        }
        Update::Partial(self.runs)
    }
}

// Tile origins are local to each display. Its top left need not be aligned
// with the global 8-pixel descriptor grid.
fn tiles(rect: Rect) -> impl Iterator<Item = Rect> {
    let end_x = rect.x + rect.width;
    let end_y = rect.y + rect.height;
    (rect.y..end_y).step_by(8).flat_map(move |y| {
        (rect.x..end_x).step_by(8).map(move |x| Rect {
            x,
            y,
            width: (end_x - x).min(8),
            height: (end_y - y).min(8),
        })
    })
}

fn bitmap(bits: &mut Bits<'_>, [a, b]: [Pixel; 2]) -> io::Result<Tile> {
    let rows = bits.read(8)?;
    let mut tile = [a; 64];
    for (i, row) in tile.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        if rows & (128 >> i) != 0 {
            continue;
        }
        let pixels = bits.read(8)?;
        for (j, pixel) in row.iter_mut().enumerate() {
            if pixels & (128 >> j) == 0 {
                *pixel = b;
            }
        }
    }
    Ok(tile)
}

fn color(bits: &mut Bits<'_>) -> io::Result<Pixel> {
    Ok(from_ycbcr(
        bits.read(8)? as u8,
        (bits.read(6)? << 2) as u8,
        (bits.read(6)? << 2) as u8,
    ))
}

#[derive(Default)]
pub(super) struct Mvs {
    quant: Quant,
    cache: Cache,
    screen: Screen,
}

impl Mvs {
    pub(super) fn release_peak(&mut self) {
        self.cache.rendered = Vec::new();
    }

    pub(super) fn resized(&mut self) {
        self.screen = Screen::default();
    }

    pub(super) fn decode(
        &mut self,
        data: &[u8],
        rect: Rect,
        pixels: &mut Pixels,
    ) -> io::Result<Update> {
        let mut changes = Changes::default();
        let result = match data.first() {
            Some(2) => {
                self.quant.update(&data[1..])?;
                self.cache.rendered.clear();
                return Ok(Update::None);
            }
            Some(0) if data.len() >= 6 => {
                let split = u32::from_be_bytes([0, data[3], data[4], data[5]]) as usize;
                let header = data
                    .get(6..split)
                    .ok_or_else(|| invalid("MVS 主体偏移量无效。"))?;
                let mut header = Bits::new(header);
                header.flag()?;
                self.screen.prepare(pixels)?;
                self.full(
                    rect,
                    [data[1], data[2]],
                    header,
                    Bits::new(&data[split..]),
                    &mut changes,
                )
            }
            Some(1) if data.len() >= 3 => {
                self.screen.prepare(pixels)?;
                self.partial(
                    rect,
                    [data[1], data[2]],
                    Bits::new(&data[3..]),
                    &mut changes,
                )
            }
            _ => return Err(invalid("MVS 更新头部无效。")),
        };
        if let Err(e) = result {
            // A malformed packet may have polluted its own predictors or
            // inserted incomplete cache entries. None are safe to reuse.
            self.resized();
            self.cache = Cache::default();
            return Err(e);
        }
        Ok(changes.publish(&self.screen, rect, pixels))
    }

    fn full(
        &mut self,
        rect: Rect,
        thresholds: [u8; 2],
        mut header: Bits<'_>,
        mut body: Bits<'_>,
        changes: &mut Changes,
    ) -> io::Result<()> {
        let screen = &mut self.screen;
        screen.sequence = screen.sequence.wrapping_add(1);

        let mut dpcm = Coefficients::zero();
        let mut previous_dct = None;
        let mut previous = rect;
        let mut solid = BLACK;
        let mut colors = [WHITE, [254, 213, 181, 255]];
        let mut kind = 0;
        let mut left = 0;
        for tile in tiles(rect) {
            if left == 0 {
                kind = header.read(3)?;
                left = header.run()?;
            }
            left -= 1;
            let i = screen.index(tile);
            screen.descriptors[i].sequence = screen.sequence;
            screen.descriptors[i].source = None;
            match kind {
                0 => screen.put(tile, &[WHITE; 64], changes),
                1 => {
                    let (x, y) = (previous.x, previous.y);
                    screen.descriptors[i].source =
                        i.checked_sub(1).map(|index| Source { index, x, y });
                    screen.copy(x, y, tile, changes);
                }
                2 => {
                    if let Some(y) = tile.y.checked_sub(8) {
                        let x = tile.x;
                        screen.descriptors[i].source = Some(Source {
                            index: i - screen.cols,
                            x,
                            y,
                        });
                        screen.copy(x, y, tile, changes);
                    }
                }
                3 => screen.put(tile, &bitmap(&mut body, [WHITE, BLACK])?, changes),
                4 => {
                    let two = body.flag()?;
                    let reuse = body.flag()?;
                    if two {
                        if !reuse {
                            colors = [color(&mut body)?, color(&mut body)?];
                        }
                        screen.put(tile, &bitmap(&mut body, colors)?, changes);
                    } else {
                        if !reuse {
                            solid = color(&mut body)?;
                        }
                        screen.put(tile, &[solid; 64], changes);
                    }
                }
                5 => {
                    if !body.flag()? {
                        previous_dct = Some((
                            dpcm.predict(&mut body, thresholds)?,
                            self.quant.render_full(&dpcm),
                        ));
                    }
                    let (baseline, rendered) = previous_dct
                        .as_ref()
                        .ok_or_else(|| invalid("MVS 重复块缺少前一个 DCT 块。"))?;
                    screen.descriptors[i].baseline = Some(*baseline);
                    screen.put(tile, rendered, changes);
                }
                _ => {
                    let slot = if kind == 6 {
                        body.read(16)? as u16
                    } else {
                        self.cache.last.wrapping_add(1)
                    };
                    if let Some(pixels) = self.cache.load(slot, &self.quant) {
                        screen.put(tile, pixels, changes);
                    }
                }
            }
            previous = tile;
        }
        header.marker(b"m")?;
        body.marker(b"m")
    }

    fn partial(
        &mut self,
        rect: Rect,
        limits: [u8; 2],
        mut bits: Bits<'_>,
        changes: &mut Changes,
    ) -> io::Result<()> {
        let screen = &mut self.screen;
        for tile in tiles(rect) {
            let i = screen.index(tile);
            match bits.read(2)? {
                0 => (),
                1 => {
                    let baseline = screen.descriptors[i]
                        .baseline
                        .as_ref()
                        .ok_or_else(|| invalid("MVS 增量块缺少完整基准。"))?;
                    let (coeffs, entry) = baseline.refine(&mut bits, limits)?;
                    screen.put(tile, &self.quant.render(&coeffs), changes);
                    self.cache.insert(entry)?;
                }
                2 => {
                    let descriptor = &screen.descriptors[i];
                    if let Some(source) = descriptor.source
                        && descriptor.sequence == screen.descriptors[source.index].sequence
                    {
                        screen.copy(source.x, source.y, tile, changes);
                    }
                }
                _ => {
                    let slot = if bits.flag()? {
                        self.cache.last.wrapping_add(1)
                    } else {
                        bits.read(16)? as u16
                    };
                    if let Some(pixels) = self.cache.load(slot, &self.quant) {
                        screen.put(tile, pixels, changes);
                    }
                }
            }
        }
        bits.marker(b"mvs")
    }
}
