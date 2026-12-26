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
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::net::UdpSocket;

#[cfg(test)]
mod tests;

const PORTS: [u16; 2] = [5900, 5901];
const BATCH_LIMIT: usize = 65_536; // NativeMedia.read() limit.
const BURST: usize = 64;

#[derive(Default)]
pub(crate) struct Stats {
    packets: [AtomicU64; 2],
    inline_bytes: AtomicU64,
    batches: AtomicU64,
    peak_batch: AtomicU64,
    batch_us: AtomicU64,
    flush_us: AtomicU64,
    retries: AtomicU64,
    feedback_messages: AtomicU64,
    feedback_reports: AtomicU64,
    rejected: AtomicU64,
    errors: AtomicU64,
}

pub(crate) async fn stats(State(s): State<Arc<Session>>) -> Response {
    if s.target.identity.is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let m = &s.stats;
    axum::Json(serde_json::json!({
        "audioPackets": m.packets[0].load(Relaxed),
        "videoPackets": m.packets[1].load(Relaxed),
        "inlineBytes": m.inline_bytes.load(Relaxed),
        "batches": m.batches.load(Relaxed),
        "peakBatchPackets": m.peak_batch.load(Relaxed),
        "peakBatchUs": m.batch_us.load(Relaxed),
        "peakFlushUs": m.flush_us.load(Relaxed),
        "receiveRetries": m.retries.load(Relaxed),
        "feedbackMessages": m.feedback_messages.load(Relaxed),
        "feedbackReports": m.feedback_reports.load(Relaxed),
        "rejected": m.rejected.load(Relaxed),
        "errors": m.errors.load(Relaxed),
    }))
    .into_response()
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
                let mut ready = [srtp::READY, 0, 0, 0, 0];
                ready[1..].copy_from_slice(&epoch.to_be_bytes());
                Ok(Some(Message::Binary(Bytes::copy_from_slice(&ready))))
            }
            Some(srtp::COMMIT) if receiver.commit(&bytes) => Ok(None),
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

fn take_batch(batch: &mut BytesMut, rejected: u32, stats: &Stats) -> Message {
    batch[1..5].copy_from_slice(&rejected.to_be_bytes());
    stats.inline_bytes.fetch_add(batch.len() as u64, Relaxed);
    stats.batches.fetch_add(1, Relaxed);
    Message::Binary(batch.split().freeze())
}

async fn pump(
    socket: &mut WebSocket,
    udp: &[UdpSocket; 2],
    mut stream: Stream,
    stats: &Stats,
) -> io::Result<()> {
    let mut packet = vec![0u8; BATCH_LIMIT];
    let mut batch = BytesMut::with_capacity(BATCH_LIMIT);
    let mut retries = [0; 2];
    // Fair selection gives reports, audio and video a turn even under
    // continuous input. The kernel's bounded socket queue provides backpressure.
    loop {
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
            ready = udp[0].readable() => { ready?; 0 },
            ready = udp[1].readable() => { ready?; 1 },
        };
        let start = Instant::now();
        packet[0] = index as u8;
        let mut accepted = 0;
        for _ in 0..BURST {
            let (n, from) = match udp[index].try_recv_from(&mut packet[1..]) {
                Ok(result) => result,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err)
                    if retries[index] < 3
                        && matches!(
                            err.kind(),
                            io::ErrorKind::ConnectionRefused
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::Interrupted
                        ) =>
                {
                    retries[index] += 1;
                    stats.retries.fetch_add(1, Relaxed);
                    break;
                }
                Err(err) => return Err(err),
            };
            retries[index] = 0;
            if n == 0 || from.ip() != stream.remote.ip() {
                continue;
            }
            let Some(receiver) = &mut stream.receiver else {
                socket
                    .feed(Message::Binary(Bytes::copy_from_slice(&packet[..n + 1])))
                    .await
                    .map_err(io::Error::other)?;
                accepted += 1;
                continue;
            };
            let Some((epoch, length)) = receiver.open(index as u8, &mut packet[1..=n]) else {
                stats.rejected.fetch_add(1, Relaxed);
                continue;
            };
            if !batch.is_empty() && batch.len() + 7 + length > BATCH_LIMIT {
                socket
                    .feed(take_batch(&mut batch, receiver.rejected(), stats))
                    .await
                    .map_err(io::Error::other)?;
            }
            if batch.is_empty() {
                if !batch.try_reclaim(BATCH_LIMIT) {
                    batch = BytesMut::with_capacity(BATCH_LIMIT);
                }
                batch.extend_from_slice(&[srtp::BATCH, 0, 0, 0, 0]);
            }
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
            socket
                .feed(take_batch(&mut batch, receiver.rejected(), stats))
                .await
                .map_err(io::Error::other)?;
        }
        stats.peak_batch.fetch_max(accepted, Relaxed);
        stats.packets[index].fetch_add(accepted, Relaxed);
        let flush = Instant::now();
        socket.flush().await.map_err(io::Error::other)?;
        stats
            .flush_us
            .fetch_max(flush.elapsed().as_micros() as u64, Relaxed);
        stats
            .batch_us
            .fetch_max(start.elapsed().as_micros() as u64, Relaxed);
    }
}
