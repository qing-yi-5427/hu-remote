// Local NVDEC relay for one Annex B stream per socket. The normal path
// is 8-bit HEVC 4:4:4. AVC 4:2:0 is restricted to native presentation.
//
// After `ready`, input is [f64 BE DON][access unit]. A signed DON of
// -(DON + 1) requests decoding without transferring that picture's pixels.
// Output is
// [f64 BE DON][u16 BE width][u16 BE height][primaries, transfer, matrix,
// fullRange][Y][U][V]. Planes are tightly packed at visible dimensions.
// Nine bytes (nonnegative DON and zero) acknowledge buffered input. DON
// and one mark a reference-only picture completed by the parser. Eight
// bytes mark an undisplayed DON at end of stream. Text `drain` ends with
// `drained`.
// Shared WebView2 slots are negotiated separately on the same socket.
// The opt-in GPU transport emits only the 16-byte picture header. GPU
// commands start with 0xff and can commit, release, and place that socket's
// pictures. Completed commit and placement reply with [0xff, 0] and
// [0xff, 2, visible] respectively, with visible either 0 or 1.
// Cursor sampling uses a local copy request [0xff, 3, x:u16be, y:u16be]
// followed by a nonblocking read [0xff, 4]. The read replies [0xff, 3]
// with 64 × 64 luma bytes appended only when the GPU copy has completed.

use crate::hevc_shared::{Mapping, Peer};
use crate::picture_buffer::PictureBuffers;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;

const MAX_TIMESTAMP: f64 = (1_u64 << 53) as f64 - 1.0;
const OUTPUT_HEADER: usize = 16;

impl NativeFormat {
    pub(super) fn probe_arg(self) -> &'static str {
        match self {
            Self::Hevc444 => "--probe-hevc",
            Self::Avc420 => "--probe-avc",
        }
    }

    pub(super) fn for_probe(arg: &str) -> Option<Self> {
        [Self::Hevc444, Self::Avc420]
            .into_iter()
            .find(|kind| kind.probe_arg() == arg)
    }
}

impl Flow {
    fn transfer_pixels(
        &mut self,
        info: CUVIDPARSERDISPINFO,
        geometry: Geometry,
        color: [u8; 4],
    ) -> Report<()> {
        let header = picture_header(info.timestamp, geometry, color);
        if self.kind != NativeFormat::Hevc444 {
            return Err("no host transfer for NV12");
        }
        let width = usize::from(geometry.width);
        let height = usize::from(geometry.height);
        let pixels = 3 * width * height;
        let lease = self.shared.as_ref().and_then(|shared| shared.acquire());
        let length = OUTPUT_HEADER + if lease.is_some() { 8 } else { pixels };
        let mut reply = if lease.is_some() {
            // A normal shared-slot path doesn't retain earlier raw fallback frames.
            self.host_pictures.clear();
            BytesMut::with_capacity(length)
        } else {
            self.host_pictures
                .allocate(length)
                .map_err(|_| "NVDEC frame allocation")?
        };
        reply.extend_from_slice(&header);
        let target = if let Some(lease) = lease {
            reply.extend_from_slice(&lease.index.to_be_bytes());
            reply.extend_from_slice(&lease.number.to_be_bytes());
            self.mapping
                .as_mut()
                .and_then(|mapping| mapping.slot(lease))
                .ok_or("NVDEC shared slot")?
        } else {
            &mut reply.spare_capacity_mut()[..pixels]
        };

        Self::read_surface(
            self.driver,
            self.decoder,
            info.picture_index,
            geometry,
            Some(target),
            &mut self.gpu_perf,
        )?;
        if let Some(lease) = lease {
            if !self
                .shared
                .as_ref()
                .is_some_and(|shared| shared.publish(lease))
            {
                return Err("NVDEC shared slot closed");
            }
        } else {
            // SAFETY: The synchronous CUDA transfer filled every pixel of
            // the three planes in the reserved spare capacity.
            unsafe { reply.set_len(length) };
        }
        let reply = reply.freeze();
        if lease.is_none() {
            self.host_pictures.remember(&reply);
        }
        self.send(Message::Binary(reply))
    }

    fn send(&self, message: Message) -> Report<()> {
        self.output
            .as_ref()
            .ok_or("missing reference output")?
            .blocking_send(message)
            .map_err(|_| "viewer disconnected")
    }
}

impl Decoder {
    fn submit(&mut self, input: &[u8]) -> Report<()> {
        let (token, output, data) = request(input)?;
        self.submit_unit(token, output, data)
    }

    fn submit_native_batch(
        &mut self,
        first: &[u8],
        commands: &mut mpsc::Receiver<Message>,
    ) -> Report<Option<Message>> {
        self.submit(first)?;
        let mut fence = None;
        let mut count = 1;
        for _ in 1..NATIVE_DECODE_BATCH {
            match next_queued_native(commands, self.last_gpu_token) {
                Some(DecodeAhead::AccessUnit(data)) => {
                    self.submit(&data)?;
                    count += 1;
                }
                Some(DecodeAhead::Fence(message)) => {
                    fence = Some(message);
                    break;
                }
                None => break,
            }
        }
        self.flow.flush_outputs(self.flow.deferred_outputs.len())?;
        self.flow.gpu_perf.decode_batch(count);
        Ok(fence)
    }

    fn drain(&mut self) -> Report<()> {
        let mut packet = CUVIDSOURCEDATAPACKET {
            flags: CUVID_PKT_ENDOFSTREAM,
            payload_size: 0,
            payload: ptr::null(),
            timestamp: 0,
        };
        self.parse(&mut packet)?;
        self.flow.flush_outputs(self.flow.deferred_outputs.len())?;
        for (token, _) in std::mem::take(&mut self.flow.pending) {
            self.flow
                .send(Message::Binary(timestamp(token).to_vec().into()))?;
        }
        self.flow.send(Message::Text("drained".into()))
    }

    fn gpu_command(&mut self, input: &[u8]) -> Report<()> {
        let gpu = self.flow.gpu.as_mut().ok_or("unexpected GPU command")?;
        match gpu_command(input)? {
            GpuCommand::Commit {
                stride,
                entries,
                len,
            } => {
                gpu.commit(stride, &entries[..len], &mut self.flow.gpu_perf)?;
                self.flow.cold_gpu.point("first-commit");
                self.flow.cold_gpu.finish();
                self.flow.send(Message::Binary([0xff, 0].as_slice().into()))
            }
            GpuCommand::Release(token) => {
                gpu.release(token);
                Ok(())
            }
            GpuCommand::Place(placement) => {
                let visible = gpu.place(placement, &mut self.flow.gpu_perf)?;
                let ack = if visible {
                    b"\xff\x02\x01"
                } else {
                    b"\xff\x02\x00"
                };
                self.flow.send(Message::Binary(Bytes::from_static(ack)))
            }
            // Local viewer only. Never wait for the GPU or fail presentation
            // when an optional cursor sample is unavailable.
            GpuCommand::CursorCopy(x, y) => {
                gpu.copy_cursor(x, y);
                Ok(())
            }
            GpuCommand::CursorRead => {
                let mut reply = vec![0xff, 3];
                gpu.read_cursor(&mut reply);
                self.flow.send(Message::Binary(reply.into()))
            }
        }
    }
}
fn request(input: &[u8]) -> Report<(i64, PictureOutput, &[u8])> {
    let (header, data) = input
        .split_first_chunk::<8>()
        .ok_or("invalid NVDEC request")?;
    let wire_don = f64::from_be_bytes(*header);
    let (don, output) = if wire_don < 0.0 {
        (-wire_don - 1.0, PictureOutput::ReferenceOnly)
    } else {
        (wire_don, PictureOutput::Pixels)
    };
    if !(0.0..=MAX_TIMESTAMP).contains(&don)
        || wire_don.fract() != 0.0
        || !data.starts_with(&[0, 0, 0, 1]) && !data.starts_with(&[0, 0, 1])
    {
        return Err("invalid NVDEC timestamp or Annex B access unit");
    }
    Ok((don as i64 + 1, output, data))
}

fn timestamp(token: i64) -> [u8; 8] {
    ((token - 1) as f64).to_be_bytes()
}

fn picture_header(token: i64, geometry: Geometry, color: [u8; 4]) -> [u8; OUTPUT_HEADER] {
    let mut bytes = [0; OUTPUT_HEADER];
    bytes[..8].copy_from_slice(&timestamp(token));
    bytes[8..10].copy_from_slice(&geometry.width.to_be_bytes());
    bytes[10..12].copy_from_slice(&geometry.height.to_be_bytes());
    bytes[12..].copy_from_slice(&color);
    bytes
}

enum GpuCommand {
    Commit {
        stride: u16,
        entries: [(u8, i64); MAX_STRIPES],
        len: usize,
    },
    Release(i64),
    Place(Option<gpu::Placement>),
    CursorCopy(u16, u16),
    CursorRead,
}

fn gpu_don(bytes: &[u8]) -> Report<i64> {
    let don = f64::from_be_bytes(bytes.try_into().map_err(|_| "invalid GPU picture token")?);
    if !(0.0..=MAX_TIMESTAMP).contains(&don) || don.fract() != 0.0 {
        return Err("invalid GPU picture token");
    }
    Ok(don as i64 + 1)
}

fn gpu_command(input: &[u8]) -> Report<GpuCommand> {
    match input {
        [0xff, 0, count, high, low, payload @ ..] => {
            let stride = u16::from_be_bytes([*high, *low]);
            let len = usize::from(*count);
            if !(1..=MAX_STRIPES).contains(&len)
                || payload.len() != len * 9
                || stride == 0
                || u32::from(stride) > MAX_HEIGHT
            {
                return Err("invalid GPU commit size or stride");
            }
            let mut entries = [(0, 0); MAX_STRIPES];
            let mut mask = 0_u8;
            for (i, entry) in payload.as_chunks::<9>().0.iter().enumerate() {
                let stripe = entry[0];
                let token = gpu_don(&entry[1..])?;
                if usize::from(stripe) >= MAX_STRIPES
                    || mask & (1 << stripe) != 0
                    || entries[..i].iter().any(|&(_, existing)| existing == token)
                {
                    return Err("invalid or duplicate GPU stripe");
                }
                mask |= 1 << stripe;
                entries[i] = (stripe, token);
            }
            Ok(GpuCommand::Commit {
                stride,
                entries,
                len,
            })
        }
        [0xff, 1, payload @ ..] => Ok(GpuCommand::Release(gpu_don(payload)?)),
        [0xff, 3, xh, xl, yh, yl] => Ok(GpuCommand::CursorCopy(
            u16::from_be_bytes([*xh, *xl]),
            u16::from_be_bytes([*yh, *yl]),
        )),
        [0xff, 4] => Ok(GpuCommand::CursorRead),
        [0xff, 2] => Ok(GpuCommand::Place(None)),
        [0xff, 2, payload @ ..] => {
            // One menu may append four edges and its radius in 1/256 client
            // pixels. Every other exclusion keeps the established rectangle.
            let (rectangles, rounded_menu) = if payload.len() % 16 == 4 && payload.len() >= 52 {
                let (rectangles, shape) = payload.split_at(payload.len() - 20);
                let fields: &[[u8; 4]; 5] = shape
                    .as_chunks::<4>()
                    .0
                    .try_into()
                    .expect("rounded exclusion size");
                let [left, top, right, bottom, radius] = fields.map(i32::from_be_bytes);
                let shape = gpu::RoundedExclusion::new([left, top, right, bottom], radius)?;
                (rectangles, Some(shape))
            } else {
                (payload, None)
            };
            if !(32..=160).contains(&rectangles.len()) || !rectangles.len().is_multiple_of(16) {
                return Err("invalid GPU placement length");
            }
            let mut rects = rectangles.as_chunks::<16>().0.iter().map(gpu_rect);
            let image = rects.next().expect("image rectangle")?;
            let clip = rects.next().expect("clip rectangle")?;
            Ok(GpuCommand::Place(Some(gpu::Placement {
                image,
                clip,
                exclusions: rects.collect::<Report<Vec<_>>>()?,
                rounded_menu,
            })))
        }
        _ => Err("unknown GPU command"),
    }
}

fn gpu_rect(bytes: &[u8; 16]) -> Report<[i32; 4]> {
    let mut rect = [0_i32; 4];
    for (value, bytes) in rect.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *value = i32::from_be_bytes(*bytes);
    }
    let [x, y, width, height] = rect;
    if width <= 0
        || height <= 0
        || x.checked_add(width).is_none()
        || y.checked_add(height).is_none()
    {
        return Err("invalid GPU placement");
    }
    Ok(rect)
}

enum Receipt {
    Buffered = 0,
    ReferenceOnly = 1,
}

fn receipt(token: i64, kind: Receipt) -> Message {
    let mut bytes = timestamp(token).to_vec();
    bytes.push(kind as u8);
    Message::Binary(bytes.into())
}

enum DecodeAhead {
    AccessUnit(Bytes),
    Fence(Message),
}

fn next_queued_native(
    commands: &mut mpsc::Receiver<Message>,
    last_token: i64,
) -> Option<DecodeAhead> {
    // An empty queue is an immediate flush boundary. Consume neither an
    // extra command nor any future media to create a bigger batch.
    Some(match commands.try_recv().ok()? {
        Message::Binary(data) if request(&data).is_ok_and(|(token, _, _)| token > last_token) => {
            DecodeAhead::AccessUnit(data)
        }
        command => DecodeAhead::Fence(command),
    })
}

fn run(
    mut commands: mpsc::Receiver<Message>,
    output: mpsc::Sender<Message>,
    shared: Option<Arc<Peer>>,
    gpu: Option<GpuTarget>,
) {
    let kind = gpu
        .as_ref()
        .map_or(NativeFormat::Hevc444, |target| target.kind);
    let Some(mut decoder) = Decoder::new(kind, Some(output.clone()), shared, gpu) else {
        let _ = output.blocking_send(Message::Text("unavailable".into()));
        return;
    };
    decoder.flow.cold_gpu.point("socket-ready");
    if decoder.flow.send(Message::Text("ready".into())).is_err() {
        return;
    }
    let has_presenter = decoder.flow.gpu.is_some();
    let mut drained = false;
    let mut next = None;
    while let Some(message) = next.take().or_else(|| {
        decoder
            .flow
            .gpu_perf
            .time(Phase::CommandIdle, || commands.blocking_recv())
    }) {
        let result = match message {
            Message::Binary(data) if has_presenter && data.first() == Some(&0xff) => {
                decoder.gpu_command(&data)
            }
            Message::Binary(data) if has_presenter && !drained => decoder
                .submit_native_batch(&data, &mut commands)
                .map(|fence| next = fence),
            Message::Binary(data) if !drained => decoder.submit(&data),
            Message::Text(text) if !drained && text.as_str() == "drain" => {
                drained = true;
                decoder.drain()
            }
            _ => Err("unsupported NVDEC command"),
        };
        if let Err(reason) = result {
            let _ = output.blocking_send(Message::Close(Some(CloseFrame {
                code: 1011,
                reason: reason.into(),
            })));
            return;
        }
        // Presentation still accepts commit and release for EOS output.
        if drained && !has_presenter {
            return;
        }
    }
}

// Flush the first reply immediately, together with any descriptors that
// the same decode pass has already produced. Never wait to fill a batch.
async fn flush_ready_replies<W: futures_util::Sink<Message> + Unpin>(
    writer: &mut W,
    first: Message,
    replies: &mut mpsc::Receiver<Message>,
    limit: usize,
) -> Result<(), W::Error> {
    writer.feed(first).await?;
    for _ in 1..limit {
        let Ok(message) = replies.try_recv() else {
            break;
        };
        writer.feed(message).await?;
    }
    writer.flush().await
}

pub async fn serve(socket: WebSocket, shared: Option<Arc<Peer>>, gpu: Option<GpuTarget>) {
    let socket_lifetime = gpu.as_ref().map(|target| target.peer.socket_lifetime());
    // Only the native renderer batches compressed commands. The decoder's
    // DPB retains the surfaces; the worker queue stores only display metadata.
    // One blocking worker keeps the CUDA context and all device work together.
    // A GPU reply is a tiny descriptor, not the raster. Give the worker
    // room to return one batch without blocking after each stripe. Raw
    // and shared-buffer transports keep the single-reply bound.
    let batch = if gpu.is_some() {
        NATIVE_DECODE_BATCH
    } else {
        1
    };
    let (commands, reader) = mpsc::channel(batch);
    let (output, mut replies) = mpsc::channel(batch);
    let shared_worker = shared.clone();
    let wait_for_presenter_drop = gpu.is_some();
    let worker = tokio::task::spawn_blocking(move || run(reader, output, shared_worker, gpu));
    let (mut writer, mut reader) = socket.split();
    let shared_receiver = shared.as_ref().map(Arc::clone);
    let receive = async move {
        while let Some(Ok(message)) = reader.next().await {
            if let Some(peer) = &shared_receiver {
                match &message {
                    Message::Text(text)
                        if let Some(generation) = text.as_str().strip_prefix("shared-ready:") =>
                    {
                        peer.ready(generation);
                        continue;
                    }
                    Message::Binary(bytes) if bytes.len() == 8 => {
                        let index = u32::from_be_bytes(bytes[..4].try_into().expect("four bytes"));
                        let lease = u32::from_be_bytes(bytes[4..].try_into().expect("four bytes"));
                        peer.acknowledge(index, lease);
                        continue;
                    }
                    _ => {}
                }
            }
            match message {
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => continue,
                message => {
                    if commands.send(message).await.is_err() {
                        // Let buffered terminal output reach the client first.
                        std::future::pending::<()>().await;
                    }
                }
            }
        }
    };
    let send = async move {
        while let Some(message) = replies.recv().await {
            if flush_ready_replies(&mut writer, message, &mut replies, batch)
                .await
                .is_err()
            {
                return;
            }
        }
        let _ = writer.close().await;
    };
    tokio::select! {
        () = receive => {}
        () = send => {}
    }
    drop(socket_lifetime);
    if let Some(peer) = shared {
        peer.close();
    }
    if wait_for_presenter_drop {
        let _ = worker.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AU: [u8; 5] = [0, 0, 0, 1, 0x02];

    #[tokio::test]
    async fn replies_flush_only_ready_messages_in_order_within_the_transport_limit() {
        let (tx, mut rx) = mpsc::channel(8);
        let sent = std::cell::RefCell::new(Vec::new());
        let mut writer = futures_util::sink::unfold((), |(), reply| {
            sent.borrow_mut().push(reply);
            std::future::ready(Ok::<_, std::convert::Infallible>(()))
        });
        let msg = |i| Message::Binary(Bytes::from(vec![i]));
        for id in 1..6 {
            tx.try_send(msg(id)).unwrap();
        }
        flush_ready_replies(&mut writer, msg(0), &mut rx, 1)
            .await
            .unwrap();
        assert_eq!(*sent.borrow(), [msg(0)]);
        for count in [5, 6] {
            let first = rx.try_recv().unwrap();
            flush_ready_replies(&mut writer, first, &mut rx, NATIVE_DECODE_BATCH)
                .await
                .unwrap();
            assert_eq!(*sent.borrow(), (0..count).map(msg).collect::<Vec<_>>());
        }
    }

    #[test]
    fn direct_avc_accepts_complete_i_and_p_pictures_only() {
        let i = [0, 0, 0, 1, 0x65, 0xb8]; // first_mb = 0, I
        let p = [0, 0, 1, 0x41, 0xc0]; // first_mb = 0, P
        let later = [0, 0, 1, 0x41, 0x50]; // first_mb = 1, P
        assert!(avc_in_decode_order(&i));
        assert!(avc_in_decode_order(&p));
        assert!(avc_in_decode_order(&[p, later].concat()));
        assert!(avc_in_decode_order(
            &[&[0, 0, 1, 0x67, 0x44][..], &i].concat()
        ));
        assert!(avc_in_decode_order(&[0, 0, 1, 0x65, 0x88, 0x80])); // all I
        assert!(avc_in_decode_order(&[0, 0, 1, 0x41, 0x98])); // all P
        assert!(!avc_in_decode_order(&later));
        assert!(!avc_in_decode_order(&[p, p].concat()));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0xa0])); // B
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0x9c])); // all B
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x81, 0xc0]));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x67, 0x44]));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0x80]));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0, 0, 3, 1]));
    }

    #[test]
    fn native_codec_probes_select_the_exact_parser_and_surface_format() {
        use NativeFormat::*;
        assert_eq!(NativeFormat::for_probe("--probe-hevc"), Some(Hevc444));
        assert_eq!(NativeFormat::for_probe("--probe-avc"), Some(Avc420));
        assert_eq!(NativeFormat::for_probe("--codec"), None);
        assert_eq!(NativeFormat::for_probe("--probe-avc=1"), None);
        assert!(Avc420.codec() == cudaVideoCodec::H264);
        assert!(Avc420.chroma() == cudaVideoChromaFormat::YUV420);
        assert!(Avc420.surface() == cudaVideoSurfaceFormat::NV12);
        assert!(Hevc444.codec() == cudaVideoCodec::HEVC);
        assert!(Hevc444.chroma() == cudaVideoChromaFormat::YUV444);
        assert!(Hevc444.surface() == cudaVideoSurfaceFormat::YUV444);
    }

    #[test]
    fn native_lookahead_consumes_only_present_ascending_access_units() {
        let (tx, mut rx) = mpsc::channel(NATIVE_DECODE_BATCH);
        assert!(next_queued_native(&mut rx, 1).is_none());
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(1.0))))
            .unwrap();
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(-3.0))))
            .unwrap();
        tx.try_send(Message::Binary(Bytes::from_static(&[0xff, 2])))
            .unwrap();
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(3.0))))
            .unwrap();

        let Some(DecodeAhead::AccessUnit(normal)) = next_queued_native(&mut rx, 1) else {
            panic!("normal queued input should be parsed");
        };
        assert_eq!(&normal[..], &packet(1.0));
        let Some(DecodeAhead::AccessUnit(reference)) = next_queued_native(&mut rx, 2) else {
            panic!("reference-only input should also be parsed");
        };
        assert_eq!(request(&reference).unwrap().1, PictureOutput::ReferenceOnly);
        assert!(matches!(next_queued_native(&mut rx, 3),
            Some(DecodeAhead::Fence(Message::Binary(bytes))) if bytes[..] == [0xff, 2]));
        assert_eq!(rx.len(), 1, "commands after the placement stay queued");
        assert!(matches!(
            next_queued_native(&mut rx, 3),
            Some(DecodeAhead::AccessUnit(_))
        ));
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(3.0))))
            .unwrap();
        assert!(matches!(
            next_queued_native(&mut rx, 4),
            Some(DecodeAhead::Fence(_))
        ));
        tx.try_send(Message::Text("drain".into())).unwrap();
        assert!(matches!(next_queued_native(&mut rx, 4),
            Some(DecodeAhead::Fence(Message::Text(text))) if text.as_str() == "drain"));
    }

    #[test]
    fn reusing_a_surface_flushes_its_prior_pictures_and_receipts_in_fifo_order() {
        let picture = |index, token, height, output| {
            Delivery::Picture(DisplayedPicture {
                info: CUVIDPARSERDISPINFO {
                    picture_index: index,
                    timestamp: token,
                    progressive_frame: 1,
                    top_field_first: 0,
                    repeat_first_field: 0,
                },
                geometry: Geometry {
                    coded_width: 3840,
                    coded_height: 544,
                    left: 0,
                    top: 0,
                    width: 3840,
                    height,
                },
                color: [12, 13, 1, 1],
                output,
            })
        };
        let mut outputs = VecDeque::from([
            picture(3, 3, 544, PictureOutput::Pixels),
            Delivery::Buffered(8),
            picture(0, 6, 528, PictureOutput::ReferenceOnly),
            picture(5, 8, 544, PictureOutput::Pixels),
        ]);
        assert_eq!(outputs_before_reuse(&outputs, 7), 0);
        assert_eq!(outputs_before_reuse(&outputs, 3), 1);
        let reuse = outputs_before_reuse(&outputs, 0);
        assert_eq!(reuse, 3);
        let emitted: Vec<_> = outputs
            .drain(..reuse)
            .map(|entry| match entry {
                Delivery::Picture(picture) => {
                    if picture.info.timestamp == 6 {
                        assert_eq!(picture.geometry.height, 528);
                        assert_eq!(picture.output, PictureOutput::ReferenceOnly);
                    }
                    picture.info.timestamp
                }
                Delivery::Buffered(token) => token,
            })
            .collect();
        assert_eq!(emitted, [3, 8, 6]);
        assert_eq!(outputs_before_reuse(&outputs, 0), 0);
        assert_eq!(outputs_before_reuse(&outputs, 5), 1);
    }

    #[test]
    fn full_height_i444_combines_planes_even_with_horizontal_crop() {
        let geometry = Geometry {
            coded_width: 3840,
            coded_height: 544,
            left: 2,
            top: 0,
            width: 3836,
            height: 544,
        };
        let mut output = vec![MaybeUninit::uninit(); 3 * 3836 * 544];
        let mut copies = geometry.copy_regions(&mut output);
        let (start, rows, target) = copies.next().unwrap();
        assert_eq!((start, rows, target.len()), (0, 1632, 3836 * 1632));
        assert!(copies.next().is_none());
    }

    #[test]
    fn vertical_crops_keep_coded_plane_gaps_out_of_the_packed_result() {
        let pitch = 8;
        let source: Vec<u8> = (0..96).collect();
        for top in [0, 1, 2] {
            let geometry = Geometry {
                coded_width: 6,
                coded_height: 4,
                left: 1,
                top,
                width: 4,
                height: 2,
            };
            let mut output = [MaybeUninit::uninit(); 24];
            let mut simulated = Vec::new();
            for (first, rows, target) in geometry.copy_regions(&mut output) {
                assert_eq!((rows, target.len()), (2, 8));
                for row in first..first + rows {
                    let offset = row * pitch + geometry.left;
                    simulated.extend_from_slice(&source[offset..offset + 4]);
                }
            }
            let expected: Vec<u8> = [1, 9, 33, 41, 65, 73]
                .into_iter()
                .flat_map(|start| (start + top as u8 * 8)..(start + top as u8 * 8 + 4))
                .collect();
            assert_eq!(simulated, expected);
        }
    }

    fn packet(wire_don: f64) -> [u8; 13] {
        let mut packet = [0; 13];
        packet[..8].copy_from_slice(&wire_don.to_be_bytes());
        packet[8..].copy_from_slice(&AU);
        packet
    }

    #[test]
    fn signed_requests_keep_the_same_positive_parser_token() {
        for don in [0.0, 7.0, MAX_TIMESTAMP] {
            let token = don as i64 + 1;
            assert_eq!(
                request(&packet(don)),
                Ok((token, PictureOutput::Pixels, &AU[..]))
            );
            assert_eq!(
                request(&packet(-(don + 1.0))),
                Ok((token, PictureOutput::ReferenceOnly, &AU[..]))
            );
        }
        assert_eq!(
            request(&packet(-0.0)),
            Ok((1, PictureOutput::Pixels, &AU[..]))
        );
    }

    #[test]
    fn reference_only_requests_obey_existing_annex_b_and_don_bounds() {
        for invalid in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1.5,
            -0.5,
            -1.5,
            MAX_TIMESTAMP + 1.0,
            -(MAX_TIMESTAMP + 3.0),
        ] {
            assert!(request(&packet(invalid)).is_err(), "accepted {invalid}");
        }
        let mut invalid = packet(-1.0);
        invalid[11] = 0;
        assert!(request(&invalid).is_err());
    }

    #[test]
    fn buffered_and_reference_only_responses_have_distinct_status_bytes() {
        for (kind, code) in [(Receipt::Buffered, 0), (Receipt::ReferenceOnly, 1)] {
            let Message::Binary(data) = receipt(8, kind) else {
                panic!("invalid receipt type");
            };
            assert_eq!(&data[..8], &7.0_f64.to_be_bytes());
            assert_eq!(&data[8..], &[code]);
        }
        assert_eq!(timestamp(8), 7.0_f64.to_be_bytes());
    }

    #[test]
    fn gpu_descriptor_is_the_existing_pixel_header_without_pixels() {
        let geometry = Geometry {
            coded_width: 3840,
            coded_height: 544,
            left: 0,
            top: 0,
            width: 3840,
            height: 540,
        };
        let data = picture_header(44, geometry, [12, 13, 1, 1]);
        assert_eq!(
            (&data[..8], &data[8..12], &data[12..]),
            (
                43.0_f64.to_be_bytes().as_slice(),
                [15, 0, 2, 28].as_slice(),
                [12, 13, 1, 1].as_slice()
            )
        );
    }

    fn commit(stride: u16, entries: &[(u8, f64)]) -> Vec<u8> {
        let mut command = vec![0xff, 0, entries.len() as u8];
        command.extend_from_slice(&stride.to_be_bytes());
        for (stripe, don) in entries {
            command.push(*stripe);
            command.extend_from_slice(&don.to_be_bytes());
        }
        command
    }

    #[test]
    fn gpu_cursor_requests_have_fixed_size_and_network_order() {
        assert!(matches!(
            gpu_command(&[0xff, 3, 0x04, 0xd2, 2, 32]),
            Ok(GpuCommand::CursorCopy(1234, 544))
        ));
        assert!(matches!(
            gpu_command(&[0xff, 4]),
            Ok(GpuCommand::CursorRead)
        ));
        for malformed in [&[0xff, 3][..], &[0xff, 3, 0, 1, 2], &[0xff, 4, 0]] {
            assert!(gpu_command(malformed).is_err());
        }
    }

    #[test]
    fn gpu_commit_preserves_sparse_stripe_indices_and_parser_tokens() {
        let command = commit(544, &[(3, 147.0), (1, 121.0)]);
        let Ok(GpuCommand::Commit {
            stride,
            entries,
            len,
        }) = gpu_command(&command)
        else {
            panic!("could not decode sparse commit");
        };
        assert_eq!(stride, 544);
        assert_eq!(&entries[..len], &[(3, 148), (1, 122)]);
        for bad in [
            commit(0, &[(1, 0.0)]),
            commit(544, &[]),
            commit(544, &[(4, 0.0)]),
            commit(544, &[(3, 0.0), (3, 1.0)]),
            commit(544, &[(2, 0.0), (3, 0.0)]),
            commit(544, &[(1, -1.0)]),
            commit(544, &[(1, MAX_TIMESTAMP + 1.0)]),
            commit(544, &[(1, f64::NAN)]),
            command[..command.len() - 1].to_vec(),
        ] {
            assert!(gpu_command(&bad).is_err(), "accepted {bad:?}");
        }
        let mut release = vec![0xff, 1];
        release.extend_from_slice(&0.0_f64.to_be_bytes());
        assert!(matches!(gpu_command(&release), Ok(GpuCommand::Release(1))));
    }

    #[test]
    fn gpu_tokens_cannot_be_reused_after_stage_release_or_reference_only() {
        let mut last = 0;
        let (first, _, _) = request(&packet(23.0)).unwrap();
        let (second, _, _) = request(&packet(-25.0)).unwrap();
        assert!(advance_gpu_token(&mut last, first).is_ok());
        assert!(advance_gpu_token(&mut last, second).is_ok());
        assert!(advance_gpu_token(&mut last, first).is_err());
        assert!(advance_gpu_token(&mut last, second).is_err());
        assert!(advance_gpu_token(&mut last, second + 2).is_ok());
    }

    #[test]
    fn gpu_placement_accepts_negative_image_origin_and_bounded_exclusions() {
        fn encode(rects: &[[i32; 4]]) -> Vec<u8> {
            let mut command = vec![0xff, 2];
            command.extend(rects.iter().flatten().flat_map(|value| value.to_be_bytes()));
            command
        }
        assert!(matches!(
            gpu_command(&[0xff, 2]),
            Ok(GpuCommand::Place(None))
        ));
        let image = [-40, 0, 4000, 2200];
        let clip = [0, 35, 3840, 2100];
        let tray = [0, 1990, 800, 145];
        let Ok(GpuCommand::Place(Some(placed))) = gpu_command(&encode(&[image, clip, tray])) else {
            panic!("could not decode placement");
        };
        assert_eq!(placed.image, image);
        assert_eq!(placed.clip, clip);
        assert_eq!(placed.exclusions, vec![tray]);
        assert_eq!(placed.rounded_menu, None);
        let edges = [64, 512, 8192, 23040];
        let mut rounded = encode(&[image, clip, tray]);
        rounded.extend(
            edges
                .into_iter()
                .chain([13 * 256])
                .flat_map(i32::to_be_bytes),
        );
        let Ok(GpuCommand::Place(Some(placed))) = gpu_command(&rounded) else {
            panic!("could not decode rounded tool menu");
        };
        assert_eq!(placed.exclusions, vec![tray]);
        assert_eq!(
            placed.rounded_menu,
            Some(gpu::RoundedExclusion::new(edges, 13 * 256).unwrap())
        );
        assert!(gpu_command(&rounded[..rounded.len() - 1]).is_err());
        assert!(gpu_command(&encode(&[image])).is_err());
        assert!(gpu_command(&encode(&[image; 11])).is_err());
        assert!(gpu_command(&encode(&[image, [0, 0, 0, 12]])).is_err());
        assert!(gpu_command(&encode(&[image, [i32::MAX, 0, 1, 12]])).is_err());
    }
}
