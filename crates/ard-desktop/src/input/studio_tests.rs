// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Synthetic egui frames exercise production event ordering without the OS
//! clipboard, input injection, a live remote desktop, or a window handle.
use super::*;
use egui::{MouseWheelUnit as Unit, pos2, vec2};

struct Harness {
    input: RemoteInput,
    screen: Screen,
    options: InputOptions,
    hover: Pos2,
}

impl Default for Harness {
    fn default() -> Self {
        let mut input = RemoteInput {
            captured: true,
            ..RemoteInput::default()
        };
        input.set_studio(StudioControls::default());
        let screen = Screen::place(
            Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0)),
            [400, 300],
            1.0,
            false,
            &mut Vec2::default(),
        )
        .unwrap();
        Self {
            input,
            screen,
            options: InputOptions {
                read_only: false,
                blocked: false,
                layout: ModifierLayout::WINDOWS,
                reverse_scroll: false,
                sync_clipboard: false,
                send_modifiers: true,
                fullscreen: true,
            },
            hover: pos2(50.0, 80.0),
        }
    }
}

impl Harness {
    fn state(&mut self) -> &mut studio::Studio {
        self.input.studio.as_deref_mut().unwrap()
    }
    fn frame(&mut self, time: f64, events: &[Event]) -> Vec<Output<'static>> {
        self.state().now = time;
        let mut out = Vec::new();
        self.input.process_events(
            (events, (Modifiers::NONE, Some(self.hover))),
            clipboard_keys::Frame::default(),
            &self.screen,
            &self.options,
            &mut |e| {
                out.push(match e {
                    Output::Key(k, d) => Output::Key(k, d),
                    Output::Pointer(x, y, b) => Output::Pointer(x, y, b),
                    Output::Scroll(x, y, dx, dy) => Output::Scroll(x, y, dx, dy),
                    Output::Pixels(x, y, dx, dy) => Output::Pixels(x, y, dx, dy),
                    Output::Magnify(x, y, p, r) => Output::Magnify(x, y, p, r),
                    Output::Text(_) => panic!("unexpected text output"),
                });
                true
            },
            &mut |_| panic!("unexpected clipboard action"),
        );
        out
    }
}

fn key(key: Key, pressed: bool) -> Event {
    Event::Key {
        key,
        pressed,
        modifiers: Modifiers::NONE,
        physical_key: Some(key),
        repeat: false,
    }
}
fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    }
}
fn wheel(unit: Unit, delta: Vec2) -> Event {
    Event::MouseWheel {
        unit,
        delta,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn fractional_wheel_units_keep_each_axis_order_and_natural_direction() {
    use Output::Pixels;
    let mut h = Harness::default();
    let events = [
        wheel(Unit::Point, vec2(0.25, -0.125)),
        wheel(Unit::Line, vec2(2.5, -1.0)),
        wheel(Unit::Page, vec2(0.0, 2.0)),
    ];
    assert_eq!(
        h.frame(0.0, &events),
        [
            Pixels(50, 80, -0.25, 0.125),
            Pixels(50, 80, -47.5, 19.0),
            Pixels(50, 80, 0.0, -912.0)
        ]
    );
    h.options.reverse_scroll = true;
    assert_eq!(h.frame(0.2, &events[..1]), [Pixels(50, 80, 0.25, -0.125)]);
    assert!(
        h.frame(
            0.3,
            &[
                wheel(Unit::Line, vec2(f32::NAN, 0.0)),
                wheel(Unit::Point, Vec2::ZERO)
            ]
        )
        .is_empty()
    );
}

#[test]
fn locked_device_deltas_are_not_replayed_as_absolute_click_positions() {
    use Output::{Pixels, Pointer};
    let mut h = Harness::default();
    h.screen = Screen::place_zoomed(
        Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0)),
        [800, 600],
        2.0,
        0.5,
        &mut Vec2::default(),
    )
    .unwrap();
    h.state().locked = true;
    let events = [
        Event::MouseMoved(vec2(2.5, -4.0)),
        Event::PointerMoved(pos2(-1.0, -1.0)),
        Event::MouseMoved(vec2(1.5, 0.0)),
        button(pos2(-10.0, -10.0), true),
        wheel(Unit::Point, vec2(1.0, 2.0)),
    ];
    assert_eq!(
        h.frame(0.0, &events),
        [
            Pointer(404, 296, 0),
            Pointer(404, 296, 1),
            Pixels(404, 296, -1.0, -2.0)
        ]
    );
    assert_eq!(h.input.local_pointer(), Some((404, 296, true)));
    assert_eq!(h.input.ui_pointer(&h.screen), Some(pos2(202.0, 148.0)));
    assert_eq!(
        h.frame(
            0.1,
            &[
                Event::MouseMoved(vec2(4096.0, -1024.0)),
                key(Key::Escape, true)
            ]
        ),
        [Pointer(799, 0, 1), Pointer(799, 0, 0)]
    );
    assert!(!h.input.pointer_locked());
    assert!(h.input.ui_pointer(&h.screen).is_none());
    assert!(h.frame(0.2, &[key(Key::Escape, false)]).is_empty());
}

#[test]
fn keyboard_pointer_steps_and_click_timing_match_desk_controls() {
    use Output::Pointer;
    let mut h = Harness::default();
    h.state().config.keyboard_pointer = true;
    assert_eq!(
        h.frame(
            0.0,
            &[
                key(Key::ArrowDown, true),
                key(Key::ArrowDown, false),
                key(Key::Enter, true)
            ]
        ),
        [Pointer(200, 162, 0)]
    );
    assert_eq!(
        h.frame(0.55, &[key(Key::Enter, false)]),
        [Pointer(200, 162, 1), Pointer(200, 162, 0)]
    );
    h.frame(1.0, &[key(Key::Enter, true)]);
    let mut repeat = key(Key::Enter, true);
    if let Event::Key { repeat, .. } = &mut repeat {
        *repeat = true;
    }
    h.frame(1.5, &[repeat]);
    assert_eq!(
        h.frame(1.551, &[key(Key::Enter, false)]),
        [Pointer(200, 162, 4), Pointer(200, 162, 0)]
    );
    h.frame(2.0, &[key(Key::Enter, true), Event::WindowFocused(false)]);
    assert!(h.frame(3.0, &[key(Key::Enter, false)]).is_empty());
}

#[test]
fn magnify_series_holds_its_anchor_and_ends_or_cancels_once() {
    use Output::Magnify;
    let mut h = Harness::default();
    h.state().magnify = true;
    assert_eq!(h.frame(0.0, &[Event::Zoom(1.5)]), [Magnify(50, 80, 1, 1.5)]);
    h.hover = pos2(30.0, 35.0);
    assert_eq!(
        h.frame(0.1, &[Event::Zoom(0.75)]),
        [Magnify(50, 80, 2, 0.75)]
    );
    assert!(h.frame(0.2, &[]).is_empty());
    assert_eq!(h.frame(0.3, &[]), [Magnify(50, 80, 4, 1.0)]);
    assert_eq!(
        h.frame(0.4, &[Event::Zoom(1.25), Event::WindowFocused(false)]),
        [Magnify(30, 35, 1, 1.25), Magnify(30, 35, 8, 1.0)]
    );
    assert!(h.frame(0.8, &[]).is_empty());
}

#[test]
fn local_zoom_uses_absolute_logical_scale_and_bounds_pan() {
    let mut h = Harness::default();
    h.state().config.trackpad = true;
    assert!(
        h.frame(0.0, &[Event::Zoom(0.5), Event::Zoom(1.5)])
            .is_empty()
    );
    assert_eq!(h.input.take_zoom(), Some(0.75));
    assert_eq!(h.input.take_zoom(), None);
    let mut pan = vec2(1000.0, -2000.0);
    let screen = Screen::place_zoomed(h.screen.clip, [800, 600], 1.5, 0.75, &mut pan).unwrap();
    assert_eq!(pan, vec2(150.0, -112.5));
    assert_eq!(screen.scale(), Vec2::splat(0.75));
    assert_eq!(screen.map(screen.clip.min), (0, 200));
    assert!(Screen::place_zoomed(h.screen.clip, [800, 600], 1.5, f32::NAN, &mut pan).is_none());
}
