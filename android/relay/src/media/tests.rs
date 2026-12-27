use super::*;
use axum::{Router, routing::get};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

// The two WebCrypto fixtures span a sequence number wrap. They use the
// same test-only master material and SSRC as the shared SRTP tests.
const FIRST: &str = "90e0fffe00000064deadbeefabcd0001010203043fd3b541d6ab650813c7ab8b34519f6449";
const NEXT: &str = "90e0000000000064deadbeefabcd0001010203045b782407527fad7e5142dfec651815ef10";
const REPORT: &str = "80c80003deadbeef83e1a77221568c0080000001cace40b95ad36527d55b";

fn hex(input: &str) -> Vec<u8> {
    input
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|digits| u8::from_str_radix(std::str::from_utf8(digits).unwrap(), 16).unwrap())
        .collect()
}

fn setup() -> Vec<u8> {
    let mut bytes = vec![srtp::CONFIGURE, 0, 0, 0, 1];
    for _ in 0..4 {
        bytes.extend(1u8..=32);
        bytes.extend((242u8..=255).rev());
    }
    bytes
}

async fn round_trip(test_addr: SocketAddr) {
    let peer = bind(test_addr, [0; 2]).unwrap();
    let ports = peer.each_ref().map(|s| s.local_addr().unwrap().port());
    let targets = Arc::new(bind(test_addr, [0; 2]).unwrap());
    let stats = Arc::new(Stats::default());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = socket.local_addr().unwrap();
    let mapped = targets.clone();
    let counters = stats.clone();
    let app = Router::new().route(
        "/media",
        get(move |ws: WebSocketUpgrade| {
            let stream = Stream {
                remote: test_addr,
                ports,
                receiver: Some(MediaReceiver::default()),
            };
            async move {
                stream.prime(&mapped).await;
                ws.on_upgrade(move |mut ws| async move {
                    let _ = pump(&mut ws, &mapped, stream, &counters).await;
                })
            }
        }),
    );
    let task = tokio::spawn(async move {
        axum::serve(socket, app).await.unwrap();
    });
    let (mut client, _) = connect_async(format!("ws://{ws_addr}/media"))
        .await
        .unwrap();
    for i in 0..2 {
        let (n, from) = peer[i].recv_from(&mut [0; 1]).await.unwrap();
        assert_eq!(n, 0);
        assert_eq!(from, targets[i].local_addr().unwrap());
    }
    client
        .send(ClientMessage::Binary(setup().into()))
        .await
        .unwrap();
    let ready = client.next().await.unwrap().unwrap();
    assert_eq!(ready.into_data().as_ref(), &[srtp::READY, 0, 0, 0, 1]);
    client
        .send(ClientMessage::Binary(vec![srtp::COMMIT, 0, 0, 0, 1].into()))
        .await
        .unwrap();
    let mut plain = vec![srtp::FEEDBACK, 0, 0, 0, 1, 1];
    plain.extend(hex("80c80003deadbeef020406080a0c0e10"));
    client
        .send(ClientMessage::Binary(plain.into()))
        .await
        .unwrap();
    let mut received = [0; 128];
    let (n, _) = peer[1].recv_from(&mut received).await.unwrap();
    assert_eq!(&received[..n], &hex(REPORT));
    for i in [1, 0] {
        let dest = targets[i].local_addr().unwrap();
        // Send video from the other socket on the same interface. The
        // different port must neither bypass nor preempt validation.
        for sample in [FIRST, FIRST, NEXT] {
            peer[0].send_to(&hex(sample), dest).await.unwrap();
        }
        let mut seq = Vec::new();
        while seq.len() < 2 {
            let data = client.next().await.unwrap().unwrap().into_data();
            assert_eq!(data[0], srtp::BATCH);
            assert_eq!((data.len() - 5) % 34, 0);
            for record in data[5..].as_chunks::<34>().0 {
                assert_eq!(&record[..7], &[0, 0, 0, 1, i as u8, 0, 27]);
                assert_eq!(&record[27..], &[12, 34, 56, 78, 90, 3, 5]);
                seq.push(u16::from_be_bytes([record[9], record[10]]));
            }
        }
        assert_eq!(seq, [65534, 0]);
    }
    assert_eq!(stats.feedback_reports.load(Relaxed), 1);
    assert_eq!(
        stats
            .rejected_by_channel
            .each_ref()
            .map(|n| n.load(Relaxed)),
        [1, 1]
    );
    assert_eq!(stats.rejected_other_port.load(Relaxed), 1);
    assert_eq!(stats.configurations.load(Relaxed), 1);
    assert_eq!(stats.commits.load(Relaxed), 1);
    let batches = stats.batches.each_ref().map(|v| v.load(Relaxed));
    assert!(batches.iter().all(|n| (1..=2).contains(n)));
    assert_eq!(
        stats.single_video_batches.load(Relaxed),
        if batches[1] == 1 { 0 } else { 2 }
    );
    assert_eq!(stats.packets.each_ref().map(|n| n.load(Relaxed)), [2, 2]);
    client.close(None).await.unwrap();
    task.abort();
}

#[tokio::test]
async fn ipv4_and_ipv6_media_reject_replays_and_keep_feedback_on_the_same_interface() {
    for addr in ["127.0.0.1:0", "[::1]:0"] {
        timeout(Duration::from_secs(3), round_trip(addr.parse().unwrap()))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn port_notice_stays_on_the_existing_peer_and_feedback_requires_commit() {
    let address = "127.0.0.1:0".parse().unwrap();
    let peer = bind(address, [0; 2]).unwrap();
    let udp = bind(address, [0; 2]).unwrap();
    let stats = Stats::default();
    let mut stream = Stream {
        remote: address,
        ports: PORTS,
        receiver: Some(MediaReceiver::default()),
    };
    let ports = peer.each_ref().map(|s| s.local_addr().unwrap().port());
    for invalid in [&[2, 0, 80, 0, 80][..], &[3, 4], &[6, 0, 0, 0, 1], &[7, 1]] {
        assert!(
            stream
                .control(Bytes::copy_from_slice(invalid), &udp, &stats)
                .await
                .is_err()
        );
    }
    assert_eq!(stream.ports, PORTS);
    let mut announced = vec![2];
    announced.extend(ports.into_iter().flat_map(u16::to_be_bytes));
    stream
        .control(announced.into(), &udp, &stats)
        .await
        .unwrap();
    assert_eq!(stream.ports, ports);
    for i in 0..2 {
        let (n, from) = timeout(Duration::from_secs(1), peer[i].recv_from(&mut [0; 1]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(from, udp[i].local_addr().unwrap());
    }
    stream.control(setup().into(), &udp, &stats).await.unwrap();
    let mut report = vec![srtp::FEEDBACK, 0, 0, 0, 1, 1];
    report.extend(hex("80c80003deadbeef020406080a0c0e10"));
    assert!(stream.control(report.into(), &udp, &stats).await.is_err());
}
