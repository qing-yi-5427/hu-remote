//! Optional ARD status panel data. Do not log, serialize, or retain it after
//! the session. A large or malformed avatar never prevents a usable desktop.
use crate::SessionControl;
use crate::wire::{MAX_TEXT, ReadWire, invalid};
use flate2::read::ZlibDecoder;
use std::{
    io::{self, Read},
    sync::Arc,
};

#[derive(Default, Clone)]
pub struct RemoteInfo {
    pub username: String,
    pub avatar_png: Option<Arc<[u8]>>,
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
    if size > MAX_TEXT {
        return Err(invalid("Mac 用户信息超过允许的大小。"));
    }
    reader.skip(4)?;
    let compressed = reader.read_bytes(size, MAX_TEXT)?;
    let mut png = Vec::new();
    let avatar = if !compressed.is_empty()
        && ZlibDecoder::new(&compressed[..])
            .take(32769)
            .read_to_end(&mut png)
            .is_ok()
        && png.len() <= 32768
        && png.starts_with(b"\x89PNG\r\n\x1a\n")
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
