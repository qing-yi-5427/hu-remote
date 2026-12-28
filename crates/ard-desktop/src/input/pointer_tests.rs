// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! The egui backend is exercised without an OS window. These tests inspect
//! viewport commands and remote events, never grabbing a real pointer.
use super::*;
use egui::{Context, CursorGrab, RawInput, ViewportCommand, ViewportId};

fn toolbar_clicked(raw: RawInput) -> bool {
    let ctx = Context::default();
    let mut clicked = false;
    let mut draw = |ctx: &Context| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let bar = Rect::from_min_size(pos2(8., 8.), vec2(128., 32.));
            clicked |= ui
                .interact(bar, ui.id().with("menu"), egui::Sense::click())
                .clicked();
        });
    };
    let _ = ctx.run(
        RawInput {
            screen_rect: raw.screen_rect,
            events: vec![Event::PointerMoved(pos2(28., 20.))],
            ..Default::default()
        },
        &mut draw,
    );
    let _ = ctx.run(raw, draw);
    clicked
}

#[test]
fn lock_excludes_the_triggering_toolbar_pixel_without_reordering_remote_motion() {
    use Output::{Pixels, Pointer};
    let mut h = Harness::default();
    let ctx = Context::default();
    let pos = pos2(28., 20.);
    let mut raw = RawInput {
        screen_rect: Some(h.screen.clip),
        events: vec![
            Event::MouseMoved(vec2(2., -3.)),
            Event::PointerMoved(pos),
            Event::MouseMoved(vec2(4., 1.)),
            button(pos, true),
            wheel(Unit::Point, vec2(1., -2.)),
            button(pos, false),
        ],
        ..Default::default()
    };
    h.input.mask_locked_pointer(&mut raw);
    assert!(toolbar_clicked(raw.clone()));
    let output = ctx.run(RawInput::default(), |ctx| h.state().grab(ctx));
    let commands = &output.viewport_output[&ViewportId::ROOT].commands;
    assert!(commands.contains(&ViewportCommand::CursorGrab(CursorGrab::Locked)));
    assert!(commands.contains(&ViewportCommand::CursorVisible(false)));

    // Lock may start after the menu has closed, with no movement at all.
    let mut idle = RawInput::default();
    h.input.mask_locked_pointer(&mut idle);
    assert!(matches!(idle.events.as_slice(), [Event::PointerGone]));
    idle.events.clear();
    h.input.mask_locked_pointer(&mut idle);
    assert!(idle.events.is_empty());

    h.input.mask_locked_pointer(&mut raw);
    assert!(!toolbar_clicked(raw.clone()));
    assert_eq!(
        h.frame(0.01, &raw.events),
        [
            Pointer(206, 148, 0),
            Pointer(206, 148, 1),
            Pixels(206, 148, -1., 2.),
            Pointer(206, 148, 0),
        ]
    );
    let mut exit = RawInput {
        events: vec![button(pos, true), key(Key::Escape, true)],
        ..Default::default()
    };
    h.input.mask_locked_pointer(&mut exit);
    assert_eq!(
        h.frame(0.02, &exit.events),
        [Pointer(206, 148, 1), Pointer(206, 148, 0)]
    );
    assert!(!h.input.pointer_locked());
    let output = ctx.run(RawInput::default(), |ctx| h.state().finish(ctx));
    let commands = &output.viewport_output[&ViewportId::ROOT].commands;
    assert!(commands.contains(&ViewportCommand::CursorGrab(CursorGrab::None)));
    assert!(commands.contains(&ViewportCommand::CursorVisible(true)));
}

#[test]
fn locked_touch_echoes_are_not_mouse_clicks_and_blur_returns_the_pointer() {
    use Output::Pointer;
    use egui::TouchPhase;
    let mut h = Harness::default();
    h.state().locked = true;
    let pos = pos2(32., 14.);
    let mut raw = RawInput {
        events: vec![
            finger(1, TouchPhase::Start, pos.x, pos.y),
            Event::PointerMoved(pos),
            button(pos, true),
            finger(1, TouchPhase::End, pos.x, pos.y),
            button(pos, false),
            Event::PointerGone,
            Event::MouseMoved(vec2(3., 4.)),
            button(pos, true),
            Event::WindowFocused(false),
        ],
        ..Default::default()
    };
    h.input.mask_locked_pointer(&mut raw);
    assert_eq!(
        h.frame(0., &raw.events),
        [
            Pointer(203, 154, 0),
            Pointer(203, 154, 1),
            Pointer(203, 154, 0)
        ]
    );
    assert!(!h.input.captured && !h.input.pointer_locked());
    raw.events = vec![Event::PointerMoved(pos)];
    h.input.mask_locked_pointer(&mut raw);
    assert!(matches!(raw.events.as_slice(), [Event::PointerMoved(point)] if *point == pos));
}

#[test]
fn physical_buttons_and_wheel_reclaim_the_pointer_without_a_move() {
    use Output::{Pixels, Pointer};
    for split in [false, true] {
        let mut h = Harness::default();
        h.state().config.keyboard_pointer = true;
        let physical = h.hover;
        let right = [key(Key::ArrowRight, true), key(Key::ArrowRight, false)];
        assert_eq!(h.frame(0., &right), [Pointer(212, 150, 0)]);
        let click = [
            button(physical, true),
            wheel(Unit::Point, vec2(1., -2.)),
            button(physical, false),
        ];
        let mut out = Vec::new();
        if split {
            out.extend(h.frame(0.01, &click[..1]));
            assert!(h.input.ui_pointer(&h.screen).is_none());
            out.extend(h.frame(0.02, &click[1..]));
        } else {
            out.extend(h.frame(0.01, &click));
        }
        assert_eq!(
            out,
            [
                Pointer(50, 80, 1),
                Pixels(50, 80, -1., 2.),
                Pointer(50, 80, 0)
            ]
        );
        assert!(h.input.ui_pointer(&h.screen).is_none());
        assert_eq!(h.frame(0.03, &right), [Pointer(224, 150, 0)]);
        assert_eq!(h.frame(0.04, &click[1..2]), [Pixels(50, 80, -1., 2.)]);
        assert!(h.input.ui_pointer(&h.screen).is_none());
        h.state().locked = true;
        assert_eq!(
            h.frame(0.05, &click),
            [
                Pointer(224, 150, 1),
                Pixels(224, 150, -1., 2.),
                Pointer(224, 150, 0)
            ]
        );
        assert_eq!(h.input.ui_pointer(&h.screen), Some(pos2(224., 150.)));
    }
}
