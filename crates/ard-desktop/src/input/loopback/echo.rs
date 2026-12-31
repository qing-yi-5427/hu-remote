// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Timer endpoints are an actual egui input dispatch and the first complete
//! RFB image containing the requested counter. No OS window, clipboard,
//! keyboard injection, eframe event loop or GPU presentation is involved.
use super::*;
use ard_core::{Frame, PreparedClipboardImage, StudioEvent};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::Path,
};

#[derive(Deserialize)]
struct Workload {
    kind: Kind,
    #[serde(rename = "pauseMs")]
    pause_ms: Vec<u64>,
    warmup: usize,
    samples: usize,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Key,
    Click,
    Image,
    Text,
}

enum Payload {
    Text(String),
    Image(Vec<u8>),
}

fn marker(frame: &Frame) -> u8 {
    assert_eq!((frame.width, frame.height), (960, 600));
    let mut id = 0u8;
    for cell in 0..16 {
        let x = 352 + cell * 16 + 8;
        let pixel = |y: usize| {
            let p = (y * 960 + x) * 4;
            let b = frame.bgra[p];
            assert!(matches!(b, 16 | 241) && frame.bgra[p + 1] == b && frame.bgra[p + 2] == b);
            b
        };
        let top = pixel(244);
        let bottom = pixel(356);
        assert_eq!(u16::from(top) + u16::from(bottom), 257, "inverted marker");
        let bit = u8::from(top == 241);
        if (2..9).contains(&cell) {
            id |= bit << (cell - 2);
        } else {
            assert_eq!(
                bit,
                u8::from(cell == 0 || cell >= 9 && cell % 2 == 1),
                "marker guard"
            );
        }
    }
    id
}

fn next(session: &Session, end: Instant) -> Server {
    loop {
        assert!(Instant::now() < end, "marker or clipboard timeout");
        match session
            .recv_event(end.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            Server::RemoteEnded => panic!("early EOF"),
            Server::Disconnected(error) => panic!("unexpected disconnect: {error}"),
            event @ (Server::Clipboard(_) | Server::Studio(StudioEvent::ClipboardImage { .. })) => {
                return event;
            }
            Server::FrameReady => return Server::FrameReady,
            Server::ClipboardUnavailable | Server::ClipboardTooLarge => {
                panic!("missing clipboard reply")
            }
            _ => {}
        }
    }
}

fn wait_for(session: &Session, wanted: u8) -> Instant {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(matches!(next(session, deadline), Server::FrameReady));
        if let Some(frame) = session.control.take_frame() {
            let index = marker(&frame);
            let now = Instant::now();
            session.control.recycle_frame(frame);
            if index == wanted {
                return now;
            }
            assert_eq!(
                index,
                wanted.wrapping_sub(1) & 127,
                "unrelated or skipped frame"
            );
        }
    }
}

struct Viewer {
    ctx: egui::Context,
    input: RemoteInput,
    options: InputOptions,
    screen: Screen,
    clipboard: Clipboard,
    first: Instant,
}

impl Viewer {
    fn new() -> Self {
        let mut input = RemoteInput::new(0);
        input.set_studio(StudioControls::default());
        input.capture();
        let screen = Screen::place(
            Rect::from_min_size(Pos2::ZERO, vec2(960., 600.)),
            [960, 600],
            1.,
            false,
            &mut Vec2::default(),
        )
        .unwrap();
        Self {
            ctx: Default::default(),
            input,
            screen,
            options: InputOptions {
                blocked: false,
                read_only: false,
                sync_clipboard: false,
                layout: ModifierLayout::WINDOWS,
                reverse_scroll: false,
                windows_ime: false,
                send_modifiers: true,
                fullscreen: true,
            },
            // Both directions disabled, no HWND, no OS calls.
            clipboard: Clipboard::new(0).directions(false, false),
            first: Instant::now(),
        }
    }
    fn submit(&mut self, control: &SessionControl, kind: Kind) {
        let time = self.first.elapsed();
        let events = if kind == Kind::Key {
            let mut key = |down| {
                self.input.studio.as_mut().unwrap().keys.capture.simulate(
                    65,
                    down,
                    false,
                    false,
                    time.as_millis() as u32,
                );
                Event::Key {
                    key: Key::A,
                    physical_key: Some(Key::A),
                    pressed: down,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }
            };
            vec![key(true), Event::Text("a".into()), key(false)]
        } else {
            let click = |pressed| Event::PointerButton {
                pos: pos2(53., 79.),
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            vec![click(true), click(false)]
        };
        let frame = egui::RawInput {
            screen_rect: Some(self.screen.clip),
            time: Some(time.as_secs_f64()),
            events,
            focused: true,
            ..Default::default()
        };
        let mut passes = 0;
        let _ = self.ctx.run(frame, |ctx| {
            passes += 1;
            self.input.process(
                ctx,
                control,
                &self.screen,
                &self.options,
                &mut self.clipboard,
            );
        });
        assert_eq!(passes, 1);
    }
}

impl Payload {
    fn load(folder: &Path, kind: Kind, n: usize) -> Self {
        let path = folder.join(format!("payload-{n}"));
        match kind {
            Kind::Text => Self::Text(fs::read_to_string(path).unwrap()),
            Kind::Image => Self::Image(fs::read(path).unwrap()),
            _ => unreachable!(),
        }
    }
    fn send(&self, c: &SessionControl) {
        match self {
            Self::Text(t) => c.clipboard(t).unwrap(),
            Self::Image(bytes) => c
                .clipboard_image_prepared(PreparedClipboardImage::prepare(bytes).unwrap())
                .unwrap(),
        }
    }
    fn confirm(&self, session: &Session) -> u64 {
        let start = Instant::now();
        match self {
            Self::Text(_) => session.control.request_clipboard().unwrap(),
            Self::Image(_) => session.control.request_image().unwrap(),
        }
        match (self, next(session, start + Duration::from_secs(10))) {
            (Self::Text(sent), Server::Clipboard(text)) => {
                assert!(sent == &text, "text round trip")
            }
            (Self::Image(sent), Server::Studio(StudioEvent::ClipboardImage { mime, data })) => {
                assert_eq!(mime, "image/png");
                assert!(sent == &data, "image round trip");
            }
            _ => panic!("wrong response type"),
        }
        start.elapsed().as_nanos() as u64
    }
}

#[test]
#[ignore = "run python -B qa/native/input/echo.py with synthetic peers"]
fn measured() {
    let path = std::env::var_os("HU_INPUT_TRACE").unwrap();
    let data = fs::read(&path).unwrap();
    let trace: Trace = serde_json::from_slice(&data).unwrap();
    assert!(!trace.hp && !trace.virtual_login);
    let raw: Value = serde_json::from_slice(&data).unwrap();
    let work: Workload = serde_json::from_value(raw["echo"].clone()).unwrap();
    assert!(work.samples > 0 && work.samples <= 10000 && work.warmup <= 128);
    assert!(!work.pause_ms.is_empty() && work.pause_ms.iter().all(|ms| *ms <= 17));
    let folder = Path::new(&path).parent().unwrap();
    let payloads = matches!(work.kind, Kind::Text | Kind::Image)
        .then(|| [0, 1].map(|n| Payload::load(folder, work.kind, n)));
    let session = ready(&trace);
    let mut viewer = Viewer::new();
    let port = std::env::var("HU_INPUT_SCHEDULE")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let mut timer = (port != 0).then(|| {
        let socket = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
        socket.set_nodelay(true).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        socket
    });
    let mut pause_ns = Vec::with_capacity(work.samples);
    let mut marker_ns = Vec::with_capacity(work.samples);
    let mut read_ns = Vec::with_capacity(work.samples);
    for i in 0..work.warmup + work.samples {
        let pause = work.pause_ms[i % work.pause_ms.len()];
        let waited = if pause != 0 {
            let timer = timer.as_mut().unwrap();
            let start = Instant::now();
            timer.write_all(&[pause as u8]).unwrap();
            let mut reply = [0];
            timer.read_exact(&mut reply).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(reply[0], pause as u8);
            elapsed.as_nanos() as u64
        } else {
            0
        };
        if i >= work.warmup {
            pause_ns.push(waited);
        }
        let payload = payloads.as_ref().map(|p| &p[i % 2]);
        let start = Instant::now();
        if let Some(data) = payload {
            data.send(&session.control);
        } else {
            viewer.submit(&session.control, work.kind);
        }
        let end = wait_for(&session, ((i + 1) & 127) as u8);
        assert!(end >= start);
        let read = payload.map(|p| p.confirm(&session));
        if i >= work.warmup {
            marker_ns.push((end - start).as_nanos() as u64);
            if let Some(ns) = read {
                read_ns.push(ns);
            }
        }
    }
    if payloads.is_none() {
        barrier(&session);
    }
    session.control.disconnect();
    println!(
        "\nECHO_NS={}",
        serde_json::json!({"markerNs":marker_ns,"readNs":read_ns,"pauseNs":pause_ns})
    );
}
