//! Two connected-route UDP sockets with authenticated per-generation media.
//! The peer IP comes from the established TCP socket. A port announcement
//! changes only the return port, never the peer or receive interface.

use mio::{Interest, Registry, Token, net::UdpSocket};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::VecDeque,
    io,
    net::SocketAddr,
    time::{Duration, Instant},
};

use super::{
    FeedbackGate, MediaEvent, StreamConfig,
    srtp::{Epoch, FEEDBACK_CAPACITY, MediaReceiver},
    stream::Stream,
};
use crate::hp_control::{Ports, StreamKeys, feedback::full_intra_request};

pub(super) const PORTS: [u16; 2] = [5900, 5901];
const STARTUP_BYTES: usize = 8 << 20;
const STARTUP_PACKETS: usize = 16384;
const FEEDBACK_LIMIT: usize = 512;
const BURST: usize = 64;
const RETRY: Duration = Duration::from_millis(1);

pub(super) fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn port(mut addr: SocketAddr, p: u16) -> SocketAddr {
    addr.set_port(p);
    addr
}

fn same_host(a: SocketAddr, b: SocketAddr) -> bool {
    match (a, b) {
        (SocketAddr::V4(a), SocketAddr::V4(b)) => a.ip() == b.ip(),
        (SocketAddr::V6(a), SocketAddr::V6(b)) => {
            a.ip() == b.ip() && (!a.ip().is_unicast_link_local() || a.scope_id() == b.scope_id())
        }
        _ => false,
    }
}

fn open(local: SocketAddr) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::for_address(local), Type::DGRAM, Some(Protocol::UDP))?;
    if local.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    // Android can cap SO_RCVBUF. A clamped or unsupported size must not
    // prevent binding the interface chosen by the TCP connection.
    let _ = socket.set_recv_buffer_size(4 << 20);
    socket.bind(&local.into())?;
    socket.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(socket.into()))
}

struct Sealed {
    channel: usize,
    addr: SocketAddr,
    size: usize,
    data: [u8; FEEDBACK_CAPACITY],
}

pub(super) struct Transport {
    udp: [UdpSocket; 2],
    peer: SocketAddr,
    ports: [u16; 2],
    receiver: MediaReceiver,
    outgoing: VecDeque<Sealed>,
    feedback_gate: Option<FeedbackGate>,
    #[cfg(feature = "feedback-clock")]
    clock: Option<super::feedback_clock::FeedbackClock>,
    pub sent: u64,
    pub rejected: [u64; 2],
    pub rejected_port: [u64; 2],
    pub foreign: u64,
    pub retries: u64,
}

impl Transport {
    fn prime(&self) {
        for (channel, udp) in self.udp.iter().enumerate() {
            // Let stateful filters see an outbound datagram before macOS
            // sends the one-off codec parameter sets.
            let _ = udp.send_to(&[], port(self.peer, self.ports[channel]));
        }
    }

    fn send(&mut self, packet: &Sealed) -> io::Result<bool> {
        #[cfg(feature = "feedback-clock")]
        let start = self.clock.as_ref().map(|_| super::feedback_clock::ticks());
        // One check covers both immediate sends and retries. Keep the
        // existing bounded FIFO, including its sealed indices, while the
        // control plane determines whether this stream remains current.
        if self
            .feedback_gate
            .as_ref()
            .is_some_and(FeedbackGate::pending)
        {
            return Ok(false);
        }
        match self.udp[packet.channel].send_to(&packet.data[..packet.size], packet.addr) {
            Ok(sent) if sent == packet.size => {
                #[cfg(feature = "feedback-clock")]
                if let (Some(clock), Some(start)) = (&mut self.clock, start) {
                    clock.sent(packet.channel, start);
                }
                self.sent += 1;
                Ok(true)
            }
            Ok(_) => Err(io::ErrorKind::WriteZero.into()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        while let Some(packet) = self.outgoing.pop_front() {
            if !self.send(&packet)? {
                self.outgoing.push_front(packet);
                break;
            }
        }
        Ok(())
    }

    pub fn feedback(&mut self, id: u64, channel: usize, plain: &[u8]) -> io::Result<()> {
        if self.outgoing.len() >= FEEDBACK_LIMIT {
            return Err(io::Error::other("HP feedback queue is full"));
        }
        let mut data = [0u8; FEEDBACK_CAPACITY];
        let size = self
            .receiver
            .seal(id, channel, plain, &mut data)
            .ok_or_else(invalid)?;
        let packet = Sealed {
            channel,
            addr: port(self.peer, self.ports[channel]),
            size,
            data,
        };
        // A deferred datagram retains its assigned SRTCP index and peer.
        // Later reports never bypass it, even if the socket becomes writable.
        if !self.outgoing.is_empty() || !self.send(&packet)? {
            self.outgoing.push_back(packet);
        }
        Ok(())
    }
}

struct Primed {
    channel: usize,
    arrival: Instant,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Pending {
    queue: VecDeque<Primed>,
    bytes: usize,
    overflow: bool,
}

impl Pending {
    fn push(&mut self, channel: usize, arrival: Instant, data: &[u8]) {
        if self.overflow
            || self.bytes + data.len() > STARTUP_BYTES
            || self.queue.len() == STARTUP_PACKETS
        {
            self.overflow = true;
            return;
        }
        self.bytes += data.len();
        self.queue.push_back(Primed {
            channel,
            arrival,
            bytes: data.to_vec(),
        });
    }
}

/// Synchronous media owner for hosts with their own event loop. Prefer
/// [super::MediaWorker] if reading RFB can block. One poll reads at most 64
/// datagrams, emits ready access units and handles due feedback without waiting.
pub struct MediaSession {
    transport: Transport,
    stream: Option<Stream>,
    pending: Pending,
    ready: VecDeque<Primed>,
    buffer: Box<[u8]>,
    channel: usize,
    errors: [u8; 2],
}

impl MediaSession {
    pub fn bind(local: SocketAddr, peer: SocketAddr) -> io::Result<Self> {
        Self::bind_ports(local, peer, PORTS, PORTS)
    }

    pub(super) fn bind_ports(
        local: SocketAddr,
        peer: SocketAddr,
        ports: [u16; 2],
        remote: [u16; 2],
    ) -> io::Result<Self> {
        if local.is_ipv4() != peer.is_ipv4()
            || local.ip().is_unspecified()
            || peer.ip().is_unspecified()
            || local.ip().is_multicast()
            || peer.ip().is_multicast()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let udp = [open(port(local, ports[0]))?, open(port(local, ports[1]))?];
        let transport = Transport {
            udp,
            peer,
            ports: remote,
            receiver: MediaReceiver::default(),
            outgoing: VecDeque::new(),
            feedback_gate: None,
            #[cfg(feature = "feedback-clock")]
            clock: super::feedback_clock::FeedbackClock::for_peer(peer),
            sent: 0,
            rejected: [0; 2],
            rejected_port: [0; 2],
            foreign: 0,
            retries: 0,
        };
        transport.prime();
        Ok(Self {
            transport,
            stream: None,
            pending: Pending::default(),
            ready: VecDeque::new(),
            buffer: vec![0; u16::MAX as usize].into_boxed_slice(),
            channel: 0,
            errors: [0; 2],
        })
    }

    pub(crate) fn with_feedback_gate(mut self, gate: &FeedbackGate) -> Self {
        self.transport.feedback_gate = Some(gate.clone());
        self
    }

    pub(super) fn register(&mut self, registry: &Registry) -> io::Result<()> {
        for (i, udp) in self.transport.udp.iter_mut().enumerate() {
            registry.register(udp, Token(i), Interest::READABLE)?;
        }
        Ok(())
    }

    pub fn set_ports(&mut self, ports: Ports) -> io::Result<()> {
        if ports.audio < 1024 || ports.video < 1024 {
            return Err(invalid());
        }
        self.transport.ports = [ports.audio, ports.video];
        self.transport.prime();
        Ok(())
    }

    pub fn stage(&mut self, generation: u64, keys: &StreamKeys) -> io::Result<()> {
        self.stage_epoch(Epoch::from_keys(generation, keys))
    }

    pub(super) fn stage_epoch(&mut self, epoch: Epoch) -> io::Result<()> {
        if !self.transport.receiver.stage(epoch) {
            return Err(invalid());
        }
        self.pending = Pending::default();
        Ok(())
    }

    pub fn abort(&mut self, generation: u64) {
        if self.transport.receiver.abort(generation) {
            self.pending = Pending::default();
        }
    }

    pub fn commit(&mut self, config: StreamConfig) -> io::Result<()> {
        #[cfg(feature = "feedback-clock")]
        let worker = self
            .transport
            .clock
            .as_ref()
            .map(|_| super::feedback_clock::ticks());
        let video = config.answer.video;
        if !(1..=4).contains(&video.stripes)
            || video.width == 0
            || video.height == 0
            || !self.transport.receiver.activate(config.generation)
        {
            return Err(invalid());
        }
        self.transport.outgoing.clear();
        let mut stream = Stream::new(config, Instant::now());
        let pending = std::mem::take(&mut self.pending);
        self.ready = pending.queue;
        stream.startup_overflow = pending.overflow;
        self.stream = Some(stream);
        #[cfg(feature = "feedback-clock")]
        if let (Some(clock), Some(worker)) = (&mut self.transport.clock, worker) {
            clock.activated(config.generation, worker);
        }
        Ok(())
    }

    pub fn silence_feedback(&mut self, generation: u64) {
        if let Some(s) = &mut self.stream
            && s.config.generation == generation
        {
            s.silent = true;
            self.transport.outgoing.clear();
        }
    }

    pub fn full_intra(&mut self, generation: u64) -> io::Result<()> {
        if let Some(s) = &self.stream
            && s.config.generation == generation
            && !s.silent
            && s.config.feedback.full_intra
        {
            self.transport
                .feedback(generation, 1, &full_intra_request(s.config.video_ssrc))?;
        }
        Ok(())
    }

    pub fn note_input(&self) {
        if let Some(s) = &self.stream {
            s.video.gate.note_input(Instant::now());
        }
    }

    pub fn poll(&mut self, mut deliver: impl FnMut(MediaEvent)) -> io::Result<usize> {
        self.pump(&mut deliver, |_| Ok(true))
    }

    pub(super) fn wait_for(&self, now: Instant) -> Option<Duration> {
        if !self.ready.is_empty() {
            return Some(Duration::ZERO);
        }
        let media = self.stream.as_ref().map(Stream::deadline);
        let next = if self.transport.outgoing.is_empty() {
            media?
        } else {
            // A geometry request is not a blocked socket. Commit and abort
            // wake the worker; keep audio and reports on their own deadlines.
            let retry = self
                .transport
                .feedback_gate
                .as_ref()
                .and_then(FeedbackGate::resize_until)
                .filter(|&until| until > now)
                .unwrap_or(now + RETRY);
            media.map_or(retry, |at| at.min(retry))
        };
        Some(next.saturating_duration_since(now))
    }

    pub(super) fn pump(
        &mut self,
        deliver: &mut dyn FnMut(MediaEvent),
        mut control: impl FnMut(&mut Self) -> io::Result<bool>,
    ) -> io::Result<usize> {
        self.transport.flush()?;
        let mut read = 0;
        let mut empty = 0;
        while read < BURST {
            if let Some(p) = self.ready.pop_front() {
                read += 1;
                if let Some(stream) = &mut self.stream {
                    stream.accept(&mut self.transport, p.channel, &p.bytes, p.arrival, deliver)?;
                }
                if !control(self)? {
                    return Ok(read);
                }
                continue;
            }
            // Rotate the first channel after either becomes readable so a
            // sustained video flood cannot starve sound or vice versa.
            let i = self.channel;
            self.channel ^= 1;
            match self.transport.udp[i].recv_from(&mut self.buffer) {
                Ok((len, addr)) => {
                    read += 1;
                    empty = 0;
                    self.errors[i] = 0;
                    // A key announcement can race the very first packet
                    // between poll readiness and recv_from. Consume commands
                    // before authenticating it, never after.
                    if !control(self)? {
                        return Ok(read);
                    }
                    if len == 0 {
                        continue;
                    }
                    if !same_host(addr, self.transport.peer) {
                        self.transport.foreign += 1;
                        continue;
                    }
                    self.accept_packet(i, addr.port(), len, Instant::now(), deliver)?;
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    empty += 1;
                    if empty == 2 {
                        break;
                    }
                }
                Err(err)
                    if self.errors[i] < 3
                        && matches!(
                            err.kind(),
                            io::ErrorKind::Interrupted
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::ConnectionRefused
                        ) =>
                {
                    // A delayed ICMP error for the zero-length prime is not
                    // grounds to resend any packet or replay any report.
                    self.errors[i] += 1;
                    self.transport.retries += 1;
                }
                Err(err) => return Err(err),
            }
        }
        if let Some(stream) = &mut self.stream
            && self.ready.is_empty()
        {
            stream.tick(&mut self.transport, Instant::now(), deliver)?;
        }
        Ok(read)
    }

    fn accept_packet(
        &mut self,
        i: usize,
        port: u16,
        len: usize,
        now: Instant,
        deliver: &mut dyn FnMut(MediaEvent),
    ) -> io::Result<()> {
        let tr = &mut self.transport;
        let Some((id, len)) = tr.receiver.open_datagram(i as u8, &mut self.buffer[..len]) else {
            tr.rejected[i] += 1;
            tr.rejected_port[i] += u64::from(port != tr.ports[i]);
            return Ok(());
        };
        let plain = &self.buffer[..len];
        if let Some(stream) = &mut self.stream
            && stream.config.generation == id
        {
            if self.ready.is_empty() {
                stream.accept(tr, i, plain, now, deliver)?;
            } else {
                // Commit raced this receive. It still follows the packets
                // that were already authenticated before the answer.
                self.ready.push_back(Primed {
                    channel: i,
                    arrival: now,
                    bytes: plain.to_vec(),
                });
            }
        } else {
            self.pending.push(i, now, plain);
        }
        Ok(())
    }
}

pub(super) fn saturated(read: usize) -> bool {
    read >= BURST
}
