use super::ingress::Ingress;
use super::{BatchTiming, Relaxed, Stats, Stream, WebSocket, WebSocketUpgrade, bind, pump};
use axum::{Router, routing::get, serve::Listener};
use futures_util::{SinkExt, StreamExt};
use std::{net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader, DuplexStream, duplex},
    net::UdpSocket,
    sync::mpsc,
    time::timeout,
};
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};

// Exercise axum's real WebSocket with a fixed receive window. A TCP loopback
// socket can absorb a platform-dependent amount of data before blocking.
struct OneConnection(Option<DuplexStream>);

impl Listener for OneConnection {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.0.take() {
            Some(stream) => (stream, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn bounded_websocket() -> (WebSocket, WebSocketStream<BufReader<DuplexStream>>) {
    let (server, client) = duplex(512);
    let (tx, mut rx) = mpsc::channel(1);
    let app = Router::new().route(
        "/media",
        get(move |ws: WebSocketUpgrade| async move {
            ws.on_upgrade(move |socket| async move {
                assert!(tx.send(socket).await.is_ok());
            })
        }),
    );
    let listener = tokio::spawn(async move {
        axum::serve(OneConnection(Some(server)), app).await.unwrap();
    });
    let (client, _) = client_async("ws://127.0.0.1/media", BufReader::with_capacity(8, client))
        .await
        .unwrap();
    let server = rx.recv().await.unwrap();
    listener.abort();
    let _ = listener.await;
    (server, client)
}

async fn exercise_blocked_pump(cancel: bool) {
    let (mut server, mut client) = bounded_websocket().await;
    let local = (Ipv4Addr::LOCALHOST, 0).into();
    let peer = bind(local, [0; 2]).unwrap();
    let udp = Arc::new(bind(local, [0; 2]).unwrap());
    let addresses = udp.each_ref().map(|socket| socket.local_addr().unwrap());
    let bindings = Arc::downgrade(&udp);
    // The pass-through mode makes every sequence number visible to the test.
    // Both modes use the same ingress, WebSocket flush and cancellation path.
    let stream = Stream {
        remote: local,
        ports: peer
            .each_ref()
            .map(|socket| socket.local_addr().unwrap().port()),
        receiver: None,
    };
    let stats = Arc::new(Stats::default());
    let counters = stats.clone();
    let worker = tokio::spawn(async move { pump(&mut server, &udp, stream, &counters).await });

    peer[1].send_to(&[0; 1200], addresses[1]).await.unwrap();
    // Peek at the first frame without consuming it. Even with the 8-byte
    // BufReader, the 512-byte pipe cannot hold this complete frame.
    assert!(!client.get_mut().fill_buf().await.unwrap().is_empty());
    const COUNT: u8 = 8;
    const SIZE: usize = 256;
    for seq in 1..=COUNT {
        for lane in [1, 0] {
            peer[lane]
                .send_to(&[seq; SIZE], addresses[lane])
                .await
                .unwrap();
        }
    }
    // Both high-water marks must advance while the first write is blocked.
    // Only the independent reader can publish them at this point.
    let expected = u64::from(COUNT) * ((SIZE + super::ingress::PREFIX) as u64);
    while stats
        .ingress
        .peak_bytes
        .iter()
        .any(|v| v.load(Relaxed) < expected)
    {
        tokio::task::yield_now().await;
    }
    assert!(stats.slowest.lock().unwrap().channel.is_none());
    if cancel {
        // Drop the in-progress pump while the page is still not reading.
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
    } else {
        // A control message sent during the stall must reach the same UDP
        // peer after recovery. No ordering between audio and video is assumed.
        client
            .send(Message::Binary(vec![0, 42].into()))
            .await
            .unwrap();
        let mut next = [1u8, 0];
        for _ in 0..=2 * COUNT {
            let message = client.next().await.unwrap().unwrap();
            assert!(message.is_binary());
            let bytes = message.into_data();
            let lane = usize::from(bytes[0]);
            let seq = next[lane];
            assert_eq!(bytes.len(), if seq == 0 { 1201 } else { SIZE + 1 });
            assert!(bytes[1..].iter().all(|&byte| byte == seq));
            next[lane] += 1;
        }
        assert_eq!(next, [COUNT + 1; 2]);
        let mut report = [0; 2];
        let (n, from) = peer[0].recv_from(&mut report).await.unwrap();
        assert_eq!((n, report[0], from), (1, 42, addresses[0]));
        client.close(None).await.unwrap();
        worker.await.unwrap().unwrap();
        assert_eq!(stats.packets[0].load(Relaxed), u64::from(COUNT));
        assert_eq!(stats.packets[1].load(Relaxed), u64::from(COUNT) + 1);
    }
    assert!(bindings.upgrade().is_none());
    // No sleep or retry. This also detects a surviving duplicate descriptor.
    let _rebound = addresses.map(|addr| std::net::UdpSocket::bind(addr).unwrap());
}

#[tokio::test]
async fn websocket_resume_preserves_both_lanes_and_close_releases_ports() {
    timeout(Duration::from_secs(5), exercise_blocked_pump(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelling_a_blocked_websocket_write_releases_ports_without_a_read() {
    timeout(Duration::from_secs(5), exercise_blocked_pump(true))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stalled_video_consumer_keeps_audio_live_and_video_in_order() {
    let bind = || UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));
    let udp = Arc::new([bind().await.unwrap(), bind().await.unwrap()]);
    let peer = bind().await.unwrap();
    let audio = udp[0].local_addr().unwrap();
    let video = udp[1].local_addr().unwrap();
    let mut input = Ingress::new(udp, Ipv4Addr::LOCALHOST.into(), Arc::default());
    // Hold back the video consumer across multiple buffer boundaries. Pace
    // the producer by receiver progress, independent of host socket limits.
    let mut data = [0u8; 1200];
    timeout(Duration::from_secs(5), async {
        for n in 0..384u32 {
            data[..4].copy_from_slice(&n.to_be_bytes());
            peer.send_to(&data, video).await.unwrap();
            if n % 4 == 3 {
                while input.peak_bytes(1) < (n as usize + 1) * (data.len() + super::ingress::PREFIX)
                {
                    tokio::task::yield_now().await;
                }
            }
        }
        peer.send_to(&[42], audio).await.unwrap();
        input.readable(0).await.unwrap();
        let port = peer.local_addr().unwrap().port();
        assert_eq!(input.try_recv(0, &mut data).unwrap(), (1, port));
        assert_eq!(data[0], 42);
        for n in 0..384u32 {
            assert_eq!(input.try_recv(1, &mut data).unwrap(), (data.len(), port));
            assert_eq!(data[..4], n.to_be_bytes());
        }
    })
    .await
    .unwrap();
}

#[test]
fn slowest_turn_keeps_correlated_phases_even_when_flush_peaks_elsewhere() {
    let stats = Stats::default();
    let slow = BatchTiming {
        total_us: 6_000,
        feed_us: 200,
        flush_us: 50,
        channel: Some(1),
        accepted: 27,
    };
    let blocked = BatchTiming {
        total_us: 5_000,
        feed_us: 100,
        flush_us: 4_800,
        channel: Some(0),
        accepted: 2,
    };
    stats.record_timing(blocked);
    stats.record_timing(slow);
    stats.record_timing(blocked);
    let peak = *stats.slowest.lock().unwrap();
    assert_eq!(peak.total_us, 6_000);
    assert_eq!(peak.feed_us, 200);
    assert_eq!(peak.flush_us, 50);
    assert_eq!(peak.channel, Some(1));
    assert_eq!(peak.accepted, 27);
    assert_eq!(stats.flush_us.load(Relaxed), 4_800);
}
