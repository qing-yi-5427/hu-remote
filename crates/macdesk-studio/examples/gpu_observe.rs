//! Same native video worker as the desktop application. This probe never
//! requests control, accesses a clipboard or saves any remote frame pixels.
//! Use qa/native/lan.py to run it on an isolated Windows desktop.
use ard_core::{
    AdvancedOptions, Authentication, ConnectCancellation, ConnectionOptions, DisplayMode, Event,
    FrameQuality, StudioEvent, VideoOptions, connect_advanced,
    hp_media::{MediaEvent, VideoCodec},
    identity::HostIdentity,
};
use macdesk_studio::{
    native_video::{Position, VideoSurface},
    playback::{Notice, VideoInput},
};
use std::{
    env,
    io::{self, BufRead},
    net::{SocketAddr, TcpStream},
    ptr::null_mut,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{Foundation::HWND, UI::WindowsAndMessaging::*},
    core::w,
};
use zeroize::Zeroizing;

struct Window(HWND);

impl Window {
    fn open() -> io::Result<Self> {
        if env::var_os("HU_QA_PRIVATE_DESKTOP").is_none() {
            return Err(io::Error::other("run with qa/native/lan.py"));
        }
        // SAFETY: STATIC is a built-in window class. All optional handles
        // and creation data are null. The owner thread pumps until teardown.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!("Hu native GPU test"),
                WS_POPUP,
                0,
                0,
                3840,
                2160,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: This thread owns the live window on a private desktop.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(Self(hwnd))
    }

    fn pump(&self) {
        // SAFETY: The window and message are local to this UI thread.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, self.0, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: Owned window. All presentation threads have stopped.
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let host = args.next().ok_or("host")?;
    let seconds: u64 = args.next().ok_or("duration")?.parse()?;
    let port: u16 = args.next().ok_or("port")?.parse()?;
    let target = SocketAddr::new(args.next().ok_or("IP")?.parse()?, port);
    let codec = match args.next().as_deref() {
        Some("hevc") => VideoCodec::Hevc,
        Some("h264") => VideoCodec::H264,
        _ => return Err("invalid codec".into()),
    };
    let mut lines = io::stdin().lock().lines();
    let username = lines
        .next()
        .ok_or("username missing")??
        .trim_start_matches('\u{feff}')
        .to_owned();
    let mut password = Zeroizing::new(lines.next().ok_or("password missing")??);
    let identity = HostIdentity::for_endpoint(&host, port)?;
    let input = VideoInput::default();
    let delivery = input.delivery(Arc::new(|event| {
        if let MediaEvent::Stats(s) = event {
            println!(
                "udp={:?} rejected={:?} skipped={} audio={} malformed={}",
                s.packets, s.rejected, s.assembly.skipped, s.audio.frames, s.malformed
            );
        }
    }));
    let started = Instant::now();
    let (timing_tx, timing_rx) = mpsc::sync_channel(8192);
    let detailed = env::var_os("HU_QA_ALL_GPU_CALLS").is_some();
    let delivery = Arc::new(move |event: MediaEvent| {
        if detailed {
            let now = started.elapsed().as_micros();
            let row = match &event {
                MediaEvent::Video(p) => Some(("v", p.first_at, p.frame, p.stripe, p.timestamp)),
                MediaEvent::Audio(a) => Some(("a", a.first_at, a.seq, 0, a.timestamp)),
                _ => None,
            };
            if let Some((kind, at, frame, stripe, timestamp)) = row {
                let _ = timing_tx.try_send((
                    kind,
                    at.saturating_duration_since(started).as_micros(),
                    now,
                    frame,
                    stripe,
                    timestamp,
                ));
            }
        }
        delivery(event);
    });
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
        DisplayMode::Virtual,
        |_| FrameQuality::FullColor,
        |_, _, end, _| {
            TcpStream::connect_timeout(&target, end.saturating_duration_since(Instant::now()))
                .map_err(ard_core::Error::Address)
        },
        AdvancedOptions {
            view_only: true,
            video: Some(VideoOptions::new(codec, delivery)),
            virtual_size: Some((1920, 1080, 2)),
            ..Default::default()
        },
    )?;
    println!(
        "encrypted_ms={:.2}",
        started.elapsed().as_secs_f64() * 1000.
    );
    let window = Window::open()?;
    let surface = VideoSurface::new(window.0 as isize)?;
    let (tx, rx) = mpsc::channel();
    let player = input.start(
        session.control.clone(),
        surface,
        false,
        true,
        Arc::new(move |event| {
            let _ = tx.send(event);
        }),
    )?;
    player.position(Some(Position::full(3840, 2160)));
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut frames = 0;
    let mut failed = false;
    let mut committed = None;
    while Instant::now() < deadline {
        window.pump();
        for (kind, at, now, frame, stripe, timestamp) in timing_rx.try_iter() {
            println!("rx {kind} {at} {now} {frame} {stripe} {timestamp}");
        }
        while let Ok(event) = rx.try_recv() {
            match event {
                Notice::CursorHidden(_) | Notice::Surface(_) => (),
                Notice::Waiting(reason) => println!("waiting={reason}"),
                Notice::Failed {
                    generation, detail, ..
                } => {
                    eprintln!("decoder_failure={detail} generation={generation}");
                    failed = true;
                }
                Notice::Presented(p) => {
                    let v = p.stream;
                    if frames == 0 {
                        println!(
                            "first_commit_ms={:.2} codec={:?} width={} height={} stripes={}",
                            p.shown_at.duration_since(started).as_secs_f64() * 1000.,
                            p.stream.codec,
                            v.width,
                            v.height,
                            v.stripes
                        );
                    }
                    if v.width != 3840 || v.height != 2160 || p.stream.codec != codec {
                        failed = true;
                    }
                    println!(
                        "frame {} {} {} {} {} {} {} {} {}",
                        p.stream.generation,
                        p.source,
                        p.shown_at.duration_since(started).as_micros(),
                        p.shown_at.saturating_duration_since(p.first_at).as_micros(),
                        p.waiting,
                        p.queue.decoded,
                        p.queue.late,
                        p.queue.superseded,
                        p.queue.retired
                    );
                    frames += 1;
                    committed = Some(p.queue);
                }
            }
        }
        match session.recv_event(Duration::from_millis(8)) {
            Ok(Event::Studio(StudioEvent::Video(stream))) => {
                println!(
                    "negotiated={:?} stripes={} generation={}",
                    stream.codec, stream.answer.video.stripes, stream.generation
                );
                player.refresh();
            }
            Ok(Event::Studio(StudioEvent::VideoHeld | StudioEvent::VideoReady(_))) => {
                player.refresh()
            }
            Ok(Event::Studio(StudioEvent::VideoState(state))) => println!("state={state:?}"),
            Ok(Event::Disconnected(_) | Event::RemoteEnded | Event::FirstPictureTimeout)
            | Err(ard_core::RecvError::Closed) => {
                failed = true;
                break;
            }
            _ => (),
        }
    }
    session.control.disconnect();
    player.finish().map_err(|_| "video worker panicked")?;
    println!("surface_commits={frames} captured={committed:?}");
    if failed || frames == 0 {
        return Err("native playback verification failed".into());
    }
    Ok(())
}
