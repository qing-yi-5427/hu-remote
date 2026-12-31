// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! See qa/native/input/loopback.py. Use only a local, ephemeral, encrypted
//! peer. All keyboard metadata, display rectangles and frame events are
//! generated in memory. Never ask the OS for a window, clipboard or input.

mod echo;

use super::*;
use ard_core::{
    AdvancedOptions, Authentication, ConnectCancellation, ConnectionOptions, DisplayMode,
    Event as Server, FrameQuality, RecvError, Session, VideoOptions, connect_advanced_direct,
    hp_media::{MediaEvent, VideoCodec},
};
use egui::{MouseWheelUnit, pos2, vec2};
use serde::Deserialize;
use serde_json::Value;
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
struct Trace {
    size: [u16; 2],
    hp: bool,
    #[serde(rename = "virtualLogin")]
    virtual_login: bool,
    #[serde(rename = "mediaOnly")]
    media_only: bool,
    scenes: Vec<Scene>,
}

#[derive(Deserialize)]
struct Scene {
    name: String,
    rows: Vec<Value>,
    crop: [f32; 4],
    scale: f32,
    dpi: f32,
    #[serde(default)]
    passthrough: bool,
    #[serde(default)]
    keyboard: bool,
    #[serde(default)]
    locked: bool,
    layout: Option<String>,
}

fn barrier(session: &Session) {
    session.control.request_clipboard().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match session
            .recv_event(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            Server::Clipboard(text) => {
                assert_eq!(text, "Hu·回环 📋");
                break;
            }
            Server::FrameReady => {
                if let Some(frame) = session.control.take_frame() {
                    session.control.recycle_frame(frame);
                }
            }
            Server::Disconnected(error) => panic!("unexpected disconnect: {error}"),
            Server::RemoteEnded => panic!("peer closed early"),
            _ => {}
        }
    }
}

fn ready(trace: &Trace) -> Session {
    let port = std::env::var("HU_INPUT_PEER")
        .expect("synthetic port")
        .parse()
        .unwrap();
    let [w, h] = trace.size;
    let (tx, rx) = mpsc::sync_channel(16);
    let video = trace.hp.then(|| {
        VideoOptions::new(
            VideoCodec::H264,
            Arc::new(move |event| {
                if let MediaEvent::Video(p) = event {
                    assert_eq!(p.codec, VideoCodec::H264);
                    let _ = tx.try_send((p.generation, p.frame, p.stripe, p.key));
                }
            }),
        )
    });
    let s = connect_advanced_direct(
        ConnectionOptions {
            host: "127.0.0.1".into(),
            port,
            identity: None,
            auth: Authentication::MacAccount {
                username: "fixture".into(),
                password: "fixture-pass".into(),
            },
        },
        &ConnectCancellation::default(),
        if trace.virtual_login {
            DisplayMode::Virtual
        } else {
            DisplayMode::Shared
        },
        |_| FrameQuality::FullColor,
        AdvancedOptions {
            virtual_size: trace.hp.then_some((u32::from(w) / 2, u32::from(h) / 2, 2)),
            video,
            ..Default::default()
        },
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    let c = &s.control;
    if trace.media_only {
        assert!(!c.accepts_input());
        assert!(c.key(97, true).is_err());
        assert!(c.pointer(2, 3, 1).is_err());
    }
    let mut picture: Option<(u64, u16)> = None;
    let mut mask = 0u8;
    loop {
        assert!(Instant::now() < deadline, "initial picture timed out");
        // The fake output only acknowledges a complete authenticated key
        // picture. Assembly, presentation gate and input routing are real.
        while let Ok((generation, frame, stripe, key)) = rx.try_recv() {
            if picture != Some((generation, frame)) {
                // All fixture bands come from the same encoder. A whole
                // 4K picture comprises one IDR and three following bands.
                if !key || stripe != 0 {
                    continue;
                }
                picture = Some((generation, frame));
                mask = 0;
            }
            assert_eq!(mask.count_ones(), u32::from(stripe));
            mask |= 1 << stripe;
        }
        if let Some((generation, _)) = picture
            && let Some(config) = c.video_config()
            && generation == config.generation
            && mask.count_ones() == u32::from(config.answer.video.stripes)
            && c.before_present(generation)
        {
            assert!(c.presented(generation));
            break;
        }
        match s.recv_event(Duration::from_millis(10)) {
            Ok(Server::FrameReady) => {
                if let Some(frame) = c.take_frame() {
                    assert!(!trace.hp, "unconfirmed pixels escaped");
                    c.recycle_frame(frame);
                    break;
                }
            }
            Ok(Server::Disconnected(error)) => panic!("unexpected disconnect: {error}"),
            Ok(Server::RemoteEnded) | Err(RecvError::Closed) => panic!("peer closed early"),
            _ => {}
        }
    }
    assert_eq!(c.display_size(), (w, h));
    assert_eq!(c.rfb_active(), !trace.hp);
    assert!(c.accepts_input());
    barrier(&s);
    s
}

struct Scenario {
    input: RemoteInput,
    options: InputOptions,
    screen: Screen,
    mods: Modifiers,
    hover: Option<Pos2>,
    now: u32,
}

impl Scenario {
    fn new(scene: &Scene, size: [u16; 2]) -> Self {
        let [x, y, w, h] = scene.crop;
        let [full_w, full_h] = size.map(f32::from);
        let mut pan =
            vec2((full_w - w) * 0.5 - x, (full_h - h) * 0.5 - y) * scene.scale * scene.dpi;
        let screen = Screen::place_zoomed(
            Rect::from_min_size(Pos2::ZERO, vec2(w, h) * scene.scale),
            size,
            scene.dpi,
            scene.scale,
            &mut pan,
        )
        .unwrap();
        let mut input = RemoteInput {
            captured: true,
            ..Default::default()
        };
        input.set_studio(StudioControls {
            caps_lock_passthrough: scene.passthrough,
            keyboard_pointer: scene.keyboard,
            ..Default::default()
        });
        input.studio.as_mut().unwrap().locked = scene.locked;
        Self {
            input,
            screen,
            now: 0,
            mods: Modifiers::NONE,
            hover: None,
            options: InputOptions {
                blocked: false,
                read_only: false,
                sync_clipboard: false,
                layout: ModifierLayout::from_code(scene.layout.as_deref().unwrap_or("mco"))
                    .unwrap(),
                reverse_scroll: false,
                windows_ime: false,
                send_modifiers: true,
                fullscreen: true,
            },
        }
    }

    fn events(&mut self, row: &Value) -> Vec<Event> {
        let kind = row[0].as_str().unwrap();
        if kind == "burst" {
            return row
                .as_array()
                .unwrap()
                .iter()
                .skip(1)
                .flat_map(|step| self.events(step))
                .collect();
        }
        let n = |i: usize| row[i].as_f64().unwrap() as f32;
        let flag = |i: usize| row[i].as_bool().unwrap_or(false);
        self.now += if kind == "arrow" {
            row[4].as_u64().unwrap_or(15) as u32
        } else {
            15
        };
        let state = self.input.studio.as_mut().unwrap();
        state.now = f64::from(self.now) / 1000.0;
        let event = match kind {
            "move" => Event::PointerMoved(pos2(n(1), n(2))),
            "relative" => Event::MouseMoved(vec2(n(1), n(2)) * self.screen.pixels_per_point),
            "down" | "up" => Event::PointerButton {
                pos: pos2(n(2), n(3)),
                button: match row[1].as_u64().unwrap() {
                    1 => PointerButton::Primary,
                    2 => PointerButton::Secondary,
                    4 => PointerButton::Middle,
                    8 => PointerButton::Extra1,
                    16 => PointerButton::Extra2,
                    _ => panic!("unknown button"),
                },
                pressed: kind == "down",
                modifiers: self.mods,
            },
            "wheel" => {
                self.hover = Some(pos2(n(4), n(5)));
                Event::MouseWheel {
                    unit: [
                        MouseWheelUnit::Point,
                        MouseWheelUnit::Line,
                        MouseWheelUnit::Page,
                    ][n(3) as usize],
                    delta: vec2(-n(1), -n(2)),
                    modifiers: self.mods,
                }
            }
            "unlock" => Event::WindowFocused(false),
            "altgr" => {
                let capture = &mut state.keys.capture;
                let down = flag(1);
                let (first, second) = if down { (17, 18) } else { (18, 17) };
                capture.simulate(first, down, first == 18, false, self.now);
                self.mods = capture.simulate(second, down, second == 18, false, self.now);
                return Vec::new();
            }
            "location" => {
                // Independently project the trace to egui-winit's logical
                // and physical keys. No JS keysym enters the native side.
                let code = row[1].as_str().unwrap();
                let label = row[2].as_str().unwrap();
                let pressed = flag(4);
                let flags = ((n(5) as isize) << 16) | (isize::from(flag(6)) << 24);
                self.mods =
                    state
                        .keys
                        .capture
                        .simulate_flags(n(3) as u16, pressed, flags, self.now);
                let physical = match code.strip_prefix("Numpad") {
                    Some(digit) if digit.len() == 1 => Key::from_name(digit),
                    Some("Enter") => Some(Key::Enter),
                    Some("Add") => Some(Key::Plus),
                    Some("Subtract") => Some(Key::Minus),
                    Some("Divide") => Some(Key::Slash),
                    Some(_) => None,
                    None => Key::from_name(label),
                };
                let mut events = Vec::with_capacity(2);
                if let Some(key) = Key::from_name(label).or(physical) {
                    events.push(Event::Key {
                        key,
                        physical_key: physical,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers {
                            mac_cmd: false,
                            ..self.mods
                        },
                    });
                }
                if pressed && label.len() == 1 && !self.mods.ctrl {
                    events.push(Event::Text(label.to_owned()));
                }
                return events;
            }
            "arrow" | "key" => {
                let code = row[1].as_str().unwrap();
                let (pressed, repeat) = if kind == "key" {
                    self.mods = state.keys.capture.simulate(
                        n(2) as u16,
                        flag(4),
                        code.ends_with("Right"),
                        flag(5),
                        self.now,
                    );
                    if code.starts_with("Control")
                        || code.starts_with("Meta")
                        || code.starts_with("Alt")
                        || code.starts_with("Shift")
                        || matches!(code, "CapsLock" | "ScrollLock" | "PrintScreen")
                    {
                        return Vec::new();
                    }
                    (flag(4), flag(5))
                } else {
                    (flag(2), flag(3))
                };
                let key = Key::from_name(code.strip_prefix("Key").unwrap_or(code))
                    .unwrap_or_else(|| panic!("{code}"));
                let event = Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat,
                    // egui-winit does not set mac_cmd on Windows.
                    modifiers: Modifiers {
                        mac_cmd: false,
                        ..self.mods
                    },
                };
                if pressed && code.starts_with("Key") && !self.mods.ctrl {
                    return vec![
                        event,
                        Event::Text(
                            char::from_u32((row[3].as_u64().unwrap() as u32) & 0xffffff)
                                .unwrap()
                                .to_string(),
                        ),
                    ];
                }
                event
            }
            _ => panic!("{row}"),
        };
        vec![event]
    }

    fn run(&mut self, session: &Session, scene: &Scene, timings: &mut Vec<u64>) {
        let c = &session.control;
        self.input.studio.as_mut().unwrap().backing = !c.rfb_active();
        for row in &scene.rows {
            // Both clients hold the long press during active media, but
            // the intentional hold is outside the round-trip measurement.
            if row[0] == "arrow"
                && let Some(ms) = row[4].as_u64()
            {
                std::thread::sleep(Duration::from_millis(ms.min(600)));
            }
            let started = Instant::now();
            let events = self.events(row);
            let mut pointer = None;
            self.input.process_events(
                (&events, (self.mods, self.hover)),
                Default::default(),
                &self.screen,
                &self.options,
                &mut |e| {
                    if let Output::Pointer(x, y, b) = e {
                        pointer = Some((x, y, b & 7 != 0));
                    }
                    assert!(e.send(c), "{}: {row}", scene.name);
                    true
                },
                &mut |_| panic!("unexpected clipboard action"),
            );
            if let Some(point) = pointer {
                assert_eq!(
                    self.input.local_pointer(),
                    Some(point),
                    "{}: {row}",
                    scene.name
                );
            }
            barrier(session);
            timings.push(started.elapsed().as_nanos() as u64);
        }
        assert!(
            self.input.pressed.is_empty()
                && self.input.studio.as_ref().unwrap().keys.is_empty()
                && self.input.buttons == 0,
            "{}",
            scene.name
        );
        assert_eq!(self.input.mods, MacModifiers::default(), "{}", scene.name);
    }
}

#[test]
#[ignore = "run python -B qa/native/input/loopback.py with synthetic peers"]
fn encrypted() {
    let path = std::env::var_os("HU_INPUT_TRACE").unwrap();
    let trace: Trace = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let session = ready(&trace);
    let mut timings = Vec::new();
    for scene in &trace.scenes {
        Scenario::new(scene, trace.size).run(&session, scene, &mut timings);
    }
    println!("\nINPUT_NS={timings:?}");
    assert_eq!(session.control.rfb_active(), !trace.hp);
    assert!(session.control.accepts_input());
    session.control.disconnect();
}
