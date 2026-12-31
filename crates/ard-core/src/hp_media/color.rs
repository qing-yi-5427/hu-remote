// SPDX-License-Identifier: MPL-2.0
// Port of vendor/viewer/ard/hp/avc-color.js. See vendor/viewer/LICENSE.

//! Recover VUI color and low-delay metadata for the *active* SPS. Keep a
//! tracker per AVC decoder generation and retain the result alongside the DON
//! until that picture is displayed, even when decoder output is reordered.

use super::{VideoCodec, VideoPicture};

/// H.273 numeric values. Unknown individual tags use the legacy BT.709 fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoColor {
    pub full_range: bool,
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
}

/// Visible rectangle within a progressive eight-bit 4:2:0 coded surface.
/// Kept separate from the desktop dimensions in the control-plane answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvcGeometry {
    pub coded_width: u16,
    pub coded_height: u16,
    pub left: u16,
    pub top: u16,
    pub width: u16,
    pub height: u16,
}

impl AvcGeometry {
    fn from_mbs(width: u32, height: u32, crop: [u32; 4]) -> Option<Self> {
        let coded_width = u16::try_from(width.checked_add(1)?.checked_mul(16)?).ok()?;
        let coded_height = u16::try_from(height.checked_add(1)?.checked_mul(16)?).ok()?;
        let pixels = |n: u32| u16::try_from(n.checked_mul(2)?).ok();
        let [left, right, top, bottom] = crop.map(pixels);
        let width = coded_width.checked_sub(left?)?.checked_sub(right?)?;
        let height = coded_height.checked_sub(top?)?.checked_sub(bottom?)?;
        (width != 0 && height != 0).then_some(Self {
            coded_width,
            coded_height,
            left: left?,
            top: top?,
            width,
            height,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvcMetadata {
    pub geometry: Option<AvcGeometry>,
    pub color: Option<VideoColor>,
    pub can_release_first: bool,
}

pub struct AvcColor {
    sps: [Option<AvcMetadata>; 32],
    pps: [Option<u8>; 256],
}

impl Default for AvcColor {
    fn default() -> Self {
        Self {
            sps: [None; 32],
            pps: [None; 256],
        }
    }
}

impl VideoPicture {
    /// Matches the Android compositor selection on a self-contained keyframe.
    /// For subsequent slices without parameters keep an AvcColor per stream.
    pub fn display_p3(&self) -> bool {
        self.codec == VideoCodec::H264
            && AvcColor::default()
                .metadata_for_picture(&self.data)
                .and_then(|m| m.color)
                .is_some_and(|c| c.primaries == 12)
    }
}

#[derive(Default)]
struct Rbsp<'a> {
    bytes: &'a [u8],
    zeros: u8,
    byte: u8,
    left: u8,
}

impl<'a> Rbsp<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            ..Self::default()
        }
    }

    fn byte(&mut self) -> Option<u8> {
        let (&first, tail) = self.bytes.split_first()?;
        self.bytes = tail;
        let mut byte = first;
        if self.zeros == 2 && byte <= 3 {
            if byte != 3 {
                return None;
            }
            let (&escaped, rest) = self.bytes.split_first()?;
            if escaped > 3 {
                return None;
            }
            self.zeros = 0;
            self.bytes = rest;
            byte = escaped;
        }
        self.zeros = if byte == 0 { self.zeros + 1 } else { 0 };
        Some(byte)
    }

    fn bits(&mut self, count: u8) -> Option<u32> {
        let mut result = 0;
        for _ in 0..count {
            if self.left == 0 {
                self.byte = self.byte()?;
                self.left = 8;
            }
            self.left -= 1;
            result = (result << 1) | u32::from((self.byte >> self.left) & 1);
        }
        Some(result)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.bits(1)? != 0)
    }

    fn ue(&mut self, limit: u32) -> Option<u32> {
        let mut length = 0;
        while !self.flag()? {
            length += 1;
            if length > 31 {
                return None;
            }
        }
        let value = ((1u32 << length) - 1) + self.bits(length)?;
        (value <= limit).then_some(value)
    }

    fn signed(&mut self) -> Option<i32> {
        let code = self.ue(u32::MAX)?;
        Some(if code & 1 == 0 {
            -((code / 2) as i32)
        } else {
            code.div_ceil(2) as i32
        })
    }

    fn skip_scaling(&mut self, count: usize) -> Option<()> {
        let mut last = 8u8;
        for _ in 0..count {
            last = last.wrapping_add(self.signed()? as u8);
            if last == 0 {
                break;
            }
        }
        Some(())
    }

    fn skip_hrd(&mut self) -> Option<()> {
        let count = self.ue(31)? + 1;
        self.bits(8)?;
        for _ in 0..count {
            self.ue(u32::MAX)?;
            self.ue(u32::MAX)?;
            self.flag()?;
        }
        self.bits(20)?;
        Some(())
    }

    fn no_reorder(&mut self, max_refs: u32) -> Option<bool> {
        if self.flag()? {
            self.ue(5)?;
            self.ue(5)?;
        }
        if self.flag()? {
            self.bits(32)?;
            self.bits(32)?;
            self.flag()?;
        }
        let nal = self.flag()?;
        if nal {
            self.skip_hrd()?;
        }
        let vcl = self.flag()?;
        if vcl {
            self.skip_hrd()?;
        }
        if nal || vcl {
            self.flag()?;
        }
        self.flag()?;
        if !self.flag()? {
            return Some(false);
        }
        self.flag()?;
        for _ in 0..4 {
            self.ue(u32::MAX)?;
        }
        let reorder = self.ue(16)?;
        let buffering = self.ue(16)?;
        Some(reorder == 0 && buffering >= max_refs)
    }

    fn signal(&mut self) -> Option<Option<VideoColor>> {
        if !self.flag()? {
            return Some(None);
        }
        self.bits(3)?;
        let full_range = self.flag()?;
        if self.flag()? {
            let p = self.bits(8)? as u8;
            let t = self.bits(8)? as u8;
            let m = self.bits(8)? as u8;
            if (p, t, m) != (2, 2, 2) {
                return Some(Some(VideoColor {
                    full_range,
                    primaries: if matches!(p, 1 | 5 | 6 | 9 | 12) {
                        p
                    } else {
                        1
                    },
                    transfer: if matches!(t, 1 | 6 | 8 | 13 | 16 | 18) {
                        t
                    } else {
                        1
                    },
                    matrix: if matches!(m, 0 | 1 | 5 | 6 | 9) { m } else { 1 },
                }));
            }
        }
        Some(full_range.then_some(VideoColor {
            full_range,
            primaries: 1,
            transfer: 13,
            matrix: 6,
        }))
    }

    fn metadata(&mut self, profile: u32) -> Option<AvcMetadata> {
        let mut nv12 = true;
        if matches!(
            profile,
            44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244
        ) {
            let chroma = self.ue(3)?;
            if chroma == 3 {
                self.flag()?;
            }
            let luma_depth = self.ue(6)?;
            let chroma_depth = self.ue(6)?;
            nv12 = chroma == 1 && luma_depth == 0 && chroma_depth == 0;
            self.flag()?;
            if self.flag()? {
                for i in 0..if chroma == 3 { 12 } else { 8 } {
                    if self.flag()? {
                        self.skip_scaling(if i < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }
        self.ue(12)?;
        let order = self.ue(2)?;
        if order == 0 {
            self.ue(12)?;
        }
        if order == 1 {
            self.flag()?;
            self.signed()?;
            self.signed()?;
            let n = self.ue(255)?;
            for _ in 0..n {
                self.signed()?;
            }
        }
        let max_refs = self.ue(16)?;
        self.flag()?;
        let width = self.ue(u32::MAX)?;
        let height = self.ue(u32::MAX)?;
        let progressive = self.flag()?;
        if !progressive {
            self.flag()?;
        }
        self.flag()?;
        let mut crop = [0; 4];
        if self.flag()? {
            for value in &mut crop {
                *value = self.ue(u32::MAX)?;
            }
        }
        let geometry = if nv12 && progressive {
            AvcGeometry::from_mbs(width, height, crop)
        } else {
            None
        };
        let mut can_release_first = profile == 66;
        let mut color = None;
        if self.flag()? {
            if self.flag()? && self.bits(8)? == 255 {
                self.bits(32)?;
            }
            if self.flag()? {
                self.flag()?;
            }
            color = self.signal()?;
            // Unsupported trailing VUI does not invalidate a complete color tag.
            can_release_first |= self.no_reorder(max_refs).unwrap_or(false);
        }
        Some(AvcMetadata {
            geometry,
            color,
            can_release_first: can_release_first && order == 2,
        })
    }
}

fn start(bytes: &[u8], from: usize) -> Option<usize> {
    let index = bytes
        .get(from..)?
        .windows(4)
        .position(|p| p[..3] == [0, 0, 1])?;
    Some(from + index + 3)
}

impl AvcColor {
    /// Limit inspection to the 32 KiB prefix and 16 bytes of the first slice.
    /// An unreadable replacement invalidates only its own parameter ID.
    pub fn metadata_for_picture(&mut self, bytes: &[u8]) -> Option<AvcMetadata> {
        let bytes = &bytes[..bytes.len().min(32 * 1024)];
        let mut at = start(bytes, 0)?;
        loop {
            let kind = bytes[at] & 31;
            if matches!(kind, 1 | 2 | 5) {
                let mut r = Rbsp::new(&bytes[at + 1..bytes.len().min(at + 17)]);
                r.ue(u32::MAX)?;
                let slice = r.ue(9)? % 5;
                let sps = self.pps[r.ue(255)? as usize]?;
                let mut result = self.sps[usize::from(sps)]?;
                result.can_release_first &= slice != 1;
                return Some(result);
            }
            let next = start(bytes, at + 1);
            let end = next.map_or(bytes.len(), |n| n - 3);
            let mut r = Rbsp::new(&bytes[at + 1..end]);
            if kind == 7 {
                if let (Some(profile), Some(_), Some(id)) = (r.bits(8), r.bits(16), r.ue(31)) {
                    self.sps[id as usize] = r.metadata(profile);
                }
            } else if kind == 8
                && let Some(id) = r.ue(255)
            {
                self.pps[id as usize] = r.ue(31).map(|n| n as u8);
            }
            at = next?;
        }
    }
}
