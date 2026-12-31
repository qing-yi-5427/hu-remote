//! OS loopback with synthetic WebCrypto vectors. Ephemeral ports keep the
//! tests independent of installed clients and any live remote sessions.

use super::*;
use crate::hp_control::{Answer, Ports, StreamKeys, Video};
use std::{
    net::{SocketAddr, UdpSocket},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(3);

fn vector(name: &str) -> Vec<u8> {
    let hex = include_str!("test-vectors.txt")
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(id, _)| *id == name)
        .unwrap()
        .1;
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|d| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap())
        .collect()
}

fn keys(id: u8) -> StreamKeys {
    StreamKeys {
        audio: std::array::from_fn(|i| i as u8 + id * 19),
        video: std::array::from_fn(|i| i as u8 + id * 19 + 37),
    }
}

fn config(generation: u64) -> StreamConfig {
    let mut config = StreamConfig {
        answer: Answer {
            version: 2,
            audio_ssrc: 1111,
            video: Video {
                ssrc: u32::MAX,
                width: 3840,
                height: 2160,
                stripes: 2,
            },
        },
        generation,
        codec: VideoCodec::H264,
        video_ssrc: 99,
        audio_ssrc: 98,
        initial: true,
        ..Default::default()
    };
    config.feedback.rate_control = false;
    config
}

struct Peer {
    udp: [UdpSocket; 2],
    dest: [SocketAddr; 2],
}

impl Peer {
    fn open() -> (Self, MediaSession) {
        let ip = "127.0.0.1:0".parse::<SocketAddr>().unwrap();
        let udp = std::array::from_fn(|_| {
            let udp = UdpSocket::bind(ip).unwrap();
            udp.set_read_timeout(Some(TIMEOUT)).unwrap();
            udp
        });
        let ports = udp.each_ref().map(|s| s.local_addr().unwrap().port());
        let session = MediaSession::bind_ports(ip, ip, [0; 2], ports).unwrap();
        let dest = udp.each_ref().map(|s| {
            let (n, addr) = s.recv_from(&mut [0u8; 1]).unwrap();
            assert_eq!(n, 0);
            addr
        });
        assert_ne!(dest[0], dest[1]);
        (Self { udp, dest }, session)
    }

    fn send(&self, channel: usize, name: &str) {
        self.send_raw(channel, &vector(name));
    }

    fn send_raw(&self, channel: usize, bytes: &[u8]) {
        assert_eq!(
            self.udp[channel]
                .send_to(bytes, self.dest[channel])
                .unwrap(),
            bytes.len()
        );
    }

    fn expect_empty(&self, channel: usize) {
        let socket = &self.udp[channel];
        socket.set_nonblocking(true).unwrap();
        let result = socket.recv_from(&mut [0; 256]);
        socket.set_nonblocking(false).unwrap();
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    fn recv(&self, channel: usize) -> Vec<u8> {
        let mut buffer = [0; 256];
        let (n, addr) = self.udp[channel].recv_from(&mut buffer).unwrap();
        assert_eq!(addr, self.dest[channel]);
        buffer[..n].to_vec()
    }
}

fn pump(session: &mut MediaSession, count: usize) -> Vec<MediaEvent> {
    let mut events = Vec::new();
    let mut seen = 0;
    let deadline = Instant::now() + TIMEOUT;
    while seen < count {
        seen += session.poll(|e| events.push(e)).unwrap();
        assert!(Instant::now() < deadline, "saw {seen} of {count} datagrams");
        if seen < count {
            std::thread::yield_now();
        }
    }
    events
}

#[test]
fn protected_rtp_before_answer_and_epoch_rollover() {
    let (peer, mut session) = Peer::open();
    let first = 1 + (1u64 << 32);
    session.stage(first, &keys(1)).unwrap();
    assert!(session.stage(first, &keys(2)).is_err());
    assert!(session.commit(config(first + 1)).is_err());
    for channel in ["1-sr", "1-v65535", "1-v1", "1-v0", "1-v0"] {
        peer.send(1, channel);
    }
    for channel in ["1-a65534", "1-a0", "1-a65535", "1-a1"] {
        peer.send(0, channel);
    }
    assert!(pump(&mut session, 9).is_empty());
    session.commit(config(first)).unwrap();
    let mut video = Vec::new();
    let mut audio = Vec::new();
    for e in pump(&mut session, 8) {
        match e {
            MediaEvent::Video(p) => {
                assert_eq!(p.generation, first);
                if p.don == 65535 {
                    assert_eq!(p.stamp.sender_ntp, Some((345678u64 << 32) | 0x8000_0000));
                    assert_eq!(p.data, [0, 0, 0, 1, 0x65, 0x88]);
                    assert!(p.key && p.random_access);
                } else {
                    assert_eq!(p.data, [0, 0, 0, 1, 0x41, 0x9a]);
                    assert!(!p.key && !p.random_access);
                }
                video.push((p.don, p.frame, p.stripe));
            }
            MediaEvent::Audio(a) => {
                assert_eq!(a.generation, first);
                assert_eq!(a.lost, 0);
                assert_eq!(a.data, [a.seq as u8, 0, 0xff]);
                audio.push(a.seq);
            }
            _ => panic!("unexpected media event"),
        }
    }
    assert_eq!(video, [(65535, 65535, 0), (65536, 65535, 1), (65537, 1, 0)]);
    assert_eq!(audio, [65534, 65535, 0, 1]);
    for ack in ["1-ack65535", "1-ack0", "1-ack1"] {
        assert_eq!(peer.recv(1), vector(ack));
    }
    session.stage(first + 1, &keys(2)).unwrap();
    peer.send(1, "2-v65535");
    assert!(pump(&mut session, 1).is_empty());
    session.abort(first + 1);
    assert!(session.commit(config(first + 1)).is_err());
    session.stage(first + 2, &keys(2)).unwrap();
    peer.send(1, "2-v65535");
    assert!(pump(&mut session, 1).is_empty());
    session.abort(first + 1);
    session.commit(config(first + 2)).unwrap();
    let events = pump(&mut session, 1);
    assert!(matches!(&events[..],[MediaEvent::Video(p)] if p.generation == first + 2));
    assert_eq!(peer.recv(1), vector("2-ack65535"));
    peer.send(1, "1-v3");
    peer.send(1, "2-foreign");
    let mut damaged = vector("2-v0");
    damaged[21] ^= 1;
    peer.send_raw(1, &damaged);
    assert!(pump(&mut session, 3).is_empty());
    peer.send(1, "2-unsupported");
    assert!(matches!(
        &pump(&mut session, 1)[..],
        [MediaEvent::UnsupportedVideo {
            payload_type: 100,
            ..
        }]
    ));
    peer.send(1, "2-v0");
    assert!(matches!(&pump(&mut session,1)[..],[MediaEvent::Video(p)] if p.don == 65536));
    assert_eq!(peer.recv(1), vector("2-ack0"));
}

#[test]
fn geometry_request_buffers_only_feedback_and_yields_to_answer_or_timeout() {
    let gate = FeedbackGate::default();
    let (peer, session) = Peer::open();
    let mut session = session.with_feedback_gate(&gate);
    session.stage(1, &keys(1)).unwrap();
    session.commit(config(1)).unwrap();

    // Use a future start for the simulated handover, independent of OS scheduling.
    gate.begin_resize(Instant::now() + TIMEOUT);
    session.stage(2, &keys(2)).unwrap();
    peer.send(1, "1-v65535");
    let events = pump(&mut session, 1);
    assert!(matches!(&events[..], [MediaEvent::Video(p)] if p.generation == 1));
    peer.expect_empty(1);
    let answer = gate.answer();
    gate.end_resize();
    session.poll(|_| {}).unwrap();
    peer.expect_empty(1);
    session.abort(2);
    drop(answer);
    session.poll(|_| {}).unwrap();
    assert_eq!(peer.recv(1), vector("1-ack65535"));

    // A missing answer cannot starve the original stream.
    let start = Instant::now();
    gate.begin_resize(start);
    let until = gate.resize_until().unwrap();
    assert!(until > start && until <= start + Duration::from_millis(100));
    gate.begin_resize(start - Duration::from_millis(101));
    session.stage(3, &keys(2)).unwrap();
    peer.send(1, "1-v0");
    pump(&mut session, 1);
    assert_eq!(peer.recv(1), vector("1-ack0"));
}

#[test]
fn unresolved_answers_defer_retries_and_rejection_preserves_old_feedback_order() {
    let gate = FeedbackGate::default();
    let (peer, session) = Peer::open();
    let mut session = session.with_feedback_gate(&gate);
    session.stage(1, &keys(1)).unwrap();
    session.commit(config(1)).unwrap();
    session.stage(2, &keys(2)).unwrap();
    peer.send(1, "1-v65535");
    pump(&mut session, 1);
    // The old stream is live throughout an outstanding offer.
    assert_eq!(peer.recv(1), vector("1-ack65535"));

    let first = gate.answer();
    let later = gate.answer();
    for name in ["1-v0", "1-v1"] {
        peer.send(1, name);
        let events = pump(&mut session, 1);
        assert!(matches!(&events[..], [MediaEvent::Video(p)] if p.generation == 1));
    }
    peer.expect_empty(1);
    session.abort(2);
    drop(first);
    session.poll(|_| {}).unwrap();
    peer.expect_empty(1);
    assert!(gate.pending());
    drop(later);
    session.poll(|_| {}).unwrap();
    for ack in ["1-ack0", "1-ack1"] {
        assert_eq!(peer.recv(1), vector(ack));
    }
    peer.expect_empty(1);
}

#[test]
fn accepted_answer_follows_worker_command_and_discards_only_previous_feedback() {
    let gate = FeedbackGate::default();
    let (peer, session) = Peer::open();
    let (tx, rx) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let worker = MediaWorker::start(
        session.with_feedback_gate(&gate),
        Arc::new(move |ev| {
            if let MediaEvent::Video(p) = ev {
                tx.send((p.generation, p.don)).unwrap();
                if p.generation == 1 && p.don == 65536 {
                    // Hold the worker until commit is queued. No timing sleeps.
                    wait.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                }
            }
        }),
    )
    .unwrap();
    worker.stage(1, &keys(1)).unwrap();
    worker.commit(config(1)).unwrap();
    worker.stage(2, &keys(2)).unwrap();
    peer.send(1, "1-v65535");
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), (1, 65535));
    assert_eq!(peer.recv(1), vector("1-ack65535"));

    let held = gate.answer();
    peer.send(1, "2-v65535"); // Early media must survive the handover.
    peer.send(1, "1-v0");
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), (1, 65536));
    worker.commit_answer(config(2), Some(held)).unwrap();
    assert!(gate.pending());
    peer.expect_empty(1);
    resume.send(()).unwrap();
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), (2, 65535));
    assert!(!gate.pending());
    assert_eq!(peer.recv(1), vector("2-ack65535"));
    peer.send(1, "2-v0");
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), (2, 65536));
    assert_eq!(peer.recv(1), vector("2-ack0"));
}

#[test]
fn a_dropped_answer_unblocks_just_its_own_session() {
    let gates = [FeedbackGate::default(), FeedbackGate::default()];
    let mut sessions = gates.each_ref().map(|gate| {
        let (peer, session) = Peer::open();
        let mut session = session.with_feedback_gate(gate);
        session.stage(1, &keys(1)).unwrap();
        session.commit(config(1)).unwrap();
        (peer, session)
    });
    let ignored = gates[0].answer();
    for (_, session) in &mut sessions {
        session.full_intra(1).unwrap();
    }
    assert_eq!(sessions[1].0.recv(1), vector("1-fir"));
    sessions[0].0.expect_empty(1);
    drop(ignored);
    sessions[0].1.poll(|_| {}).unwrap();
    assert_eq!(sessions[0].0.recv(1), vector("1-fir"));
}

#[test]
fn worker_preserves_feedback_order_and_wakes_after_idle() {
    let (peer, session) = Peer::open();
    let (tx, rx) = mpsc::channel();
    let worker = MediaWorker::start(session, Arc::new(move |ev| tx.send(ev).unwrap())).unwrap();
    assert!(
        worker
            .set_ports(Ports {
                audio: 22,
                video: 5901
            })
            .is_err()
    );
    let mut config = config(1);
    config.feedback.rate_control = true;
    worker.stage(1, &keys(1)).unwrap();
    worker.commit(config).unwrap();
    worker.full_intra(2).unwrap(); // stale request never consumes an index
    worker.full_intra(1).unwrap();
    assert_eq!(peer.recv(1), vector("1-fir"));
    worker.note_input().unwrap();
    peer.send(1, "1-v65535");
    peer.send(1, "1-v65535");
    peer.send(1, "1-v1"); // Missing DON 0, force the assembler timer
    peer.send(0, "1-a65534");
    let mut videos = 0;
    let mut audio = 0;
    let mut stalls = 0;
    loop {
        match rx.recv_timeout(TIMEOUT).unwrap() {
            MediaEvent::Video(p) => {
                assert_eq!(p.don, 65535);
                videos += 1;
            }
            MediaEvent::Audio(_) => audio += 1,
            MediaEvent::Stalled {
                expected_don,
                buffered,
                ..
            } => {
                assert_eq!((expected_don, buffered), (Some(65536), 1));
                stalls += 1;
            }
            MediaEvent::Stats(stats) => {
                assert_eq!(stats.packets, [1, 2]);
                assert_eq!(stats.rejected, [0, 1]);
                assert_eq!(stats.assembly.pictures, 1);
                assert_eq!(stats.assembly_stalls, 1);
                // An authenticated fragment waiting behind a missing DON is
                // not a delivered unit and cannot supply an output timestamp.
                assert_eq!(stats.media_units, [1, 1, 0, 0, 0]);
                assert_eq!(stats.correlated_units, [0; 5]);
                assert_eq!(stats.sender_reports, [0; 5]);
                assert_eq!(stats.video_network[0].unwrap().received, 2);
                assert_eq!(stats.audio_network.unwrap().received, 1);
                assert!(stats.feedback_sent >= 5);
                break;
            }
            _ => panic!("unexpected media event"),
        }
    }
    assert_eq!((videos, audio, stalls), (1, 1, 1));
    assert_eq!(&peer.recv(0)[..4], &[0x81, 201, 0, 7]);
    let mut rate = false;
    let mut next_index = 2;
    loop {
        let p = peer.recv(1);
        let pos = p.len() - 14;
        let index = u32::from_be_bytes(p[pos..pos + 4].try_into().unwrap());
        assert_eq!(index, 0x8000_0000 | next_index);
        if next_index == 2 {
            assert_eq!(p[..4], [0x80, 204, 0, 3]);
        } else if p[..4] == [0x81, 201, 0, 7] {
            break;
        } else {
            assert_eq!(p[..4], [0x80, 204, 0, 7]);
            rate = true;
        }
        next_index += 1;
    }
    assert!(rate);
    drop(worker);
    for port in peer.dest {
        UdpSocket::bind(port).unwrap();
    }
}

#[test]
fn drop_from_the_media_callback_never_joins_itself() {
    let (peer, session) = Peer::open();
    let thread_owner = Arc::new(Mutex::new(None::<MediaWorker>));
    let handle = thread_owner.clone();
    let (tx, rx) = mpsc::channel();
    let worker = MediaWorker::start(
        session,
        Arc::new(move |e| {
            if let MediaEvent::Video(_) = e {
                drop(handle.lock().unwrap().take());
                tx.send(()).unwrap();
            }
        }),
    )
    .unwrap();
    worker.stage(1, &keys(1)).unwrap();
    worker.commit(config(1)).unwrap();
    *thread_owner.lock().unwrap() = Some(worker);
    peer.send(1, "1-v65535");
    rx.recv_timeout(TIMEOUT).unwrap();
    assert!(thread_owner.lock().unwrap().is_none());
}

#[test]
fn port_changes_redirect_only_encrypted_feedback_and_recovery_silences_old_stream() {
    let (peer, mut session) = Peer::open();
    let alternate = UdpSocket::bind("127.0.0.1:0").unwrap();
    alternate.set_read_timeout(Some(TIMEOUT)).unwrap();
    session
        .set_ports(Ports {
            audio: peer.udp[0].local_addr().unwrap().port(),
            video: alternate.local_addr().unwrap().port(),
        })
        .unwrap();
    let mut buffer = [0; 256];
    assert_eq!(alternate.recv_from(&mut buffer).unwrap(), (0, peer.dest[1]));
    session.stage(1, &keys(1)).unwrap();
    session.commit(config(1)).unwrap();
    session.full_intra(1).unwrap();
    let (n, from) = alternate.recv_from(&mut buffer).unwrap();
    assert_eq!(from, peer.dest[1]);
    assert_eq!(&buffer[..n], vector("1-fir"));
    session.silence_feedback(1);
    peer.send(1, "1-v65535");
    assert!(matches!(&pump(&mut session, 1)[..], [MediaEvent::Video(_)]));
    session.full_intra(1).unwrap();
    alternate.set_nonblocking(true).unwrap();
    assert_eq!(
        alternate.recv_from(&mut buffer).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn refuse_wildcards_and_wrong_address_family() {
    for (local, peer) in [
        ("0.0.0.0:0", "127.0.0.1:0"),
        ("127.0.0.1:0", "[::1]:0"),
        ("127.0.0.1:0", "224.0.0.1:0"),
    ] {
        assert!(
            MediaSession::bind_ports(
                local.parse().unwrap(),
                peer.parse().unwrap(),
                [0; 2],
                [0; 2]
            )
            .is_err()
        );
    }
}
