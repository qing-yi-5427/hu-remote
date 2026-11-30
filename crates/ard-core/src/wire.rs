use std::io::{self, Read, Write};

use aes::Aes128;
use aes::cipher::{Block, BlockDecrypt, BlockEncrypt, KeyInit};
use sha1::{Digest, Sha1};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

pub(crate) const MAX_TEXT: usize = 1024 * 1024;

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) trait ReadWire: Read {
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut data = [0; N];
        self.read_exact(&mut data)?;
        Ok(data)
    }

    fn read_bytes(&mut self, length: usize, limit: usize) -> io::Result<Vec<u8>> {
        if length > limit {
            return Err(invalid("远端消息超过允许的大小。"));
        }
        let mut data = vec![0; length];
        self.read_exact(&mut data)?;
        Ok(data)
    }

    fn skip(&mut self, mut length: usize) -> io::Result<()> {
        let mut scratch = [0; 1024];
        while length != 0 {
            let count = length.min(scratch.len());
            self.read_exact(&mut scratch[..count])?;
            length -= count;
        }
        Ok(())
    }

    fn text(&mut self) -> io::Result<Vec<u8>> {
        let length = self.u32()? as usize;
        self.read_bytes(length, MAX_TEXT)
    }
}

impl<T: Read + ?Sized> ReadWire for T {}

pub(crate) struct Tunnel {
    cipher: Aes128,
    iv: [u8; 16],
    seq: u32,
    buffer: Zeroizing<Vec<u8>>,
    start: usize,
    end: usize,
}

impl Tunnel {
    pub(crate) fn new(key: &[u8; 16], iv: [u8; 16]) -> Self {
        Self {
            cipher: Aes128::new(key.into()),
            iv,
            seq: 0,
            buffer: Zeroizing::new(Vec::new()),
            start: 0,
            end: 0,
        }
    }

    fn digest(&self, body: &[u8]) -> [u8; 20] {
        let mut sha = Sha1::new();
        sha.update(self.seq.to_be_bytes());
        sha.update(body);
        sha.finalize().into()
    }

    pub(crate) fn write(&mut self, writer: &mut impl Write, payload: &[u8]) -> io::Result<()> {
        for packet in payload.chunks(16_384) {
            let len = (packet.len() + 22).next_multiple_of(16);
            let tag = len - 20;
            self.buffer.resize(len + 2, 0);
            self.buffer[0..2].copy_from_slice(&(len as u16).to_be_bytes());
            self.buffer[2..4].copy_from_slice(&(packet.len() as u16).to_be_bytes());
            self.buffer[4..4 + packet.len()].copy_from_slice(packet);
            self.buffer[4 + packet.len()..2 + tag].fill(0);
            let digest = self.digest(&self.buffer[2..2 + tag]);
            self.buffer[2 + tag..].copy_from_slice(&digest);
            for part in self.buffer[2..].as_chunks_mut::<16>().0 {
                for (byte, iv) in part.iter_mut().zip(self.iv) {
                    *byte ^= iv;
                }
                self.cipher
                    .encrypt_block(Block::<Aes128>::from_mut_slice(part));
                self.iv.copy_from_slice(part);
            }
            writer.write_all(&self.buffer)?;
            self.seq = self.seq.wrapping_add(1);
        }
        Ok(())
    }

    pub(crate) fn read(&mut self, reader: &mut impl Read, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.start == self.end {
            let len = reader.u16()? as usize;
            if len < 32 || !len.is_multiple_of(16) {
                return Err(invalid("Mac 加密数据包长度无效。"));
            }
            self.buffer.resize(len, 0);
            reader.read_exact(&mut self.buffer)?;
            for part in self.buffer.as_chunks_mut::<16>().0 {
                let mut next_iv = [0; 16];
                next_iv.copy_from_slice(part);
                self.cipher
                    .decrypt_block(Block::<Aes128>::from_mut_slice(part));
                for (byte, iv) in part.iter_mut().zip(self.iv) {
                    *byte ^= iv;
                }
                self.iv = next_iv;
            }
            let data_len = u16::from_be_bytes([self.buffer[0], self.buffer[1]]) as usize;
            let tag = len - 20;
            let digest = self.digest(&self.buffer[..tag]);
            if !bool::from(digest.ct_eq(&self.buffer[tag..])) || data_len + 2 > tag {
                return Err(invalid("Mac 加密会话的数据校验失败。"));
            }
            self.seq = self.seq.wrapping_add(1);
            self.start = 2;
            self.end = 2 + data_len;
        }
        let count = out.len().min(self.end - self.start);
        out[..count].copy_from_slice(&self.buffer[self.start..self.start + count]);
        self.start += count;
        Ok(count)
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.iv.zeroize();
    }
}

pub(crate) struct Inbound<R> {
    pub(crate) inner: R,
    pub(crate) tunnel: Option<Tunnel>,
}

impl<R: Read> Read for Inbound<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match &mut self.tunnel {
            Some(tunnel) => tunnel.read(&mut self.inner, out),
            None => self.inner.read(out),
        }
    }
}

pub(crate) struct Outbound<W> {
    pub(crate) inner: W,
    pub(crate) tunnel: Option<Tunnel>,
}

impl<W: Write> Outbound<W> {
    pub(crate) fn send(&mut self, payload: &[u8]) -> io::Result<()> {
        match &mut self.tunnel {
            Some(tunnel) => tunnel.write(&mut self.inner, payload),
            None => self.inner.write_all(payload),
        }
    }
}
