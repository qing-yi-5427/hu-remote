use super::*;
use eframe::egui::{Modifiers, Pos2};

fn button(pressed: bool) -> Event {
    Event::PointerButton {
        pos: pos2(50., 20.),
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn input(events: Vec<Event>) -> RawInput {
    RawInput {
        events,
        ..Default::default()
    }
}

#[test]
fn local_release_during_surface_replacement_keeps_the_whole_chord_local() {
    let ctx = Context::default();
    let _ = ctx.run(input(vec![button(true), Event::PointerGone]), |_| {});
    let mut suspended = Suspended::default();
    suspended.capture(&ctx);
    let second = |pressed| Event::PointerButton {
        pos: pos2(14., 9.),
        button: PointerButton::Secondary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    assert!(suspended.consume(&Event::PointerMoved(pos2(14., 9.))));
    assert!(!suspended.consume(&Event::Text("key".into())));
    assert!(suspended.consume(&second(true)));
    assert!(suspended.consume(&button(false)));
    assert!(suspended.consume(&Event::Zoom(1.1)));
    assert!(suspended.consume(&second(false)));
    assert!(!suspended.consume(&button(true)));
}

fn point(x: i16, y: i16) -> LPARAM {
    (isize::from(y) << 16) | x as u16 as isize
}

fn release() -> Releases {
    let mut releases = Releases::default();
    releases.note(WM_LBUTTONUP, 0, point(-12, 54));
    releases
}

fn client_click() -> Releases {
    let mut native = Releases::default();
    native.note(WM_MOUSEMOVE, 0, point(640, 417));
    native.note(WM_LBUTTONDOWN, 1, point(640, 417));
    native.note(WM_LBUTTONUP, 0, point(640, 417));
    native
}

#[test]
fn reentry_at_the_same_pixel_restores_one_real_click_only_once() {
    let ctx = Context::default();
    let _ = ctx.run(
        input(vec![
            Event::PointerMoved(pos2(640., 417.)),
            Event::PointerGone,
        ]),
        |_| {},
    );
    let mut raw = input(vec![Event::PointerGone]);
    raw.focused = true;
    client_click().finish(&ctx, &mut raw);
    assert!(matches!(raw.events.as_slice(), [
        Event::PointerGone,
        Event::PointerButton {button:PointerButton::Primary,pressed:true,pos:a,..},
        Event::PointerButton {button:PointerButton::Primary,pressed:false,pos:b,..},
        Event::PointerGone
    ] if *a == pos2(640.,417.) && *b==*a));
    let expected = raw.events.clone();
    client_click().finish(&ctx, &mut raw);
    assert_eq!(raw.events, expected);
}

#[test]
fn stationary_wheel_only_recovers_one_known_client_location() {
    let ctx = Context::default();
    let wheel = Event::MouseWheel {
        unit: eframe::egui::MouseWheelUnit::Line,
        delta: eframe::egui::vec2(0., 1.),
        modifiers: Modifiers::NONE,
    };
    let mut batch = Releases::default();
    batch.note(WM_MOUSEWHEEL, 0, point(-180, 21));
    let mut raw = input(vec![wheel.clone()]);
    raw.focused = false;
    batch.stationary_wheel(&ctx, &mut raw, |_| panic!("unfocused"));
    raw.focused = true;
    batch.stationary_wheel(&ctx, &mut raw, |_| None);
    assert_eq!(raw.events, std::slice::from_ref(&wheel));
    let pos = pos2(640., 11.);
    batch.stationary_wheel(&ctx, &mut raw, |p| {
        assert_eq!(p, point(-180, 21));
        Some(pos)
    });
    assert_eq!(
        raw.events,
        [Event::PointerMoved(pos), wheel.clone(), Event::PointerGone]
    );
    batch.note(WM_MOUSEHWHEEL, 0, point(-170, 21));
    raw.events = vec![wheel.clone(), wheel];
    batch.stationary_wheel(&ctx, &mut raw, |_| panic!("two positions"));
}

#[test]
fn pending_press_precedes_its_wheel_and_never_reorders_a_previous_wheel() {
    let ctx = Context::default();
    let wheel = Event::MouseWheel {
        unit: eframe::egui::MouseWheelUnit::Line,
        delta: eframe::egui::vec2(0., 1.),
        modifiers: Modifiers::NONE,
    };
    let point = point(640, 417);
    let mut batch = Releases::default();
    batch.note(WM_MOUSEMOVE, 0, point);
    batch.note(WM_LBUTTONDOWN, 1, point);
    batch.note(WM_MOUSEWHEEL, 1, point);
    let mut raw = input(vec![wheel.clone(), Event::PointerGone]);
    raw.focused = true;
    batch.finish(&ctx, &mut raw);
    assert!(matches!(
        &raw.events[0],
        Event::PointerButton { pressed: true, .. }
    ));
    assert_eq!(raw.events[1], wheel);
    let mut earlier = Releases::default();
    earlier.note(WM_MOUSEWHEEL, 0, point);
    earlier.note(WM_MOUSEMOVE, 0, point);
    earlier.note(WM_LBUTTONDOWN, 1, point);
    let mut wrong = input(vec![wheel.clone()]);
    wrong.focused = true;
    earlier.finish(&ctx, &mut wrong);
    assert_eq!(wrong.events, vec![wheel]);
}

#[test]
fn reentry_needs_an_unambiguous_native_press_with_focus() {
    let ctx = Context::default();
    let mut absent = input(vec![Event::PointerGone]);
    absent.focused = false;
    client_click().finish(&ctx, &mut absent);
    assert_eq!(absent.events, vec![Event::PointerGone]);
    absent.focused = true;
    let mut mixed = client_click();
    mixed.note(WM_RBUTTONDOWN, 2, point(640, 417));
    let mut moved = client_click();
    moved.note(WM_MOUSEMOVE, 0, point(650, 420));
    let mut unmatched = Releases::default();
    unmatched.note(WM_MOUSEMOVE, 1, point(641, 417));
    unmatched.note(WM_LBUTTONDOWN, 1, point(640, 417));
    let mut isolated = Releases::default();
    isolated.note(WM_LBUTTONDOWN, 1, point(640, 417));
    let mut mask = Releases::default();
    mask.note(WM_MOUSEMOVE, 1, point(640, 417));
    for batch in [mixed, moved, unmatched, isolated, mask] {
        batch.finish(&ctx, &mut absent);
        assert_eq!(absent.events, vec![Event::PointerGone]);
    }
    for event in [
        Event::PointerMoved(pos2(640., 417.)),
        Event::WindowFocused(false),
        Event::Text("x".into()),
    ] {
        let mut raw = input(vec![event.clone()]);
        client_click().finish(&ctx, &mut raw);
        assert_eq!(raw.events, vec![event]);
    }
}

#[test]
fn a_complete_then_a_lost_release_in_one_frame_do_not_leave_a_drag_open() {
    let mut raw = input(vec![
        button(true),
        button(false),
        button(true),
        Event::PointerGone,
    ]);
    let mut batch = release();
    batch.note(WM_LBUTTONUP, 0, point(55, 44));
    batch.finish(&Context::default(), &mut raw);
    assert!(
        matches!(raw.events.as_slice(), [_,_,_,_,Event::PointerButton { pressed:false,pos,.. },Event::PointerGone] if *pos==pos2(55.,44.))
    );
}

#[test]
fn an_overlay_can_consume_the_last_physical_release() {
    let ctx = Context::default();
    let mut s = Suspended::default();
    let _ = ctx.run(input(vec![button(true)]), |_| {});
    s.capture(&ctx);
    let _ = ctx.run(input(vec![button(false)]), |_| {});
    s.refresh(&ctx);
    assert!(!s.consume(&button(true)));
}

#[test]
fn captured_drag_can_finish_after_the_pointer_left_on_an_earlier_frame() {
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.5);
    let _ = ctx.run(input(vec![button(true), Event::PointerGone]), |_| {});
    assert!(ctx.input(|i| i.pointer.primary_down() && i.pointer.latest_pos().is_none()));
    let mut next = input(vec![]);
    release().finish(&ctx, &mut next);
    assert!(matches!(next.events.as_slice(),
        [Event::PointerButton {pressed: false, pos: Pos2{x, y}, ..}, Event::PointerGone]
        if *x == -8. && *y == 36.
    ));
    let _ = ctx.run(next, |_| {});
    assert!(ctx.input(|i| !i.pointer.any_down() && i.pointer.latest_pos().is_none()));
}

#[test]
fn a_lost_release_in_one_frame_does_not_create_an_extra_press() {
    let mut raw = input(vec![button(true), Event::PointerGone]);
    release().finish(&Context::default(), &mut raw);
    assert!(matches!(
        raw.events.as_slice(),
        [
            Event::PointerButton { pressed: true, .. },
            Event::PointerGone,
            Event::PointerButton { pressed: false, .. },
            Event::PointerGone
        ]
    ));
}

#[test]
fn reentry_motion_cannot_extend_a_released_drag() {
    let ctx = Context::default();
    let _ = ctx.run(input(vec![button(true), Event::PointerGone]), |_| {});
    let moved = Event::PointerMoved(pos2(78., 28.));
    let mut raw = input(vec![moved.clone()]);
    let mut batch = release();
    batch.note(WM_MOUSEMOVE, 0, point(78, 28));
    batch.finish(&ctx, &mut raw);
    assert_eq!(raw.events.len(), 2);
    assert!(
        matches!(&raw.events[0], Event::PointerButton {pressed:false,pos,..} if *pos==pos2(-12.,54.))
    );
    assert_eq!(raw.events[1], moved);
    let _ = ctx.run(raw, |_| {});
    assert!(ctx.input(|i| !i.pointer.any_down() && i.pointer.latest_pos() == Some(pos2(78., 28.))));
}

#[test]
fn never_release_an_unheld_button_or_duplicate_a_complete_event() {
    for events in [
        vec![],
        vec![Event::PointerGone],
        vec![button(true), button(false), Event::PointerGone],
        vec![button(true), Event::PointerMoved(pos2(40., 30.))],
        vec![button(false), button(true), Event::PointerGone],
    ] {
        let mut raw = input(events.clone());
        release().finish(&Context::default(), &mut raw);
        assert_eq!(raw.events, events);
    }
}

#[test]
fn release_is_per_button_and_does_not_cross_the_observed_window() {
    let ctx = Context::default();
    let mut releases = Releases::default();
    releases.note(WM_RBUTTONUP, 0, point(2, 1));
    releases.note(WM_XBUTTONUP, 3 << 16, 0);
    let mut raw = input(vec![button(true), Event::PointerGone]);
    releases.finish(&ctx, &mut raw);
    assert_eq!(raw.events.len(), 2);
    PENDING.with(|p| p.replace((1, release())));
    let mut observer = Observer(2);
    observer.reconcile(&ctx, &mut raw);
    assert_eq!(raw.events.len(), 2);
    observer.0 = 1;
    observer.reconcile(&ctx, &mut raw);
    assert_eq!(raw.events.len(), 4);
    observer.reconcile(&ctx, &mut raw);
    assert_eq!(raw.events.len(), 4);
    observer.0 = 0;
    PENDING.with(|p| p.replace(Default::default()));
}
