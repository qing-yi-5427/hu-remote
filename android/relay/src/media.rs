//! The WebView negotiates keys and assembles pictures. Receive directly
//! into reusable storage, verify in Rust and issue one inline WebSocket
//! batch per available UDP burst. Do not wait to fill an incomplete batch.

use crate::{
    server::{Route, Session},
    srtp::{self, MediaReceiver},
};
use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
};
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::net::UdpSocket;

mod ingress;
#[cfg(any(target_os = "android", target_os = "linux", test))]
mod kernel;
#[cfg(test)]
mod schedule_tests;
#[cfg(test)]
mod tests;

const PORTS: [u16; 2] = [5900, 5901];
const BATCH_LIMIT: usize = 65_536; // NativeMedia.read() limit.
const BURST: usize = 64;

#[derive(Clone, Copy, Default)]
struct BatchTiming {
    total_us: u64,
    feed_us: u64,
    flush_us: u64,
    channel: Option<usize>,
    accepted: u64,
}

#[derive(Default)]
pub(crate) struct Stats {
    packets: [AtomicU64; 2],
    inline_bytes: AtomicU64,
    batches: [AtomicU64; 2],
    single_video_batches: AtomicU64,
    peak_batch: AtomicU64,
    batch_us: AtomicU64,
    flush_us: AtomicU64,
    slowest: Mutex<BatchTiming>,
    burst_hits: [AtomicU64; 2],
    ingress: Arc<ingress::Counters>,
    feedback_messages: AtomicU64,
    feedback_reports: AtomicU64,
    rejected_by_channel: [AtomicU64; 2],
    rejected_other_port: AtomicU64,
    configurations: AtomicU64,
    commits: AtomicU64,
    errors: AtomicU64,
}

impl Stats {
    fn record_timing(&self, timing: BatchTiming) {
        self.flush_us.fetch_max(timing.flush_us, Relaxed);
        // The atomic is a quick filter. Publish the complete slowest turn
        // together so a stats read cannot mix phases from different turns.
        let current = self.batch_us.load(Relaxed);
        if current != 0 && timing.total_us <= current {
            return;
        }
        let mut peak = self.slowest.lock().unwrap_or_else(|e| e.into_inner());
        if peak.channel.is_none() || timing.total_us > peak.total_us {
            *peak = timing;
            self.batch_us.store(timing.total_us, Relaxed);
        }
    }
}

pub(crate) async fn stats(
    State(s): State<Arc<Session>>,
    #[cfg(any(target_os = "android", target_os = "linux"))] uri: Uri,
) -> Response {
    if s.target.identity.is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let m = &s.stats;
    // Enable per-datagram clock reads only for sessions requesting diagnostics.
    m.ingress.time_receives.store(true, Relaxed);
    let [audio_blocked, video_blocked] = m
        .ingress
        .receive_gaps_blocked
        .each_ref()
        .map(|v| v.load(Relaxed));
    let [audio_batches, video_batches] = m.batches.each_ref().map(|v| v.load(Relaxed));
    let [audio_rejected, video_rejected] =
        m.rejected_by_channel.each_ref().map(|v| v.load(Relaxed));
    let peak = *m.slowest.lock().unwrap_or_else(|e| e.into_inner());
    let report = serde_json::json!({
        "audioPackets": m.packets[0].load(Relaxed),
        "videoPackets": m.packets[1].load(Relaxed),
        "inlineBytes": m.inline_bytes.load(Relaxed),
        "batches": audio_batches + video_batches,
        "audioBatches": audio_batches,
        "videoBatches": video_batches,
        "singleVideoBatches": m.single_video_batches.load(Relaxed),
        "peakBatchPackets": m.peak_batch.load(Relaxed),
        "peakBatchUs": peak.total_us,
        "peakBatchFeedUs": peak.feed_us,
        "peakBatchFlushUs": peak.flush_us,
        "peakBatchChannel": peak.channel,
        "peakBatchAccepted": peak.accepted,
        "peakFlushUs": m.flush_us.load(Relaxed),
        "audioBurstHits": m.burst_hits[0].load(Relaxed),
        "videoBurstHits": m.burst_hits[1].load(Relaxed),
        "audioQueuePeakBytes": m.ingress.peak_bytes[0].load(Relaxed),
        "videoQueuePeakBytes": m.ingress.peak_bytes[1].load(Relaxed),
        "receiveRetries": m.ingress.retries.load(Relaxed),
        "audioReceiveGaps": m.ingress.receive_gaps[0].load(Relaxed),
        "videoReceiveGaps": m.ingress.receive_gaps[1].load(Relaxed),
        "audioReceiveGapPeakUs": m.ingress.receive_gap_peak_us[0].load(Relaxed),
        "videoReceiveGapPeakUs": m.ingress.receive_gap_peak_us[1].load(Relaxed),
        "audioReceiveGapsBlocked": audio_blocked,
        "videoReceiveGapsBlocked": video_blocked,
        "feedbackMessages": m.feedback_messages.load(Relaxed),
        "feedbackReports": m.feedback_reports.load(Relaxed),
        "rejected": audio_rejected + video_rejected,
        "audioRejected": audio_rejected,
        "videoRejected": video_rejected,
        "rejectedOtherPort": m.rejected_other_port.load(Relaxed),
        "configurations": m.configurations.load(Relaxed),
        "commits": m.commits.load(Relaxed),
        "errors": m.errors.load(Relaxed),
    });
    #[cfg(any(target_os = "android", target_os = "linux"))]
    let report = m
        .ingress
        .kernel
        .report(report, uri.query() == Some("kernel=1"));
    axum::Json(report).into_response()
}

fn with_port(mut addr: SocketAddr, port: u16) -> SocketAddr {
    addr.set_port(port);
    addr
}

fn bind(local: SocketAddr, ports: [u16; 2]) -> io::Result<[UdpSocket; 2]> {
    let bind_one = |port| {
        // Match the TCP interface and address family, preserving link-local
        // scope ids. No wildcard UDP listeners, including on VPN interfaces.
        let socket = Socket::new(Domain::for_address(local), Type::DGRAM, Some(Protocol::UDP))?;
        if local.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        let _ = socket.set_recv_buffer_size(4 << 20);
        socket.bind(&with_port(local, port).into())?;
        socket.set_nonblocking(true)?;
        UdpSocket::from_std(socket.into())
    };
    Ok([bind_one(ports[0])?, bind_one(ports[1])?])
}

pub(crate) async fn upgrade(
    State(s): State<Arc<Session>>,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Response {
    if s.target.identity.is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ws = ws
        .protocols([srtp::SUBPROTOCOL, "ard-media"])
        .max_message_size(65508);
    if ws.selected_protocol().is_none() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if uri.query() == Some("probe") {
        let reason = if s.media.available_permits() > 0 {
            "free"
        } else {
            "busy"
        };
        return ws
            .on_upgrade(move |mut ws| async move {
                let _ = ws
                    .send(Message::Close(Some(CloseFrame {
                        code: 1000,
                        reason: reason.into(),
                    })))
                    .await;
            })
            .into_response();
    }
    let Ok(slot) = s.media.clone().try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    let mut route = s.route.subscribe();
    let Route::Connected(peer) = *route.borrow_and_update() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(udp) = bind(peer.local, PORTS) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let native = ws
        .selected_protocol()
        .is_some_and(|p| p == srtp::SUBPROTOCOL);
    let stream = Stream {
        remote: peer.remote,
        ports: PORTS,
        receiver: native.then(MediaReceiver::default),
    };
    // The viewer may announce media readiness to the remote as soon as
    // WebSocket.onopen fires. Prime UDP before the HTTP upgrade response.
    stream.prime(&udp).await;
    ws.on_upgrade(move |mut ws| async move {
        let _slot = slot;
        // Drop the last binding before returning the session permit.
        let udp = Arc::new(udp);
        let result = tokio::select! {
            biased;
            _ = route.changed() => return,
            result = pump(&mut ws, &udp, stream, &s.stats) => result,
        };
        if let Err(err) = result {
            s.stats.errors.fetch_add(1, Relaxed);
            let code = if err.kind() == io::ErrorKind::InvalidData {
                1008
            } else {
                1011
            };
            let close = CloseFrame {
                code,
                reason: "media relay stopped".into(),
            };
            let _ = tokio::time::timeout(
                Duration::from_millis(100),
                ws.send(Message::Close(Some(close))),
            )
            .await;
        }
    })
    .into_response()
}

struct Stream {
    remote: SocketAddr,
    ports: [u16; 2],
    receiver: Option<MediaReceiver>,
}

impl Stream {
    async fn prime(&self, udp: &[UdpSocket; 2]) {
        // Prime stateful firewalls before the first codec parameter packets.
        for (i, socket) in udp.iter().enumerate() {
            let _ = socket
                .send_to(&[], with_port(self.remote, self.ports[i]))
                .await;
        }
    }

    async fn control(
        &mut self,
        bytes: Bytes,
        udp: &[UdpSocket; 2],
        stats: &Stats,
    ) -> io::Result<Option<Message>> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        if let [2, a, b, c, d] = bytes[..] {
            let ports = [u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])];
            if ports.iter().any(|p| *p < 1024) {
                return Err(invalid());
            }
            self.ports = ports;
            self.prime(udp).await;
            return Ok(None);
        }
        let Some(receiver) = &mut self.receiver else {
            let (&channel, packet) = bytes.split_first().ok_or_else(invalid)?;
            let index = usize::from(channel);
            let socket = udp.get(index).ok_or_else(invalid)?;
            socket
                .send_to(packet, with_port(self.remote, self.ports[index]))
                .await?;
            return Ok(None);
        };
        match bytes.first().copied() {
            Some(srtp::CONFIGURE) => {
                let epoch = receiver.configure(&bytes).ok_or_else(invalid)?;
                stats.configurations.fetch_add(1, Relaxed);
                let mut ready = [srtp::READY, 0, 0, 0, 0];
                ready[1..].copy_from_slice(&epoch.to_be_bytes());
                Ok(Some(Message::Binary(Bytes::copy_from_slice(&ready))))
            }
            Some(srtp::COMMIT) if receiver.commit(&bytes) => {
                stats.commits.fetch_add(1, Relaxed);
                Ok(None)
            }
            Some(srtp::FEEDBACK | srtp::PICTURE_ACKS) => {
                let records = srtp::feedback_records(&bytes).ok_or_else(invalid)?;
                stats.feedback_messages.fetch_add(1, Relaxed);
                let mut packet = [0; srtp::FEEDBACK_CAPACITY];
                for record in records {
                    let (channel, n) =
                        receiver.feedback(record, &mut packet).ok_or_else(invalid)?;
                    let dest = with_port(self.remote, self.ports[channel]);
                    udp[channel].send_to(&packet[..n], dest).await?;
                    stats.feedback_reports.fetch_add(1, Relaxed);
                }
                Ok(None)
            }
            _ => Err(invalid()),
        }
    }
}

fn take_batch(
    batch: &mut BytesMut,
    rejected: u32,
    channel: usize,
    count: usize,
    stats: &Stats,
) -> Message {
    batch[1..5].copy_from_slice(&rejected.to_be_bytes());
    stats.inline_bytes.fetch_add(batch.len() as u64, Relaxed);
    stats.batches[channel].fetch_add(1, Relaxed);
    if channel == 1 && count == 1 {
        stats.single_video_batches.fetch_add(1, Relaxed);
    }
    Message::Binary(batch.split().freeze())
}

async fn timed_feed(
    socket: &mut WebSocket,
    message: Message,
    spent: &mut Duration,
) -> io::Result<()> {
    let start = Instant::now();
    socket.feed(message).await.map_err(io::Error::other)?;
    *spent += start.elapsed();
    Ok(())
}

async fn pump(
    socket: &mut WebSocket,
    udp: &Arc<[UdpSocket; 2]>,
    mut stream: Stream,
    stats: &Stats,
) -> io::Result<()> {
    let mut packet = vec![0u8; BATCH_LIMIT];
    let mut batch = BytesMut::with_capacity(BATCH_LIMIT);
    // Socket reads keep running when WebView stalls a write. This single
    // consumer still owns all control and ordered per-stream processing.
    let mut ingress = ingress::Ingress::new(
        Arc::clone(udp),
        stream.remote.ip(),
        Arc::clone(&stats.ingress),
    );
    let mut saturated = false;
    loop {
        if saturated {
            // A ready queue can keep this task running even without a write.
            // Allow cancellation and the readers to run between full bursts.
            tokio::task::yield_now().await;
            saturated = false;
        }
        let index = tokio::select! {
            control = socket.next() => {
                match control {
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Some(reply) = stream.control(bytes, udp, stats).await? {
                            socket.send(reply).await.map_err(io::Error::other)?;
                        }
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => (),
                    Some(Err(err)) => return Err(io::Error::other(err)),
                    _ => return Ok(()),
                }
                continue;
            },
            ready = ingress.readable(0) => { ready?; 0 },
            ready = ingress.readable(1) => { ready?; 1 },
        };
        let start = Instant::now();
        let mut feed = Duration::ZERO;
        packet[0] = index as u8;
        let mut accepted = 0;
        let mut records = 0;
        for received in 0..BURST {
            let (n, port) = match ingress.try_recv(index, &mut packet[1..]) {
                Ok(result) => result,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => return Err(err),
            };
            if received + 1 == BURST {
                stats.burst_hits[index].fetch_add(1, Relaxed);
                saturated = true;
            }
            let Some(receiver) = &mut stream.receiver else {
                let message = Message::Binary(Bytes::copy_from_slice(&packet[..n + 1]));
                timed_feed(socket, message, &mut feed).await?;
                accepted += 1;
                continue;
            };
            let Some((epoch, length)) = receiver.open(index as u8, &mut packet[1..=n]) else {
                stats.rejected_by_channel[index].fetch_add(1, Relaxed);
                // A sender port change is only a clue. Port numbers never
                // leave the pump and don't affect validation or routing.
                if port != stream.ports[index] {
                    stats.rejected_other_port.fetch_add(1, Relaxed);
                }
                continue;
            };
            if !batch.is_empty() && batch.len() + 7 + length > BATCH_LIMIT {
                let message = take_batch(&mut batch, receiver.rejected(), index, records, stats);
                timed_feed(socket, message, &mut feed).await?;
            }
            if batch.is_empty() {
                records = 0;
                if !batch.try_reclaim(BATCH_LIMIT) {
                    batch = BytesMut::with_capacity(BATCH_LIMIT);
                }
                batch.extend_from_slice(&[srtp::BATCH, 0, 0, 0, 0]);
            }
            records += 1;
            batch.extend_from_slice(&epoch.to_be_bytes());
            batch.extend_from_slice(&[index as u8]);
            batch.extend_from_slice(&(length as u16).to_be_bytes());
            batch.extend_from_slice(&packet[1..=length]);
            accepted += 1;
        }
        if accepted == 0 {
            continue;
        }
        if let Some(receiver) = &stream.receiver {
            let message = take_batch(&mut batch, receiver.rejected(), index, records, stats);
            timed_feed(socket, message, &mut feed).await?;
        }
        stats.peak_batch.fetch_max(accepted, Relaxed);
        stats.packets[index].fetch_add(accepted, Relaxed);
        let flush = Instant::now();
        socket.flush().await.map_err(io::Error::other)?;
        let end = Instant::now();
        stats.record_timing(BatchTiming {
            total_us: (end - start).as_micros() as u64,
            feed_us: feed.as_micros() as u64,
            flush_us: (end - flush).as_micros() as u64,
            channel: Some(index),
            accepted,
        });
    }
}
