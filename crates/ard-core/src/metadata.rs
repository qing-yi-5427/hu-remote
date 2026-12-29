//! Optional ARD status panel data. Do not log, serialize, or retain it after
//! the session. A large or malformed avatar never prevents a usable desktop.
use crate::SessionControl;
use crate::wire::{ReadWire, invalid};
use flate2::read::ZlibDecoder;
use std::{
    io::{self, Read},
    sync::Arc,
};

// v0.3.5 accepts at most 1 MiB of compressed avatar data, and skips
// larger representations while the entire 1102 record fits noVNC's
// 40 MiB receive queue. Neither limit is an image pixel budget.
const AVATAR_WIRE: usize = 1024 * 1024;
const AVATAR_PNG: usize = 32 * 1024;
const USER_INFO_WIRE: usize = 40 * 1024 * 1024;

#[derive(Default, Clone)]
pub struct RemoteInfo {
    pub username: String,
    /// At most 32 KiB, signature checked. Bound dimensions and decoded
    /// pixel buffers separately at the platform's image decoder.
    pub avatar_png: Option<Arc<[u8]>>,
    /// Some older senders use a square 32-bit bitmap instead of a PNG.
    /// The two source representations never coexist for the same user.
    pub avatar_raw: Option<Arc<[u8]>>,
    /// Latest ARD desktop encoding preference sent to the Mac, independent of
    /// the negotiated high-performance codec.
    pub quality: Option<crate::FrameQuality>,
    /// True only once both directions have switched to the ARD tunnel.
    pub encrypted: bool,
    pub device_version: Option<u16>,
    pub input: Option<InputSource>,
    pub cursor: Option<(u16, u16)>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct InputSource {
    pub sources: u16,
    pub flags: u32,
    pub name: String,
}

impl RemoteInfo {
    pub(crate) fn set_user(&mut self, name: String, avatar: Option<Arc<[u8]>>) {
        self.username = name;
        (self.avatar_png, self.avatar_raw) = match avatar {
            Some(data) if data.starts_with(b"\x89PNG\r\n\x1a\n") => (Some(data), None),
            Some(data) if raw_avatar(&data) => (None, Some(data)),
            _ => (None, None),
        };
    }
}

fn raw_avatar(data: &[u8]) -> bool {
    let side = (data.len() / 4).isqrt();
    side > 0 && side * side * 4 == data.len() && !data.starts_with(b"\x89PNG")
}

impl SessionControl {
    pub fn remote_info(&self) -> Option<RemoteInfo> {
        let state = &self.shared.advanced;
        (state.enabled && state.exchange_allowed()).then(|| state.info.lock().unwrap().clone())
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches('\0')
        .to_owned()
}

pub(crate) fn user(reader: &mut impl Read) -> io::Result<(String, Option<Arc<[u8]>>)> {
    let count = usize::from(reader.u16()?);
    let name = text(&reader.read_bytes(count, u16::MAX as usize)?);
    let size = reader.u32()? as usize;
    if size > USER_INFO_WIRE - 10 - count {
        return Err(invalid("Mac 用户信息超过允许的大小。"));
    }
    reader.skip(4)?; // image encoding
    if size > AVATAR_WIRE {
        // Stay on the authenticated reader. The next rectangle may already
        // follow this optional avatar in the same encrypted record.
        reader.skip(size)?;
        return Ok((name, None));
    }
    let compressed = reader.read_bytes(size, AVATAR_WIRE)?;
    let mut png = Vec::new();
    let avatar = if !compressed.is_empty()
        && ZlibDecoder::new(&compressed[..])
            .take((AVATAR_PNG + 1) as u64)
            .read_to_end(&mut png)
            .is_ok()
        && png.len() <= AVATAR_PNG
        && (png.starts_with(b"\x89PNG\r\n\x1a\n") || raw_avatar(&png))
    {
        Some(Arc::from(png))
    } else {
        None
    };
    Ok((name, avatar))
}

pub(crate) fn keyboard(mut data: &[u8]) -> io::Result<InputSource> {
    let sources = data.u16()?;
    let flags = data.u32()?;
    let length = usize::from(data.u16()?);
    let name = text(
        data.get(..length)
            .ok_or_else(|| invalid("Mac 输入源描述已截断。"))?,
    );
    Ok(InputSource {
        sources,
        flags,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    fn keyboard_fields_stay_in_their_own_rectangle() {
        let bytes = [0, 2, 0, 0, 0, 4, 0, 3, 0xe6, 0x96, 0x87, 0xfe];
        let source = keyboard(&bytes).unwrap();
        assert_eq!(
            (source.sources, source.flags, source.name.as_str()),
            (2, 4, "文")
        );
        for n in 0..11 {
            assert!(keyboard(&bytes[..n]).is_err());
        }
    }

    #[test]
    fn oversized_optional_avatar_preserves_the_next_authenticated_rectangle() {
        use crate::wire::{Inbound, Tunnel};
        let body = AVATAR_WIRE + 1;
        let mut record = vec![0, 1, b'A'];
        record.extend((body as u32).to_be_bytes());
        record.extend([0; 4]);
        record.resize(record.len() + body, 0xfe);
        record.extend(1109u32.to_be_bytes());
        record.extend([0, 9, 0, 2, 0, 0, 0, 8, 0, 1, b'K']);
        let mut encrypted = Vec::new();
        let make = || Tunnel::new(&[34; 16], [17; 16]);
        make().write(&mut encrypted, &record).unwrap();
        let mut reader = Inbound {
            inner: encrypted.as_slice(),
            tunnel: Some(make()),
        };
        assert_eq!(user(&mut reader).unwrap(), ("A".to_owned(), None));
        assert_eq!(reader.u32().unwrap(), 1109);
        let count = reader.u16().unwrap();
        let info = keyboard(&reader.read_bytes(count.into(), 64).unwrap()).unwrap();
        assert_eq!((info.sources, info.flags, info.name.as_str()), (2, 8, "K"));
    }

    #[test]
    fn skipped_avatar_is_bounded_and_a_short_record_still_stops_parsing() {
        let header = |size: u32| {
            let mut h = vec![0, 1, b'B'];
            h.extend(size.to_be_bytes());
            h.extend([0; 4]);
            h
        };
        let max = USER_INFO_WIRE - 11;
        let h = header(max as u32);
        let mut body = h
            .as_slice()
            .chain(io::repeat(0).take(max as u64))
            .chain(&b"tail"[..]);
        assert_eq!(user(&mut body).unwrap(), ("B".into(), None));
        assert_eq!(body.array::<4>().unwrap(), *b"tail");
        for too_large in [max as u32 + 1, u32::MAX] {
            let h = header(too_large);
            assert_eq!(
                user(&mut h.as_slice()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        let h = header((AVATAR_WIRE + 1) as u32);
        assert_eq!(
            user(&mut h.as_slice()).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn raw_avatar_only_accepts_square_pixels_and_replaces_other_formats() {
        let mut info = RemoteInfo::default();
        let mut packed = ZlibEncoder::new(Vec::new(), Compression::fast());
        packed.write_all(&[1, 3, 5, 255].repeat(16)).unwrap();
        let packed = packed.finish().unwrap();
        let mut body = vec![0, 1, b'B'];
        body.extend((packed.len() as u32).to_be_bytes());
        body.extend([0; 4]);
        body.extend(packed);
        let (name, data) = user(&mut body.as_slice()).unwrap();
        info.set_user(name, data);
        assert!(info.avatar_png.is_none());
        assert_eq!(info.avatar_raw.as_deref().unwrap().len(), 64);
        info.set_user(
            "next".into(),
            Some(Arc::from(b"\x89PNG\r\n\x1a\n".as_slice())),
        );
        assert!(info.avatar_raw.is_none() && info.avatar_png.is_some());
        for bytes in [vec![], vec![1; 15], vec![1; 20], b"\x89PNG".to_vec()] {
            info.set_user("final".into(), Some(Arc::from(bytes)));
            assert!(info.avatar_raw.is_none() && info.avatar_png.is_none());
        }
    }

    #[test]
    fn optional_avatar_does_not_consume_the_next_rectangle() {
        for length in [24, 32768, 32769] {
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            png.resize(length, 0);
            let mut zipped = ZlibEncoder::new(Vec::new(), Compression::fast());
            zipped.write_all(&png).unwrap();
            let packed = zipped.finish().unwrap();
            let mut bytes = vec![0, 1, b'A'];
            bytes.extend((packed.len() as u32).to_be_bytes());
            bytes.extend([0; 4]);
            bytes.extend(packed);
            bytes.push(0xfe);
            let mut reader = &bytes[..];
            let (name, image) = user(&mut reader).unwrap();
            assert_eq!(name, "A");
            assert_eq!(image.as_deref(), (length <= 32768).then_some(&png[..]));
            assert_eq!(reader, &[0xfe]);
        }
    }
}
