// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard/hp/{native-media,seq}.js. See vendor/viewer/LICENSE.

/// A view of one authenticated RTP packet. No allocation for CSRCs, padding
/// or the ARD packet-count/header extension.
pub(super) struct Rtp<'a> {
    pub ssrc: u32,
    pub seq: u16,
    pub timestamp: u32,
    pub payload_type: u8,
    pub extension: &'a [u8],
    pub payload: &'a [u8],
}

impl<'a> Rtp<'a> {
    pub fn parse(bytes: &'a [u8]) -> Option<Rtp<'a>> {
        let h = bytes.first_chunk::<12>()?;
        if h[0] >> 6 != 2 {
            return None;
        }
        let head = 12 + usize::from(h[0] & 15) * 4;
        let mut start = head;
        if h[0] & 16 != 0 {
            let ext = bytes.get(head..)?.first_chunk::<4>()?;
            start += 4 + 4 * usize::from(u16::from_be_bytes([ext[2], ext[3]]));
        }
        let mut end = bytes.len();
        if h[0] & 32 != 0 {
            let padding = usize::from(*bytes.last()?);
            if padding == 0 {
                return None;
            }
            end = end.checked_sub(padding)?;
        }
        Some(Rtp {
            seq: u16::from_be_bytes([h[2], h[3]]),
            timestamp: u32::from_be_bytes(h[4..8].try_into().ok()?),
            ssrc: u32::from_be_bytes(h[8..12].try_into().ok()?),
            payload_type: h[1] & 127,
            extension: bytes.get(head..start)?,
            payload: bytes.get(start..end)?,
        })
    }
}

pub(super) fn delta(to: u16, from: u16) -> i16 {
    to.wrapping_sub(from) as i16
}

pub(super) fn extend(reference: i64, wire: u16) -> i64 {
    reference + i64::from(delta(wire, reference as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csrc_extension_padding_and_truncation() {
        let mut p = [
            0xb1, 0xfb, 0xff, 0xfe, 0, 0, 1, 144, 1, 2, 3, 4, 8, 9, 10, 11, 0x93, 0x11, 0, 1, 0, 1,
            0, 4, 0x65, 0x88, 0, 0, 3,
        ];
        let r = Rtp::parse(&p).unwrap();
        assert_eq!(r.ssrc, 0x01020304);
        assert_eq!(r.timestamp, 400);
        assert_eq!(r.seq, 0xfffe);
        assert_eq!(r.payload_type, 123);
        assert_eq!(r.extension, &p[16..24]);
        assert_eq!(r.payload, [0x65, 0x88]);
        for n in 0..p.len() {
            assert!(Rtp::parse(&p[..n]).is_none(), "truncated to {n}");
        }
        p[28] = 0;
        assert!(Rtp::parse(&p).is_none());
        p[28] = 6;
        assert!(Rtp::parse(&p).is_none());
        p[28] = 3;
        p[18] = 0xff;
        assert!(Rtp::parse(&p).is_none());
    }
}
