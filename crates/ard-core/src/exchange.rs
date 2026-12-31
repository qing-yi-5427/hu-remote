/* C3/C4: AppleClipboardProtocol and AppleFileTransferProtocol interoperability
 * reference: https://github.com/burakgon/OpenScreens/tree/main/Vendor/rootshell-vnc
 * MIT License
 * Copyright (c) 2026 Rootshell LLC, Kit Knox
 * Copyright (c) 2026 Burak Goncu
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to deal
 * in the Software without restriction, including without limitation the rights
 * to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 * OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 * SOFTWARE.
 */
//! Encrypted Apple pasteboard and file exchange. The session owns a single
//! active transfer. The UI never chooses an output path on behalf of the peer.
use crate::{
    Error, StudioEvent,
    frame::Inflate,
    session::WriteGrant,
    wire::{MAX_TEXT, ReadWire, invalid},
};
use flate2::{Compression, write::ZlibEncoder};
use rand::{RngCore, rngs::OsRng};
use std::io::{self, Write};
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;
use zeroize::Zeroizing;

#[derive(Default)]
pub(crate) struct Reads(std::collections::VecDeque<ReadKind>);

enum ReadKind {
    Automatic(WriteGrant),
    Image(Instant, WriteGrant),
    Expired,
}

impl Reads {
    pub fn push(&mut self, image: bool, grant: WriteGrant) -> Result<(), Error> {
        if self.0.len() >= 64 {
            return Err(Error::QueueFull);
        }
        self.0.push_back(if image {
            ReadKind::Image(Instant::now() + Duration::from_secs(10), grant)
        } else {
            ReadKind::Automatic(grant)
        });
        Ok(())
    }
    /// Image and text requests have identical ARD wire records. A discarded
    /// body could belong to any later live pasteboard read.
    pub fn has_live(&self, now: Instant) -> bool {
        self.0.iter().any(|slot| match slot {
            ReadKind::Automatic(_) => true,
            ReadKind::Image(deadline, _) => now < *deadline,
            ReadKind::Expired => false,
        })
    }

    pub fn next_expiry(&self, now: Instant) -> Option<Duration> {
        self.0.iter().find_map(|item| match item {
            ReadKind::Image(end, _) => Some(end.saturating_duration_since(now)),
            _ => None,
        })
    }
    fn retire(&mut self, count: usize) -> usize {
        let mut missed = 0;
        for slot in self.0.iter_mut().take(count) {
            if !matches!(slot, ReadKind::Expired) {
                *slot = ReadKind::Expired;
                missed += 1;
            }
        }
        missed
    }

    pub fn cancel(&mut self) -> usize {
        self.retire(self.0.len())
    }

    pub fn expire(&mut self) -> usize {
        // UI replies are FIFO too. An earlier unanswered text request
        // cannot consume the notification for a later timed-out image.
        let first = self.0.iter().position(
            |item| matches!(item,ReadKind::Image(deadline, _) if *deadline<=Instant::now()),
        );
        first.map_or(0, |i| self.retire(i + 1))
    }

    pub fn grant(&self) -> Option<WriteGrant> {
        match self.0.front()? {
            ReadKind::Image(_, grant) | ReadKind::Automatic(grant) => Some(*grant),
            ReadKind::Expired => None,
        }
    }

    /// Inspect without consuming while the reader drains the authenticated
    /// body. A concurrent timeout or revocation may still retire this slot.
    pub fn front(&self) -> (bool, Option<bool>) {
        let image = match self.0.front() {
            Some(ReadKind::Expired) => None,
            Some(ReadKind::Image(..)) => Some(true),
            _ => Some(false),
        };
        (!self.0.is_empty(), image)
    }

    /// ARD replies carry no request nonce. Leave a tombstone after an image
    /// timeout so a late image cannot satisfy a new paste or text request.
    pub fn reply(&mut self) -> Option<bool> {
        let (_, image) = self.front();
        self.0.pop_front();
        image
    }
}

const MIB: usize = 1 << 20;
const PASTEBOARD_TEXT: &[u8] = b"public.utf8-plain-text";
pub(crate) const MAX_FILE: usize = 128 * MIB;
pub(crate) const MAX_PACKED: usize = 16 * MIB;
pub(crate) const MAX_PLAIN: usize = 32 * MIB;
const MAX_CHUNK: usize = 4 * MIB;
const TIMEOUT: Duration = Duration::from_secs(30);
const BAD_NAME: &str = "该文件名无法安全地在 Windows 和 Mac 之间传输。";
const BAD_FILE: &str = "仅支持一次传输一个不超过 128 MiB 的普通文件。";
const MALFORMED: &str = "Mac 文件传输消息格式无效。";
const ITEM_NAME: usize = 104;

fn field<'a>(data: &mut &'a [u8], max: usize) -> io::Result<&'a [u8]> {
    let len = data.u32()? as usize;
    if len > max || len > data.len() {
        return Err(invalid("剪贴板格式错误。"));
    }
    let (value, rest) = data.split_at(len);
    *data = rest;
    Ok(value)
}

fn utf16_text(bytes: &[u8], external: bool) -> Option<String> {
    // Intel and Apple silicon Macs use little-endian native UTF-16. External
    // UTF-16 defaults to big-endian. Never guess from zero bytes in CJK text.
    let (data, big) = match bytes {
        [0xfe, 0xff, rest @ ..] => (rest, true),
        [0xff, 0xfe, rest @ ..] => (rest, false),
        _ => (bytes, external),
    };
    let (units, tail) = data.as_chunks::<2>();
    if !tail.is_empty() {
        return None;
    }
    let unit = if big {
        u16::from_be_bytes
    } else {
        u16::from_le_bytes
    };
    char::decode_utf16(units.iter().copied().map(unit))
        .collect::<Result<String, _>>()
        .ok()
}

/// Select a representation of the first item. Keep alternatives borrowed
/// until we know the sender didn't also include its explicit UTF-8 text.
pub(crate) fn find_text(mut data: &[u8]) -> io::Result<Option<String>> {
    let mut wide = None;
    let mut plain = None;
    for _ in 0..data.u32()? {
        let name = field(&mut data, MAX_PLAIN)?;
        data.skip(4)?;
        for _ in 0..data.u32()? {
            field(&mut data, MAX_PLAIN)?;
            field(&mut data, MAX_PLAIN)?;
        }
        let value = field(&mut data, MAX_PLAIN)?;
        match name {
            PASTEBOARD_TEXT => return Ok(Some(String::from_utf8_lossy(value).into_owned())),
            b"public.utf16-plain-text" => wide = Some((value, false)),
            b"public.utf16-external-plain-text" => wide = Some((value, true)),
            b"public.plain-text" | b"NSStringPboardType" => plain = Some(value),
            _ => (),
        }
    }
    Ok(wide
        .and_then(|(bytes, external)| utf16_text(bytes, external))
        .or_else(|| {
            let bytes = plain?;
            match bytes {
                [0xfe, 0xff, ..] | [0xff, 0xfe, ..] => utf16_text(bytes, false),
                _ => std::str::from_utf8(bytes).ok().map(str::to_owned),
            }
        }))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Image {
    Tiff,
    Jpeg,
    Png,
}
impl Image {
    fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Tiff => "image/tiff",
        }
    }
    fn label(value: &[u8]) -> Option<Self> {
        match value {
            b"public.png" | b"image/png" => Some(Self::Png),
            b"public.jpeg" | b"image/jpeg" => Some(Self::Jpeg),
            b"public.tiff" | b"image/tiff" => Some(Self::Tiff),
            _ => None,
        }
    }
    fn detect(value: &[u8]) -> Option<Self> {
        if value.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if value.len() >= 4 && value.starts_with(b"\xff\xd8\xff") {
            Some(Self::Jpeg)
        } else if value.starts_with(b"II*\0") || value.starts_with(b"MM\0*") {
            Some(Self::Tiff)
        } else {
            None
        }
    }
}

/// Read all representations, but copy only the winning one.
pub(crate) fn find_image(mut data: &[u8]) -> io::Result<Option<StudioEvent>> {
    let mut best: Option<(Image, &[u8])> = None;
    let mut items = 0;
    while !data.is_empty() {
        items += 1;
        let count = data.u32()?;
        if items > 256 || count > 256 {
            return Err(invalid("剪贴板项目过多。"));
        }
        for _ in 0..count {
            let mut format = Image::label(field(&mut data, 4096)?);
            data.skip(4)?;
            let tags = data.u32()?;
            if tags > 64 {
                return Err(invalid("剪贴板标签过多。"));
            }
            for _ in 0..tags {
                field(&mut data, 4096)?;
                let value = field(&mut data, 4096)?;
                format = format.or_else(|| Image::label(value));
            }
            let value = field(&mut data, MAX_PLAIN)?;
            if let Some(format) = format
                && Image::detect(value) == Some(format)
                && best.is_none_or(|(prior, _)| prior < format)
            {
                best = Some((format, value));
            }
        }
    }
    Ok(best.map(|(format, value)| StudioEvent::ClipboardImage {
        mime: format.mime(),
        data: value.to_vec(),
    }))
}

/// An opaque, bounded pasteboard record suitable for construction on a
/// worker thread. Admission to a particular session still requires a fresh
/// authorization check. Encoded clipboard data is cleared when dropped.
pub struct PreparedClipboardImage(pub(crate) Zeroizing<Vec<u8>>);

impl PreparedClipboardImage {
    pub fn prepare(data: &[u8]) -> Result<Self, Error> {
        image_message(data).map(Self)
    }
}

/// Compress once before admission to the ordered input queue. The session id
/// is filled by the writer, since a reply may arrive before this write.
pub(crate) fn image_message(data: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
    if data.len() > 8 * MIB {
        return Err(Error::Input("图片超过 8 MiB。"));
    }
    let label: &[u8] = match Image::detect(data) {
        Some(Image::Png) => b"public.png",
        Some(Image::Jpeg) => b"public.jpeg",
        _ => return Err(Error::Input("发送图片支持 PNG 和 JPEG。")),
    };
    let bytes = pasteboard_message(0, label, data, Compression::default())?;
    if bytes.len() - 16 > 7 * MIB {
        return Err(Error::Input("压缩后的图片超过 7 MiB。"));
    }
    Ok(bytes)
}

pub(crate) fn text_message(id: u32, text: &str) -> io::Result<Zeroizing<Vec<u8>>> {
    if text.len() > MAX_TEXT {
        return Err(invalid("剪贴板文本超过 1 MiB。"));
    }
    // Level 7 enables zlib-rs's longer match search. Level 6 still uses
    // twice as many bytes as the v0.3.5 deflator for long repeated text.
    pasteboard_message(id, PASTEBOARD_TEXT, text.as_bytes(), Compression::new(7))
}

// Both callers bound the data before compression. Stream directly from the
// borrowed UTF-8 or image into the final message, keeping no plaintext copy.
fn pasteboard_message(
    id: u32,
    label: &[u8],
    data: &[u8],
    compression: Compression,
) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(vec![0; 16]);
    let mut encoder = ZlibEncoder::new(&mut *bytes, compression);
    encoder.write_all(&1u32.to_be_bytes())?;
    encoder.write_all(&(label.len() as u32).to_be_bytes())?;
    encoder.write_all(label)?;
    encoder.write_all(&[0; 8])?;
    encoder.write_all(&(data.len() as u32).to_be_bytes())?;
    encoder.write_all(data)?;
    // Native text records end on a sync-flush boundary, as in the original
    // viewer. Images keep their independent, terminated zlib stream.
    if label == PASTEBOARD_TEXT {
        encoder.flush_finish()?;
    } else {
        encoder.finish()?;
    }
    let size = bytes.len() - 16;
    bytes[0] = 31;
    bytes[4..8].copy_from_slice(&id.to_be_bytes());
    bytes[8..12].copy_from_slice(&((20 + label.len() + data.len()) as u32).to_be_bytes());
    bytes[12..16].copy_from_slice(&(size as u32).to_be_bytes());
    Ok(bytes)
}

fn leaf(value: &str) -> Result<&str, &'static str> {
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if value.is_empty()
        || value.len() > 255
        || value.ends_with(['.', ' '])
        || value.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
        || value.chars().any(|ch| ch < ' ')
        || matches!(stem.as_str(), "CON" | "AUX" | "PRN" | "NUL")
        || matches!(
            stem.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
    {
        Err(BAD_NAME)
    } else {
        Ok(value)
    }
}

fn check_path(path: &str) -> Result<(), Error> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.len() > 1279
        || path.chars().any(|ch| ch < ' ' || ch == '\\')
        || path.split('/').any(|p| matches!(p, "." | ".."))
    {
        Err(Error::Input("请输入有效的 Mac 绝对路径。"))
    } else {
        Ok(())
    }
}

fn message(cmd: u16, id: u32, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; 14 + len];
    bytes[0] = 34;
    bytes[2..6].copy_from_slice(&((len + 8) as u32).to_be_bytes());
    bytes[6..8].copy_from_slice(&1u16.to_be_bytes());
    bytes[8..10].copy_from_slice(&cmd.to_be_bytes());
    bytes[10..14].copy_from_slice(&id.to_be_bytes());
    bytes
}

fn begin(id: u32, path: &str, upload: bool) -> Vec<u8> {
    let mut b = message(if upload { 2 } else { 1 }, id, 11 + path.len());
    b[17] = u8::from(!upload);
    b[20..24].copy_from_slice(&(path.len() as u32).to_be_bytes());
    b[24..24 + path.len()].copy_from_slice(path.as_bytes());
    b
}

fn upload_header(id: u32, folder: &str, name: &str, len: u64, seconds: u64) -> Vec<u8> {
    let mut bytes = begin(id, folder, true);
    let mut summary = message(100, id, 52);
    for (offset, value) in [(8, len), (16, len), (24, 1), (32, 1)] {
        summary[14 + offset..22 + offset].copy_from_slice(&value.to_be_bytes());
    }
    bytes.extend(summary);
    let mut item = message(101, id, 105 + name.len());
    let b = &mut item[14..];
    b[0] = 1;
    b[42..50].copy_from_slice(&len.to_be_bytes());
    // Macintosh epoch. The wire carries a 48-bit unsigned integer.
    let stamp = seconds
        .saturating_add(2_082_844_800)
        .min((1u64 << 48) - 1)
        .to_be_bytes();
    for offset in [50, 58, 66, 74] {
        b[offset..offset + 6].copy_from_slice(&stamp[2..]);
    }
    b[94..96].copy_from_slice(&0o100644u16.to_be_bytes());
    b[100..102].copy_from_slice(&(name.len() as u16).to_be_bytes());
    b[104..104 + name.len()].copy_from_slice(name.as_bytes());
    bytes.extend(item);
    bytes
}

mod download;
mod upload;
use download::Staging;
pub use download::{DownloadReceipt, DownloadToken};
use upload::Upload;

#[derive(Default)]
struct Download {
    data: Vec<u8>,
    staging: Option<Box<Staging>>,
    complete: bool,
    name: Option<String>,
    file_size: usize,
    total: usize,
    received: usize,
    inflate: Option<Inflate>,
}

enum Direction {
    Upload(Upload),
    Download(Download),
}

#[derive(Clone, Copy, PartialEq)]
enum Sent {
    Nothing,
    Request,
    UploadComplete,
}

pub(crate) struct Job {
    pub id: u32,
    grant: Option<WriteGrant>,
    sent: Sent,
    name: String,
    first: Option<Vec<u8>>,
    deadline: Instant,
    direction: Direction,
}

pub(crate) enum Step {
    Send(Vec<u8>, Option<StudioEvent>),
    Wait(Duration),
    Fail(&'static str),
}

fn id() -> Result<u32, Error> {
    let mut b = [0; 4];
    OsRng.try_fill_bytes(&mut b).map_err(io::Error::other)?;
    Ok(u32::from_ne_bytes(b).max(1))
}

impl Job {
    pub fn bind(&mut self, grant: WriteGrant) {
        self.grant = Some(grant);
    }

    pub fn authorized(&self, shared: &crate::session::Shared) -> bool {
        self.grant.is_some_and(|g| g.valid(shared))
    }

    pub fn upload(
        name: String,
        folder: String,
        data: Vec<u8>,
        seconds: u64,
    ) -> Result<Self, Error> {
        Self::new_upload(name, folder, Upload::memory(data), seconds)
    }

    pub fn upload_reader(
        name: String,
        folder: String,
        size: u64,
        seconds: u64,
        reader: impl io::Read + Send + 'static,
    ) -> Result<Self, Error> {
        if size > MAX_FILE as u64 {
            return Err(Error::Input(BAD_FILE));
        }
        Self::new_upload(
            name,
            folder,
            Upload::reader(size as usize, Box::new(reader)),
            seconds,
        )
    }

    pub fn activate(&mut self, wake: impl Fn() + Send + 'static) -> io::Result<()> {
        match &mut self.direction {
            Direction::Upload(up) => up.activate(self.id, wake)?,
            Direction::Download(down) => {
                if let Some(stage) = down.staging.as_mut() {
                    stage.activate(wake)?;
                }
            }
        }
        Ok(())
    }

    fn new_upload(
        name: String,
        folder: String,
        source: Upload,
        seconds: u64,
    ) -> Result<Self, Error> {
        leaf(&name).map_err(Error::Input)?;
        check_path(&folder)?;
        if source.size() > MAX_FILE {
            return Err(Error::Input(BAD_FILE));
        }
        let id = id()?;
        Ok(Self {
            id,
            grant: None,
            sent: Sent::Nothing,
            first: Some(upload_header(
                id,
                &folder,
                &name,
                source.size() as u64,
                seconds,
            )),
            name,
            deadline: Instant::now() + TIMEOUT,
            direction: Direction::Upload(source),
        })
    }

    pub fn download(path: String) -> Result<Self, Error> {
        Self::new_download(path, None)
    }

    pub fn download_writer<W: Write + Send + 'static>(
        path: String,
        stage: W,
    ) -> Result<(Self, DownloadReceipt<W>), Error> {
        let (staging, receipt) = Staging::new(stage);
        Ok((Self::new_download(path, Some(Box::new(staging)))?, receipt))
    }

    fn new_download(path: String, staging: Option<Box<Staging>>) -> Result<Self, Error> {
        check_path(&path)?;
        let name = leaf(path.rsplit('/').next().unwrap_or_default())
            .map_err(Error::Input)?
            .to_owned();
        let id = id()?;
        Ok(Self {
            id,
            grant: None,
            sent: Sent::Nothing,
            name,
            first: Some(begin(id, &path, false)),
            deadline: Instant::now() + TIMEOUT,
            direction: Direction::Download(Download {
                staging,
                ..Default::default()
            }),
        })
    }

    pub fn cancel_staging(&self) {
        if let Direction::Download(down) = &self.direction
            && let Some(stage) = down.staging.as_ref()
        {
            stage.cancel();
        }
    }

    pub fn staging_ready(&mut self, now: Instant) -> Result<Option<DownloadToken>, &'static str> {
        if now < self.deadline
            && let Direction::Download(down) = &mut self.direction
            && let Some(stage) = down.staging.as_mut()
        {
            return stage.poll();
        }
        Ok(None)
    }

    /// Only the active job may match a writer notification. A stale
    /// completion never cancels or consumes a replacement request.
    pub fn publish_staging(&mut self, token: DownloadToken, writable: bool) -> Option<StudioEvent> {
        let Direction::Download(down) = &mut self.direction else {
            return None;
        };
        let stage = down.staging.as_mut()?;
        if !down.complete || stage.token() != token {
            return None;
        }
        if !writable {
            stage.cancel();
        }
        match stage.publish(token) {
            Ok(()) => Some(StudioEvent::DownloadReady {
                name: down.name.take().expect("verified file name"),
                token,
                size: down.file_size as u64,
            }),
            Err(reason) => Some(StudioEvent::TransferError(reason.to_owned())),
        }
    }

    // Only a successful writer owns these transitions. Preparing or
    // dequeuing a record does not make an early acknowledgement valid.
    pub fn did_send(&mut self) {
        self.sent = if matches!(&self.direction,Direction::Upload(up) if up.finished()) {
            Sent::UploadComplete
        } else {
            Sent::Request
        };
    }

    pub fn remote_cancel(&self) -> Option<Vec<u8>> {
        (self.sent != Sent::Nothing).then(|| self.cancel())
    }

    pub fn cancel(&self) -> Vec<u8> {
        message(5, self.id, 0)
    }

    /// One 32 KiB file packet per turn. Pointer/key releases always get an
    /// opportunity to run before the next chunk, with no unbounded queue.
    pub fn next(&mut self, now: Instant) -> Step {
        if now >= self.deadline {
            return Step::Fail("Mac 未确认文件传输，操作超时。");
        }
        if let Some(header) = self.first.take() {
            self.deadline = now + TIMEOUT;
            return Step::Send(header, None);
        }
        if let Direction::Upload(up) = &mut self.direction {
            let step = up.next(self.id, self.deadline - now);
            if matches!(step, Step::Send(..)) {
                self.deadline = now + TIMEOUT;
            }
            return step;
        }
        Step::Wait(self.deadline - now)
    }

    /// Record is already bounded to 1 MiB and consumed in its entirety.
    /// Other transfer ids, including late acknowledgements, do not extend
    /// the active request's deadline.
    pub fn receive(&mut self, mut record: &[u8]) -> Result<Option<StudioEvent>, &'static str> {
        let version = record.u16().map_err(|_| MALFORMED)?;
        let command = record.u16().map_err(|_| MALFORMED)?;
        if record.u32().map_err(|_| MALFORMED)? != self.id {
            return Ok(None);
        }
        if self.sent == Sent::Nothing {
            return Ok(None);
        }
        if version != 1 || self.first.is_some() {
            return Err(MALFORMED);
        }
        match &mut self.direction {
            Direction::Upload(_) => {
                if command != 200 {
                    return Ok(None);
                }
                let status = record.u16().map_err(|_| MALFORMED)?;
                if status != 0 {
                    return Err("Mac 没有保存文件。");
                }
                if self.sent != Sent::UploadComplete {
                    return Err("Mac 提前结束了上传。");
                }
                let len = if record.is_empty() {
                    0
                } else {
                    record.u16().map_err(|_| MALFORMED)? as usize
                };
                let name = if len == 0 {
                    self.name.clone()
                } else {
                    leaf(
                        std::str::from_utf8(record.get(..len).ok_or(MALFORMED)?)
                            .map_err(|_| BAD_NAME)?,
                    )?
                    .to_owned()
                };
                Ok(Some(StudioEvent::Uploaded(name)))
            }
            Direction::Download(down) => {
                if down.complete {
                    return Ok(None);
                }
                let result = down.consume(command, record, &self.name)?;
                if (100..=104).contains(&command) {
                    self.deadline = Instant::now() + TIMEOUT;
                }
                Ok(result)
            }
        }
    }
}

impl Download {
    fn consume(
        &mut self,
        cmd: u16,
        body: &[u8],
        expected: &str,
    ) -> Result<Option<StudioEvent>, &'static str> {
        let word = |at: usize| -> Result<u64, &'static str> {
            Ok(u64::from_be_bytes(
                body.get(at..at + 8).ok_or(MALFORMED)?.try_into().unwrap(),
            ))
        };
        // A memory-backed job is already removed when 104 arrives. During
        // asynchronous flush the same id must not reopen a completed file.
        if self.complete {
            return Ok(None);
        }
        match cmd {
            100 => {
                if word(8)? > MAX_FILE as u64 || word(24)? > 1 || word(40)? > 0 {
                    return Err(BAD_FILE);
                }
            }
            101 => {
                if self.name.is_some() || body.len() < 104 || body[0] != 1 || body[92..94] != [0, 0]
                {
                    return Err(BAD_FILE);
                }
                let n = u16::from_be_bytes([body[100], body[101]]) as usize;
                let bytes = body.get(ITEM_NAME..ITEM_NAME + n).ok_or(BAD_NAME)?;
                let name = leaf(std::str::from_utf8(bytes).map_err(|_| BAD_NAME)?)?;
                if !name.nfc().eq(expected.nfc()) {
                    return Err("Mac 返回的文件与所选路径不符。");
                }
                let size = word(42)?;
                let total = size.checked_add(word(34)?).ok_or(BAD_FILE)?;
                if total > MAX_FILE as u64 {
                    return Err(BAD_FILE);
                }
                self.file_size = size as usize;
                self.total = total as usize;
                self.name = Some(name.to_owned());
            }
            102 | 103 => {
                if self.name.is_none() {
                    return Err("Mac 在文件信息之前发送了数据。");
                }
                let mut chunk = body;
                let data = if cmd == 102 {
                    let n = chunk.u32().map_err(|_| MALFORMED)? as usize;
                    if n != chunk.len() {
                        return Err(MALFORMED);
                    }
                    chunk
                } else {
                    chunk.skip(2).map_err(|_| MALFORMED)?;
                    let plain = chunk.u32().map_err(|_| MALFORMED)? as usize;
                    let packed = chunk.u32().map_err(|_| MALFORMED)? as usize;
                    if plain > MAX_CHUNK
                        || packed != chunk.len()
                        || plain > self.total - self.received
                    {
                        return Err(MALFORMED);
                    }
                    let inflater = self.inflate.get_or_insert_with(Inflate::new);
                    inflater.expand(chunk, plain).map_err(|_| MALFORMED)?;
                    if inflater.output().len() != plain {
                        return Err(MALFORMED);
                    }
                    inflater.output()
                };
                if data.len() > self.total - self.received {
                    return Err("Mac 发送了多余的文件数据。");
                }
                // Resource fork bytes are counted for protocol completeness.
                // Only the regular file's data fork is returned to the caller.
                let copy = data.len().min(self.file_size.saturating_sub(self.received));
                if let Some(stage) = &self.staging {
                    stage.push(&data[..copy])?;
                } else {
                    // EventQueue accounts for allocation capacity. Vec's normal
                    // doubling can exceed the accepted file length on the final
                    // fragment (e.g. 128 MiB delivered in 32,767-byte chunks).
                    let required = self.data.len() + copy;
                    if required > self.data.capacity() {
                        // Grow incrementally until a whole maximum-size chunk
                        // has arrived. Reserve the rest once, avoiding a final
                        // 64 MiB + 128 MiB transient allocation on large files.
                        let capacity = if self.data.len() >= MAX_CHUNK {
                            self.file_size
                        } else {
                            (self.data.capacity() * 2)
                                .max(required)
                                .max(32 * 1024)
                                .min(self.file_size)
                        };
                        self.data
                            .try_reserve_exact(capacity - self.data.len())
                            .map_err(|_| "文件接收内存不足。")?;
                    }
                    self.data.extend_from_slice(&data[..copy]);
                }
                self.received += data.len();
                return Ok(Some(StudioEvent::TransferProgress {
                    done: self.received as u64,
                    total: self.total as u64,
                }));
            }
            104 => {
                if (!body.is_empty() && body.get(..4) != Some(&[0; 4]))
                    || self.received != self.total
                    || (self.staging.is_none() && self.data.len() != self.file_size)
                {
                    return Err("Mac 没有完整发送所选文件。");
                }
                if self.name.is_none() {
                    return Err(BAD_FILE);
                }
                self.complete = true;
                if let Some(stage) = &self.staging {
                    stage.finish();
                    return Ok(None);
                }
                let name = self.name.take().ok_or(BAD_FILE)?;
                return Ok(Some(StudioEvent::Downloaded {
                    name,
                    data: std::mem::take(&mut self.data),
                }));
            }
            _ => (),
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    const ID: u32 = 0x10203040;
    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
    #[test]
    fn text_pasteboard_boundaries_headers_and_inflation_budget() {
        let sample = "Hu Remote 0　合成剪贴板测试\n模拟数据 ⌘🌙\n";
        let mut full = sample.repeat(MAX_TEXT / sample.len());
        while full.len() < MAX_TEXT {
            full.push('x');
        }
        assert_eq!(full.len(), MAX_TEXT);
        for text in ["", "a\0b\r\n中🌙", full.as_str()] {
            let bytes = text_message(ID, text).unwrap();
            assert!(bytes.ends_with(&[0, 0, 0xff, 0xff]));
            assert_eq!(&bytes[..4], &[31, 0, 0, 0]);
            assert_eq!(&bytes[4..8], &ID.to_be_bytes());
            let size = 20 + PASTEBOARD_TEXT.len() + text.len();
            assert_eq!(&bytes[8..12], &(size as u32).to_be_bytes());
            assert_eq!(&bytes[12..16], &((bytes.len() - 16) as u32).to_be_bytes());
            let mut inflater = Inflate::new();
            inflater.expand(&bytes[16..], size).unwrap();
            let data = inflater.output();
            assert_eq!(data.len(), size);
            assert_eq!(&data[..4], &1_u32.to_be_bytes());
            assert_eq!(&data[4..8], &(PASTEBOARD_TEXT.len() as u32).to_be_bytes());
            assert_eq!(&data[8..size - text.len() - 12], PASTEBOARD_TEXT);
            assert_eq!(
                &data[size - text.len() - 12..size - text.len() - 4],
                &[0; 8]
            );
            assert_eq!(
                &data[size - text.len() - 4..size - text.len()],
                &(text.len() as u32).to_be_bytes()
            );
            assert_eq!(&data[size - text.len()..], text.as_bytes());
            assert!(Inflate::new().expand(&bytes[16..], size - 1).is_err());
            if text.len() == MAX_TEXT {
                // v0.3.5 uses about 3.2 KiB. Leave room for valid DEFLATE
                // variation while rejecting the old 12 KiB wire regression.
                assert!(bytes.len() <= 4 * 1024);
            }
        }
        full.push('x');
        assert!(text_message(ID, &full).is_err());
    }

    #[test]
    fn image_pasteboard_preserves_raw_and_compressed_limits() {
        use rand::{SeedableRng, rngs::StdRng};
        let mut data = vec![0; 8 * MIB];
        data[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        let packet = image_message(&data).unwrap();
        assert_eq!(&packet[..8], &[31, 0, 0, 0, 0, 0, 0, 0]);
        data.push(0);
        assert!(matches!(
            image_message(&data),
            Err(Error::Input("图片超过 8 MiB。"))
        ));
        data.truncate(7 * MIB);
        StdRng::seed_from_u64(7).fill_bytes(&mut data[8..]);
        assert!(matches!(
            image_message(&data),
            Err(Error::Input("压缩后的图片超过 7 MiB。"))
        ));
    }

    #[test]
    fn matches_v035_upload_download_and_inflated_pasteboard() {
        let mut examples = 0;
        for line in include_str!("exchange-reference.txt").lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            match fields[0] {
                "image" => {
                    let data = hex(fields[1]);
                    let packet = image_message(&data).unwrap();
                    let mut inflater = Inflate::new();
                    inflater.expand(&packet[16..], MAX_PLAIN).unwrap();
                    assert_eq!(inflater.output(), hex(fields[2]));
                    assert!(
                        matches!(find_image(inflater.output()).unwrap(),Some(StudioEvent::ClipboardImage{data:ref value,..}) if *value==data)
                    );
                }
                "download" => assert_eq!(begin(ID, "/Users/QA/互-test.txt", false), hex(fields[1])),
                "upload" => {
                    let n = fields[1].parse::<usize>().unwrap();
                    let mut job = Job::upload(
                        "互-test.txt".into(),
                        "/Users/QA/Downloads".into(),
                        vec![42; n],
                        1733333333,
                    )
                    .unwrap();
                    let mut hash = Sha256::new();
                    while let Step::Send(mut bytes, _) = job.next(Instant::now()) {
                        job.did_send();
                        let mut at = 0;
                        while at < bytes.len() {
                            bytes[at + 10..at + 14].copy_from_slice(&ID.to_be_bytes());
                            at += 6 + u32::from_be_bytes(bytes[at + 2..at + 6].try_into().unwrap())
                                as usize;
                        }
                        hash.update(bytes);
                    }
                    assert_eq!(format!("{:x}", hash.finalize()), fields[2]);
                    let ack = message(200, job.id, 4);
                    assert!(
                        matches!(job.receive(&ack[6..]),Ok(Some(StudioEvent::Uploaded(ref name))) if name=="互-test.txt")
                    );
                }
                _ => panic!("unknown vector"),
            }
            examples += 1;
        }
        assert_eq!(examples, 10);
    }

    fn file_record(name: &str, size: u64, resource: u64) -> Vec<u8> {
        let mut body = vec![0; 105 + name.len()];
        body[0] = 1;
        body[34..42].copy_from_slice(&resource.to_be_bytes());
        body[42..50].copy_from_slice(&size.to_be_bytes());
        body[100..102].copy_from_slice(&(name.len() as u16).to_be_bytes());
        body[104..104 + name.len()].copy_from_slice(name.as_bytes());
        body
    }

    #[test]
    fn irregular_chunks_fit_the_file_event_capacity_without_preallocating_untrusted_lengths() {
        let mut down = Download::default();
        let name = "odd.bin";
        let n = 2 * MIB;
        down.consume(101, &file_record(name, n as u64, 0), name)
            .unwrap();
        assert_eq!(down.data.capacity(), 0);
        let mut total = 0;
        while total < n {
            let len = 32_767.min(n - total);
            let mut part = (len as u32).to_be_bytes().to_vec();
            part.resize(len + 4, 45);
            down.consume(102, &part, name).unwrap();
            assert!(down.data.capacity() <= n);
            total += len;
        }
        let Some(StudioEvent::Downloaded { data, .. }) = down.consume(104, &[], name).unwrap()
        else {
            panic!("missing download")
        };
        assert!(data.len() == n && data.capacity() <= n && data.iter().all(|&v| v == 45));
    }

    #[test]
    fn download_handles_decomposed_filenames_and_distinguishes_resource_forks() {
        let mut down = Download::default();
        let expected = "café.txt";
        assert!(
            down.consume(101, &file_record("cafe\u{301}.txt", 6, 3), expected)
                .is_ok()
        );
        assert!(down.consume(102, b"\0\0\0\x03abc", expected).is_ok());
        assert!(down.consume(104, &[], expected).is_err());
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(b"defXYZ").unwrap();
        let packed = z.finish().unwrap();
        let mut chunk = vec![0, 0, 0, 0, 0, 6];
        chunk.extend_from_slice(&(packed.len() as u32).to_be_bytes());
        chunk.extend_from_slice(&packed);
        assert!(matches!(
            down.consume(103, &chunk, expected),
            Ok(Some(StudioEvent::TransferProgress { done: 9, total: 9 }))
        ));
        assert!(
            matches!(down.consume(104,&[],expected),Ok(Some(StudioEvent::Downloaded{ref data,..})) if data==b"abcdef")
        );
    }

    #[test]
    fn rejects_unsafe_names_bad_paths_oversize_streams_and_early_acks() {
        for path in [
            "relative",
            "//x",
            "/x/../file",
            "/x/./file",
            "/x/CON.txt",
            "/x/LPT1",
            "/x/file. ",
            "/x/file:stream",
            "/x/",
            "/x\\file",
        ] {
            assert!(Job::download(path.into()).is_err(), "{path}");
        }
        let mut d = Download::default();
        for data in [
            file_record("x", u64::MAX, 1),
            file_record("x", MAX_FILE as u64, 1),
            file_record("y", 1, 0),
        ] {
            assert!(d.consume(101, &data, "x").is_err());
        }
        assert!(d.consume(102, b"\0\0\0\x01x", "x").is_err());
        assert!(
            d.consume(101, &file_record("x", MAX_FILE as u64, 0), "x")
                .is_ok()
        );
        assert_eq!(d.data.capacity(), 0);
        assert!(
            d.consume(103, &[0, 0, 0, 64, 0, 1, 0, 0, 0, 0], "x")
                .is_err()
        );
        let mut job = Job::upload("x".into(), "/".into(), vec![0; 16], 1).unwrap();
        assert!(matches!(job.next(Instant::now()), Step::Send(..)));
        assert!(job.remote_cancel().is_none());
        job.did_send();
        let other = message(200, job.id.wrapping_add(1), 4);
        assert!(matches!(job.receive(&other[6..]), Ok(None)));
        let own = message(200, job.id, 4);
        assert!(job.receive(&own[6..]).is_err());
        assert!(matches!(job.next(Instant::now() + TIMEOUT), Step::Fail(_)));
        assert_eq!(job.cancel(), message(5, job.id, 0));
        assert!(matches!(job.next(Instant::now()), Step::Send(..)));
        job.did_send();
        assert!(matches!(job.next(Instant::now()), Step::Send(..)));
        // The 104 packet exists, but hasn't been sent yet.
        assert!(job.receive(&own[6..]).is_err());
        job.did_send();
        assert!(matches!(
            job.receive(&own[6..]),
            Ok(Some(StudioEvent::Uploaded(_)))
        ));
    }

    #[test]
    fn missing_image_reply_leaves_the_live_request_waiting_for_a_distinct_response() {
        let mut reads = Reads::default();
        reads
            .0
            .push_back(ReadKind::Image(Instant::now(), WriteGrant::default()));
        assert!(!reads.has_live(Instant::now()));
        assert_eq!(reads.expire(), 1);
        assert!(!reads.has_live(Instant::now()));
        reads.push(false, WriteGrant::default()).unwrap();
        assert!(reads.has_live(Instant::now()));
        // The peer skipped the image reply. Reject the ambiguous reply,
        // preserving the live text slot and its original position.
        assert_eq!(reads.reply(), None);
        assert_eq!(reads.front(), (true, Some(false)));
        assert_eq!(reads.reply(), Some(false));
        assert_eq!(reads.front(), (false, Some(false)));
    }

    #[test]
    fn image_priority_validation_and_timeout_preserve_reply_order() {
        let mut data = vec![];
        for line in include_str!("exchange-reference.txt")
            .lines()
            .filter(|s| s.starts_with("image "))
        {
            data.extend(hex(line.split_whitespace().nth(2).unwrap()));
        }
        assert!(matches!(
            find_image(&data),
            Ok(Some(StudioEvent::ClipboardImage {
                mime: "image/png",
                ..
            }))
        ));
        data.pop();
        assert!(find_image(&data).is_err());
        assert!(image_message(b"not an image").is_err());
        let mut reads = Reads::default();
        reads
            .0
            .push_back(ReadKind::Image(Instant::now(), WriteGrant::default()));
        reads.push(false, WriteGrant::default()).unwrap();
        reads.push(true, WriteGrant::default()).unwrap();
        assert_eq!(reads.expire(), 1);
        assert_eq!(reads.reply(), None);
        assert_eq!(reads.reply(), Some(false));
        assert_eq!(reads.reply(), Some(true));
        reads.push(false, WriteGrant::default()).unwrap();
        reads
            .0
            .push_back(ReadKind::Image(Instant::now(), WriteGrant::default()));
        reads.push(false, WriteGrant::default()).unwrap();
        assert_eq!(reads.front(), (true, Some(false)));
        assert_eq!(reads.expire(), 2);
        assert_eq!(reads.expire(), 0);
        assert_eq!(reads.reply(), None);
        assert_eq!(reads.reply(), None);
        assert_eq!(reads.reply(), Some(false));
        assert_eq!(reads.front(), (false, Some(false)));
    }
}
