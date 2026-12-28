use std::io::{self, Read};
use std::time::Instant;

use flate2::{Decompress, FlushDecompress, Status};

use crate::FrameDecodeStats;
use crate::legacy_pixels::{LegacyPixels, Update};
use crate::wire::{ReadWire, invalid};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub(crate) fn read(reader: &mut impl Read) -> io::Result<Self> {
        Ok(Self {
            x: reader.u16()?,
            y: reader.u16()?,
            width: reader.u16()?,
            height: reader.u16()?,
        })
    }

    pub(crate) fn area(self) -> usize {
        self.width as usize * self.height as usize
    }

    fn right(self) -> usize {
        self.x as usize + self.width as usize
    }

    fn bottom(self) -> usize {
        self.y as usize + self.height as usize
    }

    fn intersect_or_touch(self, other: Self) -> bool {
        (self.x as usize) <= other.right()
            && (other.x as usize) <= self.right()
            && (self.y as usize) <= other.bottom()
            && (other.y as usize) <= self.bottom()
    }

    fn bbox(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            width: (self.right().max(other.right()) - x as usize) as u16,
            height: (self.bottom().max(other.bottom()) - y as usize) as u16,
        }
    }
}

pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
    pub damage: Vec<Rect>,
    pub(crate) generation: u64,
}

#[derive(Clone)]
pub struct Cursor {
    pub hotspot_x: u16,
    pub hotspot_y: u16,
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
}

impl Cursor {
    pub(crate) fn hidden() -> Self {
        Self {
            hotspot_x: 0,
            hotspot_y: 0,
            width: 0,
            height: 0,
            bgra: Vec::new(),
        }
    }
}

pub(crate) fn add_damage(damage: &mut Vec<Rect>, mut rect: Rect) {
    // Limit overdraw for L-shaped changes and keep scattered text updates sparse.
    let area = |r: Rect| u64::from(r.width) * u64::from(r.height);
    damage.retain(|other| {
        if rect.intersect_or_touch(*other) {
            let combined = rect.bbox(*other);
            if area(combined) <= (area(rect) + area(*other)) * 5 / 4 + 128 {
                rect = combined;
                return false;
            }
        }
        true
    });
    // Bound work for fragmented updates. Merge into the least expensive region.
    if damage.len() >= 96 {
        let best = damage
            .iter()
            .enumerate()
            .min_by_key(|(_, r)| area(rect.bbox(**r)) - area(**r))
            .unwrap()
            .0;
        rect = rect.bbox(damage.swap_remove(best));
    }
    damage.push(rect);
}

impl Update {
    fn regions<'a>(&'a self, rect: &'a Rect) -> &'a [Rect] {
        match self {
            Update::Full => std::slice::from_ref(rect),
            Update::Partial(runs) => runs,
            Update::None => &[],
        }
    }

    pub(crate) fn add_damage(self, damage: &mut Vec<Rect>, rect: Rect) {
        let regions = self.regions(&rect);
        // Rendering damage can include clean pixels. Keep exact coverage
        // separate so a fragmented update cannot reveal missing pixels.
        if regions.len() > 96 {
            add_damage(damage, regions.iter().copied().reduce(Rect::bbox).unwrap());
        } else {
            for &run in regions {
                add_damage(damage, run);
            }
        }
    }
}

pub(crate) struct Pixels {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) data: Vec<u8>,
    coverage: Option<Coverage>,
}

// Only an initializing raster needs this bitmap. Damage bounds are not
// sufficient: merging two adjacent rectangles can include undrawn pixels.
struct Coverage {
    known: Vec<u64>,
    missing: usize,
    invalid_copy: bool,
    copy_refresh_requested: bool,
}

impl Coverage {
    fn mark(&mut self, mut start: usize, end: usize) {
        while start < end {
            let offset = start % 64;
            let count = (end - start).min(64 - offset);
            let mask = (u64::MAX >> (64 - count)) << offset;
            let word = &mut self.known[start / 64];
            self.missing -= (mask & !*word).count_ones() as usize;
            *word |= mask;
            start += count;
        }
    }

    fn copy_row(&mut self, start: usize, dest: usize, width: usize) {
        for x in 0..width {
            let x = if start < dest { width - 1 - x } else { x };
            let source = start + x;
            let target = dest + x;
            let known = self.known[source / 64] & (1 << (source % 64)) != 0;
            let word = &mut self.known[target / 64];
            let mask = 1 << (target % 64);
            let was_known = *word & mask != 0;
            if known {
                self.missing -= usize::from(!was_known);
                *word |= mask;
            } else {
                self.invalid_copy = true;
                self.missing += usize::from(was_known);
                *word &= !mask;
            }
        }
    }
}

impl Pixels {
    pub(crate) fn new(width: u16, height: u16) -> io::Result<Self> {
        let mut pixels = Self {
            width: 0,
            height: 0,
            data: Vec::new(),
            coverage: None,
        };
        if width != 0 || height != 0 {
            pixels.resize(width, height)?;
        }
        Ok(pixels)
    }

    pub(crate) fn resize(&mut self, width: u16, height: u16) -> io::Result<bool> {
        let count = width as usize * height as usize;
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 || count > 36_000_000 {
            return Err(invalid("远端屏幕尺寸不受支持。"));
        }
        if self.width == width && self.height == height {
            return Ok(false);
        }
        self.width = width;
        self.height = height;
        if count * 4 < self.data.len() {
            self.data = vec![0; count * 4];
        } else {
            self.data.clear();
            self.data.resize(count * 4, 0);
        }
        self.begin_raster(count);
        Ok(true)
    }

    /// Pixel coverage belongs to one display epoch. Rectangles in the
    /// outer update carrying the tunnel acknowledgement cannot count
    /// towards the first encrypted picture, including CopyRect sources.
    pub(crate) fn discard_setup_raster(&mut self) -> bool {
        let count = self.full().area();
        if count == 0
            || self
                .coverage
                .as_ref()
                .is_some_and(|c| c.missing == count && !c.invalid_copy)
        {
            return false;
        }
        self.data.fill(0);
        self.begin_raster(count);
        true
    }

    fn begin_raster(&mut self, count: usize) {
        self.data[3..]
            .iter_mut()
            .step_by(4)
            .for_each(|alpha| *alpha = 255);
        self.coverage = Some(Coverage {
            known: vec![0; count.div_ceil(64)],
            missing: count,
            invalid_copy: false,
            copy_refresh_requested: false,
        });
    }

    pub(crate) fn complete(&self) -> bool {
        self.width != 0 && self.coverage.is_none()
    }

    pub(crate) fn request_copy_refresh(&mut self) -> bool {
        if let Some(coverage) = &mut self.coverage
            && coverage.invalid_copy
            && !coverage.copy_refresh_requested
        {
            coverage.copy_refresh_requested = true;
            return true;
        }
        false
    }

    pub(crate) fn full(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }

    fn check(&self, rect: Rect) -> io::Result<()> {
        if rect.width == 0
            || rect.height == 0
            || rect.right() > self.width as usize
            || rect.bottom() > self.height as usize
        {
            return Err(invalid("收到超出屏幕边界的图像。"));
        }
        Ok(())
    }

    fn at(&self, x: u16, y: u16) -> usize {
        (y as usize * self.width as usize + x as usize) * 4
    }

    pub(crate) fn copy_damage_to(&self, output: &mut [u8], rect: Rect) {
        let row_bytes = rect.width as usize * 4;
        for offset in 0..rect.height {
            let start = self.at(rect.x, rect.y + offset);
            output[start..start + row_bytes].copy_from_slice(&self.data[start..start + row_bytes]);
        }
    }

    pub(crate) fn decode(
        &mut self,
        reader: &mut impl Read,
        rect: Rect,
        encoding: i32,
        codecs: &mut Codecs,
    ) -> io::Result<Update> {
        if matches!(encoding, 1000 | 1001) && (rect.width == 0 || rect.height == 0) {
            return Ok(Update::None);
        }
        // 1011 type 2 has no raster. Only a 129-byte quantization packet
        // can use an empty or otherwise out-of-bounds rectangle.
        let area = match self.check(rect) {
            Ok(()) => rect.area(),
            Err(_) if encoding == 1011 => 0,
            Err(error) => return Err(error),
        };
        let mut update = Update::Full;
        match encoding {
            0 => self.raw(reader, rect)?,
            1 => self.copy(reader, rect)?,
            2 => self.rre(reader, rect)?,
            5 => self.hextile(reader, rect)?,
            6 | 16 | 1000..=1002 | 1011 => {
                let length = reader.u32()? as usize;
                let limit = if area == 0 {
                    129
                } else {
                    (1024 * 1024 + 8 * area).min(160 * 1024 * 1024)
                };
                if length == 0 || length > limit {
                    return Err(invalid("压缩图像大小不受支持。"));
                }
                read_payload(reader, &mut codecs.compressed, length)?;
                let started = Instant::now();
                if matches!(encoding, 1000 | 1001 | 1011) {
                    update = codecs
                        .legacy
                        .decode(encoding, &codecs.compressed, rect, self)?;
                } else {
                    let tiles =
                        (rect.width as usize).div_ceil(64) * (rect.height as usize).div_ceil(64);
                    let (inflater, maximum) = match encoding {
                        6 => (&mut codecs.zlib, area * 4),
                        1002 => (&mut codecs.reduced_color, area * 2),
                        _ => (&mut codecs.zrle, area * 4 + tiles * 382),
                    };
                    inflater.expand(&codecs.compressed, maximum)?;
                    let mut plain = inflater.output();
                    match encoding {
                        6 => self.raw(&mut plain, rect)?,
                        1002 => self.rgb555(&mut plain, rect)?,
                        _ => self.zrle(&mut plain, rect)?,
                    }
                    if !plain.is_empty() {
                        return Err(invalid("解压后的图像包含多余数据。"));
                    }
                }
                codecs.stats.compressed_bytes += length as u64;
                codecs.stats.decode_micros += started.elapsed().as_micros() as u64;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Mac 发送了未协商的图像格式（{encoding}）。"),
                ));
            }
        }
        let count = match encoding {
            0 => &mut codecs.stats.raw_rectangles,
            6 => &mut codecs.stats.zlib_rectangles,
            16 => &mut codecs.stats.zrle_rectangles,
            1002 => &mut codecs.stats.reduced_color_rectangles,
            _ => &mut codecs.stats.other_rectangles,
        };
        *count += 1;
        let regions = update.regions(&rect);
        codecs.stats.pixels += regions.iter().map(|r| r.area() as u64).sum::<u64>();
        if let Some(coverage) = &mut self.coverage {
            if encoding != 1 {
                let width = usize::from(self.width);
                for &region in regions {
                    for row in usize::from(region.y)..region.bottom() {
                        let start = row * width + usize::from(region.x);
                        coverage.mark(start, start + usize::from(region.width));
                    }
                }
                // A full MVS update can contain an unknown cache or match
                // source. Request one replacement while coverage has holes.
                if encoding == 1011
                    && codecs.compressed.first() == Some(&0)
                    && !matches!(update, Update::Full)
                {
                    coverage.invalid_copy = true;
                }
            }
            if coverage.missing == 0 {
                self.coverage = None;
            }
        }
        Ok(update)
    }

    fn raw(&mut self, reader: &mut impl Read, rect: Rect) -> io::Result<()> {
        let row_bytes = rect.width as usize * 4;
        if rect.width == self.width {
            let start = self.at(0, rect.y);
            return read_bgrx(reader, &mut self.data[start..start + rect.area() * 4]);
        }
        for dy in 0..rect.height {
            let start = self.at(rect.x, rect.y + dy);
            read_bgrx(reader, &mut self.data[start..start + row_bytes])?;
        }
        Ok(())
    }

    fn rgb555(&mut self, source: &mut &[u8], rect: Rect) -> io::Result<()> {
        let count = rect.area() * 2;
        let bytes = source
            .get(..count)
            .ok_or_else(|| invalid("彩色图块的像素数据不完整。"))?;
        *source = &source[count..];
        let input_stride = rect.width as usize * 2;
        for (dy, row) in bytes.chunks_exact(input_stride).enumerate() {
            let start = self.at(rect.x, rect.y + dy as u16);
            let out = &mut self.data[start..start + input_stride * 2];
            for (&[high, low], pixel) in row
                .as_chunks::<2>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<4>().0)
            {
                let word = u16::from_be_bytes([high, low]);
                let expand = |part| ((part << 3) | (part >> 2)) as u8;
                *pixel = [
                    expand(word & 31),
                    expand((word >> 5) & 31),
                    expand((word >> 10) & 31),
                    255,
                ];
            }
        }
        Ok(())
    }

    fn copy(&mut self, reader: &mut impl Read, rect: Rect) -> io::Result<()> {
        let src = Rect {
            x: reader.u16()?,
            y: reader.u16()?,
            ..rect
        };
        self.check(src)?;
        let bottom_up = src.y < rect.y;
        for i in 0..rect.height {
            let row = if bottom_up { rect.height - 1 - i } else { i };
            let start = self.at(src.x, src.y + row);
            let dest = self.at(rect.x, rect.y + row);
            self.data
                .copy_within(start..start + rect.width as usize * 4, dest);
            if let Some(coverage) = &mut self.coverage {
                coverage.copy_row(start / 4, dest / 4, usize::from(rect.width));
            }
        }
        Ok(())
    }

    fn fill(&mut self, rect: Rect, color: [u8; 4]) {
        let row_bytes = rect.width as usize * 4;
        for dy in 0..rect.height {
            let start = self.at(rect.x, rect.y + dy);
            for pixel in self.data[start..start + row_bytes].as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&color);
            }
        }
    }

    fn rre(&mut self, reader: &mut impl Read, rect: Rect) -> io::Result<()> {
        let count = reader.u32()? as usize;
        if count > rect.area() {
            return Err(invalid("RRE 图块包含过多子区域。"));
        }
        self.fill(rect, full_color(reader)?);
        for _ in 0..count {
            let color = full_color(reader)?;
            let mut sub = Rect::read(reader)?;
            if sub.width == 0
                || sub.height == 0
                || sub.right() > rect.width as usize
                || sub.bottom() > rect.height as usize
            {
                return Err(invalid("RRE 子区域超出边界。"));
            }
            sub.x += rect.x;
            sub.y += rect.y;
            self.fill(sub, color);
        }
        Ok(())
    }

    fn hextile(&mut self, reader: &mut impl Read, rect: Rect) -> io::Result<()> {
        let mut bg = [0, 0, 0, 255];
        let mut fg = bg;
        for dy in (0..rect.height).step_by(16) {
            for dx in (0..rect.width).step_by(16) {
                let tile = Rect {
                    x: rect.x + dx,
                    y: rect.y + dy,
                    width: (rect.width - dx).min(16),
                    height: (rect.height - dy).min(16),
                };
                let flags = reader.u8()?;
                if flags & !31 != 0 {
                    return Err(invalid("无效的 Hextile 图块。"));
                }
                if flags & 1 != 0 {
                    self.raw(reader, tile)?;
                    continue;
                }
                if flags & 2 != 0 {
                    bg = full_color(reader)?;
                }
                if flags & 4 != 0 {
                    fg = full_color(reader)?;
                }
                self.fill(tile, bg);
                if flags & 8 == 0 {
                    continue;
                }
                for _ in 0..reader.u8()? {
                    let color = if flags & 16 == 0 {
                        fg
                    } else {
                        full_color(reader)?
                    };
                    let pos = reader.u8()? as u16;
                    let extent = reader.u8()? as u16;
                    let (x, y) = (pos >> 4, pos & 15);
                    let (width, height) = ((extent >> 4) + 1, (extent & 15) + 1);
                    if x + width > tile.width || y + height > tile.height {
                        return Err(invalid("Hextile 子区域超出边界。"));
                    }
                    self.fill(
                        Rect {
                            x: tile.x + x,
                            y: tile.y + y,
                            width,
                            height,
                        },
                        color,
                    );
                }
            }
        }
        Ok(())
    }

    fn zrle(&mut self, reader: &mut &[u8], rect: Rect) -> io::Result<()> {
        let mut palette = [[0; 4]; 127];
        let mut tile = [0; 64 * 64 * 4];
        for dy in (0..rect.height).step_by(64) {
            for dx in (0..rect.width).step_by(64) {
                let bounds = Rect {
                    x: rect.x + dx,
                    y: rect.y + dy,
                    width: (rect.width - dx).min(64),
                    height: (rect.height - dy).min(64),
                };
                let count = bounds.area();
                let mode = reader.u8()?;
                if mode == 0 {
                    let (input, rest) = reader
                        .split_at_checked(count * 3)
                        .ok_or_else(|| invalid("ZRLE 原始图块的像素数据不完整。"))?;
                    *reader = rest;
                    let stride = bounds.width as usize * 3;
                    for (dy, row) in input.chunks_exact(stride).enumerate() {
                        let start = self.at(bounds.x, bounds.y + dy as u16);
                        let output = &mut self.data[start..start + bounds.width as usize * 4];
                        expand_bgr(row, output);
                    }
                    continue;
                } else {
                    let colors = (mode & 127) as usize;
                    let rle = mode & 128 != 0;
                    if (rle && colors == 1) || (!rle && colors > 16) {
                        return Err(invalid("无效的 ZRLE 调色板。"));
                    }
                    for color in &mut palette[..colors] {
                        *color = compact_color(reader)?;
                    }
                    if mode == 1 {
                        self.fill(bounds, palette[0]);
                        continue;
                    }
                    if rle {
                        let mut pos = 0;
                        while pos < count {
                            let (color, repeated) = if colors == 0 {
                                (compact_color(reader)?, true)
                            } else {
                                let index = reader.u8()?;
                                (
                                    palette_color(&palette[..colors], index & 127)?,
                                    index & 128 != 0,
                                )
                            };
                            let end = pos
                                + if repeated {
                                    run(reader, count - pos)?
                                } else {
                                    1
                                };
                            for pixel in tile[pos * 4..end * 4].as_chunks_mut::<4>().0 {
                                pixel.copy_from_slice(&color);
                            }
                            pos = end;
                        }
                    } else {
                        let bits = match colors {
                            2 => 1,
                            3..=4 => 2,
                            _ => 4,
                        };
                        let mask = (1 << bits) - 1;
                        for row in tile[..count * 4].chunks_exact_mut(bounds.width as usize * 4) {
                            for group in row.chunks_mut(32 / bits) {
                                let packed = reader.u8()?;
                                for (index, pixel) in
                                    group.as_chunks_mut::<4>().0.iter_mut().enumerate()
                                {
                                    let id = (packed >> (8 - bits * (index + 1))) & mask;
                                    pixel.copy_from_slice(&palette_color(&palette[..colors], id)?);
                                }
                            }
                        }
                    }
                }
                for (dy, row) in tile[..count * 4]
                    .chunks_exact(bounds.width as usize * 4)
                    .enumerate()
                {
                    let start = self.at(bounds.x, bounds.y + dy as u16);
                    self.data[start..start + row.len()].copy_from_slice(row);
                }
            }
        }
        Ok(())
    }
}

fn read_bgrx(reader: &mut impl Read, output: &mut [u8]) -> io::Result<()> {
    reader.read_exact(output)?;
    output[3..]
        .iter_mut()
        .step_by(4)
        .for_each(|alpha| *alpha = 255);
    Ok(())
}

fn expand_bgr(input: &[u8], output: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // `expand_bgr_ssse3` checks the length of each unaligned vector load.
        unsafe { expand_bgr_ssse3(input, output) };
        return;
    }
    expand_bgr_scalar(input, output);
}

fn expand_bgr_scalar(input: &[u8], output: &mut [u8]) {
    for (&[b, g, r], pixel) in input
        .as_chunks::<3>()
        .0
        .iter()
        .zip(output.as_chunks_mut::<4>().0)
    {
        *pixel = [b, g, r, 255];
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn expand_bgr_ssse3(input: &[u8], output: &mut [u8]) {
    use std::arch::x86_64::{
        _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8, _mm_shuffle_epi8,
        _mm_storeu_si128,
    };

    let order = _mm_setr_epi8(0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1);
    let alpha = _mm_set1_epi32(i32::from_le_bytes([0, 0, 0, 255]));
    let groups = (input.len().saturating_sub(4) / 12).min(output.len() / 16);
    for i in 0..groups {
        // The source has four extra bytes for the wide load. The destination is exactly 16 bytes.
        unsafe {
            let rgb = _mm_loadu_si128(input.as_ptr().add(i * 12).cast());
            let rgba = _mm_or_si128(_mm_shuffle_epi8(rgb, order), alpha);
            _mm_storeu_si128(output.as_mut_ptr().add(i * 16).cast(), rgba);
        }
    }
    expand_bgr_scalar(&input[groups * 12..], &mut output[groups * 16..]);
}

fn full_color(reader: &mut impl Read) -> io::Result<[u8; 4]> {
    let mut color = reader.array::<4>()?;
    color[3] = 255;
    Ok(color)
}

fn compact_color(reader: &mut impl Read) -> io::Result<[u8; 4]> {
    let [b, g, r] = reader.array::<3>()?;
    Ok([b, g, r, 255])
}

fn palette_color(palette: &[[u8; 4]], index: u8) -> io::Result<[u8; 4]> {
    palette
        .get(index as usize)
        .copied()
        .ok_or_else(|| invalid("ZRLE 颜色索引无效。"))
}

fn run(reader: &mut impl Read, max: usize) -> io::Result<usize> {
    let mut count = 1;
    loop {
        let delta = reader.u8()? as usize;
        count += delta;
        if count > max {
            return Err(invalid("ZRLE 游程超出边界。"));
        }
        if delta < 255 {
            return Ok(count);
        }
    }
}

fn read_payload(reader: &mut impl Read, buffer: &mut Vec<u8>, length: usize) -> io::Result<()> {
    if length <= buffer.capacity() {
        buffer.resize(length, 0);
        return reader.read_exact(buffer);
    }
    let mut chunk = [0; 64 * 1024];
    buffer.clear();
    while buffer.len() < length {
        let count = chunk.len().min(length - buffer.len());
        reader.read_exact(&mut chunk[..count])?;
        let required = buffer.len() + count;
        if required > buffer.capacity() {
            let capacity = buffer
                .capacity()
                .saturating_mul(2)
                .max(required)
                .min(length);
            buffer
                .try_reserve_exact(capacity - buffer.len())
                .map_err(io::Error::other)?;
        }
        buffer.extend_from_slice(&chunk[..count]);
    }
    Ok(())
}

pub(crate) struct Codecs {
    compressed: Vec<u8>,
    zrle: Inflate,
    zlib: Inflate,
    reduced_color: Inflate,
    legacy: LegacyPixels,
    pub(crate) stats: FrameDecodeStats,
}

impl Codecs {
    pub(crate) fn new() -> Self {
        Self {
            compressed: Vec::new(),
            zrle: Inflate::new(),
            zlib: Inflate::new(),
            reduced_color: Inflate::new(),
            legacy: LegacyPixels::default(),
            stats: FrameDecodeStats::default(),
        }
    }

    pub(crate) fn resized(&mut self) {
        self.legacy.resized();
    }

    pub(crate) fn release_peak(&mut self) {
        self.compressed = Vec::new();
        self.legacy.release_peak();
        for inflater in [&mut self.zlib, &mut self.zrle, &mut self.reduced_color] {
            inflater.release_peak();
        }
    }
}

pub(crate) struct Inflate {
    decoder: Decompress,
    output: Vec<u8>,
    written: usize,
}

impl Inflate {
    pub(crate) fn release_peak(&mut self) {
        self.output = Vec::new();
        self.written = 0;
    }

    pub(crate) fn new() -> Self {
        Self {
            decoder: Decompress::new(true),
            output: Vec::new(),
            written: 0,
        }
    }

    pub(crate) fn output(&self) -> &[u8] {
        &self.output[..self.written]
    }

    pub(crate) fn into_output(mut self) -> Vec<u8> {
        self.output.truncate(self.written);
        self.output
    }

    pub(crate) fn expand(&mut self, compressed: &[u8], max: usize) -> io::Result<()> {
        self.written = 0;
        let ceiling = max + 1;
        let mut offset = 0;
        let mut available = self.output.len().max(64 * 1024).min(ceiling);
        loop {
            if self.output.len() < available {
                self.output
                    .try_reserve(available - self.output.len())
                    .map_err(io::Error::other)?;
                self.output.resize(available, 0);
            }
            let input_before = self.decoder.total_in();
            let output_before = self.decoder.total_out();
            let status = self
                .decoder
                .decompress(
                    &compressed[offset..],
                    &mut self.output[self.written..available],
                    FlushDecompress::Sync,
                )
                .map_err(|_| invalid("无法解压 Mac 发送的数据。"))?;
            let consumed = (self.decoder.total_in() - input_before) as usize;
            let produced = (self.decoder.total_out() - output_before) as usize;
            offset += consumed;
            self.written += produced;
            if self.written > max {
                return Err(invalid("Mac 发送的数据解压后超出允许的大小。"));
            }
            if status == Status::StreamEnd {
                self.decoder.reset(true);
                if offset != compressed.len() {
                    return Err(invalid("压缩数据包含多余字节。"));
                }
                return Ok(());
            }
            if offset == compressed.len() && self.written < available {
                return Ok(());
            }
            if consumed == 0 && produced == 0 {
                return Err(invalid("Mac 发送了不完整的压缩数据。"));
            }
            if self.written == available {
                available = (available * 2).min(ceiling);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(payload: &[u8]) -> Vec<u8> {
        let mut bytes = (payload.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn mvs_coverage_excludes_missing_tiles_and_quantization() {
        let mut p = Pixels::new(16, 8).unwrap();
        let mut codecs = Codecs::new();
        let mut damage = Vec::new();
        let all = p.full();
        let left = Rect { width: 8, ..all };
        let right = Rect { x: 8, ..left };
        let empty = Rect {
            width: 0,
            height: 0,
            ..all
        };
        let mut quant = [8; 129];
        quant[0] = 2;
        p.decode(&mut packet(&quant).as_slice(), empty, 1011, &mut codecs)
            .unwrap()
            .add_damage(&mut damage, empty);
        assert!(damage.is_empty());
        assert_eq!(codecs.stats.pixels, 0);
        assert!(!p.complete());

        // White on the left, a never-populated cache slot on the right.
        let data = [0, 15, 25, 0, 0, 9, 6, 54, 128, 0, 1, 109];
        p.decode(&mut packet(&data).as_slice(), all, 1011, &mut codecs)
            .unwrap()
            .add_damage(&mut damage, all);
        assert_eq!(damage, [left]);
        assert_eq!(codecs.stats.pixels, 64);
        assert!(!p.complete());
        assert!(p.request_copy_refresh());
        assert!(!p.request_copy_refresh());
        let single = [0, 15, 25, 0, 0, 8, 3, 104, 109];
        p.decode(&mut packet(&single).as_slice(), right, 1011, &mut codecs)
            .unwrap()
            .add_damage(&mut damage, right);
        assert_eq!(damage, [all]);
        assert_eq!(codecs.stats.pixels, 128);
        assert!(p.complete());
        assert!(p.data.iter().all(|&b| b == 255));
    }

    #[test]
    fn legacy_wire_limits_and_empty_rectangles_preserve_the_next_message() {
        let mut p = Pixels::new(3, 1).unwrap();
        let mut codecs = Codecs::new();
        let empty = Rect {
            height: 0,
            ..p.full()
        };
        for encoding in [1000, 1001] {
            let mut reader = &[0x42][..];
            assert_eq!(
                p.decode(&mut reader, empty, encoding, &mut codecs).unwrap(),
                Update::None
            );
            assert_eq!(reader, &[0x42]);
            let raw: &[u8] = if encoding == 1000 {
                &[0x80]
            } else {
                &[0xf0, 0x10]
            };
            let compressed = miniz_oxide::deflate::compress_to_vec_zlib(raw, 6);
            let mut bytes = packet(&compressed);
            bytes.push(0x53);
            let mut reader = bytes.as_slice();
            assert_eq!(
                p.decode(&mut reader, p.full(), encoding, &mut codecs)
                    .unwrap(),
                Update::Full
            );
            assert_eq!(reader, &[0x53]);
            assert!(p.complete());
        }
        codecs.release_peak();
        for encoding in [1000, 1001, 1011] {
            let bytes = [255, 255, 255, 255, 0x64];
            let mut reader = bytes.as_slice();
            assert!(
                p.decode(&mut reader, p.full(), encoding, &mut codecs)
                    .is_err()
            );
            assert_eq!(reader, &[0x64]);
            assert_eq!(codecs.compressed.capacity(), 0);
        }
        assert!(
            p.decode(&mut packet(&[0; 129]).as_slice(), empty, 1011, &mut codecs)
                .is_err()
        );
    }

    #[test]
    fn compressed_storage_grows_only_after_complete_chunks() {
        let mut buffer = Vec::new();
        let announced = 160 * 1024 * 1024;
        assert!(read_payload(&mut &[][..], &mut buffer, announced).is_err());
        assert_eq!(buffer.capacity(), 0);
        let received = vec![42; 70 * 1024];
        assert!(read_payload(&mut &received[..], &mut buffer, announced).is_err());
        assert_eq!(buffer, received[..64 * 1024]);
        assert_eq!(buffer.capacity(), 64 * 1024);
        read_payload(&mut &received[..], &mut buffer, received.len()).unwrap();
        assert_eq!(buffer, received);
        assert_eq!(buffer.capacity(), received.len());
    }

    #[test]
    fn releasing_codec_storage_preserves_the_zlib_stream() {
        use flate2::{Compress, Compression, FlushCompress};

        let pixels = (0..4096u32).flat_map(u32::to_be_bytes).collect::<Vec<_>>();
        let mut encoder = Compress::new(Compression::default(), true);
        let mut first = Vec::with_capacity(32768);
        encoder
            .compress_vec(&pixels, &mut first, FlushCompress::Sync)
            .unwrap();
        let mut second = Vec::with_capacity(32768);
        encoder
            .compress_vec(&pixels, &mut second, FlushCompress::Sync)
            .unwrap();
        assert!(second.len() < first.len() / 4);

        let mut codecs = Codecs::new();
        codecs.compressed = first;
        codecs
            .zlib
            .expand(&codecs.compressed, pixels.len())
            .unwrap();
        assert_eq!(codecs.zlib.output(), pixels);
        codecs.release_peak();
        assert_eq!(codecs.compressed.capacity(), 0);
        assert_eq!(codecs.zlib.output.capacity(), 0);
        codecs.zlib.expand(&second, pixels.len()).unwrap();
        assert_eq!(codecs.zlib.output(), pixels);
    }

    #[test]
    fn bgr_expansion_preserves_every_pixel_including_odd_tail_widths() {
        for width in 0..=64 {
            let input = (0..width * 3)
                .map(|index| (index * 17) as u8)
                .collect::<Vec<_>>();
            let mut actual = vec![0; width * 4];
            let mut expected = actual.clone();
            expand_bgr(&input, &mut actual);
            expand_bgr_scalar(&input, &mut expected);
            assert_eq!(actual, expected, "width {width}");
        }
    }
}

#[cfg(test)]
#[test]
fn scattered_cells_stay_sparse_and_bounded() {
    let mut regions = Vec::new();
    for i in 0..200 {
        add_damage(
            &mut regions,
            Rect {
                x: i % 20 * 160,
                y: i / 20 * 160,
                width: 32,
                height: 32,
            },
        );
        if i == 32 {
            assert_eq!(regions.len(), 33);
        }
        assert!(regions.len() <= 96);
    }
    for i in 0..200 {
        assert!(regions.iter().any(|r| r.x <= i % 20 * 160
            && r.y <= i / 20 * 160
            && r.right() >= (i % 20 * 160 + 32) as usize
            && r.bottom() >= (i / 20 * 160 + 32) as usize));
    }
}
