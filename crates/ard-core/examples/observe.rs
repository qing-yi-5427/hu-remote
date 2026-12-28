//! Read-only smoke test. No frame pixels, endpoint, title or clipboard content
//! are written. Login fields are two lines on a private stdin, never argv.
use ard_core::{
    AdvancedOptions, Authentication, ConnectCancellation, ConnectionOptions, DisplayMode, Event,
    FrameQuality, StudioEvent, connect_advanced, identity::HostIdentity,
};
use std::{
    env,
    io::{self, BufRead},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let host = args
        .next()
        .ok_or("observe <host> [seconds] [port] [resolved IP]")?;
    let seconds: u64 = args.next().unwrap_or("10".into()).parse()?;
    let port: u16 = args.next().unwrap_or("5900".into()).parse()?;
    let peer = args.next().unwrap_or_else(|| host.clone());
    let mut lines = io::stdin().lock().lines();
    let username = lines
        .next()
        .ok_or("username missing")??
        .trim_start_matches('\u{feff}')
        .to_owned();
    let mut password = Zeroizing::new(lines.next().ok_or("password missing")??);
    let identity = HostIdentity::for_endpoint(&host, port)?;
    let started = Instant::now();
    let session = connect_advanced(
        ConnectionOptions {
            host,
            port,
            identity: Some(identity),
            auth: Authentication::MacAccount {
                username,
                password: std::mem::take(&mut *password),
            },
        },
        &ConnectCancellation::default(),
        DisplayMode::Shared,
        |_| FrameQuality::FullColor,
        |_, port, end, _| {
            use std::net::{TcpStream, ToSocketAddrs};
            let target = (peer.as_str(), port)
                .to_socket_addrs()
                .map_err(ard_core::Error::Address)?
                .next()
                .ok_or_else(|| ard_core::Error::Address(io::ErrorKind::NotFound.into()))?;
            TcpStream::connect_timeout(&target, end.saturating_duration_since(Instant::now()))
                .map_err(ard_core::Error::Address)
        },
        AdvancedOptions {
            view_only: true,
            ..Default::default()
        },
    )?;
    println!(
        "encrypted_ms={:.2} initial={}x{} magnify={}",
        started.elapsed().as_secs_f64() * 1000.,
        session.info.width,
        session.info.height,
        session.control.supports_magnify()
    );
    let mut frames = 0;
    let observed = Instant::now();
    let mut previous = None;
    let mut intervals = Vec::new();
    while observed.elapsed() < Duration::from_secs(seconds) {
        match session.recv_event(Duration::from_millis(100)) {
            Ok(Event::FrameReady) => {
                if let Some(frame) = session.control.take_frame() {
                    let now = Instant::now();
                    if let Some(prev) = previous.replace(now) {
                        intervals.push(now.duration_since(prev).as_secs_f64() * 1000.);
                    } else {
                        println!(
                            "first_complete_ms={:.2} pixels={}x{}",
                            started.elapsed().as_secs_f64() * 1000.,
                            frame.width,
                            frame.height
                        );
                    }
                    frames += 1;
                    session.control.recycle_frame(frame);
                }
            }
            Ok(Event::Studio(StudioEvent::Displays { displays, .. })) => {
                println!("monitors={}", displays.len())
            }
            Ok(Event::Disconnected(_) | Event::RemoteEnded) | Err(ard_core::RecvError::Closed) => {
                return Err("unexpected disconnect".into());
            }
            _ => (),
        }
    }
    let stats = session.control.stats();
    session.control.disconnect();
    println!(
        "frames={frames} updates={} coalesced={} wire_bytes={} raw={} zrle={} zlib={} intervals_ms={intervals:.3?}",
        stats.decoded_updates,
        stats.coalesced_frames,
        stats.received_bytes,
        stats.framebuffer.raw_rectangles,
        stats.framebuffer.zrle_rectangles,
        stats.framebuffer.zlib_rectangles
    );
    if frames == 0 {
        return Err("no complete frame".into());
    }
    Ok(())
}
