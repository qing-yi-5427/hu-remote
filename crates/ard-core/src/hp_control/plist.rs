// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! The flat bplist00 dictionary used by each ARD audio/video offer.
//! Unknown server metadata must not prevent reading the negotiated blob.
//! Do not recursively decode untrusted arrays or object graphs.

use crate::Error;
use std::collections::HashSet;

const MAGIC: &[u8; 8] = b"bplist00";
const ENDPOINT: &str = "avcMediaStreamOptionRemoteEndpointInfo";
const MODE: &str = "avcMediaStreamNegotiatorMode";
const BLOB: &str = "avcMediaStreamNegotiatorMediaBlob";
const CALL_ID: &str = "avcMediaStreamOptionCallID";
const BAD: Error = Error::Protocol("Mac 媒体协商属性列表无效。");

fn sized(out: &mut Vec<u8>, kind: u8, bytes: &[u8]) -> Result<(), Error> {
    let n = u16::try_from(bytes.len()).map_err(|_| BAD)?;
    match n {
        0..=14 => out.push(kind | n as u8),
        15..=255 => out.extend_from_slice(&[kind | 15, 0x10, n as u8]),
        _ => {
            out.extend_from_slice(&[kind | 15, 0x11]);
            out.extend_from_slice(&n.to_be_bytes());
        }
    }
    out.extend_from_slice(bytes);
    Ok(())
}

/// Stable object order, widths and dictionary offsets match the existing
/// viewer. Only the nested endpoint protobuf can contain non-ASCII text.
pub(super) fn offer(
    endpoint: &[u8],
    mode: u8,
    blob: &[u8],
    call_id: &str,
) -> Result<Vec<u8>, Error> {
    if !call_id.is_ascii() {
        return Err(BAD);
    }
    let mut out = Vec::with_capacity(256 + blob.len());
    out.extend_from_slice(MAGIC);
    let mut offsets = [0usize; 9];
    offsets[0] = out.len();
    out.extend_from_slice(&[0xd4, 1, 2, 3, 4, 5, 6, 7, 8]);
    for (i, name) in [ENDPOINT, MODE, BLOB, CALL_ID].iter().enumerate() {
        offsets[i + 1] = out.len();
        sized(&mut out, 0x50, name.as_bytes())?;
    }
    offsets[5] = out.len();
    sized(&mut out, 0x40, endpoint)?;
    offsets[6] = out.len();
    out.extend_from_slice(&[0x10, mode]);
    offsets[7] = out.len();
    sized(&mut out, 0x40, blob)?;
    offsets[8] = out.len();
    sized(&mut out, 0x50, call_id.as_bytes())?;
    let table = u16::try_from(out.len()).map_err(|_| BAD)?;
    let offset_size = if table < 256 { 1 } else { 2 };
    for offset in offsets {
        out.extend_from_slice(&(offset as u16).to_be_bytes()[2 - offset_size..]);
    }
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0, offset_size as u8, 1]);
    out.extend_from_slice(&9u64.to_be_bytes());
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&u64::from(table).to_be_bytes());
    Ok(out)
}

fn uint(bytes: &[u8], width: usize) -> Result<usize, Error> {
    let mut buf = [0; 8];
    buf[8 - width..].copy_from_slice(bytes.get(..width).ok_or(BAD)?);
    usize::try_from(u64::from_be_bytes(buf)).map_err(|_| BAD)
}

fn read_sized(bytes: &[u8]) -> Result<(usize, &[u8]), Error> {
    let (&kind, rest) = bytes.split_first().ok_or(BAD)?;
    let len = kind & 0xf;
    if len != 15 {
        return Ok((usize::from(len), rest));
    }
    let (&int, rest) = rest.split_first().ok_or(BAD)?;
    if !(0x10..=0x13).contains(&int) {
        return Err(BAD);
    }
    let width = 1usize << (int & 0xf);
    Ok((uint(rest, width)?, &rest[width..]))
}

fn data(bytes: &[u8]) -> Result<&[u8], Error> {
    let (length, rest) = read_sized(bytes)?;
    rest.get(..length).ok_or(BAD)
}

/// Bound the total bytes inspected across aliasing object references. A
/// legitimate plist can share a string, but cannot have duplicate keys.
/// Compare UTF-16 code units directly. An unknown text value with an
/// unpaired surrogate does not invalidate the unrelated media blob.
fn string(bytes: &[u8], budget: &mut usize) -> Result<Vec<u16>, Error> {
    let kind = bytes[0] & 0xf0;
    let (units, rest) = read_sized(bytes)?;
    *budget = budget.checked_sub(units).ok_or(BAD)?;
    match kind {
        0x50 => {
            let bytes = rest.get(..units).ok_or(BAD)?;
            if !bytes.is_ascii() {
                return Err(BAD);
            }
            Ok(bytes.iter().copied().map(u16::from).collect())
        }
        0x60 => {
            let bytes = rest.get(..units.checked_mul(2).ok_or(BAD)?).ok_or(BAD)?;
            Ok(bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_be_bytes)
                .collect())
        }
        _ => Err(BAD),
    }
}

/// Read only the media blob from an answer. All untrusted integers are
/// checked before slicing, including 64-bit offsets on 32-bit Android.
pub(super) fn media_blob(bytes: &[u8]) -> Result<&[u8], Error> {
    if !bytes.starts_with(MAGIC) || bytes.len() < 40 {
        return Err(BAD);
    }
    let (body, trailer) = bytes.split_at(bytes.len() - 32);
    let offset_width = usize::from(trailer[6]);
    let ref_width = usize::from(trailer[7]);
    let count = uint(&trailer[8..], 8)?;
    let top = uint(&trailer[16..], 8)?;
    let table_at = uint(&trailer[24..], 8)?;
    if !(1..=4).contains(&offset_width)
        || !(1..=2).contains(&ref_width)
        || count == 0
        || top >= count
        || table_at <= 8
        || table_at > body.len()
        || count.checked_mul(offset_width) != Some(body.len() - table_at)
    {
        return Err(BAD);
    }
    let (objects, table) = body.split_at(table_at);
    let object = |index: usize| -> Result<&[u8], Error> {
        if index >= count {
            return Err(BAD);
        }
        let offset = uint(&table[index * offset_width..], offset_width)?;
        if !(8..table_at).contains(&offset) {
            return Err(BAD);
        }
        Ok(&objects[offset..])
    };
    let dictionary = object(top)?;
    if dictionary[0] & 0xf0 != 0xd0 {
        return Err(BAD);
    }
    let (pairs, refs) = read_sized(dictionary)?;
    if pairs > refs.len() / (2 * ref_width) {
        return Err(BAD);
    }
    let item = |i: usize| object(uint(&refs[i * ref_width..], ref_width)?);
    let mut names = HashSet::new();
    let mut budget = bytes.len().saturating_mul(2);
    let mut blob = None;
    for i in 0..pairs {
        let name = string(item(i)?, &mut budget)?;
        let is_blob = name.iter().copied().eq(BLOB.encode_utf16());
        if !names.insert(name) {
            return Err(BAD);
        }
        let value = item(pairs + i)?;
        match value[0] & 0xf0 {
            0x10 => {
                let width = 1usize << (value[0] & 0xf);
                if value.len() <= width {
                    return Err(BAD);
                }
            }
            0x40 => {
                let data = data(value)?;
                if is_blob {
                    blob = Some(data);
                }
            }
            0x50 | 0x60 => {
                string(value, &mut budget)?;
            }
            _ => (), // Unsupported metadata is intentionally ignored.
        }
    }
    blob.ok_or(BAD)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_small_and_large_offsets_and_rejects_all_truncations() {
        for length in [0, 15, 512] {
            let sample = vec![7; length];
            let bytes = offer(&[42], 8, &sample, "C").unwrap();
            assert_eq!(media_blob(&bytes).unwrap(), sample);
            assert_eq!(bytes[bytes.len() - 26], if length < 100 { 1 } else { 2 });
            for end in 0..bytes.len() {
                assert!(
                    media_blob(&bytes[..end]).is_err(),
                    "unexpected prefix length {end}"
                );
            }
        }
    }
    #[test]
    fn refuses_duplicate_non_blob_keys_and_out_of_range_offsets() {
        let original = offer(&[], 8, &[42], "A").unwrap();
        let mut duplicate = original.clone();
        duplicate[10] = duplicate[9];
        assert!(media_blob(&duplicate).is_err());
        for position in [6, 7, 8, 16, 24] {
            let mut corrupt = original.clone();
            let index = corrupt.len() - 32 + position;
            corrupt[index] = 255;
            assert!(media_blob(&corrupt).is_err());
        }
        for byte in 0..original.len() {
            let mut changed = original.clone();
            changed[byte] ^= 255;
            let _ = media_blob(&changed);
        }
    }
}
