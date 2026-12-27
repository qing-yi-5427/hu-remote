//! Bounded UDP read-ahead. Only the pump owns the packet processing order.
use super::{BATCH_LIMIT, BURST};
use std::{
    collections::VecDeque,
    io,
    net::IpAddr,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::{
    net::UdpSocket,
    sync::{Notify, oneshot},
};

const MAX_PACKET: usize = BATCH_LIMIT - 1;
// The negotiated ports can change while packets wait in the queue. Compare
// the source at the pump, without publishing endpoint information in stats.
pub(super) const PREFIX: usize = 4; // u16 size, u16 source port
const BLOCK_BYTES: usize = MAX_PACKET + PREFIX;
// With one consumer block and one read buffer per socket, about 1.75 MiB.
const BLOCKS: [usize; 2] = [2, 22];
const VIDEO_WAKE_PACKETS: usize = 16;
type Sockets = Arc<[UdpSocket; 2]>;

#[derive(Default)]
pub(super) struct Counters {
    pub(super) retries: AtomicU64,
    pub(super) peak_bytes: [AtomicU64; 2],
    pub(super) time_receives: AtomicBool,
    pub(super) receive_gaps: [AtomicU64; 2],
    pub(super) receive_gap_peak_us: [AtomicU64; 2],
    pub(super) receive_gaps_blocked: [AtomicU64; 2],
    #[cfg(any(target_os = "android", target_os = "linux"))]
    pub(super) kernel: super::kernel::Stats,
}

// Each socket starts a fresh baseline even if the session reuses its counters.
#[derive(Default)]
struct ReceiveTiming {
    previous: Option<Instant>,
    blocked: bool,
}

impl ReceiveTiming {
    async fn wait_for_space(&mut self, space: &Notify) {
        // A stored permit can complete immediately. Only a suspended read
        // can mark the next interval as affected by waiting for queue space.
        let mut notified = std::pin::pin!(space.notified());
        std::future::poll_fn(|cx| {
            let result = notified.as_mut().poll(cx);
            self.blocked |= result.is_pending();
            result
        })
        .await;
    }

    fn received(&mut self, counters: &Counters, index: usize, clock: impl FnOnce() -> Instant) {
        if self.previous.is_none() && !counters.time_receives.load(Relaxed) {
            return;
        }
        let now = clock();
        let blocked = std::mem::take(&mut self.blocked);
        let Some(previous) = self.previous.replace(now) else {
            return;
        };
        let gap = now.duration_since(previous);
        let micros = gap.as_micros() as u64;
        let peak = &counters.receive_gap_peak_us[index];
        if micros > peak.load(Relaxed) {
            peak.fetch_max(micros, Relaxed);
        }
        if gap > Duration::from_millis(50) {
            counters.receive_gaps[index].fetch_add(1, Relaxed);
            if blocked {
                counters.receive_gaps_blocked[index].fetch_add(1, Relaxed);
            }
        }
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn register_reader(socket: &UdpSocket) -> io::Result<UdpSocket> {
    // Duplicate the already bound, nonblocking descriptor. No second bind,
    // socket option changes or competing reads from the original handle.
    let copy = socket2::SockRef::from(socket).try_clone()?;
    UdpSocket::from_std(copy.into())
}

struct Queue {
    ready: VecDeque<Vec<u8>>,
    free: Vec<Vec<u8>>,
    queued: usize,
    index: usize,
    counters: Arc<Counters>,
    error: Option<io::Error>,
}

impl Queue {
    fn new(index: usize, counters: Arc<Counters>) -> Self {
        let count = BLOCKS[index];
        Self {
            ready: VecDeque::with_capacity(count),
            free: (0..count)
                .map(|_| Vec::with_capacity(BLOCK_BYTES))
                .collect(),
            queued: 0,
            index,
            counters,
            error: None,
        }
    }

    // None means full. Never split a packet across blocks or overwrite an
    // older one. A partially filled tail is immediately available to read.
    fn push(&mut self, packet: &[u8], port: u16) -> Option<bool> {
        let first = self.ready.is_empty();
        let size = PREFIX + packet.len();
        if self
            .ready
            .back()
            .is_none_or(|tail| tail.len() + size > BLOCK_BYTES)
        {
            self.ready.push_back(self.free.pop()?);
        }
        let tail = self.ready.back_mut().unwrap();
        tail.extend_from_slice(&(packet.len() as u16).to_le_bytes());
        tail.extend_from_slice(&port.to_le_bytes());
        tail.extend_from_slice(packet);
        self.queued += size;
        // Publish on the producer side, including while the WebSocket
        // consumer is blocked or is about to be cancelled. Don't acquire
        // the queue lock again at the end of every consumer burst.
        let peak = &self.counters.peak_bytes[self.index];
        if self.queued as u64 > peak.load(Relaxed) {
            peak.fetch_max(self.queued as u64, Relaxed);
        }
        Some(first)
    }
}

struct Shared {
    queue: Mutex<Queue>,
    readable: Notify,
    space: Notify,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fail(&self, error: io::Error) {
        self.lock().error = Some(error);
        self.readable.notify_one();
    }
}

fn retryable(error: io::ErrorKind, consecutive: u8) -> bool {
    consecutive < 3
        && matches!(
            error,
            io::ErrorKind::ConnectionRefused
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::Interrupted
        )
}

async fn receive<const GROUP_VIDEO: bool>(
    shared: &Shared,
    socket: &UdpSocket,
    peer: IpAddr,
    counters: &Counters,
    index: usize,
) {
    let mut scratch = vec![0; MAX_PACKET];
    let mut consecutive = 0;
    let mut timing = ReceiveTiming::default();
    #[cfg(any(target_os = "android", target_os = "linux"))]
    let mut probe = super::kernel::Probe::new(&counters.kernel, index);
    loop {
        let mut wake_at = None;
        for position in 0..BURST {
            // After an empty -> nonempty video transition, include only
            // datagrams already readable. Never await another one to fill a
            // batch. Count even empty or foreign datagrams against the cap.
            if wake_at == Some(position) {
                shared.readable.notify_one();
                wake_at = None;
            }
            let packet = 'read: {
                #[cfg(any(target_os = "android", target_os = "linux"))]
                if probe.enabled() {
                    break 'read probe.read(socket, &mut scratch, wake_at.is_some()).await;
                }
                if wake_at.is_some() {
                    break 'read socket.try_recv_from(&mut scratch);
                }
                socket.recv_from(&mut scratch).await
            };
            let (n, from) = match packet {
                Ok(packet) => packet,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if retryable(e.kind(), consecutive) => {
                    consecutive += 1;
                    counters.retries.fetch_add(1, Relaxed);
                    break;
                }
                Err(e) => return shared.fail(e),
            };
            consecutive = 0;
            if n == 0 || from.ip() != peer {
                continue;
            }
            timing.received(counters, index, Instant::now);
            #[cfg(any(target_os = "android", target_os = "linux"))]
            if let Some(now) = timing.previous {
                probe.observe(socket, now);
            }
            loop {
                let pushed = shared.lock().push(&scratch[..n], from.port());
                if let Some(first) = pushed {
                    if first {
                        if GROUP_VIDEO {
                            // A running pump may already have taken a block.
                            // Do not extend the original wake deadline.
                            wake_at.get_or_insert(position + VIDEO_WAKE_PACKETS);
                        } else {
                            shared.readable.notify_one();
                        }
                    }
                    break;
                }
                // Keep this datagram in scratch and stop reading until the
                // consumer has returned a block. A notification holds a permit.
                if wake_at.take().is_some() {
                    shared.readable.notify_one();
                }
                timing.wait_for_space(&shared.space).await;
            }
        }
        // WouldBlock, a transient error or the end of the outer burst.
        // A terminal error already wakes the reader through Shared::fail.
        if wake_at.is_some() {
            shared.readable.notify_one();
        }
        tokio::task::yield_now().await;
    }
}

struct Lane {
    shared: Arc<Shared>,
    block: Vec<u8>,
    cursor: usize,
}

struct Reader {
    stop: oneshot::Sender<()>,
    thread: thread::JoinHandle<()>,
}

pub(super) struct Ingress([Lane; 2], Option<Reader>);

impl Drop for Ingress {
    fn drop(&mut self) {
        if let Some(reader) = self.1.take() {
            // No queue lock is held here. Sending wakes the dedicated
            // thread even if both sockets are idle or both pools are full.
            let _ = reader.stop.send(());
            let _ = reader.thread.join();
        }
    }
}

impl Ingress {
    pub(super) fn new(udp: Sockets, peer: IpAddr, counters: Arc<Counters>) -> Self {
        Self::start::<{ cfg!(target_os = "android") }>(udp, peer, counters)
    }

    fn start<const GROUP_VIDEO: bool>(udp: Sockets, peer: IpAddr, counters: Arc<Counters>) -> Self {
        let lanes: [Lane; 2] = std::array::from_fn(|index| Lane {
            shared: Arc::new(Shared {
                queue: Mutex::new(Queue::new(index, counters.clone())),
                readable: Notify::new(),
                space: Notify::new(),
            }),
            block: Vec::with_capacity(BLOCK_BYTES),
            cursor: 0,
        });
        let [audio, video] = lanes.each_ref().map(|lane| lane.shared.clone());
        let (stop, stopped) = oneshot::channel();
        // Windows keeps a single registration with its original I/O driver.
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        let runtime = tokio::runtime::Handle::current();
        let thread = thread::Builder::new()
            .name("hu-udp".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let run = async {
                    // Registration must happen while polling inside the new
                    // runtime, independently of the pump's readiness driver.
                    #[cfg(any(target_os = "android", target_os = "linux"))]
                    let reads = [register_reader(&udp[0])?, register_reader(&udp[1])?];
                    #[cfg(not(any(target_os = "android", target_os = "linux")))]
                    let reads = &udp;
                    tokio::select! {
                        biased;
                        _ = stopped => {},
                        _ = async {
                            tokio::join!(
                                receive::<false>(&audio, &reads[0], peer, &counters, 0),
                                receive::<GROUP_VIDEO>(&video, &reads[1], peer, &counters, 1),
                            );
                        } => {},
                    }
                    Ok::<(), io::Error>(())
                };
                #[cfg(any(target_os = "android", target_os = "linux"))]
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .build()
                    .and_then(|runtime| runtime.block_on(run));
                #[cfg(not(any(target_os = "android", target_os = "linux")))]
                let result = runtime.block_on(run);
                if let Err(error) = result {
                    video.fail(error.kind().into());
                    audio.fail(error);
                }
            });
        let reader = match thread {
            Ok(thread) => Some(Reader { stop, thread }),
            Err(error) => {
                // Report startup failure through the normal I/O path.
                lanes[1].shared.fail(error.kind().into());
                lanes[0].shared.fail(error);
                None
            }
        };
        Self(lanes, reader)
    }

    pub(super) async fn readable(&self, index: usize) -> io::Result<()> {
        let lane = &self.0[index];
        if lane.cursor < lane.block.len() {
            return Ok(());
        }
        loop {
            {
                let mut queue = lane.shared.lock();
                if !queue.ready.is_empty() {
                    return Ok(());
                }
                if let Some(error) = queue.error.take() {
                    return Err(error);
                }
            }
            lane.shared.readable.notified().await;
        }
    }

    pub(super) fn try_recv(&mut self, index: usize, dst: &mut [u8]) -> io::Result<(usize, u16)> {
        let lane = &mut self.0[index];
        if lane.cursor == lane.block.len() {
            let mut queue = lane.shared.lock();
            let Some(next) = queue.ready.pop_front() else {
                // Finish the current burst, including its WebSocket flush.
                // The next readable() reports any saved terminal I/O error.
                return Err(io::ErrorKind::WouldBlock.into());
            };
            queue.queued -= next.len();
            lane.block.clear();
            queue.free.push(std::mem::replace(&mut lane.block, next));
            lane.cursor = 0;
            drop(queue);
            lane.shared.space.notify_one();
        }
        let bytes = &lane.block[lane.cursor..];
        let n = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
        if dst.len() < n {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let port = u16::from_le_bytes([bytes[2], bytes[3]]);
        dst[..n].copy_from_slice(&bytes[PREFIX..PREFIX + n]);
        lane.cursor += PREFIX + n;
        Ok((n, port))
    }

    // Includes record prefixes, excludes the block already taken by the pump.
    #[cfg(test)]
    pub(super) fn peak_bytes(&self, index: usize) -> usize {
        self.0[index].shared.lock().counters.peak_bytes[index].load(Relaxed) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::time::timeout;

    #[test]
    fn receive_timing_is_opt_in_and_tests_the_exact_gap_before_rounding() {
        let counters = Counters::default();
        let mut audio = ReceiveTiming::default();
        audio.received(&counters, 0, || panic!("clock read before diagnostics"));
        counters.time_receives.store(true, Relaxed);
        let start = Instant::now();
        audio.received(&counters, 0, || start);
        audio.received(&counters, 0, || start + Duration::from_millis(50));
        assert_eq!(counters.receive_gaps[0].load(Relaxed), 0);
        assert_eq!(counters.receive_gap_peak_us[0].load(Relaxed), 50_000);
        audio.received(&counters, 0, || start + Duration::from_nanos(100_000_001));
        assert_eq!(counters.receive_gaps[0].load(Relaxed), 1);
        assert_eq!(counters.receive_gap_peak_us[0].load(Relaxed), 50_000);
    }

    #[test]
    fn receive_gaps_and_space_waits_are_local_to_each_reader() {
        let counters = Counters::default();
        counters.time_receives.store(true, Relaxed);
        let mut audio = ReceiveTiming::default();
        let mut video = ReceiveTiming::default();
        let start = Instant::now();
        audio.received(&counters, 0, || start);
        video.received(&counters, 1, || start);
        audio.blocked = true;
        video.blocked = true;
        audio.received(&counters, 0, || start + Duration::from_millis(5));
        video.received(&counters, 1, || start + Duration::from_millis(80));
        audio.received(&counters, 0, || start + Duration::from_millis(105));
        video.received(&counters, 1, || start + Duration::from_millis(140));
        let mut replacement = ReceiveTiming::default();
        replacement.received(&counters, 1, || start + Duration::from_secs(10));
        assert_eq!(counters.receive_gaps[0].load(Relaxed), 1);
        assert_eq!(counters.receive_gaps_blocked[0].load(Relaxed), 0);
        assert_eq!(counters.receive_gap_peak_us[0].load(Relaxed), 100_000);
        assert_eq!(counters.receive_gaps[1].load(Relaxed), 2);
        assert_eq!(counters.receive_gaps_blocked[1].load(Relaxed), 1);
        assert_eq!(counters.receive_gap_peak_us[1].load(Relaxed), 80_000);
    }

    #[tokio::test]
    async fn only_pending_space_waits_mark_the_next_interval() {
        let mut timing = ReceiveTiming::default();
        let space = Notify::new();
        space.notify_one();
        timing.wait_for_space(&space).await;
        assert!(!timing.blocked);
        tokio::join!(biased; timing.wait_for_space(&space), async { space.notify_one() });
        assert!(timing.blocked);
    }

    async fn local() -> UdpSocket {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
    }

    async fn next(input: &mut Ingress, index: usize, dst: &mut [u8]) -> usize {
        timeout(Duration::from_secs(2), input.readable(index))
            .await
            .unwrap()
            .unwrap();
        input.try_recv(index, dst).unwrap().0
    }

    #[cfg(any(target_os = "android", target_os = "linux"))]
    #[tokio::test]
    async fn timestamp_opt_in_preserves_udp_sources_payload_and_grouped_order() {
        let sockets = Arc::new([local().await, local().await]);
        let targets = sockets.each_ref().map(|s| s.local_addr().unwrap());
        let sender = local().await;
        let source = sender.local_addr().unwrap().port();
        let counters = Arc::new(Counters::default());
        let mut input =
            Ingress::start::<true>(sockets, Ipv4Addr::LOCALHOST.into(), counters.clone());
        counters.time_receives.store(true, Relaxed);
        counters.kernel.report(serde_json::json!({}), true);
        for (index, target) in targets.into_iter().enumerate() {
            // Use the ordinary path for the transition, then observe both
            // the awaited reads and the already-ready video burst.
            sender.send_to(&[42], target).await.unwrap();
            let mut dst = [0];
            assert_eq!(next(&mut input, index, &mut dst).await, 1);
            assert_eq!(dst, [42]);
            sender.send_to(&[], target).await.unwrap();
            for byte in 0..8 {
                sender.send_to(&[byte], target).await.unwrap();
            }
            for byte in 0..8 {
                timeout(Duration::from_secs(2), input.readable(index))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(input.try_recv(index, &mut dst).unwrap(), (1, source));
                assert_eq!(dst, [byte]);
            }
        }
        drop(input);
        let report = counters.kernel.report(serde_json::json!({}), false);
        eprintln!("UDP timestamp counters {report}");
        for lane in ["audio", "video"] {
            // Older kernels can refuse the option. They must still deliver
            // every packet above and must not attempt setup once per packet.
            let unavailable = &report[format!("{lane}KernelUnavailable")];
            assert!(unavailable == 0 || unavailable == 1);
            if unavailable == 0 {
                assert_eq!(report[format!("{lane}KernelPackets")], 8);
                assert_eq!(report[format!("{lane}KernelInvalid")], 0);
            }
        }
        let _ports = targets.map(|addr| std::net::UdpSocket::bind(addr).unwrap());
    }

    #[tokio::test]
    async fn grouped_video_wakes_for_a_lone_packet_without_a_second_datagram() {
        let sockets = Arc::new([local().await, local().await]);
        let addr = sockets[1].local_addr().unwrap();
        let mut input = Ingress::start::<true>(sockets, Ipv4Addr::LOCALHOST.into(), Arc::default());
        let sender = local().await;
        sender.send_to(&[42], addr).await.unwrap();
        // Wait for the actual notification: readable() can also see a queued
        // block directly, masking a missing wake for a sleeping pump.
        timeout(
            Duration::from_secs(2),
            input.0[1].shared.readable.notified(),
        )
        .await
        .unwrap();
        let mut dst = [0];
        assert_eq!(
            input.try_recv(1, &mut dst).unwrap(),
            (1, sender.local_addr().unwrap().port())
        );
        assert_eq!(dst, [42]);
        drop(input);
        let _rebound = std::net::UdpSocket::bind(addr).unwrap();
    }

    #[tokio::test]
    async fn grouped_video_passes_the_wake_limit_and_delivers_the_tail_in_order() {
        let sockets = Arc::new([local().await, local().await]);
        let video = sockets[1].local_addr().unwrap();
        let audio = sockets[0].local_addr().unwrap();
        let sender = local().await;
        // Prime the burst before starting either reader. Empty datagrams
        // consume a receive turn but must never enter the queue.
        for n in 0..=VIDEO_WAKE_PACKETS {
            sender.send_to(&[n as u8], video).await.unwrap();
        }
        sender.send_to(&[], video).await.unwrap();
        sender.send_to(&[99], audio).await.unwrap();
        let mut input = Ingress::start::<true>(sockets, Ipv4Addr::LOCALHOST.into(), Arc::default());
        let mut dst = [0];
        assert_eq!(next(&mut input, 0, &mut dst).await, 1);
        assert_eq!(dst, [99]);
        for n in 0..=VIDEO_WAKE_PACKETS {
            assert_eq!(next(&mut input, 1, &mut dst).await, 1);
            assert_eq!(dst, [n as u8]);
        }
        assert_eq!(
            input.try_recv(1, &mut dst).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn one_packet_is_ready_immediately_and_lanes_keep_their_order() {
        let sockets = Arc::new([local().await, local().await]);
        let mut input = Ingress::new(sockets.clone(), Ipv4Addr::LOCALHOST.into(), Arc::default());
        let sender = local().await;
        let mut dst = [0; 16];
        let audio = sockets[0].local_addr().unwrap();
        sender.send_to(&[], audio).await.unwrap();
        sender.send_to(&[9], audio).await.unwrap();
        assert_eq!(next(&mut input, 0, &mut dst).await, 1);
        assert_eq!(dst[0], 9);
        for n in 0..8 {
            for channel in 0..2 {
                let target = sockets[channel].local_addr().unwrap();
                sender.send_to(&[channel as u8, n], target).await.unwrap();
            }
        }
        for channel in [1, 0] {
            for n in 0..8 {
                assert_eq!(next(&mut input, channel, &mut dst).await, 2);
                assert_eq!(dst[..2], [channel as u8, n]);
            }
            assert_eq!(
                input.try_recv(channel, &mut dst).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
    }

    #[tokio::test]
    async fn full_pool_waits_without_overwriting_or_truncating() {
        let sockets = Arc::new([local().await, local().await]);
        let mut input = Ingress::new(sockets.clone(), Ipv4Addr::LOCALHOST.into(), Arc::default());
        // Seed the maximum lengths directly. The loopback MTU may be smaller.
        {
            let mut queue = input.0[0].shared.lock();
            for n in 0..BLOCKS[0] {
                assert_eq!(queue.push(&vec![n as u8; MAX_PACKET], 5900), Some(n == 0));
            }
            assert_eq!(queue.push(&[42], 5900), None);
        }
        assert_eq!(input.peak_bytes(0), BLOCKS[0] * BLOCK_BYTES);
        local()
            .await
            .send_to(&[42], sockets[0].local_addr().unwrap())
            .await
            .unwrap();
        tokio::task::yield_now().await;
        let mut dst = vec![0; MAX_PACKET];
        assert_eq!(
            input.try_recv(0, &mut dst[..1]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        for n in 0..BLOCKS[0] {
            assert_eq!(next(&mut input, 0, &mut dst).await, MAX_PACKET);
            assert!(dst.iter().all(|&b| b == n as u8));
        }
        assert_eq!(next(&mut input, 0, &mut dst).await, 1);
        assert_eq!(dst[0], 42);
    }

    #[tokio::test]
    async fn wrong_peer_is_ignored_and_drop_releases_both_ports_synchronously() {
        let sockets = Arc::new([local().await, local().await]);
        let addresses = sockets.each_ref().map(|s| s.local_addr().unwrap());
        let input = Ingress::new(
            sockets.clone(),
            Ipv4Addr::UNSPECIFIED.into(),
            Arc::default(),
        );
        local().await.send_to(&[9], addresses[0]).await.unwrap();
        assert!(
            timeout(Duration::from_millis(30), input.readable(0))
                .await
                .is_err()
        );
        drop(input);
        assert_eq!(Arc::strong_count(&sockets), 1);
        drop(sockets);
        let _ports = addresses.map(|addr| std::net::UdpSocket::bind(addr).unwrap());
    }

    #[test]
    fn only_three_consecutive_transient_errors_are_retried() {
        use io::ErrorKind::{ConnectionRefused, ConnectionReset, Interrupted, InvalidInput};
        for kind in [ConnectionRefused, ConnectionReset, Interrupted] {
            assert!(retryable(kind, 2));
            assert!(!retryable(kind, 3));
        }
        assert!(!retryable(InvalidInput, 0));
    }

    #[tokio::test]
    async fn a_full_lane_does_not_block_the_other_lane_or_shutdown() {
        check_full_lane::<false>(0).await;
        check_full_lane::<true>(1).await;
    }

    async fn check_full_lane<const GROUP_VIDEO: bool>(full: usize) {
        let sockets = Arc::new([local().await, local().await]);
        let mut input = Ingress::start::<GROUP_VIDEO>(
            sockets.clone(),
            Ipv4Addr::LOCALHOST.into(),
            Arc::default(),
        );
        let worker = input.1.as_ref().unwrap().thread.thread();
        assert_ne!(worker.id(), thread::current().id());
        let shared = Arc::downgrade(&input.0[full].shared);
        {
            let mut queue = input.0[full].shared.lock();
            let packet = vec![0; MAX_PACKET];
            for _ in 0..BLOCKS[full] {
                assert!(queue.push(&packet, 5901).is_some());
            }
        }
        let sender = local().await;
        sender
            .send_to(&[1], sockets[full].local_addr().unwrap())
            .await
            .unwrap();
        sender
            .send_to(&[2], sockets[1 - full].local_addr().unwrap())
            .await
            .unwrap();
        let mut dst = [0];
        assert_eq!(next(&mut input, 1 - full, &mut dst).await, 1);
        assert_eq!(dst, [2]);
        drop(input);
        assert!(shared.upgrade().is_none());
        assert_eq!(Arc::strong_count(&sockets), 1);
    }

    #[tokio::test]
    async fn immediate_cancellation_joins_before_reuse_without_a_runtime_tick() {
        let sockets = Arc::new([local().await, local().await]);
        for _ in 0..4 {
            let input = Ingress::new(sockets.clone(), Ipv4Addr::LOCALHOST.into(), Arc::default());
            assert!(input.1.is_some());
            let shared = Arc::downgrade(&input.0[1].shared);
            drop(input);
            assert!(shared.upgrade().is_none());
            assert_eq!(Arc::strong_count(&sockets), 1);
        }
    }

    #[tokio::test]
    async fn terminal_error_follows_the_last_complete_burst() {
        let sockets = Arc::new([local().await, local().await]);
        let mut input = Ingress::new(sockets.clone(), Ipv4Addr::LOCALHOST.into(), Arc::default());
        local()
            .await
            .send_to(&[7], sockets[1].local_addr().unwrap())
            .await
            .unwrap();
        timeout(Duration::from_secs(2), input.readable(1))
            .await
            .unwrap()
            .unwrap();
        // A second packet and a terminal error arrive before the pump has
        // finished the first burst. The error must not discard its tail.
        assert_eq!(input.0[1].shared.lock().push(&[8], 5901), Some(false));
        input.0[1]
            .shared
            .fail(io::Error::from(io::ErrorKind::ConnectionAborted));
        let mut dst = [0];
        for expected in [7, 8] {
            assert_eq!(next(&mut input, 1, &mut dst).await, 1);
            assert_eq!(dst, [expected]);
        }
        assert_eq!(
            input.try_recv(1, &mut dst).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let error = timeout(Duration::from_secs(2), input.readable(1))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[cfg(any(target_os = "android", target_os = "linux"))]
    #[tokio::test(flavor = "current_thread")]
    async fn both_readers_progress_while_the_original_reactor_is_not_polled() {
        let sockets = Arc::new([local().await, local().await]);
        let addresses = sockets.each_ref().map(|s| s.local_addr().unwrap());
        let peer = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut input = Ingress::new(sockets.clone(), Ipv4Addr::LOCALHOST.into(), Arc::default());
        // No await after creation: the originating runtime has no worker
        // thread and cannot service a readiness event during either round.
        let limit = std::time::Instant::now() + Duration::from_secs(2);
        for round in 0..2 {
            for (index, addr) in addresses.iter().enumerate() {
                let packet = [round, index as u8];
                peer.send_to(&packet, addr).unwrap();
                let mut dst = [0; 2];
                loop {
                    match input.try_recv(index, &mut dst) {
                        Ok((2, _)) => break,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            assert!(
                                std::time::Instant::now() < limit,
                                "independent reader stalled"
                            );
                            thread::sleep(Duration::from_millis(1));
                        }
                        _ => panic!("unexpected loopback datagram or read failure"),
                    }
                }
                assert_eq!(dst, packet);
            }
        }
    }

    #[tokio::test]
    async fn original_socket_still_sends_from_its_bound_port() {
        let sockets = Arc::new([local().await, local().await]);
        let peer = local().await;
        let mut input = Ingress::new(sockets.clone(), Ipv4Addr::LOCALHOST.into(), Arc::default());
        let address = sockets[0].local_addr().unwrap();
        let mut dst = [0];
        peer.send_to(&[1], address).await.unwrap();
        assert_eq!(next(&mut input, 0, &mut dst).await, 1);
        sockets[0]
            .send_to(&[2], peer.local_addr().unwrap())
            .await
            .unwrap();
        let (n, source) = timeout(Duration::from_secs(2), peer.recv_from(&mut dst))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((n, source, dst), (1, address, [2]));
    }
}
