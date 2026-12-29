// SPDX-License-Identifier: MPL-2.0
// Apple AVC packet handling adapted from the MPL-2.0 Mirra 0.21
// HpVideoAssembler.kt via vendor/viewer/ard/hp/h264.js.
// https://mirra.qust.me/licenses/HpVideoAssembler.kt
// HEVC and slice classification ported from vendor/viewer/ard/hp/rtp-video.js.
// See vendor/viewer/LICENSE.

//! Validate ARD payloads before buffering them. Unpack NAL units only when
//! the complete picture is available in RTP sequence order.

use super::{VideoCodec, video::MAX_BYTES};

#[derive(Debug, Clone, Copy)]
pub(super) enum Part {
    AvcUnit,
    HevcUnit,
    AvcParameters,
    Aggregate(usize),
    /// Payload offset and the AVC or HEVC FU header (S, E, type).
    Fragment(usize, u8),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Packet {
    pub don: Option<u16>,
    pub part: Part,
}

fn parameter_packet(p: &[u8]) -> bool {
    p.first().is_some_and(|b| b & 0x9f == 0x92)
}

fn read_unit<'a>(p: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (size, data) = p.split_first_chunk::<2>()?;
    let (unit, rest) = data.split_at_checked(usize::from(u16::from_be_bytes(*size)))?;
    *p = rest;
    (!unit.is_empty()).then_some(unit)
}

fn parameters(mut p: &[u8], mut push: impl FnMut(&[u8]) -> Option<()>) -> Option<()> {
    let tag = p.windows(4).position(|w| w == b"avcC")?;
    p = p.get(tag + 4..)?;
    if *p.first()? != 1 {
        return None;
    }
    p = p.get(5..)?;
    let mut count = 0u16;
    for (kind, mask) in [(7, 31), (8, 255)] {
        let (&n, rest) = p.split_first()?;
        p = rest;
        for _ in 0..n & mask {
            let unit = read_unit(&mut p)?;
            if unit[0] & 31 != kind {
                return None;
            }
            push(unit)?;
            count += 1;
        }
    }
    (count > 0).then_some(())
}

fn aggregate(mut p: &[u8], avc: bool, mut push: impl FnMut(&[u8]) -> Option<()>) -> Option<()> {
    if p.is_empty() {
        return None;
    }
    while !p.is_empty() {
        let unit = read_unit(&mut p)?;
        if avc && parameter_packet(unit) {
            // An avcC envelope can contain start-code-shaped private metadata.
            // Unpack only its own bounded SPS/PPS fields.
            parameters(unit, &mut push)?;
        } else if avc || unit.len() >= 2 {
            push(unit)?;
        } else {
            return None;
        }
    }
    Some(())
}

fn word(p: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*p.get(offset..)?.first_chunk::<2>()?))
}

pub(super) fn parse(p: &[u8], codec: VideoCodec) -> Option<Packet> {
    let (part, don) = if codec == VideoCodec::H264 {
        if parameter_packet(p) {
            parameters(p, |_| Some(()))?;
            (Part::AvcParameters, None)
        } else {
            if p.len() < 2 || p[0] & 0x80 != 0 {
                return None;
            }
            match p[0] & 31 {
                1..=23 => (Part::AvcUnit, None),
                24 => (Part::Aggregate(1), None),
                25 => (Part::Aggregate(3), Some(word(p, 1)?)),
                28 if p.len() >= 3 => (Part::Fragment(2, p[1]), None),
                29 if p.len() >= 5 => (Part::Fragment(4, p[1]), Some(word(p, 2)?)),
                _ => return None,
            }
        }
    } else {
        match (*p.first()? >> 1) & 63 {
            0..=47 => (Part::HevcUnit, Some(word(p, 2)?)),
            48 => (Part::Aggregate(4), Some(word(p, 2)?)),
            49 if p.len() >= 5 => (Part::Fragment(5, p[2]), Some(word(p, 3)?)),
            _ => return None,
        }
    };
    if let Part::Aggregate(offset) = part {
        aggregate(p.get(offset..)?, codec == VideoCodec::H264, |_| Some(()))?;
    }
    Some(Packet { don, part })
}

/// One owned Annex B access unit, with no platform bridge header.
pub(super) struct AccessUnit {
    pub data: Vec<u8>,
    pub key: bool,
    pub random_access: bool,
}

struct Builder {
    data: Vec<u8>,
    avc: bool,
    open: Option<(u8, usize)>,
    sps: bool,
    pps: bool,
    vcl: Option<u8>,
    homogeneous: bool,
    intra: bool,
}

impl Builder {
    fn append(&mut self, chunk: &[u8]) -> Option<()> {
        if self.data.len().checked_add(chunk.len())? > MAX_BYTES {
            return None;
        }
        self.data.extend_from_slice(chunk);
        Some(())
    }

    fn start(&mut self, header: &[u8]) -> Option<usize> {
        if self.open.is_some() {
            return None;
        }
        self.append(&[0, 0, 0, 1])?;
        let start = self.data.len();
        self.append(header)?;
        Some(start)
    }

    fn finish(&mut self, offset: usize) {
        let unit = &self.data[offset..];
        let kind = if self.avc {
            unit[0] & 31
        } else {
            (unit[0] >> 1) & 63
        };
        if self.avc {
            self.sps |= kind == 7;
            self.pps |= kind == 8;
            if !matches!(kind, 1..=5 | 19..=21) {
                return;
            }
            // SPS/PPS alone do not make a predicted picture independent.
            if self.intra {
                self.intra = match avc_slice_type(&unit[1..]) {
                    Some(2 | 7) => true,
                    Some(4 | 9) => kind == 5,
                    _ => false,
                };
            }
        } else if kind > 31 {
            return;
        }
        self.homogeneous &= *self.vcl.get_or_insert(kind) == kind;
    }

    fn unit(&mut self, bytes: &[u8]) -> Option<()> {
        let start = self.start(bytes)?;
        self.finish(start);
        Some(())
    }

    fn part(&mut self, part: Part, p: &[u8]) -> Option<()> {
        match part {
            Part::AvcUnit => self.unit(p),
            Part::HevcUnit => {
                let start = self.start(&p[..2])?;
                self.append(&p[4..])?;
                self.finish(start);
                Some(())
            }
            Part::AvcParameters => parameters(p, |n| self.unit(n)),
            Part::Aggregate(offset) => aggregate(&p[offset..], self.avc, |n| self.unit(n)),
            Part::Fragment(offset, fu) => {
                let kind = fu & if self.avc { 31 } else { 63 };
                if fu & 0x80 != 0 {
                    let start = if self.avc {
                        self.start(&[(p[0] & 0xe0) | kind])?
                    } else {
                        self.start(&[(p[0] & 0x81) | (kind << 1), p[1]])?
                    };
                    self.open = Some((kind, start));
                }
                if self.open?.0 != kind {
                    return None;
                }
                self.append(&p[offset..])?;
                if fu & 0x40 != 0 {
                    let (_, start) = self.open.take()?;
                    self.finish(start);
                }
                Some(())
            }
        }
    }
}

pub(super) fn assemble<'a>(
    codec: VideoCodec,
    parts: impl IntoIterator<Item = (Part, &'a [u8])>,
    size: usize,
) -> Option<AccessUnit> {
    let mut builder = Builder {
        data: Vec::with_capacity((size + 16).min(MAX_BYTES)),
        avc: codec == VideoCodec::H264,
        open: None,
        sps: false,
        pps: false,
        vcl: None,
        homogeneous: true,
        intra: true,
    };
    for (part, payload) in parts {
        builder.part(part, payload)?;
    }
    if builder.open.is_some() || builder.data.is_empty() {
        return None;
    }
    let key = builder.homogeneous
        && if builder.avc {
            builder.intra
                && (builder.vcl == Some(5)
                    || (builder.vcl == Some(1) && builder.sps && builder.pps))
        } else {
            matches!(builder.vcl, Some(16..=21))
        };
    // CRA and BLA_W_LP need a fresh decoder to suppress leading RASL slices.
    let random_access = key
        && if builder.avc {
            builder.vcl == Some(5)
        } else {
            matches!(builder.vcl, Some(17..=20))
        };
    Some(AccessUnit {
        data: builder.data,
        key,
        random_access,
    })
}

fn avc_slice_type(body: &[u8]) -> Option<u32> {
    // Bound parsing even for a broken RBSP. Both Exp-Golomb fields may span
    // multiple fragments and cross an emulation-prevention byte.
    let mut prefix = [0u8; 9];
    let mut count = 0;
    let mut zeros = 0;
    for &byte in body {
        if zeros == 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        prefix[count] = byte;
        count += 1;
        if count == prefix.len() {
            break;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    let mut bits = prefix[..count]
        .iter()
        .flat_map(|&byte| (0..8).rev().map(move |bit| (byte >> bit) & 1));
    let mut read = || {
        let mut length = 0;
        while bits.next()? == 0 {
            length += 1;
            if length > 31 {
                return None;
            }
        }
        let mut value = 1u32;
        for _ in 0..length {
            value = (value << 1) | u32::from(bits.next()?);
        }
        Some(value - 1)
    };
    read()?;
    read()
}
