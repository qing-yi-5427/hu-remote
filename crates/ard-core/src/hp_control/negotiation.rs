// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Encoding 1110 (server greeting), message 0x1c (client offer), and the
//! two forms of encoding 1010 (return ports and server answer).

use super::{
    Answer, KEY_BLOCK_LENGTH, Ports, StreamKeys, Video, VideoCodec, plist,
    protobuf::{self, Field, Message},
};
use crate::Error;
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use rand::{RngCore, rngs::OsRng};
use std::io::Write;
use zeroize::Zeroizing;

const MALFORMED: Error = Error::Protocol("Mac 媒体协商应答无效。");
const BAD_OFFER: Error = Error::Input("无法生成媒体协商请求。");
const MAX_BLOB: usize = 1024 * 1024;
const SECONDS_1900_TO_1970: u64 = 2_208_988_800;
const TABLE: &[&[u64]] = &[
    &[4074, 0, 16384],
    &[1, 299],
    &[4, 6500],
    &[16, 4100],
    &[0, 6_000_000, 131072],
    &[0, 20_000_000, 98304],
    &[0, 40_000_000, 12288],
    &[0, 60_000_000, 262144],
    &[0, 75_000_000, 524288],
    &[0, 100_000_000, 1048576],
];
const FEATURES_H264: &str =
    "FLS;MS:-1;LF:-1;LTR;CABAC;POS:0;EOD:1;HTS:2;RR:3;SW:4;AR:8/5,5/8;XR:8/5,5/8;";
const FEATURES_HEVC: &str = "FLS;LF:-1;POS:5;EOD:1;HTS:2;RR:3;POSE:4;SW:0;AR:8/5,5/8;XR:8/5,5/8;";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub model: String,
    pub version: String,
    pub build: String,
}

impl Default for Endpoint {
    fn default() -> Self {
        Self {
            model: "Mac13,1".into(),
            version: "2235.63.5.2".into(),
            build: "26A428".into(),
        }
    }
}

pub(super) struct Secrets {
    pub session_id: [u8; 16],
    pub keys: Box<StreamKeys>,
    pub audio_ssrc: u32,
    pub video_ssrc: u32,
    pub call_ids: [String; 2],
}

fn random(out: &mut [u8]) -> Result<(), Error> {
    OsRng
        .try_fill_bytes(out)
        .map_err(|_| Error::Protocol("无法生成媒体会话的随机数。"))
}

fn uuid() -> Result<[u8; 16], Error> {
    let mut bytes = [0; 16];
    random(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(bytes)
}

fn call_id() -> Result<String, Error> {
    let value = u128::from_be_bytes(uuid()?);
    let hex = format!("{value:032X}");
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn ssrc() -> Result<u32, Error> {
    let mut bytes = [0; 4];
    loop {
        random(&mut bytes)?;
        let value = u32::from_ne_bytes(bytes);
        if value != 0 {
            return Ok(value);
        }
    }
}

impl Secrets {
    pub fn generate() -> Result<Self, Error> {
        let mut keys = Box::new(StreamKeys {
            audio: [0; KEY_BLOCK_LENGTH],
            video: [0; KEY_BLOCK_LENGTH],
        });
        random(&mut keys.audio)?;
        random(&mut keys.video)?;
        Ok(Self {
            session_id: uuid()?,
            keys,
            audio_ssrc: ssrc()?,
            video_ssrc: ssrc()?,
            call_ids: [call_id()?, call_id()?],
        })
    }
}

pub fn ntp_from_unix_ms(ms: u64) -> u64 {
    let seconds = ms / 1000 + SECONDS_1900_TO_1970;
    let fraction = ((ms % 1000) << 32) / 1000;
    (seconds << 32) | fraction
}

fn payload_entry(out: &mut Message, codec: VideoCodec) {
    let (variants, features, last): (&[u64], _, _) = match codec {
        VideoCodec::H264 => (&[1, 2, 1, 2], FEATURES_H264, 1),
        VideoCodec::Hevc => (&[1, 2], FEATURES_HEVC, 14),
    };
    out.number(1, u64::from(codec.payload_type()));
    for &variant in variants {
        out.nested(2, |m| m.sequence(&[1, variant, 50115, 0]));
    }
    out.bytes(3, features.as_bytes());
    out.number(4, last);
}

fn descriptor(ssrc: u32, ntp: u64, video: Option<(&[VideoCodec], u8)>) -> Result<Vec<u8>, Error> {
    let mut blob = Message::default();
    blob.sequence(&[1, 1]);
    if let Some((codecs, stripes)) = video {
        if !matches!(stripes, 1 | 4)
            || codecs.is_empty()
            || stripes == 1 && !codecs.contains(&VideoCodec::H264)
        {
            return Err(BAD_OFFER);
        }
        blob.nested(5, |v| {
            v.sequence(&[u64::from(ssrc), 0]);
            for codec in [VideoCodec::H264, VideoCodec::Hevc] {
                if codecs.contains(&codec) && (stripes == 4 || codec == VideoCodec::H264) {
                    v.nested(3, |m| payload_entry(m, codec));
                }
            }
            for (field, n) in [(6, u64::from(stripes)), (7, 1), (8, 255), (9, 1), (12, 1)] {
                v.number(field, n);
            }
        });
    } else {
        blob.nested(3, |m| m.sequence(&[u64::from(ssrc), 0, 0, 7807, 0, 0]));
    }
    blob.bytes(6, b"Viceroy 1.7.0");
    blob.number(8, 0);
    for row in TABLE {
        blob.nested(9, |m| m.sequence(row));
    }
    blob.number(13, ntp);
    blob.number(14, 2);
    blob.number(16, 0);
    blob.number(18, 1);
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(blob.as_bytes())?;
    Ok(z.finish()?)
}

/// The only key-bearing control message. Allocate it once at the final
/// length, never leave a key-bearing reallocation behind, and clear on drop.
pub(super) fn build_offer(
    secrets: &Secrets,
    ntp: u64,
    endpoint: &Endpoint,
    codecs: &[VideoCodec],
    stripes: u8,
    without_cursor: bool,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut ep = Message::default();
    ep.sequence(&[0, 1]);
    for (field, text) in [
        (3, &endpoint.model),
        (4, &endpoint.version),
        (5, &endpoint.build),
    ] {
        if text.len() > u16::MAX as usize {
            return Err(BAD_OFFER);
        }
        ep.bytes(field, text.as_bytes());
    }
    let audio = plist::offer(
        ep.as_bytes(),
        8,
        &descriptor(secrets.audio_ssrc, ntp, None)?,
        &secrets.call_ids[0],
    )?;
    let video = plist::offer(
        ep.as_bytes(),
        7,
        &descriptor(secrets.video_ssrc, ntp, Some((codecs, stripes)))?,
        &secrets.call_ids[1],
    )?;
    let len = 36 + 2 * KEY_BLOCK_LENGTH + audio.len() + video.len();
    let body = u16::try_from(len - 4).map_err(|_| BAD_OFFER)?;
    let mut out = Zeroizing::new(Vec::with_capacity(len));
    out.extend_from_slice(&[0x1c, 0]);
    out.extend_from_slice(&body.to_be_bytes());
    out.extend_from_slice(&[0, 3, 0, 0, 0, if without_cursor { 5 } else { 1 }]);
    out.extend_from_slice(&(audio.len() as u16).to_be_bytes());
    out.extend_from_slice(&(video.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    out.extend_from_slice(&secrets.session_id);
    out.extend_from_slice(&secrets.keys.audio);
    out.extend_from_slice(&audio);
    out.extend_from_slice(&secrets.keys.video);
    out.extend_from_slice(&video);
    Ok(out)
}

fn u16_at(bytes: &[u8], pos: usize) -> u16 {
    u16::from_be_bytes([bytes[pos], bytes[pos + 1]])
}

fn rect(payload: &[u8], min: usize) -> Result<&[u8], Error> {
    if payload.len() < 2 {
        return Err(MALFORMED);
    }
    let len = usize::from(u16_at(payload, 0));
    if len < min {
        return Err(MALFORMED);
    }
    payload.get(2..2 + len).ok_or(MALFORMED)
}

pub fn parse_message1(payload: &[u8]) -> Result<[String; 3], Error> {
    let bytes = rect(payload, 16)?;
    let mut rest = &bytes[16..];
    let mut strings = std::array::from_fn(|_| String::new());
    for (i, text) in strings.iter_mut().enumerate() {
        let len = usize::from(u16_at(bytes, 10 + 2 * i));
        let (raw, remaining) = rest.split_at_checked(len).ok_or(MALFORMED)?;
        let used = raw.iter().rposition(|&b| b != 0).map_or(0, |n| n + 1);
        text.extend(raw[..used].iter().copied().map(char::from));
        rest = remaining;
    }
    Ok(strings)
}

/// 1010 type 1 may arrive after our offer. It never acknowledges it.
pub fn parse_stream_ports(payload: &[u8]) -> Option<Ports> {
    let bytes = rect(payload, 20).ok()?;
    (u16_at(bytes, 0) == 1).then(|| Ports {
        audio: u16_at(bytes, 8),
        video: u16_at(bytes, 14),
    })
}

/// Require a complete zlib member, including its checksum and end marker.
/// The negotiated descriptors normally contain hundreds of bytes. Limit
/// expansion before interpreting any length-delimited nested fields.
fn inflate(blob: &[u8]) -> Result<Vec<u8>, Error> {
    let mut decoder = Decompress::new(true);
    let mut out = Vec::with_capacity(1024);
    loop {
        let consumed = decoder.total_in() as usize;
        let prior_len = out.len();
        let status = decoder
            .decompress_vec(&blob[consumed..], &mut out, FlushDecompress::None)
            .map_err(|_| MALFORMED)?;
        if out.len() > MAX_BLOB {
            return Err(MALFORMED);
        }
        if status == Status::StreamEnd {
            return if decoder.total_in() as usize == blob.len() {
                Ok(out)
            } else {
                Err(MALFORMED)
            };
        }
        if out.len() == prior_len && decoder.total_in() as usize == consumed {
            return Err(MALFORMED);
        }
        if out.len() == out.capacity() {
            let additional = (MAX_BLOB + 1 - out.len()).min(out.len());
            out.reserve_exact(additional);
        }
    }
}

fn parameters<const N: usize>(
    bytes: &[u8],
    field: u32,
    wanted: [u32; N],
) -> Result<[Option<u64>; N], Error> {
    let unpacked = inflate(plist::media_blob(bytes)?)?;
    let [Some(Field::Bytes(inner))] = protobuf::read(&unpacked, [field], None)? else {
        return Err(MALFORMED);
    };
    let fields = protobuf::read(inner, wanted, Some(6))?;
    let mut numbers = [None; N];
    for (i, field) in fields.into_iter().enumerate() {
        match field {
            Some(Field::Number(n)) => numbers[i] = Some(n),
            None => (),
            _ => return Err(MALFORMED),
        }
    }
    Ok(numbers)
}

fn required<T: TryFrom<u64>>(n: Option<u64>) -> Result<T, Error> {
    T::try_from(n.ok_or(MALFORMED)?).map_err(|_| MALFORMED)
}

pub fn parse_answer(payload: &[u8], requested_stripes: u8) -> Result<Answer, Error> {
    if !matches!(requested_stripes, 1 | 4) {
        return Err(MALFORMED);
    }
    let body = rect(payload, 18)?;
    let audio_len = usize::from(u16_at(body, 8));
    let video_len = usize::from(u16_at(body, 10));
    let (audio, rest) = body[18..].split_at_checked(audio_len).ok_or(MALFORMED)?;
    let video = rest.get(..video_len).ok_or(MALFORMED)?;
    let [audio_ssrc] = parameters(audio, 3, [1])?;
    let [video_ssrc, width, height, count] = parameters(video, 5, [1, 4, 5, 6])?;
    let stripes = if requested_stripes == 1 && count.is_none() {
        1
    } else {
        required::<u8>(count)?
    };
    let video = Video {
        ssrc: required(video_ssrc)?,
        width: required(width)?,
        height: required(height)?,
        stripes,
    };
    if video.width == 0 || video.height == 0 || !(1..=requested_stripes).contains(&stripes) {
        return Err(MALFORMED);
    }
    Ok(Answer {
        version: u16_at(body, 0),
        audio_ssrc: required(audio_ssrc)?,
        video,
    })
}

#[cfg(test)]
pub(super) fn test_answer(stripes: Option<u8>) -> Vec<u8> {
    let make = |audio: bool| {
        let mut pb = Message::default();
        pb.nested(if audio { 3 } else { 5 }, |m| {
            m.number(1, if audio { 0x579aea87 } else { 0x12671595 });
            if !audio {
                m.number(4, 3840);
                m.number(5, 2160);
                if let Some(count) = stripes {
                    m.number(6, u64::from(count));
                }
            }
        });
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(pb.as_bytes()).unwrap();
        plist::offer(&[], if audio { 8 } else { 7 }, &z.finish().unwrap(), "A").unwrap()
    };
    let (audio, video) = (make(true), make(false));
    let mut out = vec![0; 20];
    out[..2].copy_from_slice(&((audio.len() + video.len() + 18) as u16).to_be_bytes());
    out[3] = 2;
    out[5] = 2;
    out[9] = 1;
    out[10..12].copy_from_slice(&(audio.len() as u16).to_be_bytes());
    out[12..14].copy_from_slice(&(video.len() as u16).to_be_bytes());
    out.extend_from_slice(&audio);
    out.extend_from_slice(&video);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offers_use_fresh_material_and_network_order_cursor_flag() {
        let secrets = Secrets::generate().unwrap();
        let second = Secrets::generate().unwrap();
        assert_ne!(secrets.session_id, second.session_id);
        assert_eq!(secrets.session_id[6] >> 4, 4);
        assert_eq!(secrets.session_id[8] >> 6, 2);
        assert!(
            secrets.keys.audio != secrets.keys.video
                && secrets.keys.audio != second.keys.audio
                && secrets.keys.video != second.keys.video
        );
        for id in &secrets.call_ids {
            assert_eq!(id.len(), 36);
            assert!(
                id.bytes()
                    .all(|b| b == b'-' || b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
            );
            assert_eq!(&id[14..15], "4");
            assert!("89AB".contains(&id[19..20]));
        }
        assert!(secrets.audio_ssrc != 0 && secrets.video_ssrc != 0);
        let offer = |codecs: &[VideoCodec], stripes, cursor| {
            build_offer(
                &secrets,
                ntp_from_unix_ms(1500),
                &Endpoint::default(),
                codecs,
                stripes,
                cursor,
            )
        };
        let normal = offer(&[VideoCodec::Hevc], 4, false).unwrap();
        let mut cursorless = offer(&[VideoCodec::Hevc], 4, true).unwrap();
        assert_eq!(normal[9], 1);
        assert_eq!(&cursorless[6..10], &[0, 0, 0, 5]);
        cursorless[9] = 1;
        assert!(cursorless == normal);
        let audio_size = usize::from(u16_at(&normal, 10));
        assert!(normal[36..128] == secrets.keys.audio);
        assert!(normal[128 + audio_size..220 + audio_size] == secrets.keys.video);
        assert_eq!(usize::from(u16_at(&normal, 2)), normal.len() - 4);
        assert!(offer(&[VideoCodec::Hevc], 1, false).is_err());
        assert!(offer(&[VideoCodec::H264], 2, false).is_err());
        assert!(offer(&[], 4, false).is_err());
        assert_eq!(
            ntp_from_unix_ms(1500),
            ((SECONDS_1900_TO_1970 + 1) << 32) | 0x80000000
        );
    }

    #[test]
    fn answer_requires_requested_layout_and_complete_descriptors() {
        for count in [None, Some(0), Some(1), Some(2), Some(3), Some(4), Some(5)] {
            let bytes = test_answer(count);
            assert_eq!(
                parse_answer(&bytes, 1).is_ok(),
                matches!(count, None | Some(1))
            );
            assert_eq!(
                parse_answer(&bytes, 4).is_ok(),
                matches!(count, Some(1..=4))
            );
            assert!(parse_answer(&bytes, 2).is_err());
        }
        let answer = test_answer(Some(4));
        let result = parse_answer(&answer, 4).unwrap();
        assert_eq!(
            result.video,
            Video {
                ssrc: 0x12671595,
                width: 3840,
                height: 2160,
                stripes: 4
            }
        );
        assert_eq!(result.audio_ssrc, 0x579aea87);
        assert!(parse_stream_ports(&answer).is_none());
        for i in 0..answer.len() {
            assert!(parse_answer(&answer[..i], 4).is_err());
        }
        for i in 0..answer.len() {
            let mut changed = answer.clone();
            changed[i] ^= 255;
            let _ = parse_answer(&changed, 4);
        }
    }

    #[test]
    fn complete_member_within_budget_required_before_reading_any_fields() {
        let pack = |n| {
            let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
            z.write_all(&vec![0; n]).unwrap();
            z.finish().unwrap()
        };
        let mut compressed = pack(8192);
        assert_eq!(inflate(&compressed).unwrap().len(), 8192);
        for i in 0..compressed.len() {
            assert!(inflate(&compressed[..i]).is_err());
        }
        compressed.push(0);
        assert!(inflate(&compressed).is_err());
        assert!(inflate(&pack(MAX_BLOB)).is_ok());
        assert!(inflate(&pack(MAX_BLOB + 1)).is_err());
    }
}
