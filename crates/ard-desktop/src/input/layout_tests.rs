// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Synthetic Win32 metadata and egui frames for alternate keyboard layouts.
//! No input hook, OS keyboard layout change or clipboard access.
use super::*;
use serde_json::{Value, json};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

fn wire(output: Vec<Output<'static>>) -> Value {
    let keys: Vec<_> = output
        .into_iter()
        .map(|e| {
            let Output::Key(symbol, down) = e else {
                panic!("unexpected event {e:?}");
            };
            (symbol, down)
        })
        .collect();
    json!(keys)
}

pub(super) fn dead(r: &Value) -> Value {
    let mut h = Harness::default();
    let (vk, slot) = match r[1].as_str().unwrap() {
        "Quote" => (VK_OEM_7, Key::Quote),
        "Backquote" => (VK_OEM_3, Key::Backtick),
        "BracketLeft" => (VK_OEM_4, Key::OpenBracket),
        "Equal" => (VK_OEM_PLUS, Key::Equals),
        "Digit6" => (VK_6, Key::Num6),
        "Digit5" => (VK_5, Key::Num5),
        "Minus" => (VK_OEM_MINUS, Key::Minus),
        "Semicolon" => (VK_OEM_1, Key::Semicolon),
        _ => panic!("unknown dead-key slot"),
    };
    let base = Key::from_name(r[2].as_str().unwrap()).unwrap();
    let text = r[3].as_str().unwrap();
    let order = r[4].as_str().unwrap();
    let mut out = vec![];
    h.state().keys.capture.simulate_flags(vk, true, 0, 0);
    if order == "translate" {
        // Redraw before WM_DEADCHAR, while winit is waiting for translation.
        out.extend(h.frame(0., &[]));
    }
    h.state().keys.capture.simulate_dead(order == "held");
    let mut events = vec![key(slot, true)];
    if order != "held" {
        h.state().keys.capture.simulate_flags(vk, false, 0, 1);
        events.push(key(slot, false));
    }
    if order == "repaint" {
        out.extend(h.frame(0.01, &events));
        events.clear();
    }
    let base_vk = if base == Key::Space {
        VK_SPACE
    } else {
        u16::from(r[2].as_str().unwrap().as_bytes()[0])
    };
    h.state().keys.capture.simulate_flags(base_vk, true, 0, 2);
    h.state().keys.capture.simulate_flags(base_vk, false, 0, 3);
    let mut composed = key(base, true);
    if let Event::Key { key, .. } = &mut composed {
        *key = Key::from_name(text).unwrap_or(base);
    }
    events.extend([composed, Event::Text(text.into()), key(base, false)]);
    if order == "held" {
        h.state().keys.capture.simulate_flags(vk, false, 0, 4);
        events.push(key(slot, false));
    }
    out.extend(h.frame(0.02, &events));
    assert!(h.state().keys.is_empty() && h.input.pressed.is_empty());
    wire(out)
}

#[test]
fn dead_accents_preserve_text_and_do_not_own_a_later_press_after_blur() {
    let mut h = Harness::default();
    let capture = &mut h.state().keys.capture;
    capture.simulate_flags(VK_OEM_7, true, 0, 0);
    capture.simulate_dead(false);
    assert!(h.frame(0., &[key(Key::Quote, true)]).is_empty());
    assert!(!h.state().keys.is_empty());
    assert!(h.frame(0.01, &[Event::WindowFocused(false)]).is_empty());
    assert!(!h.input.captured && h.state().keys.is_empty());

    h.input.captured = true;
    // Translation from the previous capture cannot mark a new key.
    h.state().keys.capture.simulate_dead(true);
    assert_eq!(
        h.frame(0.02, &[key(Key::Quote, true), key(Key::Quote, false)]),
        [Output::Key(39, true), Output::Key(39, false)]
    );
    let capture = &mut h.state().keys.capture;
    capture.simulate_flags(VK_OEM_102, true, 0, 5);
    capture.simulate_dead(false);
    capture.simulate_flags(VK_OEM_102, false, 0, 6);
    capture.simulate_flags(VK_A, true, 0, 7);
    capture.simulate_flags(VK_A, false, 0, 8);
    // A physical slot unsupported by egui has no fallback Key event.
    assert_eq!(
        h.frame(
            0.03,
            &[
                key(Key::A, true),
                Event::Text("á".into()),
                key(Key::A, false)
            ]
        ),
        [Output::Key(225, true), Output::Key(225, false)]
    );
}

#[test]
fn held_dead_accent_cannot_authorize_clipboard_sync_or_caps_switch() {
    let mut h = Harness::default();
    h.options.sync_clipboard = true;
    let capture = &mut h.state().keys.capture;
    capture.simulate_flags(VK_OEM_7, true, 0, 0);
    capture.simulate_dead(true);
    assert!(h.frame(0., &[key(Key::Quote, true)]).is_empty());
    let capture = &mut h.state().keys.capture;
    capture.simulate_flags(VK_CAPITAL, true, 0, 1);
    capture.simulate_flags(VK_CAPITAL, false, 0, 2);
    assert!(h.frame(0.01, &[]).is_empty());
    let mut events = [key(Key::C, true), key(Key::C, false)];
    for event in &mut events {
        if let Event::Key { modifiers, .. } = event {
            *modifiers = Modifiers::CTRL;
        }
    }
    // Harness panics if this attempts clipboard synchronization.
    assert_eq!(
        h.frame(0.02, &events),
        [
            Output::Key(COMMAND, true),
            Output::Key(99, true),
            Output::Key(99, false),
            Output::Key(COMMAND, false)
        ]
    );
    h.state().keys.capture.simulate_flags(VK_OEM_7, false, 0, 3);
    assert!(h.frame(0.03, &[key(Key::Quote, false)]).is_empty());
    assert!(h.state().keys.is_empty());
}

pub(super) fn double_shift(r: &Value) -> Value {
    let mut h = Harness::default();
    let first = r[1].as_u64().unwrap();
    let released = r[2].as_u64().unwrap();
    let both = r[3].as_bool().unwrap();
    let split = r[4].as_bool().unwrap();
    let stale = r[5].as_bool().unwrap();
    let mut out = vec![];
    let mut stroke = |side: u64, down: bool, frame: bool, aggregate: bool, t| {
        let scan = if side == 1 { 0x2a } else { 0x36 };
        h.state()
            .keys
            .capture
            .simulate_flags(VK_SHIFT, down, scan << 16, t);
        if frame {
            out.extend(h.frame_with_modifiers(
                f64::from(t) * 0.001,
                &[],
                if aggregate {
                    Modifiers::SHIFT
                } else {
                    Modifiers::NONE
                },
            ));
        }
    };
    stroke(first, true, split, true, 0);
    stroke(3 - first, true, split, true, 10);
    stroke(released, false, true, stale, 20);
    if both {
        stroke(3 - released, false, true, false, 30);
    }
    stroke(released, true, true, true, 40);
    stroke(released, false, true, false, 50);
    wire(out)
}

pub(super) fn process(r: &Value) -> Value {
    let mut h = Harness::default();
    let physical = Key::from_name(r[1].as_str().unwrap()).unwrap();
    let flags =
        ((r[2].as_u64().unwrap() as isize) << 16) | (isize::from(r[3].as_bool().unwrap()) << 24);
    let split = r[4].as_bool().unwrap();
    let mut output = vec![];
    h.state()
        .keys
        .capture
        .simulate_flags(VK_PROCESSKEY, true, flags, 0);
    let mut events = vec![key(physical, true)];
    if split {
        output.extend(h.frame(0., &events));
        events.clear();
    }
    // A repaint or unrelated input can separate Process from IME start.
    h.state()
        .keys
        .capture
        .simulate_flags(VK_PROCESSKEY, false, flags, 1);
    events.extend([
        Event::PointerGone,
        Event::Ime(egui::ImeEvent::Enabled),
        key(physical, false),
        Event::Ime(egui::ImeEvent::Disabled),
    ]);
    output.extend(h.frame(0.01, &events));
    assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
    wire(output)
}

#[test]
fn ime_process_does_not_activate_keyboard_pointer_and_keeps_the_actual_commit() {
    let mut h = Harness::default();
    h.state().config.keyboard_pointer = true;
    let capture = &mut h.state().keys.capture;
    capture.simulate_flags(VK_PROCESSKEY, true, 0x14b << 16, 0);
    capture.simulate_flags(VK_PROCESSKEY, false, 0x14b << 16, 1);
    assert!(
        h.frame(0., &[key(Key::ArrowLeft, true), key(Key::ArrowLeft, false)])
            .is_empty()
    );
    let events = [
        Event::Ime(egui::ImeEvent::Enabled),
        Event::Ime(egui::ImeEvent::Preedit("ni".into())),
        Event::Ime(egui::ImeEvent::Commit("你".into())),
        Event::Ime(egui::ImeEvent::Disabled),
        Event::Text("你".into()),
    ];
    let mut texts = vec![];
    h.input.process_events(
        (&events, (Modifiers::NONE, Some(h.hover))),
        clipboard_keys::Frame::default(),
        &h.screen,
        &h.options,
        &mut |event| {
            let Output::Text(s) = event else {
                panic!("IME leaked {event:?}")
            };
            texts.push(s.to_owned());
            true
        },
        &mut |_| panic!("unexpected clipboard action"),
    );
    assert_eq!(texts, ["你"]);

    // No physical slot is known for this process message. It must not
    // swallow the next real keyboard-pointer command in that frame.
    h.state()
        .keys
        .capture
        .simulate_flags(VK_PROCESSKEY, true, 0, 2);
    h.state()
        .keys
        .capture
        .simulate_flags(VK_LEFT, true, 0x14b << 16, 3);
    assert_eq!(
        h.frame(0.03, &[key(Key::ArrowLeft, true)]),
        [Output::Pointer(188, 150, 0)]
    );
}

#[test]
fn process_is_not_a_remote_shortcut_or_unlock_but_still_releases_a_real_down() {
    let mut h = Harness::default();
    h.options.sync_clipboard = true;
    h.state().locked = true;
    for (scan, code, event) in [
        (0x01, Key::Escape, key(Key::Escape, true)),
        (0x2e, Key::C, Event::Copy),
        (0x2d, Key::X, Event::Cut),
        (0x2f, Key::V, Event::Paste("synthetic".into())),
    ] {
        let capture = &mut h.state().keys.capture;
        capture.simulate_flags(VK_PROCESSKEY, true, scan << 16, 0);
        capture.simulate_flags(VK_PROCESSKEY, false, scan << 16, 1);
        assert!(h.frame(0., &[event, key(code, false)]).is_empty());
        assert!(h.input.pointer_locked() && !h.input.paste_pending_release);
    }
    h.state()
        .keys
        .capture
        .simulate_flags(VK_A, true, 0x1e << 16, 2);
    assert_eq!(h.frame(0.01, &[key(Key::A, true)]), [Output::Key(97, true)]);
    h.state()
        .keys
        .capture
        .simulate_flags(VK_PROCESSKEY, false, 0x1e << 16, 3);
    assert_eq!(
        h.frame(0.02, &[key(Key::A, false)]),
        [Output::Key(97, false)]
    );
    assert!(h.input.pressed.is_empty());
    assert!(h.frame(0.03, &[key(Key::Escape, true)]).is_empty());
    assert!(!h.input.pointer_locked());
}

pub(super) fn conversion(r: &Value) -> Value {
    let mut h = Harness::default();
    let vk = r[1].as_u64().unwrap() as u16;
    let initial = r[2].as_u64().unwrap() as u16;
    let current = r[3].as_u64().unwrap() as u16;
    let repeat = r[4].as_bool().unwrap();
    let split = r[5].as_bool().unwrap();
    let mut output = vec![];
    h.state().keys.capture.simulate_layout(vk, true, 0, initial);
    if split {
        output.extend(h.frame(0., &[]));
    }
    if repeat {
        h.state()
            .keys
            .capture
            .simulate_layout(vk, true, 1 << 30, initial);
    }
    h.state()
        .keys
        .capture
        .simulate_layout(vk, false, 0, current);
    output.extend(h.frame(0.01, &[]));
    assert!(h.state().keys.is_empty());
    wire(output)
}

#[test]
fn aliases_follow_the_active_layout_only_and_japanese_pulses_need_no_keyup() {
    let mut h = Harness::default();
    for (vk, symbol) in [(VK_KANA, 0xff24), (VK_OEM_FINISH, 0xff26)] {
        h.state().keys.capture.simulate_layout(vk, true, 0, 0x0411);
        assert_eq!(
            h.frame(0., &[]),
            [Output::Key(symbol, true), Output::Key(symbol, false)]
        );
        assert!(h.state().keys.is_empty());
    }
    // An ordinary non-Japanese key sharing a virtual-key alias still
    // reaches the remote. An unknown layout cannot select a language.
    for unknown in [0, 0x0409, 0x0804] {
        for vk in [VK_KANA, VK_KANJI, VK_OEM_FINISH] {
            h.state()
                .keys
                .capture
                .simulate_layout(vk, true, 0x1e << 16, unknown);
            h.state()
                .keys
                .capture
                .simulate_layout(vk, false, 0x1e << 16, unknown);
            assert_eq!(
                h.frame(
                    0.01,
                    &[
                        key(Key::A, true),
                        Event::Text("a".into()),
                        key(Key::A, false)
                    ]
                ),
                [Output::Key(97, true), Output::Key(97, false)]
            );
        }
    }
    // If a named Japanese key has a winit physical fallback, there is
    // still exactly one logical key. The next real key remains intact.
    let c = &mut h.state().keys.capture;
    c.simulate_layout(VK_KANJI, true, 0x29 << 16, 0x0411);
    c.simulate_layout(VK_KANJI, false, 0x29 << 16, 0x0412);
    c.simulate_flags(VK_A, true, 0x1e << 16, 1);
    c.simulate_flags(VK_A, false, 0x1e << 16, 2);
    assert_eq!(
        h.frame(
            0.02,
            &[
                key(Key::Backtick, true),
                key(Key::Backtick, false),
                key(Key::A, true),
                Event::Text("a".into()),
                key(Key::A, false)
            ]
        ),
        [
            Output::Key(0xff21, true),
            Output::Key(0xff21, false),
            Output::Key(97, true),
            Output::Key(97, false)
        ]
    );
}

#[test]
fn language_key_releases_on_blur_and_does_not_cancel_an_ime_commit() {
    let mut h = Harness::default();
    let hangul = 0xff31;
    h.state()
        .keys
        .capture
        .simulate_layout(VK_HANGUL, true, 0, 0x0812);
    assert_eq!(h.frame(0., &[]), [Output::Key(hangul, true)]);
    assert_eq!(
        h.frame(0.01, &[Event::WindowFocused(false)]),
        [Output::Key(hangul, false)]
    );
    h.input.captured = true;
    h.state()
        .keys
        .capture
        .simulate_layout(VK_KANA, false, 0, 0x0411);
    assert!(
        h.frame(0.02, &[Event::Ime(egui::ImeEvent::Enabled)])
            .is_empty()
    );
    for vk in [VK_CONVERT, VK_NONCONVERT, VK_HANJA, VK_HANGUL, VK_JUNJA] {
        let capture = &mut h.state().keys.capture;
        capture.simulate_layout(vk, true, 0, 0x0412);
        capture.simulate_layout(vk, false, 0, 0x0412);
    }
    assert!(
        h.frame(0.03, &[Event::Ime(egui::ImeEvent::Preedit("ㅎ".into()))])
            .is_empty()
    );
    let events = [
        Event::Ime(egui::ImeEvent::Commit("한글".into())),
        Event::Ime(egui::ImeEvent::Disabled),
        Event::Text("한글".into()),
    ];
    let mut committed = Vec::new();
    h.input.process_events(
        (&events, (Modifiers::NONE, Some(h.hover))),
        clipboard_keys::Frame::default(),
        &h.screen,
        &h.options,
        &mut |event| {
            let Output::Text(s) = event else {
                panic!("unexpected key {event:?}")
            };
            committed.push(s.to_owned());
            true
        },
        &mut |_| panic!("unexpected clipboard action"),
    );
    assert_eq!(committed, ["한글"]);
    assert!(h.state().keys.is_empty());
}

pub(super) fn hidden_ime_paste(r: &Value) -> Value {
    let mut h = Harness::default();
    // No modifier remap on either side of this Keyboard -> RFB vector.
    h.options.layout = ModifierLayout::from_code("cmo").unwrap();
    let right = r[1].as_u64().unwrap() == 2;
    let release = if r[2].as_bool().unwrap() {
        VK_V
    } else {
        VK_PROCESSKEY
    };
    let split = r[3].as_u64().unwrap();
    let mut output = vec![];
    let ctrl = h
        .state()
        .keys
        .capture
        .simulate(VK_CONTROL, true, right, false, 0);
    if split == 1 {
        output.extend(h.frame_with_modifiers(0., &[], ctrl));
    }
    h.state()
        .keys
        .capture
        .simulate_flags(VK_PROCESSKEY, true, 0x2f << 16, 1);
    if split == 2 {
        output.extend(h.frame_with_modifiers(0.01, &[], ctrl));
    }
    h.state()
        .keys
        .capture
        .simulate_flags(release, false, 0x2f << 16, 2);
    h.state()
        .keys
        .capture
        .simulate(VK_CONTROL, false, right, false, 3);
    let mut up = key(Key::V, false);
    if let Event::Key { modifiers, .. } = &mut up {
        *modifiers = ctrl;
    }
    output.extend(h.frame(0.02, &[up]));
    assert!(!h.input.paste_pending_release && h.input.pressed.is_empty());
    wire(output)
}

#[test]
fn hidden_ime_paste_does_not_paste_remote_content_or_cancel_the_next_real_chord() {
    let mut h = Harness::default();
    h.options.sync_clipboard = true;
    let ctrl = h
        .state()
        .keys
        .capture
        .simulate(VK_CONTROL, true, false, false, 0);
    h.state()
        .keys
        .capture
        .simulate_flags(VK_PROCESSKEY, true, 0x2f << 16, 1);
    assert_eq!(
        h.frame_with_modifiers(0., &[], ctrl),
        [Output::Key(COMMAND, true)]
    );
    assert_eq!(
        h.frame_with_modifiers(0.01, &[Event::Ime(egui::ImeEvent::Enabled)], ctrl),
        [Output::Key(COMMAND, false)]
    );
    assert_eq!(
        h.frame_with_modifiers(0.02, &[Event::Ime(egui::ImeEvent::Disabled)], ctrl),
        [Output::Key(COMMAND, true)]
    );

    let v = |pressed| Event::Key {
        key: Key::V,
        physical_key: Some(Key::V),
        pressed,
        repeat: false,
        modifiers: ctrl,
    };
    h.state()
        .keys
        .capture
        .simulate_flags(VK_V, false, 0x2f << 16, 2);
    assert!(h.frame_with_modifiers(0.03, &[v(false)], ctrl).is_empty());
    assert!(!h.input.paste_pending_release);

    // Make the next deliberate chord use the remote pasteboard only.
    h.options.sync_clipboard = false;
    h.state()
        .keys
        .capture
        .simulate_flags(VK_V, true, 0x2f << 16, 3);
    h.state()
        .keys
        .capture
        .simulate_flags(VK_V, false, 0x2f << 16, 4);
    assert_eq!(
        h.frame_with_modifiers(0.04, &[v(true), v(false)], ctrl),
        [Output::Key(118, true), Output::Key(118, false)]
    );
    h.state()
        .keys
        .capture
        .simulate(VK_CONTROL, false, false, false, 5);
    assert_eq!(h.frame(0.05, &[]), [Output::Key(COMMAND, false)]);
}
