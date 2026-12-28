// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! A synthetic Win32 shortcut and the egui events for that same action.
//! These tests never use an HWND or read the system clipboard.
use super::*;
use serde_json::{Value, json};

pub(super) fn compare(kind: &str, r: &Value, line: &str) {
    match kind {
        "hiddenPaste" | "foldedShortcut" => {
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
                "copy" => (17, 67, Key::C, Key::C, 0),
                "cut" => (17, 88, Key::X, Key::X, 0),
                "copyInsert" => (17, 45, Key::Insert, Key::Insert, 0x152 << 16),
                "copyKeypad" => (17, 45, Key::Insert, Key::Num0, 0x52 << 16),
                "delete" => (16, 46, Key::Delete, Key::Delete, 0x153 << 16),
                "deleteKeypad" => (16, 46, Key::Delete, Key::Delete, 0x53 << 16),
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
            let mut reads = Vec::new();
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
                        reads.push(match action {
                            ClipboardAction::BeforePaste(_) => "read",
                            ClipboardAction::AfterCopy => "copy",
                            ClipboardAction::ReleasePaste => {
                                panic!("all reads accepted immediately")
                            }
                        });
                        true
                    },
                );
            };
            let capture = &mut h.state().keys.capture;
            capture.simulate_flags(modifier, true, mod_flags, 0);
            let mods = capture.simulate_flags(vk, true, flags, 1);
            let mut shortcuts = clipboard_keys::Frame::default();
            shortcuts.push(key, mods);
            let mut events = Vec::new();
            if kind == "foldedShortcut" {
                events.push(match form {
                    "copy" | "copyInsert" | "copyKeypad" => Event::Copy,
                    "cut" | "delete" | "deleteKeypad" => Event::Cut,
                    _ => Event::Paste(String::new()),
                });
            }
            if split {
                frame(&mut h, shortcuts, mods, &events);
                events.clear();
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
            if !split {
                events.push(release);
            }
            frame(&mut h, shortcuts, Modifiers::NONE, &events);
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
                        ClipboardAction::ReleasePaste => panic!("all reads accepted immediately"),
                    });
                    true
                },
            );
            assert_eq!(json!(requests), r[5], "{line}");
            assert_eq!(json!(forwarded), r[6], "{line}");
            assert!(h.input.pressed.is_empty() && h.state().keys.is_empty());
        }
        _ => unreachable!(),
    }
}

fn edges(
    h: &mut Harness,
    down: Option<Key>,
    mods: Modifiers,
    events: &[Event],
    sync: &mut impl FnMut(ClipboardAction) -> bool,
) -> Vec<(u32, bool)> {
    let mut observed = clipboard_keys::Frame::default();
    if let Some(key) = down {
        observed.push(key, mods);
    }
    let mut wire = Vec::new();
    h.input.process_events(
        (events, (mods, None)),
        observed,
        &h.screen,
        &h.options,
        &mut |output| {
            let Output::Key(sym, down) = output else {
                panic!("{output:?}")
            };
            wire.push((sym, down));
            true
        },
        sync,
    );
    wire
}

#[test]
fn denied_pastes_are_not_recreated_as_remote_only_v_on_release() {
    for folded in [false, true] {
        for ctrl_first in [false, true] {
            let mut h = Harness::default();
            h.options.sync_clipboard = true;
            let capture = &mut h.state().keys.capture;
            capture.simulate(17, true, false, false, 0);
            let mods = capture.simulate(86, true, false, false, 1);
            let events = if folded {
                vec![Event::Paste(String::new())]
            } else {
                vec![]
            };
            let mut requests = 0;
            let mut sync = |action| {
                if action == ClipboardAction::ReleasePaste {
                    return false;
                }
                assert!(matches!(action, ClipboardAction::BeforePaste(_)));
                requests += 1;
                false
            };
            let mut sent = edges(&mut h, Some(Key::V), mods, &events, &mut sync);
            for vk in if ctrl_first { [17, 86] } else { [86, 17] } {
                let mods = h.state().keys.capture.simulate(vk, false, false, false, 2);
                let events = if vk == 86 {
                    vec![Event::Key {
                        key: Key::V,
                        physical_key: Some(Key::K),
                        pressed: false,
                        repeat: false,
                        modifiers: mods,
                    }]
                } else {
                    vec![]
                };
                sent.extend(edges(&mut h, None, mods, &events, &mut sync));
            }
            assert_eq!(requests, 1);
            assert_eq!(sent, [(COMMAND, true), (COMMAND, false)]);
            assert!(h.input.pressed.is_empty() && !h.input.paste_pending_release);
        }
    }
}

#[test]
fn folded_copy_repeats_expire_once_and_do_not_alias_a_physical_c() {
    let mut h = Harness::default();
    h.options.sync_clipboard = true;
    let capture = &mut h.state().keys.capture;
    capture.simulate(17, true, false, false, 0);
    capture.simulate(67, true, false, false, 1);
    let mut copies = 0;
    let mut sync = |action| {
        assert!(matches!(action, ClipboardAction::AfterCopy));
        copies += 1;
        true
    };
    let mut sent = edges(
        &mut h,
        Some(Key::C),
        Modifiers::CTRL,
        &[Event::Copy],
        &mut sync,
    );
    h.state().keys.capture.simulate(67, true, false, true, 2);
    sent.extend(edges(
        &mut h,
        Some(Key::C),
        Modifiers::CTRL,
        &[Event::Copy],
        &mut sync,
    ));
    h.state().keys.capture.simulate(67, false, false, false, 3);
    h.state().keys.capture.simulate(17, false, false, false, 4);
    sent.extend(edges(
        &mut h,
        None,
        Modifiers::NONE,
        &[Event::Key {
            key: Key::C,
            physical_key: Some(Key::K),
            pressed: false,
            repeat: false,
            modifiers: Modifiers::CTRL,
        }],
        &mut sync,
    ));
    assert_eq!(copies, 1);
    assert_eq!(
        sent,
        [
            (COMMAND, true),
            (99, true),
            (99, true),
            (99, false),
            (COMMAND, false)
        ]
    );
    assert!(h.input.pressed.is_empty());
}

#[test]
fn unmatched_ctrl_v_is_not_recovered_after_blur_or_ime() {
    for cancel in [
        Event::WindowFocused(false),
        Event::Ime(egui::ImeEvent::Enabled),
    ] {
        let mut h = Harness::default();
        h.options.sync_clipboard = true;
        let capture = &mut h.state().keys.capture;
        capture.simulate(17, true, false, false, 0);
        capture.simulate(86, true, false, false, 1);
        let mut sync = |_| panic!("paste was cancelled");
        let sent = edges(&mut h, Some(Key::V), Modifiers::CTRL, &[cancel], &mut sync);
        assert!(sent.is_empty());
        assert!(h.input.pressed.is_empty() && h.state().pending_paste.is_none());
        let sent = edges(
            &mut h,
            None,
            Modifiers::NONE,
            &[Event::Ime(egui::ImeEvent::Disabled), key(Key::V, false)],
            &mut sync,
        );
        assert!(sent.is_empty());
    }
}
