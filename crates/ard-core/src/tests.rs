use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{Block, BlockDecrypt, BlockEncrypt, KeyInit};
use des::Des;
use flate2::{Compress, Compression, FlushCompress};
use rand::rngs::OsRng;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey, pkcs8::EncodePublicKey};

use sha2::{Digest, Sha256};
use crate::frame::{Codecs, Pixels};
use crate::wire::{Inbound, ReadWire, Tunnel};
use crate::{
    Authentication, ConnectCancellation, ConnectionOptions, DisplayMode, Error, Event,
    FrameQuality, Rect, connect, connect_with_quality_by_peer,
};

fn fixture() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn accept(listener: TcpListener) -> TcpStream {
    let (socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    socket
}

fn native_options(port: u16) -> ConnectionOptions {
    ConnectionOptions {
        pinned_server_key: None,
        host: "127.0.0.1".into(),
        port,
        auth: Authentication::MacAccount {
            username: "test".into(),
            password: "synthetic".into(),
        },
    }
}

#[test]
fn account_never_uses_vnc_password_or_none() {
    let (listener, port) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(listener);
        socket.write_all(b"RFB 003.889\n").unwrap();
        assert_eq!(&socket.array::<12>().unwrap(), b"RFB 003.889\n");
        socket.write_all(&[2, 1, 2]).unwrap();
        assert_eq!(socket.read(&mut [0]).unwrap(), 0);
    });
    assert!(matches!(
        connect(native_options(port)),
        Err(Error::Authentication(_))
    ));
    server.join().unwrap();
}

#[test]
fn quality_selection_uses_the_successfully_connected_address_of_a_hostname() {
    let (listener, port) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(listener);
        socket.write_all(b"RFB 003.889\n").unwrap();
        assert_eq!(&socket.array::<12>().unwrap(), b"RFB 003.889\n");
        socket.write_all(&[1, 1]).unwrap();
    });
    let mut options = native_options(port);
    options.host = "localhost".into();
    let mut selected_peer = None;
    let result = connect_with_quality_by_peer(
        options,
        &ConnectCancellation::default(),
        DisplayMode::Shared,
        |peer| {
            selected_peer = Some(peer);
            FrameQuality::FullColor
        },
    );
    assert!(matches!(result, Err(Error::Authentication(_))));
    assert_eq!(selected_peer, Some(std::net::Ipv4Addr::LOCALHOST.into()));
    server.join().unwrap();
}

#[test]
fn custom_dialer_uses_the_saved_name_once_and_leaves_authentication_errors_terminal() {
    use crate::connect_with_dialer_by_peer;

    let (listener, port) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(listener);
        socket.write_all(b"RFB 003.889\n").unwrap();
        assert_eq!(&socket.array::<12>().unwrap(), b"RFB 003.889\n");
        socket.write_all(&[1, 1]).unwrap();
    });
    let mut calls = 0;
    let mut options = native_options(port);
    options.host = "Fixture-Mini.LOCAL.".into();
    let result = connect_with_dialer_by_peer(
        options,
        &ConnectCancellation::default(),
        DisplayMode::Shared,
        |peer| {
            assert!(peer.is_loopback());
            FrameQuality::FullColor
        },
        |host, saved_port, _, cancel| {
            assert_eq!((host, saved_port), ("Fixture-Mini.LOCAL.", port));
            assert!(!cancel.is_cancelled());
            calls += 1;
            TcpStream::connect(("127.0.0.1", port)).map_err(Error::Address)
        },
    );
    assert!(matches!(result, Err(Error::Authentication(_))));
    assert_eq!(calls, 1);
    server.join().unwrap();
}

#[test]
fn explicit_vnc_uses_challenge_and_requests_incremental_frames() {
    let (listener, port) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(listener);
        socket.write_all(b"RFB 003.003\n").unwrap();
        assert_eq!(&socket.array::<12>().unwrap(), b"RFB 003.003\n");
        socket.write_all(&2_u32.to_be_bytes()).unwrap();
        let mut challenge = [3_u8; 16];
        socket.write_all(&challenge).unwrap();
        let key = b"fixture\0".map(u8::reverse_bits);
        let des = Des::new((&key).into());
        for part in challenge.as_chunks_mut::<8>().0 {
            des.encrypt_block(Block::<Des>::from_mut_slice(part));
        }
        assert_eq!(socket.array::<16>().unwrap(), challenge);
        socket.write_all(&[0; 4]).unwrap();
        assert_eq!(socket.u8().unwrap(), 1);
        socket.write_all(&[0, 1, 0, 1]).unwrap();
        socket.write_all(&[0; 20]).unwrap();
        assert_eq!(socket.u8().unwrap(), 0);
        socket.skip(19).unwrap();
        assert_eq!(socket.u8().unwrap(), 2);
        socket.skip(1).unwrap();
        let count = socket.u16().unwrap() as usize;
        socket.skip(count * 4).unwrap();
        assert_eq!(
            socket.array::<10>().unwrap(),
            [3, 0, 0, 0, 0, 0, 0, 1, 0, 1]
        );
        socket
            .write_all(&[
                0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 22, 33, 44, 0,
            ])
            .unwrap();
        assert_eq!(
            socket.array::<10>().unwrap(),
            [3, 1, 0, 0, 0, 0, 0, 1, 0, 1]
        );
        socket.write_all(&[3, 0, 0, 0, 0, 0, 0, 1, 0xe9]).unwrap();
    });
    let session = connect(ConnectionOptions {
        pinned_server_key: None,
        host: "127.0.0.1".into(),
        port,
        auth: Authentication::VncPassword("fixture".into()),
    })
    .unwrap();
    assert!(matches!(
        session.events.recv_timeout(Duration::from_secs(4)).unwrap(),
        Event::FrameReady
    ));
    assert_eq!(
        session.control.take_frame().unwrap().bgra,
        [22, 33, 44, 255]
    );
    match session.events.recv_timeout(Duration::from_secs(4)).unwrap() {
        Event::Clipboard(text) => assert_eq!(text, "é"),
        _ => panic!("missing VNC clipboard event"),
    }
    server.join().unwrap();
}

fn consume_setting(socket: &mut TcpStream) {
    assert_eq!(socket.u8().unwrap(), 2);
    socket.skip(1).unwrap();
    let count = socket.u16().unwrap();
    let encodings = (0..count)
        .map(|_| socket.u32().unwrap() as i32)
        .collect::<Vec<_>>();
    assert!(encodings.contains(&1103));
    assert!(encodings.contains(&16));
}

fn write_server_init(socket: &mut TcpStream) {
    socket.write_all(&[0, 2, 0, 2]).unwrap();
    socket.write_all(&[0; 16]).unwrap();
    socket.write_all(&26_u32.to_be_bytes()).unwrap();
    let mut name = [0; 22];
    name[5] = 6;
    socket.write_all(&name).unwrap();
    socket.write_all(b"Test").unwrap();
    socket
        .write_all(&[0, 10, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0])
        .unwrap();
    let chosen = socket.array::<74>().unwrap();
    assert_eq!(chosen[8], 1);
    socket.write_all(&[0, 6, 0, 1, 0, 0, 0, 2]).unwrap();
    socket.write_all(&[0, 6, 0, 1, 0, 0, 0, 4]).unwrap();
}

#[test]
fn native_rsa_session_requires_tunnel_then_transfers_pixels_input_and_clipboard() {
    let (listener, port) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(listener);
        socket.write_all(b"RFB 003.889\n").unwrap();
        assert_eq!(&socket.array::<12>().unwrap(), b"RFB 003.889\n");
        socket.write_all(&[2, 30, 33]).unwrap();
        assert_eq!(
            socket.array::<15>().unwrap(),
            [33, 0, 0, 0, 10, 1, 0, b'R', b'S', b'A', b'1', 0, 0, 0, 0]
        );
        let private = RsaPrivateKey::new(&mut OsRng, 1024).unwrap();
        let public = RsaPublicKey::from(&private).to_public_key_der().unwrap();
        let der = public.as_bytes();
        socket
            .write_all(&((6 + der.len()) as u32).to_be_bytes())
            .unwrap();
        socket.write_all(&[2, 0, 0, 0]).unwrap();
        socket.write_all(&(der.len() as u16).to_be_bytes()).unwrap();
        socket.write_all(der).unwrap();
        let len = socket.u32().unwrap() as usize;
        let blob = socket.read_bytes(len, 1024).unwrap();
        assert_eq!(&blob[..8], &[1, 0, b'R', b'S', b'A', b'1', 0, 1]);
        let len = u16::from_le_bytes(blob[136..138].try_into().unwrap()) as usize;
        assert_eq!(blob.len(), 138 + len);
        let key = private.decrypt(Pkcs1v15Encrypt, &blob[138..]).unwrap();
        let cipher = Aes128::new_from_slice(&key).unwrap();
        let mut plain = blob[8..136].to_vec();
        for part in plain.as_chunks_mut::<16>().0 {
            cipher.decrypt_block(Block::<Aes128>::from_mut_slice(part));
        }
        assert_eq!(&plain[..5], b"test\0");
        assert_eq!(&plain[64..74], b"synthetic\0");
        socket.write_all(&[0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(socket.u8().unwrap(), 0xc1);
        write_server_init(&mut socket);
        assert_eq!(socket.u8().unwrap(), 0x21);
        socket.skip(65).unwrap();
        assert_eq!(socket.array::<4>().unwrap(), [10, 0, 0, 1]);
        assert_eq!(socket.array::<8>().unwrap(), [13, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(socket.array::<8>().unwrap(), [21, 0, 0, 0, 0, 0, 0, 0]);
        consume_setting(&mut socket);
        assert_eq!(socket.u8().unwrap(), 0);
        socket.skip(19).unwrap();
        consume_setting(&mut socket);
        assert_eq!(
            socket.array::<12>().unwrap(),
            [0x12, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0, 1]
        );
        assert_eq!(
            socket.array::<10>().unwrap(),
            [3, 0, 0, 0, 0, 0, 0, 2, 0, 2]
        );
        assert_eq!(
            socket.array::<16>().unwrap(),
            [9, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 2]
        );

        let auth = [13; 16];
        let iv = [7; 16];
        let mut material = [0; 32];
        material[..16].copy_from_slice(&auth);
        material[16..].copy_from_slice(&iv);
        for part in material.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(Block::<Aes128>::from_mut_slice(part));
        }
        socket
            .write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 79, 0, 0, 0, 1])
            .unwrap();
        socket.write_all(&material).unwrap();
        assert_eq!(socket.array::<8>().unwrap(), [0x12, 0, 0, 2, 0, 1, 0, 0]);
        let mut outbound = Tunnel::new(&auth, iv);
        let mut reader = Inbound {
            inner: socket.try_clone().unwrap(),
            tunnel: Some(Tunnel::new(&auth, iv)),
        };
        let raw_update = [
            0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0, 4, 3, 2, 0, 8, 7, 6, 0, 12, 11, 10, 0,
            16, 15, 14, 0,
        ];
        outbound.write(&mut socket, &raw_update).unwrap();
        assert_eq!(reader.array::<6>().unwrap(), [5, 2, 0, 1, 0, 1]);
        assert_eq!(reader.array::<8>().unwrap(), [4, 1, 0, 0, 0, 0, 0, 120]);
        for keysym in [0x0100_4e2d_u32, 0xff0d, 0xff09] {
            for press in [1, 0] {
                let bytes = reader.array::<8>().unwrap();
                assert_eq!(&bytes[..4], &[4, press, 0, 0]);
                assert_eq!(&bytes[4..], &keysym.to_be_bytes());
            }
        }
        assert_eq!(reader.u8().unwrap(), 0x1f);
        let header = reader.array::<15>().unwrap();
        let length = u32::from_be_bytes(header[11..15].try_into().unwrap()) as usize;
        let mut echoed = vec![0x1f];
        echoed.extend_from_slice(&header);
        echoed.extend(reader.read_bytes(length, 1024).unwrap());
        outbound.write(&mut socket, &echoed).unwrap();
        assert_eq!(reader.array::<8>().unwrap(), [21, 0, 0, 1, 0, 0, 0, 0]);
        outbound
            .write(&mut socket, &[0x14, 0, 0, 4, 0, 0, 0, 2])
            .unwrap();
        assert_eq!(reader.array::<8>().unwrap(), [11, 0, 0, 0, 0, 0, 0, 0]);
        outbound
            .write(
                &mut socket,
                &[0x1f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            )
            .unwrap();
    });
    let session = connect(native_options(port)).unwrap();
    assert_eq!(session.info.name, "Test");
    assert!(matches!(
        session.events.recv_timeout(Duration::from_secs(4)).unwrap(),
        Event::FrameReady
    ));
    let frame = session.control.take_frame().unwrap();
    assert_eq!(
        frame.bgra,
        [4, 3, 2, 255, 8, 7, 6, 255, 12, 11, 10, 255, 16, 15, 14, 255]
    );
    session.control.pointer(9, 9, 4).unwrap();
    session.control.key(120, true).unwrap();
    session.control.type_text("中\r\n\t").unwrap();
    session.control.clipboard("剪贴板\n🦀").unwrap();
    match session.events.recv_timeout(Duration::from_secs(4)).unwrap() {
        Event::Clipboard(text) => assert_eq!(text, "剪贴板\n🦀"),
        _ => panic!("missing clipboard event"),
    }
    session.control.set_clipboard_notifications(true).unwrap();
    assert!(matches!(
        session.events.recv_timeout(Duration::from_secs(4)).unwrap(),
        Event::ClipboardChanged
    ));
    session.control.request_clipboard().unwrap();
    assert!(matches!(
        session.events.recv_timeout(Duration::from_secs(4)).unwrap(),
        Event::ClipboardUnavailable
    ));
    server.join().unwrap();
}

#[test]
fn persistent_zrle_stream_decodes_packed_tile_and_next_update() {
    let bounds = Rect {
        x: 0,
        y: 0,
        width: 3,
        height: 2,
    };
    let mut pixels = Pixels::new(3, 2).unwrap();
    let mut codecs = Codecs::new();
    let mut zlib = Compress::new(Compression::fast(), true);
    for (pattern, expected) in [
        (
            vec![2, 5, 4, 3, 3, 2, 1, 0b0100_0000, 0b1010_0000],
            vec![5, 3, 5, 3, 5, 3],
        ),
        (vec![128, 27, 22, 18, 5], vec![27, 27, 27, 27, 27, 27]),
    ] {
        let mut compressed = Vec::with_capacity(128);
        zlib.compress_vec(&pattern, &mut compressed, FlushCompress::Sync)
            .unwrap();
        let mut message = (compressed.len() as u32).to_be_bytes().to_vec();
        message.extend_from_slice(&compressed);
        pixels
            .decode(&mut message.as_slice(), bounds, 16, &mut codecs)
            .unwrap();
        assert_eq!(
            pixels.data.iter().step_by(4).copied().collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn reduced_color_is_decoded_as_big_endian_rgb555() {
    let bounds = Rect {
        x: 0,
        y: 0,
        width: 3,
        height: 1,
    };
    let mut pixels = Pixels::new(3, 1).unwrap();
    let mut codecs = Codecs::new();
    let mut zlib = Compress::new(Compression::fast(), true);
    let mut compressed = Vec::with_capacity(128);
    zlib.compress_vec(
        &[0x7c, 0, 0x03, 0xe0, 0, 0x1f],
        &mut compressed,
        FlushCompress::Sync,
    )
    .unwrap();
    let mut message = (compressed.len() as u32).to_be_bytes().to_vec();
    message.extend_from_slice(&compressed);
    pixels
        .decode(&mut message.as_slice(), bounds, 1002, &mut codecs)
        .unwrap();
    assert_eq!(
        pixels.data,
        [0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255]
    );
}

#[test]
fn tunnel_rejects_modified_records() {
    let key = [19; 16];
    let iv = [9; 16];
    let mut encrypted = Vec::new();
    Tunnel::new(&key, iv)
        .write(&mut encrypted, b"fixture data")
        .unwrap();
    encrypted[10] ^= 0b100;
    let mut reader = Inbound {
        inner: encrypted.as_slice(),
        tunnel: Some(Tunnel::new(&key, iv)),
    };
    assert_eq!(
        reader.u8().unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
}

#[test]
#[ignore = "opt-in release-mode framebuffer decode measurement"]
fn lossless_decode_throughput() {
    use std::hint::black_box;
    use std::time::Instant;

    let mut screen = Pixels::new(3840, 2160).unwrap();
    for rect in [
        screen.full(),
        Rect {
            x: 320,
            y: 280,
            width: 960,
            height: 540,
        },
    ] {
        let color = |x: u16, y: u16| -> [u8; 3] {
            let icon = ((x / 11 + y / 13) % 3) * 21;
            let text = ((x % 10) < 3 && (y % 26) < 12) as u16 * 123;
            [
                (x / 16 + icon) as u8,
                (y / 16 + text) as u8,
                ((x + y) / 40 + icon) as u8,
            ]
        };
        let mut zrle = Vec::new();
        for tile_y in (0..rect.height).step_by(64) {
            for tile_x in (0..rect.width).step_by(64) {
                zrle.push(0);
                for y in tile_y..(tile_y + 64).min(rect.height) {
                    for x in tile_x..(tile_x + 64).min(rect.width) {
                        zrle.extend_from_slice(&color(x, y));
                    }
                }
            }
        }
        let mut zlib = Vec::new();
        for y in 0..rect.height {
            for x in 0..rect.width {
                zlib.extend_from_slice(&color(x, y));
                zlib.push(0);
            }
        }
        for (label, encoding, plain) in [("ZRLE raw tiles", 16, zrle), ("Zlib", 6, zlib)] {
            let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 1);
            let mut message = (compressed.len() as u32).to_be_bytes().to_vec();
            message.extend_from_slice(&compressed);
            let mut codecs = Codecs::new();
            let mut durations = Vec::new();
            for round in 0..25 {
                let start = Instant::now();
                screen
                    .decode(&mut message.as_slice(), rect, encoding, &mut codecs)
                    .unwrap();
                if round != 0 {
                    durations.push(start.elapsed());
                }
                black_box(&screen.data);
            }
            durations.sort_unstable();
            let median = durations[durations.len() / 2].as_secs_f64();
            let p95 = durations[durations.len() * 95 / 100].as_secs_f64();
            println!(
                "{label} {}×{}, {} wire bytes, median {:.3} ms, p95 {:.3} ms",
                rect.width,
                rect.height,
                compressed.len(),
                median * 1000.0,
                p95 * 1000.0
            );
        }
    }
}

#[test]
fn a_changed_login_key_aborts_before_the_password_is_sent() {
    let (listener, port) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(listener);
        socket.write_all(b"RFB 003.889\n").unwrap();
        assert_eq!(&socket.array::<12>().unwrap(), b"RFB 003.889\n");
        socket.write_all(&[2, 30, 33]).unwrap();
        assert_eq!(
            socket.array::<15>().unwrap(),
            [33, 0, 0, 0, 10, 1, 0, b'R', b'S', b'A', b'1', 0, 0, 0, 0]
        );
        let private = RsaPrivateKey::new(&mut OsRng, 1024).unwrap();
        let public = RsaPublicKey::from(&private).to_public_key_der().unwrap();
        let der = public.as_bytes();
        socket
            .write_all(&((6 + der.len()) as u32).to_be_bytes())
            .unwrap();
        socket.write_all(&[2, 0, 0, 0]).unwrap();
        socket.write_all(&(der.len() as u16).to_be_bytes()).unwrap();
        socket.write_all(der).unwrap();
        // Nothing may follow: the account and password stay on this side.
        let mut trailing = Vec::new();
        let _ = socket.read_to_end(&mut trailing);
        assert!(trailing.is_empty(), "credentials were sent anyway");
    });
    let mut options = native_options(port);
    options.pinned_server_key = Some([0; 32]);
    assert!(matches!(connect(options), Err(Error::ServerKey(_))));
    server.join().unwrap();
}

#[test]
fn a_remembered_login_key_accepts_the_matching_mac() {
    let (listener, port) = fixture();
    let private = RsaPrivateKey::new(&mut OsRng, 1024).unwrap();
    let public = RsaPublicKey::from(&private).to_public_key_der().unwrap();
    let pin: [u8; 32] = Sha256::digest(public.as_bytes()).into();
    let der = public.as_bytes().to_vec();
    let server = thread::spawn(move || {
        let mut socket = accept(listener);
        socket.write_all(b"RFB 003.889\n").unwrap();
        assert_eq!(&socket.array::<12>().unwrap(), b"RFB 003.889\n");
        socket.write_all(&[2, 30, 33]).unwrap();
        assert_eq!(
            socket.array::<15>().unwrap(),
            [33, 0, 0, 0, 10, 1, 0, b'R', b'S', b'A', b'1', 0, 0, 0, 0]
        );
        socket
            .write_all(&((6 + der.len()) as u32).to_be_bytes())
            .unwrap();
        socket.write_all(&[2, 0, 0, 0]).unwrap();
        socket.write_all(&(der.len() as u16).to_be_bytes()).unwrap();
        socket.write_all(&der).unwrap();
        // The credentials arrive encrypted for this key, so the pin matched.
        let len = socket.u32().unwrap() as usize;
        let blob = socket.read_bytes(len, 1024).unwrap();
        assert_eq!(&blob[..8], &[1, 0, b'R', b'S', b'A', b'1', 0, 1]);
    });
    let mut options = native_options(port);
    options.pinned_server_key = Some(pin);
    assert!(!matches!(connect(options), Err(Error::ServerKey(_))));
    server.join().unwrap();
}
