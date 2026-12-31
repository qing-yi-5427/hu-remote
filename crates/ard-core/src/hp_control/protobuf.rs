// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Small schema-specific protobuf reader/writer. Nested lengths borrow the
//! original decompressed input, and unconsumed fields are still validated.

use crate::Error;
const BAD: Error = Error::Protocol("Mac 媒体参数编码无效。");

#[derive(Default)]
pub(super) struct Message(Vec<u8>);

impl Message {
    fn varint(&mut self, mut n: u64) {
        while n > 0x7f {
            self.0.push(n as u8 | 0x80);
            n >>= 7;
        }
        self.0.push(n as u8);
    }

    pub fn number(&mut self, field: u8, value: u64) {
        self.varint(u64::from(field) << 3);
        self.varint(value);
    }

    pub fn bytes(&mut self, field: u8, data: &[u8]) {
        self.varint(u64::from(field) << 3 | 2);
        self.varint(data.len() as u64);
        self.0.extend_from_slice(data);
    }

    pub fn nested(&mut self, field: u8, build: impl FnOnce(&mut Self)) {
        let mut nested = Self::default();
        build(&mut nested);
        self.bytes(field, &nested.0);
    }

    pub fn sequence(&mut self, values: &[u64]) {
        for (i, &value) in values.iter().enumerate() {
            self.number(i as u8 + 1, value);
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn varint(cursor: &mut &[u8]) -> Result<u64, Error> {
    let mut n = 0;
    for shift in (0..=63).step_by(7) {
        let (&b, rest) = cursor.split_first().ok_or(BAD)?;
        *cursor = rest;
        if shift == 63 && b > 1 {
            return Err(BAD);
        }
        n |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(n);
        }
    }
    Err(BAD)
}

/// Return the first value for each requested field while rejecting a
/// repeated stripe count. This matches the legacy answer parser's handling
/// of extensions and avoids collecting arbitrary field lists.
pub(super) fn read<'a, const N: usize>(
    mut bytes: &'a [u8],
    wanted: [u32; N],
    unique: Option<u32>,
) -> Result<[Option<Field<'a>>; N], Error> {
    let mut result = [None; N];
    while !bytes.is_empty() {
        let tag = u32::try_from(varint(&mut bytes)?).map_err(|_| BAD)?;
        let field = tag >> 3;
        if field == 0 {
            return Err(BAD);
        }
        let value = match tag & 7 {
            0 => Field::Number(varint(&mut bytes)?),
            1 | 5 => {
                let width = if tag & 7 == 1 { 8 } else { 4 };
                bytes = bytes.get(width..).ok_or(BAD)?;
                Field::Fixed
            }
            2 => {
                let len = usize::try_from(varint(&mut bytes)?).map_err(|_| BAD)?;
                let (value, remaining) = bytes.split_at_checked(len).ok_or(BAD)?;
                bytes = remaining;
                Field::Bytes(value)
            }
            _ => return Err(BAD),
        };
        if let Some(index) = wanted.iter().position(|&n| n == field) {
            if unique == Some(field) && result[index].is_some() {
                return Err(BAD);
            }
            result[index].get_or_insert(value);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbers_unknown_fixed_fields_and_borrowed_payload() {
        let mut msg = Message::default();
        msg.sequence(&[u64::MAX, 129, 0]);
        msg.bytes(13, b"hello");
        msg.0
            .extend_from_slice(&[25, 1, 2, 3, 4, 5, 6, 7, 8, 37, 9, 10, 11, 12]);
        assert_eq!(
            read(msg.as_bytes(), [1, 2, 3, 4, 13, 15], None).unwrap(),
            [
                Some(Field::Number(u64::MAX)),
                Some(Field::Number(129)),
                Some(Field::Number(0)),
                Some(Field::Fixed),
                Some(Field::Bytes(b"hello")),
                None
            ]
        );
        assert!(read(msg.as_bytes(), [3], Some(3)).is_err());
    }

    #[test]
    fn rejects_bad_tags_and_malformed_trailing_fields_even_after_a_match() {
        for bad in [
            &[0, 1][..],
            &[1],
            &[11],
            &[12],
            &[14],
            &[15],
            &[10, 3, 1],
            &[9, 1],
            &[13, 1, 2],
            &[8, 128],
            &[8, 128, 128, 128, 128, 128, 128, 128, 128, 128, 2],
            &[128, 128, 128, 128, 16, 0],
            &[10, 255, 255, 255, 255, 255, 255, 255, 255, 255, 1],
        ] {
            let mut raw = vec![8, 1];
            raw.extend_from_slice(bad);
            assert!(read(&raw, [1], None).is_err(), "{bad:x?}");
        }
    }
}
