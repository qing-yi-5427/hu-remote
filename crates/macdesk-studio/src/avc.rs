use std::{collections::BTreeSet, ptr, slice};

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bytes::Bytes;
use openh264::decoder::Decoder;
use openh264_sys2::{SBufferInfo, dsFramePending, videoFormatI420};

use crate::picture_buffer::PictureBuffers;

const MAX_PENDING: usize = 64;
const MAX_PIXELS: usize = 8_388_608;
const MAX_WIRE_TIMESTAMP: u64 = (1 << 53) - 1;

struct AvcDecoder {
    decoder: Decoder,
    pending: BTreeSet<u64>,
    started: bool,
    pictures: PictureBuffers<1>,
}

#[derive(Debug, PartialEq, Eq)]
enum DecodeFailure {
    Codec,
    InvalidPicture,
}

#[derive(Debug, PartialEq, Eq)]
struct Submission {
    reply: Option<Bytes>,
    buffered: Option<u64>,
}

impl AvcDecoder {
    fn new() -> Result<Self, openh264::Error> {
        Ok(Self {
            decoder: Decoder::new()?,
            pending: BTreeSet::new(),
            started: false,
            pictures: PictureBuffers::default(),
        })
    }

    fn submit(&mut self, bytes: &[u8]) -> Result<Submission, DecodeFailure> {
        let (timestamp, body) = bytes
            .split_at_checked(8)
            .ok_or(DecodeFailure::InvalidPicture)?;
        let stamp = f64::from_be_bytes(
            timestamp
                .try_into()
                .map_err(|_| DecodeFailure::InvalidPicture)?,
        );
        let (&flags, packet) = body.split_first().ok_or(DecodeFailure::InvalidPicture)?;
        if flags > 1
            || !(0.0..=MAX_WIRE_TIMESTAMP as f64).contains(&stamp)
            || stamp.fract() != 0.0
            || packet.is_empty()
        {
            return Err(DecodeFailure::InvalidPicture);
        }
        // Reserve zero for OpenH264's unset timestamp. Tokens fit exactly in
        // u64, and the DON sent to the browser still fits exactly in f64.
        let token = stamp as u64 + 1;
        let skip_startup_error = !self.started && self.pending.is_empty();
        if self.pending.len() >= MAX_PENDING || !self.pending.insert(token) {
            return Err(DecodeFailure::InvalidPicture);
        }
        let reply = match self.receive(Some((token, packet))) {
            Ok(None) if flags == 1 && !self.started && self.pending.len() == 1 => {
                // The first picture of an implicit-order, low-delay stream
                // may be available before the next packet. Once references
                // are in use, let the decoder manage its output queue.
                self.receive(None)
            }
            Err(DecodeFailure::Codec) if skip_startup_error => {
                // Some Apple streams start on an undecodable non-IDR picture.
                self.pending.remove(&token);
                Ok(Some(Bytes::copy_from_slice(&encode_timestamp(token))))
            }
            result => result,
        }?;
        Ok(Submission {
            reply,
            buffered: self.pending.contains(&token).then_some(token),
        })
    }

    fn receive(&mut self, input: Option<(u64, &[u8])>) -> Result<Option<Bytes>, DecodeFailure> {
        let mut planes = [ptr::null_mut(); 3];
        let mut info = SBufferInfo::default();
        let status = if let Some((token, packet)) = input {
            let length = i32::try_from(packet.len()).map_err(|_| DecodeFailure::InvalidPicture)?;
            info.uiInBsTimeStamp = token;
            // SAFETY: The decoder owns its initialized context. The input
            // and the two writable outputs live until the call returns.
            unsafe {
                self.decoder.raw_api().decode_frame_no_delay(
                    packet.as_ptr(),
                    length,
                    planes.as_mut_ptr(),
                    &mut info,
                )
            }
        } else {
            // SAFETY: As above, with no input. The caller establishes when flushing is safe.
            unsafe {
                self.decoder
                    .raw_api()
                    .flush_frame(planes.as_mut_ptr(), &mut info)
            }
        };
        if status != 0 && !(status == dsFramePending && info.iBufferStatus == 0) {
            return Err(DecodeFailure::Codec);
        }
        if info.iBufferStatus == 0 {
            return Ok(None);
        }
        let token = info.uiOutYuvTimeStamp;
        if info.iBufferStatus != 1 || info.pDst != planes || !self.pending.remove(&token) {
            return Err(DecodeFailure::InvalidPicture);
        }
        // SAFETY: A ready frame means OpenH264 populated the union's I420 buffer descriptor.
        let system = unsafe { info.UsrData.sSystemBuffer };
        let w = usize::try_from(system.iWidth).map_err(|_| DecodeFailure::InvalidPicture)?;
        let h = usize::try_from(system.iHeight).map_err(|_| DecodeFailure::InvalidPicture)?;
        if system.iFormat != videoFormatI420
            || w == 0
            || h == 0
            || w > u16::MAX as usize
            || h > u16::MAX as usize
            || (w | h) & 1 != 0
            || w.checked_mul(h).is_none_or(|pixels| pixels > MAX_PIXELS)
        {
            return Err(DecodeFailure::InvalidPicture);
        }
        let mut reply = self
            .pictures
            .allocate(12 + w * h * 3 / 2)
            .map_err(|_| DecodeFailure::InvalidPicture)?;
        reply.extend_from_slice(&encode_timestamp(token));
        reply.extend_from_slice(&(w as u16).to_be_bytes());
        reply.extend_from_slice(&(h as u16).to_be_bytes());
        for (plane, stride, width, height) in [
            (planes[0], system.iStride[0], w, h),
            (planes[1], system.iStride[1], w / 2, h / 2),
            (planes[2], system.iStride[1], w / 2, h / 2),
        ] {
            let stride = usize::try_from(stride).map_err(|_| DecodeFailure::InvalidPicture)?;
            let end = (height - 1)
                .checked_mul(stride)
                .and_then(|offset| offset.checked_add(width))
                .filter(|end| *end <= isize::MAX as usize)
                .ok_or(DecodeFailure::InvalidPicture)?;
            if stride < width || plane.is_null() {
                return Err(DecodeFailure::InvalidPicture);
            }
            // SAFETY: DecodeFrameNoDelay/FlushFrame just returned ready planes
            // with these visible dimensions and strides. Borrow only through
            // the last visible pixel, and copy before the next decoder call.
            let pixels = unsafe { slice::from_raw_parts(plane, end) };
            for row in pixels.chunks(stride) {
                reply.extend_from_slice(&row[..width]);
            }
        }
        self.started = true;
        let reply = reply.freeze();
        self.pictures.remember(&reply);
        Ok(Some(reply))
    }
}

fn encode_timestamp(token: u64) -> [u8; 8] {
    ((token - 1) as f64).to_be_bytes()
}

async fn drain(ws: &mut WebSocket, mut decoder: AvcDecoder) -> Result<(), ()> {
    // At most one frame per pending input. Copy and send each separately so
    // even an idle, slow caller cannot accumulate an entire decoded stream.
    for _ in 0..decoder.pending.len() {
        let (next, reply) = tokio::task::spawn_blocking(move || {
            let result = decoder.receive(None);
            (decoder, result)
        })
        .await
        .map_err(|_| ())?;
        decoder = next;
        let Some(payload) = reply.map_err(|_| ())? else {
            break;
        };
        ws.send(Message::Binary(payload)).await.map_err(|_| ())?;
    }
    for token in decoder.pending {
        ws.send(Message::Binary(encode_timestamp(token).to_vec().into()))
            .await
            .map_err(|_| ())?;
    }
    ws.send(Message::Text("drained".into()))
        .await
        .map_err(|_| ())
}

pub async fn serve(mut ws: WebSocket) {
    let Ok(mut decoder) = AvcDecoder::new() else {
        return;
    };
    while let Some(Ok(message)) = ws.recv().await {
        match message {
            Message::Binary(data) => {
                let result = tokio::task::spawn_blocking(move || {
                    let reply = decoder.submit(&data);
                    (decoder, reply)
                })
                .await;
                let Ok((next, reply)) = result else { break };
                decoder = next;
                let Ok(Submission { reply, buffered }) = reply else {
                    break;
                };
                if let Some(payload) = reply
                    && ws.send(Message::Binary(payload)).await.is_err()
                {
                    return;
                }
                if let Some(token) = buffered {
                    // A nine-byte reply confirms the codec received the access unit
                    // and is holding it for picture reordering. Eight bytes is a skip.
                    let mut ack = [0; 9];
                    ack[..8].copy_from_slice(&encode_timestamp(token));
                    if ws.send(Message::Binary(ack.to_vec().into())).await.is_err() {
                        return;
                    }
                }
            }
            Message::Text(text) if text == "drain" => {
                if drain(&mut ws, decoder).await.is_ok() {
                    return;
                }
                break;
            }
            Message::Close(_) => return,
            _ => {}
        }
    }
    let _ = ws
        .send(Message::Close(Some(CloseFrame {
            code: 1011,
            reason: "Invalid AVC picture".into(),
        })))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_references_can_skip_only_before_any_picture_is_accepted() {
        let mut decoder = AvcDecoder::new().unwrap();
        let mut missing_pps = 42f64.to_be_bytes().to_vec();
        missing_pps.push(0);
        missing_pps.extend_from_slice(&[0, 0, 0, 1, 0x41, 0xe0, 0x10]);
        assert_eq!(
            decoder.submit(&missing_pps),
            Ok(Submission {
                reply: Some(Bytes::copy_from_slice(&42f64.to_be_bytes())),
                buffered: None,
            })
        );
        assert!(decoder.pending.is_empty());
        decoder.started = true;
        assert_eq!(decoder.submit(&missing_pps), Err(DecodeFailure::Codec));
    }

    #[test]
    fn invalid_timestamps_are_rejected_before_decode() {
        let mut decoder = AvcDecoder::new().unwrap();
        for timestamp in [
            f64::NAN,
            f64::INFINITY,
            -1.0,
            1.5,
            (MAX_WIRE_TIMESTAMP + 1) as f64,
        ] {
            let mut bytes = timestamp.to_be_bytes().to_vec();
            bytes.push(0);
            bytes.push(0);
            assert_eq!(decoder.submit(&bytes), Err(DecodeFailure::InvalidPicture));
        }
        assert!(decoder.pending.is_empty());
    }
}
