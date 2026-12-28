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

/// Exercise the production input gate with a real session queue and no
/// window. No branch below can reach the Windows clipboard backend.
pub(crate) fn interrupted_image_fixture(c: &SessionControl, mut barrier: impl FnMut()) {
    use crate::studio::exchange::Exchange;
    #[derive(Clone, Copy, PartialEq)]
    enum Exit {
        Blur,
        Blocked,
        Unsynced,
        NoFrame,
        ZeroArea,
        Teardown,
        ReadOnly,
        Disconnected,
    }
    use Exit::*;
    for reason in [
        Blur,
        Blocked,
        Unsynced,
        NoFrame,
        ZeroArea,
        Teardown,
        ReadOnly,
        Disconnected,
    ] {
        let mut h = Harness::default();
        let mut clip = Clipboard::new(0);
        let exchange = Exchange::new(0);
        let images = exchange.images();
        assert!(!images.paste(12));
        clip.bind_images(images.clone());
        deferred::pending_fixture(&mut h.input, &mut clip);
        assert_eq!(images.pending_paste(), Some(12));
        assert!(keys::Capture::accepts_multiply(c));
        if reason == Disconnected {
            c.disconnect();
            assert!(!c.accepts_input());
        } else {
            c.key(COMMAND, true).unwrap();
            if matches!(reason, NoFrame | ZeroArea) {
                c.pointer(5, 7, 1).unwrap();
                h.input.position = Some((5, 7));
                h.input.buttons = 1;
                h.state().locked = true; // synthetic, no OS grab
                h.state().virtual_active = true;
            }
            // Ensure the key has already reached the wire when the control
            // permission is revoked. A queued key may simply be dropped.
            barrier();
        }
        if reason == Teardown {
            h.input.release(c);
        } else if matches!(reason, NoFrame | ZeroArea) {
            use crate::profiles::Profile;
            use crate::viewer::{Mode, Viewer};
            // The peer replies to a click with a small synthetic rectangle.
            // Lose the frame in one case. In the other the decoded frame
            // is available, but the canvas has no usable area.
            if reason == NoFrame {
                c.recycle_frame(c.take_frame().expect("click frame"));
            }
            let mut v = Viewer::new(
                ard_core::DesktopInfo {
                    name: "fixture".to_owned(),
                    width: 400,
                    height: 300,
                },
                c.clone(),
                Profile {
                    clipboard: false,
                    clipboard_to_windows: false,
                    clipboard_to_mac: false,
                    ..Profile::default()
                },
                0,
            );
            v.studio = true;
            v.bind_exchange(&exchange);
            v.input = std::mem::take(&mut h.input);
            assert!(!v.has_frame());
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    vec2(if reason == ZeroArea { 0.0 } else { 400.0 }, 300.0),
                )),
                ..Default::default()
            };
            let _ = egui::Context::default().run(raw, |ctx| {
                assert_eq!(ctx.content_rect().width() == 0.0, reason == ZeroArea);
                let _ = v.ui(ctx, Mode::default(), false);
            });
            assert_eq!(v.has_frame(), reason == ZeroArea);
            h.input = std::mem::take(&mut v.input);
            assert!(!h.input.pointer_locked());
            assert!(!h.state().virtual_active);
            assert_eq!(h.input.buttons, 0);
        } else {
            h.options.blocked = reason == Blocked;
            h.options.read_only = reason == ReadOnly;
            h.options.sync_clipboard = reason != Unsynced;
            if reason == ReadOnly {
                c.set_view_only(true).unwrap();
                assert!(!c.accepts_input());
            }
            let raw = egui::RawInput {
                focused: reason != Blur,
                ..Default::default()
            };
            let _ = egui::Context::default().run(raw, |ctx| {
                h.input.process(ctx, c, &h.screen, &h.options, &mut clip);
            });
        }
        assert!(images.pending_paste().is_none());
        assert!(h.input.deferred.is_none());
        assert!(h.input.pressed.is_empty());
        assert_eq!(h.input.mods, MacModifiers::default());
        assert!(!h.input.captured);
        if matches!(reason, ReadOnly | Disconnected) {
            assert!(!keys::Capture::accepts_multiply(c));
            // Session permission can disappear before a stale UI snapshot
            // switches mode. A fresh click may not reacquire observation.
            h.options.read_only = false;
            let raw = egui::RawInput {
                focused: true,
                events: vec![
                    Event::PointerButton {
                        pos: h.hover,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                    key(Key::Num5, true),
                ],
                ..Default::default()
            };
            let _ = egui::Context::default().run(raw, |ctx| {
                h.input.process(ctx, c, &h.screen, &h.options, &mut clip);
                assert!(!h.input.captured && h.input.buttons == 0);
                h.state().locked = true; // stale synthetic grab, never an OS handle
                assert!(!h.input.set_pointer_lock(ctx, c, true));
                assert!(!h.input.pointer_locked());
            });
        }
        if reason == ReadOnly {
            c.set_view_only(false).unwrap();
        }
        if reason != Disconnected {
            barrier();
        }
    }
}

impl Harness {
    fn state(&mut self) -> &mut studio::Studio {
        self.input.studio.as_deref_mut().unwrap()
    }
    fn frame(&mut self, time: f64, events: &[Event]) -> Vec<Output<'static>> {
        self.frame_with_modifiers(time, events, Modifiers::NONE)
    }
    fn frame_with_modifiers(
        &mut self,
        time: f64,
        events: &[Event],
        modifiers: Modifiers,
    ) -> Vec<Output<'static>> {
        self.state().now = time;
        let mut out = Vec::new();
        self.input.process_events(
            (events, (modifiers, Some(self.hover))),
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
    let mut h = Harness {
        screen: Screen::place_zoomed(
            Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0)),
            [800, 600],
            2.0,
            0.5,
            &mut Vec2::default(),
        )
        .unwrap(),
        ..Harness::default()
    };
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
        // A locked noVNC synthetic pointer stops at CSS coordinate
        // 399. At 2x backing scale the server receives 798.
        [Pointer(798, 0, 1), Pointer(798, 0, 0)]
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

fn finger(id: u64, phase: egui::TouchPhase, x: f32, y: f32) -> Event {
    Event::Touch {
        device_id: egui::TouchDeviceId(7),
        id: egui::TouchId(id),
        phase,
        pos: pos2(x, y),
        force: None,
    }
}

#[test]
fn touch_discards_only_winit_echo_and_trackpad_points_start_at_center() {
    use Output::Pointer;
    use egui::TouchPhase::*;
    let mut h = Harness::default();
    h.input.captured = false;
    h.state().config.trackpad = true;
    let p = pos2(28.0, 36.0);
    assert!(
        h.frame(
            0.0,
            &[
                finger(1, Start, 28.0, 36.0),
                Event::PointerMoved(p),
                button(p, true)
            ]
        )
        .is_empty()
    );
    assert!(h.input.captured);
    assert_eq!(
        h.frame(
            0.1,
            &[
                finger(1, Move, 31.0, 38.0),
                Event::PointerMoved(pos2(31.0, 38.0))
            ]
        ),
        [Pointer(203, 152, 0)]
    );
    assert_eq!(
        h.frame(
            0.2,
            &[
                finger(1, End, 31.0, 38.0),
                button(pos2(31.0, 38.0), false),
                Event::PointerGone,
                Event::PointerMoved(p),
                button(p, true),
                button(p, false)
            ]
        ),
        [
            Pointer(203, 152, 1),
            Pointer(203, 152, 0),
            Pointer(28, 36, 0),
            Pointer(28, 36, 1),
            Pointer(28, 36, 0)
        ]
    );
    assert!(h.input.ui_pointer(&h.screen).is_none());
}

#[test]
fn trackpad_centroid_scroll_decelerates_and_new_motion_cancels_inertia() {
    use Output::Pixels;
    use egui::TouchPhase::*;
    let mut h = Harness::default();
    h.state().config.trackpad = true;
    assert_eq!(
        h.frame(
            0.0,
            &[
                finger(1, Start, 50.0, 80.0),
                finger(2, Start, 250.0, 80.0),
                finger(1, Move, 50.0, 100.0),
                finger(2, Move, 250.0, 100.0)
            ]
        ),
        [Pixels(200, 150, 0.0, -10.0), Pixels(200, 150, 0.0, -10.0)]
    );
    assert!(
        h.frame(
            0.05,
            &[finger(1, End, 50.0, 100.0), finger(2, End, 250.0, 100.0)]
        )
        .is_empty()
    );
    assert_eq!(h.frame(0.07, &[]), [Pixels(200, 150, 0.0, -8.2)]);
    assert!(h.frame(0.08, &[finger(1, Start, 50.0, 80.0)]).is_empty());
    assert!(h.frame(1.0, &[finger(1, Cancel, 50.0, 80.0)]).is_empty());
}

#[test]
fn trackpad_pinch_never_turns_into_a_tap_or_a_remote_magnify() {
    use egui::TouchPhase::*;
    let mut h = Harness::default();
    h.state().config.trackpad = true;
    h.state().magnify = true;
    assert!(
        h.frame(
            0.0,
            &[
                finger(1, Start, 50.0, 80.0),
                finger(2, Start, 150.0, 80.0),
                finger(2, Move, 175.0, 80.0),
                finger(1, End, 50.0, 80.0),
                finger(2, End, 175.0, 80.0)
            ]
        )
        .is_empty()
    );
    assert_eq!(h.input.take_zoom(), Some(1.25));
}

#[test]
fn three_finger_bindings_are_mac_roles_and_a_keyboard_request_is_one_shot() {
    use egui::TouchPhase::*;
    let mut h = Harness::default();
    h.state().config.trackpad = true;
    let start = [
        finger(1, Start, 50.0, 80.0),
        finger(2, Start, 150.0, 80.0),
        finger(3, Start, 250.0, 80.0),
    ];
    let end = [
        finger(1, End, 50.0, 80.0),
        finger(2, End, 150.0, 80.0),
        finger(3, End, 250.0, 80.0),
    ];
    let moves = [
        finger(1, Move, 25.0, 80.0),
        finger(2, Move, 125.0, 80.0),
        finger(3, Move, 225.0, 80.0),
    ];
    assert!(h.frame(0.0, &start).is_empty());
    assert!(h.frame(0.1, &moves).is_empty());
    assert_eq!(
        h.frame(0.2, &end),
        [
            Output::Key(CONTROL, true),
            Output::Key(0xff51, true),
            Output::Key(0xff51, false),
            Output::Key(CONTROL, false)
        ]
    );
    assert!(!h.input.take_keyboard_request());
    h.frame(0.3, &start);
    h.frame(0.4, &end);
    assert!(h.input.take_keyboard_request());
    assert!(!h.input.take_keyboard_request());
}

#[test]
fn direct_drag_long_press_double_tap_and_cancellation_release_cleanly() {
    use Output::Pointer;
    use egui::TouchPhase::*;
    let mut h = Harness::default();
    let start = finger(1, Start, 50.0, 80.0);
    assert_eq!(
        h.frame(0.0, &[start.clone(), finger(1, Move, 100.0, 85.0)]),
        [Pointer(50, 80, 0), Pointer(50, 80, 1), Pointer(100, 85, 1)]
    );
    assert_eq!(
        h.frame(0.1, &[finger(1, Cancel, 100.0, 85.0)]),
        [Pointer(100, 85, 0)]
    );
    h.frame(1.0, &[start]);
    assert_eq!(h.frame(2.0, &[]), [Pointer(50, 80, 0), Pointer(50, 80, 4)]);
    assert_eq!(
        h.frame(2.1, &[Event::WindowFocused(false)]),
        [Pointer(50, 80, 0)]
    );
    assert_eq!(
        h.frame(
            3.0,
            &[finger(1, Start, 120.0, 100.0), finger(1, End, 120.0, 100.0)]
        ),
        [
            Pointer(120, 100, 0),
            Pointer(120, 100, 1),
            Pointer(120, 100, 0)
        ]
    );
    assert_eq!(
        h.frame(
            3.1,
            &[finger(1, Start, 126.0, 102.0), finger(1, End, 126.0, 102.0)]
        ),
        [Pointer(120, 100, 1), Pointer(120, 100, 0)]
    );
}

#[test]
fn direct_two_finger_timeout_selects_pinch_and_uses_capability_or_ctrl_fallback() {
    use Output::{Magnify, Scroll};
    use egui::TouchPhase::*;
    let events = [
        finger(1, Start, 100.0, 80.0),
        finger(2, Start, 200.0, 80.0),
        finger(2, Move, 300.0, 80.0),
    ];
    for supported in [true, false] {
        let mut h = Harness::default();
        h.state().magnify = supported;
        assert!(h.frame(0.0, &events).is_empty());
        let out = h.frame(0.06, &[]);
        let end = h.frame(
            0.1,
            &[finger(1, End, 100.0, 80.0), finger(2, End, 300.0, 80.0)],
        );
        if supported {
            assert_eq!(out, [Magnify(150, 80, 1, 2.0)]);
            assert_eq!(end, [Magnify(150, 80, 4, 1.0)]);
        } else {
            assert_eq!(
                out,
                [
                    Output::Key(CONTROL, true),
                    Scroll(150, 80, 0, -1),
                    Output::Key(CONTROL, false)
                ]
            );
            assert!(end.is_empty());
        }
    }
}

#[test]
fn keypad_and_main_rows_can_be_held_together_and_numlock_can_change_before_release() {
    let mut h = Harness::default();
    for vk in [0x37, 0x67] {
        h.state().keys.capture.simulate(vk, true, false, false, 0);
    }
    let down = [key(Key::Num7, true), Event::Text("7".into())];
    assert_eq!(
        h.frame(0.1, &[down.clone(), down].concat()),
        [Output::Key(55, true), Output::Key(0xffb7, true)]
    );
    // NumLock changed. Only the keypad symbol should be released.
    h.state()
        .keys
        .capture
        .simulate_flags(0x24, false, 0x47 << 16, 1);
    assert_eq!(
        h.frame(0.2, &[key(Key::Home, false)]),
        [Output::Key(0xffb7, false)]
    );
    h.state()
        .keys
        .capture
        .simulate(0x67, false, false, false, 2);
    assert!(h.frame(0.3, &[key(Key::Num7, false)]).is_empty());
    h.state()
        .keys
        .capture
        .simulate(0x37, false, false, false, 3);
    assert_eq!(
        h.frame(0.4, &[key(Key::Num7, false)]),
        [Output::Key(55, false)]
    );
    assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
}

#[test]
fn keypad_center_and_decimal_keep_the_pressed_mapping_until_release_or_blur() {
    let mut h = Harness::default();
    let capture = &mut h.state().keys.capture;
    capture.simulate(0x65, true, false, false, 0);
    capture.simulate(12, false, false, false, 1);
    assert_eq!(
        h.frame(0.0, &[key(Key::Num5, true)]),
        [Output::Key(0xffb5, true), Output::Key(0xffb5, false)]
    );
    let capture = &mut h.state().keys.capture;
    capture.simulate(12, true, false, false, 2);
    capture.simulate(0x65, false, false, false, 3);
    assert_eq!(
        h.frame(0.1, &[key(Key::Num5, false)]),
        [Output::Key(0xff9d, true), Output::Key(0xff9d, false)]
    );
    h.state().keys.capture.simulate(0x6e, true, false, false, 4);
    assert_eq!(
        h.frame(0.2, &[key(Key::Comma, true), Event::Text(",".into())]),
        [Output::Key(0xffac, true)]
    );
    h.state().keys.capture.simulate(0x6e, true, false, true, 5);
    assert_eq!(
        h.frame(0.3, &[key(Key::Period, true), Event::Text(".".into())]),
        [Output::Key(0xffac, true)]
    );
    assert_eq!(
        h.frame(0.4, &[Event::WindowFocused(false)]),
        [Output::Key(0xffac, false)]
    );
    assert!(h.state().keys.is_empty() && !h.input.captured);
}

#[test]
fn keypad_center_suppresses_only_the_physical_winit_fallback() {
    let mut h = Harness::default();
    let capture = &mut h.state().keys.capture;
    capture.simulate(0x35, true, false, false, 0);
    capture.simulate_flags(12, true, 0x4c << 16, 1);
    capture.simulate_flags(12, true, (0x4c << 16) | (1 << 30), 2);
    capture.simulate_flags(12, false, 0x4c << 16, 3);
    assert_eq!(
        h.frame(
            0.0,
            &[
                key(Key::Num5, true),
                Event::Text("5".into()),
                key(Key::Num5, true),
                key(Key::Num5, true),
                key(Key::Num5, false),
            ]
        ),
        [
            Output::Key(53, true),
            Output::Key(0xff9d, true),
            Output::Key(0xff9d, false),
        ]
    );
    h.state()
        .keys
        .capture
        .simulate(0x35, false, false, false, 4);
    assert_eq!(
        h.frame(0.1, &[key(Key::Num5, false)]),
        [Output::Key(53, false)]
    );
    // A missing physical echo must not consume unrelated events.
    let capture = &mut h.state().keys.capture;
    capture.simulate_flags(12, true, 0x4c << 16, 5);
    capture.simulate_flags(12, false, 0x4c << 16, 6);
    capture.simulate(0x67, true, false, false, 7);
    capture.simulate(0x67, false, false, false, 8);
    assert_eq!(
        h.frame(0.2, &[key(Key::Num7, true), key(Key::Num7, false)]),
        [
            Output::Key(0xff9d, true),
            Output::Key(0xff9d, false),
            Output::Key(0xffb7, true),
            Output::Key(0xffb7, false)
        ]
    );
    assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
}

#[test]
fn keypad_multiply_tracks_repeats_and_ctrl_even_when_egui_emits_no_text() {
    use Output::Key as K;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_MULTIPLY};
    let mut h = Harness::default();
    let echo = || Event::Text("*".into());
    h.state()
        .keys
        .capture
        .simulate(VK_MULTIPLY, true, false, false, 0);
    assert_eq!(h.frame(0.0, &[echo()]), [K(0xffaa, true)]);
    h.state()
        .keys
        .capture
        .simulate(VK_MULTIPLY, true, false, true, 1);
    h.state()
        .keys
        .capture
        .simulate(VK_MULTIPLY, false, false, false, 2);
    assert_eq!(h.frame(0.1, &[echo()]), [K(0xffaa, true), K(0xffaa, false)]);
    for release_ctrl_first in [false, true] {
        let capture = &mut h.state().keys.capture;
        capture.simulate(VK_CONTROL, true, false, false, 3);
        let mods = capture.simulate(VK_MULTIPLY, true, false, false, 4);
        assert_eq!(
            h.frame_with_modifiers(0.2, &[], mods),
            [K(COMMAND, true), K(0xffaa, true)]
        );
        let release = if release_ctrl_first {
            [(VK_CONTROL, COMMAND), (VK_MULTIPLY, 0xffaa)]
        } else {
            [(VK_MULTIPLY, 0xffaa), (VK_CONTROL, COMMAND)]
        };
        for (vk, sym) in release {
            let mods = h.state().keys.capture.simulate(vk, false, false, false, 5);
            assert_eq!(h.frame_with_modifiers(0.3, &[], mods), [K(sym, false)]);
        }
    }
    assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
    assert_eq!(h.input.mods, MacModifiers::default());
}

#[test]
fn keypad_multiply_is_released_on_blur_and_never_replayed_after_recapture() {
    use Output::Key as K;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_MULTIPLY;
    let mut h = Harness::default();
    h.state()
        .keys
        .capture
        .simulate(VK_MULTIPLY, true, false, false, 0);
    assert_eq!(h.frame(0.0, &[Event::Text("*".into())]), [K(0xffaa, true)]);
    h.state()
        .keys
        .capture
        .simulate(VK_MULTIPLY, true, false, true, 1);
    let events = [
        Event::WindowFocused(false),
        Event::WindowFocused(true),
        button(h.hover, true),
        button(h.hover, false),
    ];
    let out = h.frame(0.1, &events);
    let keys: Vec<_> = out.into_iter().filter(|e| matches!(e, K(_, _))).collect();
    assert_eq!(keys, [K(0xffaa, false)]);
    assert!(h.input.captured);
    h.state()
        .keys
        .capture
        .simulate(VK_MULTIPLY, false, false, false, 2);
    assert!(h.frame(0.2, &[]).is_empty());
    assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
    // A regular asterisk arriving as shifted 8 remains ordinary text.
    h.state().keys.capture.simulate(0x38, true, false, false, 3);
    h.state()
        .keys
        .capture
        .simulate(0x38, false, false, false, 4);
    assert_eq!(
        h.frame(
            0.3,
            &[
                key(Key::Num8, true),
                Event::Text("*".into()),
                key(Key::Num8, false)
            ]
        ),
        [K(42, true), K(42, false)]
    );
}

#[test]
fn keypad_location_does_not_override_keyboard_pointer_or_unrelated_shortcuts() {
    let mut h = Harness::default();
    h.state().config.keyboard_pointer = true;
    h.state().keys.capture.simulate(13, true, true, false, 0);
    assert!(h.frame(0.1, &[key(Key::Enter, true)]).is_empty());
    h.state().keys.capture.simulate(13, false, true, false, 1);
    assert!(matches!(
        h.frame(0.2, &[key(Key::Enter, false)]).as_slice(),
        [Output::Pointer(_, _, 1), Output::Pointer(_, _, 0)]
    ));
    h.state().keys.capture.simulate(0x92, true, false, false, 3);
    assert_eq!(
        h.frame(0.3, &[key(Key::C, true), key(Key::C, false)]),
        [Output::Key(99, true), Output::Key(99, false)]
    );
    assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
}

#[test]
fn ime_owns_special_keyups_and_releases_previous_shortcuts_exactly_once() {
    use egui::ImeEvent::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_APPS, VK_CAPITAL};
    for (vk, symbol) in [(VK_APPS, 0xff67), (VK_CAPITAL, 0xffe5)] {
        let mut h = Harness::default();
        h.state().config.caps_lock_passthrough = true;
        let edge = |h: &mut Harness, down| {
            let mut out = Vec::new();
            h.input.native_keys(
                &mut keys::special_edge(vk, down),
                None,
                &h.options,
                &mut |event| {
                    let Output::Key(key, down) = event else {
                        panic!("unexpected output")
                    };
                    out.push((key, down));
                    true
                },
                &mut |_| panic!("unexpected clipboard action"),
            );
            out
        };
        assert_eq!(edge(&mut h, true), [(symbol, true)]);
        assert_eq!(
            h.frame(0.1, &[Event::Ime(Enabled), Event::Ime(Preedit("n".into()))]),
            [Output::Key(symbol, false)]
        );
        assert!(edge(&mut h, false).is_empty());
        assert!(h.frame(0.2, &[Event::Ime(Disabled)]).is_empty());
        assert!(h.state().keys.is_empty());
        assert!(h.input.captured);
        assert_eq!(edge(&mut h, true), [(symbol, true)]);
        assert_eq!(edge(&mut h, false), [(symbol, false)]);
    }
}

#[test]
fn ime_preedit_never_types_physical_keys_and_a_commit_is_forwarded_once() {
    use egui::ImeEvent::*;
    let mut h = Harness::default();
    let mut out = Vec::new();
    let events = [
        key(Key::N, true),
        Event::Ime(Enabled),
        Event::Ime(Preedit("ni".to_owned())),
        key(Key::I, true),
        Event::Text("i".into()),
        key(Key::I, false),
        key(Key::Enter, true),
        Event::Ime(Commit("你🙂".to_owned())),
        Event::Ime(Disabled),
        Event::Text("你🙂".to_owned()),
        key(Key::Enter, false),
        // Win32 sends Preedit("", None) before the completed string,
        // which egui-winit translates to Disabled ahead of Commit.
        Event::Ime(Enabled),
        Event::Ime(Preedit("ㅎ".to_owned())),
        Event::Ime(Disabled),
        Event::Ime(Commit("한".to_owned())),
        Event::Text("한".to_owned()),
    ];
    h.input.process_events(
        (&events, (Modifiers::NONE, Some(h.hover))),
        clipboard_keys::Frame::default(),
        &h.screen,
        &h.options,
        &mut |e| {
            let Output::Text(text) = e else {
                panic!("composition key escaped: {e:?}");
            };
            out.push(text.to_owned());
            true
        },
        &mut |_| panic!("IME cannot trigger clipboard sync"),
    );
    assert_eq!(out, ["你🙂", "한"]);
    assert_eq!(
        h.frame(
            0.2,
            &[
                key(Key::A, true),
                Event::Text("a".into()),
                key(Key::A, false)
            ]
        ),
        [Output::Key(97, true), Output::Key(97, false)]
    );
}

#[test]
#[ignore = "run node qa/native/input/compare.mjs for the JS vectors"]
fn js_v035() {
    use egui::TouchPhase;
    use serde_json::{Value, json};
    let data = std::fs::read_to_string(std::env::var_os("HU_INPUT_VECTORS").expect("fixture path"))
        .unwrap();
    let mut h = Harness::default();
    let mut counts = std::collections::BTreeMap::new();
    for (i, line) in data.lines().enumerate() {
        let r: Value = serde_json::from_str(line).unwrap();
        let n = |v: &Value| v.as_f64().unwrap() as f32;
        let kind = r[0].as_str().unwrap();
        *counts.entry(kind.to_string()).or_insert(0usize) += 1;
        match kind {
            "label" => assert_eq!(
                json!(controls::parse_shortcut(r[1].as_str().unwrap())),
                r[2],
                "{line}"
            ),
            "paste" => assert_eq!(
                json!(deferred::vector(
                    r[1].as_bool().unwrap(),
                    r[2].as_bool().unwrap(),
                    r[3].as_bool().unwrap(),
                    r[4].as_u64().unwrap() as u32
                )),
                r[5],
                "{line}"
            ),
            "hiddenPaste" => {
                let mut h = Harness::default();
                let form = r[1].as_str().unwrap();
                h.options.sync_clipboard = r[2].as_bool().unwrap();
                let right = r[3].as_bool().unwrap();
                let modifier_first = r[4].as_bool().unwrap();
                let split = r[5].as_bool().unwrap();
                let (modifier, vk, key, physical, flags) = match form {
                    "ctrl" => (17, 86, Key::V, Key::V, 0),
                    "insert" => (16, 45, Key::Insert, Key::Insert, 0x152 << 16),
                    "keypad" => (16, 45, Key::Insert, Key::Num0, 0x52 << 16),
                    _ => panic!("unexpected test"),
                };
                let mod_flags = if !right {
                    0
                } else if modifier == 17 {
                    1 << 24
                } else {
                    0x36 << 16
                };
                let mut out = Vec::new();
                let mut reads = 0;
                let mut frame = |h: &mut Harness, shortcuts, mods, events: &[Event]| {
                    h.input.process_events(
                        (events, (mods, None)),
                        shortcuts,
                        &h.screen,
                        &h.options,
                        &mut |event| {
                            let Output::Key(sym, down) = event else {
                                panic!("{event:?}")
                            };
                            out.push(json!([sym, down]));
                            true
                        },
                        &mut |action| {
                            assert!(matches!(action, ClipboardAction::BeforePaste(_)));
                            reads += 1;
                            true
                        },
                    );
                };
                let capture = &mut h.state().keys.capture;
                capture.simulate_flags(modifier, true, mod_flags, 0);
                let mods = capture.simulate_flags(vk, true, flags, 1);
                let mut shortcuts = clipboard_keys::Frame::default();
                shortcuts.push(key, mods);
                if split {
                    frame(&mut h, shortcuts, mods, &[]);
                    shortcuts = Default::default();
                }
                if modifier_first {
                    let mods = h
                        .state()
                        .keys
                        .capture
                        .simulate_flags(modifier, false, mod_flags, 2);
                    if split {
                        frame(&mut h, Default::default(), mods, &[]);
                    }
                }
                let mods = h.state().keys.capture.simulate_flags(vk, false, flags, 3);
                let release = Event::Key {
                    key,
                    physical_key: Some(physical),
                    pressed: false,
                    repeat: false,
                    modifiers: mods,
                };
                if split {
                    frame(
                        &mut h,
                        Default::default(),
                        mods,
                        std::slice::from_ref(&release),
                    );
                }
                if !modifier_first {
                    h.state()
                        .keys
                        .capture
                        .simulate_flags(modifier, false, mod_flags, 4);
                }
                let end = [release];
                frame(
                    &mut h,
                    shortcuts,
                    Modifiers::NONE,
                    if split { &[] } else { &end },
                );
                assert_eq!(json!(out), r[7], "{line}");
                assert_eq!(json!(reads), r[6], "{line}");
                assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
                assert_eq!(h.input.mods, MacModifiers::default());
            }
            "clipChord" => {
                let mut h = Harness::default();
                h.options.sync_clipboard = true;
                h.state().config.caps_lock_passthrough = r[1].as_bool().unwrap();
                let state = r[2].as_str().unwrap();
                let right = r[3].as_bool().unwrap();
                let label = r[4].as_str().unwrap();
                let letter = Key::from_name(label).unwrap();
                let vk = u16::from(label.as_bytes()[0]);
                let capture = &mut h.state().keys.capture;
                capture.simulate(17, true, right, false, 0);
                if state != "absent" {
                    capture.simulate(20, true, false, false, 1);
                }
                if state == "released" {
                    capture.simulate(20, false, false, false, 2);
                }
                capture.simulate(vk, true, false, false, 3);
                capture.simulate(vk, false, false, false, 4);
                if state == "held" {
                    capture.simulate(20, false, false, false, 5);
                }
                capture.simulate(17, false, right, false, 6);
                let mut shortcuts = clipboard_keys::Frame::default();
                shortcuts.push(letter, Modifiers::CTRL);
                let folded = match letter {
                    Key::C => Event::Copy,
                    Key::X => Event::Cut,
                    _ => Event::Paste(String::new()),
                };
                let mut forwarded = Vec::new();
                let mut requests = Vec::new();
                h.input.process_events(
                    (&[folded, key(letter, false)], (Modifiers::NONE, None)),
                    shortcuts,
                    &h.screen,
                    &h.options,
                    &mut |event| {
                        if let Output::Key(sym, down) = event
                            && sym == u32::from(vk + 32)
                        {
                            forwarded.push(down);
                        }
                        true
                    },
                    &mut |action| {
                        requests.push(match action {
                            ClipboardAction::BeforePaste(_) => "read",
                            ClipboardAction::AfterCopy => "copy",
                        });
                        true
                    },
                );
                assert_eq!(json!(requests), r[5], "{line}");
                assert_eq!(json!(forwarded), r[6], "{line}");
                assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
            }
            "location" => {
                let mut h = Harness::default();
                let vk = r[1].as_u64().unwrap() as u16;
                let flags = ((r[2].as_u64().unwrap() as isize) << 16)
                    | (isize::from(r[3].as_bool().unwrap()) << 24);
                let label = r[4].as_str().unwrap();
                let symbol = r[6].as_u64().unwrap() as u32;
                let capture = &mut h.state().keys.capture;
                capture.simulate_flags(vk, true, flags, 0);
                capture.simulate_flags(vk, false, flags, 10);
                let mut events = vec![];
                if !r[5].as_bool().unwrap() {
                    let logical = Key::from_name(label);
                    if let Some(k) = logical {
                        events.push(key(k, true));
                    }
                    if label.len() == 1 {
                        events.push(Event::Text(label.into()));
                    }
                    if let Some(k) = logical {
                        events.push(key(k, false));
                    }
                }
                assert_eq!(
                    h.frame(0.0, &events),
                    [Output::Key(symbol, true), Output::Key(symbol, false)],
                    "{line}"
                );
                assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
            }
            "native" => {
                let mut h = Harness::default();
                h.options.layout = ModifierLayout::from_code(r[1].as_str().unwrap()).unwrap();
                h.state().config.caps_lock_passthrough = r[2].as_bool().unwrap();
                let mut f = keys::fixture(r[3].as_u64().unwrap() as u16, r[4].as_bool().unwrap());
                let mut out = Vec::new();
                h.input.native_keys(
                    &mut f,
                    None,
                    &h.options,
                    &mut |e| {
                        let Output::Key(k, d) = e else { panic!() };
                        out.push(json!([k, d]));
                        true
                    },
                    &mut |_| panic!("unexpected clipboard action"),
                );
                assert_eq!(json!(out), r[5], "{line}");
            }
            "wheel" => {
                let unit = [Unit::Point, Unit::Line, Unit::Page][r[1].as_u64().unwrap() as usize];
                let delta = vec2(-n(&r[3]), -n(&r[4]));
                h.options.reverse_scroll = r[2].as_bool().unwrap();
                let out = h.frame(0.0, &[wheel(unit, delta)]);
                assert_eq!(
                    out,
                    [Output::Pixels(50, 80, n(&r[5][0]), n(&r[5][1]))],
                    "{line}"
                );
            }
            "scene" => {
                h = Harness::default();
                h.state().locked = r[1].as_bool().unwrap();
                h.state().config.trackpad = true;
                h.state().config.keyboard_pointer = true;
            }
            "settings" => assert_eq!(json!(h.input.studio().unwrap()), r[1]),
            "frame" => {
                let action = r[2].as_str().unwrap();
                let args = &r[3];
                let ev = match action {
                    "tick" => vec![],
                    "keydown" | "keyup" => {
                        let key = Key::from_name(args[0].as_str().unwrap()).unwrap();
                        vec![Event::Key {
                            key,
                            pressed: action == "keydown",
                            physical_key: Some(key),
                            repeat: args[1].as_bool().unwrap_or(false),
                            modifiers: Modifiers::NONE,
                        }]
                    }
                    "mousemove" => vec![Event::MouseMoved(vec2(n(&args[0]), n(&args[1])))],
                    "mousedown" | "mouseup" => {
                        let right = args[0] == 2 || h.input.buttons == 4;
                        vec![Event::PointerButton {
                            pos: Pos2::ZERO,
                            button: if right {
                                PointerButton::Secondary
                            } else {
                                PointerButton::Primary
                            },
                            pressed: action == "mousedown",
                            modifiers: Modifiers::NONE,
                        }]
                    }
                    _ => {
                        let phase = match action {
                            "touchstart" => TouchPhase::Start,
                            "touchmove" => TouchPhase::Move,
                            "touchend" => TouchPhase::End,
                            "touchcancel" => TouchPhase::Cancel,
                            _ => panic!("{action}"),
                        };
                        let point = |v: &Value| v.as_f64().unwrap_or(0.0) as f32;
                        vec![finger(
                            args[0].as_u64().unwrap(),
                            phase,
                            point(&args[1]),
                            point(&args[2]),
                        )]
                    }
                };
                let mut out = Vec::new();
                for e in h.frame(r[1].as_f64().unwrap() / 1000.0, &ev) {
                    out.push(match e {
                        Output::Pointer(x, y, b) => json!(["p", x, y, b]),
                        Output::Key(k, d) => json!(["k", k, d]),
                        Output::Pixels(x, y, dx, dy) => json!(["w", x, y, dx, dy]),
                        _ => panic!("{line}: {e:?}"),
                    });
                }
                if h.input.take_keyboard_request() {
                    out.push(json!(["keyboard"]));
                }
                if let Some(zoom) = h.input.take_zoom() {
                    out.push(json!(["z", zoom]));
                }
                let expected = r[4].as_array().unwrap();
                assert_eq!(out.len(), expected.len(), "line {i}: {line}, got {out:?}");
                for (a, b) in out.iter().zip(expected) {
                    let a = a.as_array().unwrap();
                    let b = b.as_array().unwrap();
                    assert_eq!(a.len(), b.len());
                    for (a, b) in a.iter().zip(b) {
                        if a.is_number() {
                            assert!(
                                (n(a) - n(b)).abs() < 0.00001,
                                "line {i}: {line}, got {out:?}"
                            );
                        } else {
                            assert_eq!(a, b, "line {i}: {line}, got {out:?}");
                        }
                    }
                }
            }
            _ => panic!("{line}"),
        }
    }
    assert!(counts["frame"] >= 90 && counts["wheel"] >= 768 && counts["native"] == 84);
    assert_eq!(counts["paste"], 16);
    assert_eq!(counts["location"], 64);
    assert_eq!(counts["clipChord"], 36);
    assert_eq!(counts["hiddenPaste"], 48);
    println!("v0.3.5 input differential: {counts:?}");
}

#[test]
fn image_paste_honors_cross_frame_keydown_and_cancels_on_blur_or_ime() {
    use Output::Key as Remote;
    for interrupt in [
        None,
        Some("blur"),
        Some("ime"),
        Some("disabled"),
        Some("paste"),
    ] {
        let mut h = Harness::default();
        h.options.sync_clipboard = true;
        let mut shortcuts = clipboard_keys::Frame::default();
        shortcuts.push(Key::V, Modifiers::CTRL);
        let mut invoked = 0;
        let mut sync = |action| {
            assert!(matches!(action, ClipboardAction::BeforePaste(_)));
            invoked += 1;
            false
        };
        let mut out = Vec::new();
        let mut send = |event: Output<'_>| {
            let Output::Key(symbol, down) = event else {
                panic!("{event:?}")
            };
            out.push(Remote(symbol, down));
            true
        };
        // Ctrl down + V down with a non-text clipboard. egui omitted
        // both the V down and Paste callbacks.
        h.input.process_events(
            (&[], (Modifiers::CTRL, None)),
            shortcuts,
            &h.screen,
            &h.options,
            &mut send,
            &mut sync,
        );
        assert_eq!(h.state().pending_paste, Some(Modifiers::CTRL));
        let events = match interrupt {
            Some("blur") => vec![Event::WindowFocused(false)],
            Some("ime") => vec![
                Event::Ime(egui::ImeEvent::Enabled),
                Event::Copy,
                Event::Cut,
                Event::Paste(String::new()),
                Event::Ime(egui::ImeEvent::Disabled),
            ],
            Some("paste") => vec![Event::Paste(String::new())],
            Some("disabled") => {
                h.options.sync_clipboard = false;
                Vec::new()
            }
            _ => Vec::new(),
        };
        h.input.process_events(
            (&events, (Modifiers::NONE, None)),
            Default::default(),
            &h.screen,
            &h.options,
            &mut send,
            &mut sync,
        );
        // Ctrl up first, then V up in a subsequent frame. A second
        // unmatched release cannot cause another upload.
        h.options.sync_clipboard = true;
        h.input.process_events(
            (
                &[key(Key::V, false), key(Key::V, false)],
                (Modifiers::NONE, None),
            ),
            Default::default(),
            &h.screen,
            &h.options,
            &mut send,
            &mut sync,
        );
        assert_eq!(
            invoked,
            usize::from(matches!(interrupt, None | Some("paste"))),
            "{interrupt:?}"
        );
        assert_eq!(h.state().pending_paste, None);
        assert!(
            out.iter().all(|event| matches!(event, Remote(COMMAND, _))),
            "{out:?}"
        );
        assert_eq!(out.last(), Some(&Remote(COMMAND, false)));
    }
}

#[test]
fn win_between_repaints_remains_held_until_the_actual_release() {
    use Output::Key as Remote;
    for (vk, right) in [(91, false), (92, true)] {
        let mut h = Harness::default();
        let capture = &mut h.state().keys.capture;
        capture.simulate(vk, true, right, false, 0);
        capture.simulate(65, true, false, false, 8);
        capture.simulate(65, false, false, false, 15);
        capture.simulate(vk, false, right, false, 22);
        // Like egui-winit on Windows, no mac_cmd and no Win-specific events.
        let symbol = CONTROL + u32::from(right);
        assert_eq!(
            h.frame(
                0.03,
                &[
                    key(Key::A, true),
                    Event::Text("a".to_string()),
                    key(Key::A, false)
                ]
            ),
            [
                Remote(symbol, true),
                Remote(97, true),
                Remote(97, false),
                Remote(symbol, false),
            ]
        );
        assert!(h.frame(0.05, &[]).is_empty());
    }
}

#[test]
fn side_buttons_do_not_mark_fixed_size_studio_pointer_packets_as_extended() {
    let mut h = Harness::default();
    let pos = pos2(33., 47.);
    for extra in [PointerButton::Extra1, PointerButton::Extra2] {
        let side = |pressed| Event::PointerButton {
            pos,
            button: extra,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let events = [
            button(pos, true),
            side(true),
            side(false),
            button(pos, false),
        ];
        let actual = h.frame(0., &events);
        assert_eq!(
            actual,
            [1, 1, 1, 0].map(|mask| Output::Pointer(33, 47, mask))
        );
    }
}

#[test]
fn studio_retains_css_scale_and_separates_drag_edges_from_original_screen() {
    let make = |dpi, scale| {
        Screen::place_zoomed(
            Rect::from_min_size(Pos2::ZERO, vec2(960., 600.) * scale),
            [960, 600],
            dpi,
            scale,
            &mut Vec2::default(),
        )
        .unwrap()
    };
    let screen = make(1.5, 0.25);
    let last = screen.clip.max;
    assert_eq!(screen.map(last), (959, 599));
    assert_eq!(screen.studio(false).map(last), (956, 596));
    assert_eq!(screen.studio(true).map(last), (959, 599));
    let image = make(1.25, 0.75);
    // This CSS height lies exactly between two device pixels.
    assert_eq!(image.image_px.height(), 563.);
    for backing in [true, false] {
        let view = image.studio(backing);
        let target = pos2(360., 225.);
        assert_eq!(view.map(target), (480, 300));
        let clipped = view
            .clipped_to(Rect::from_min_max(pos2(0., 80.), image.clip.max))
            .unwrap();
        assert_eq!(clipped.map(target), (480, 300));
        assert!(!clipped.contains(pos2(1., 67.)));
    }
}

#[test]
fn scaled_crop_preserves_subpixel_pan_and_limits_virtual_backing_coordinates() {
    let mut pan = vec2(138., 102.) * 1.875;
    let image = Screen::place_zoomed(
        Rect::from_min_size(Pos2::ZERO, vec2(480., 300.) * 1.25),
        [960, 600],
        1.5,
        1.25,
        &mut pan,
    )
    .unwrap();
    assert_eq!(image.studio(true).map(pos2(-3., -1.)), (102, 48));
    assert_eq!(image.studio(true).map(pos2(700., 600.)), (581, 347));
    assert_eq!(image.studio(false).map(pos2(700., 600.)), (581, 347));
    assert!(Screen::place_zoomed(image.clip, [960, 600], f32::MAX, 6., &mut pan).is_none());
}
