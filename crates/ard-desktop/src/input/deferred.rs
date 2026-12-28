// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Keep later keyboard input behind an asynchronous image paste, as in
//! studio-text.js. Pointer motion stays live. A paused transfer cannot hold
//! even one modifier indefinitely, move a key to another viewer, or insert
//! delayed text into a window that no longer owns input.
use super::{ClipboardAction, Key, MacModifiers, Output, RemoteInput};
use crate::clipboard::{Clipboard, PasteState};
use crate::studio::exchange::{PASTE_TIMEOUT as TIMEOUT, PasteGuard};
use ard_core::SessionControl;
use eframe::egui;
use std::time::Instant;
use zeroize::Zeroizing;

const MAX_ACTIONS: usize = 128;
const MAX_TEXT: usize = 64 * 1024;
const V: u32 = b'v' as u32;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) struct Origin {
    pub modifiers: MacModifiers,
    pub held: Option<(Key, u32)>,
}

enum Action {
    Paste { held: bool },
    Key(u32, bool),
    Text(Zeroizing<String>),
    Copied(Instant),
}

pub(super) struct Pending {
    sequence: u32,
    origin: Origin,
    until: Instant,
    actions: Vec<Action>,
    text_bytes: usize,
    guard: Option<PasteGuard>,
}

impl Pending {
    fn new(sequence: u32, origin: Origin, now: Instant) -> Self {
        Self {
            sequence,
            origin,
            until: now + TIMEOUT,
            actions: vec![Action::Paste {
                held: origin.held.is_some(),
            }],
            text_bytes: 0,
            guard: None,
        }
    }
    fn current(&self) -> bool {
        self.guard.as_ref().is_some_and(PasteGuard::current)
    }
    fn room(&self, now: Instant) -> bool {
        self.actions.len() < MAX_ACTIONS && now < self.until
    }
    fn push(&mut self, output: &Output<'_>, now: Instant) -> bool {
        if !self.room(now) {
            return false;
        }
        let action = match *output {
            Output::Key(symbol, down) => Action::Key(symbol, down),
            Output::Text(text) if text.len() <= MAX_TEXT - self.text_bytes => {
                self.text_bytes += text.len();
                Action::Text(Zeroizing::new(text.to_owned()))
            }
            _ => return false,
        };
        self.actions.push(action);
        true
    }

    fn replay(
        self,
        paste: bool,
        mut output: impl FnMut(Output<'_>) -> bool,
        mut on_copy: impl FnMut(u32, Instant),
    ) {
        let mut ok = true;
        for action in self.actions {
            match action {
                Action::Paste { held } if paste && ok => {
                    ok = output(Output::Key(V, true));
                    // A successful earlier physical keydown owns its release.
                    if !held {
                        ok &= output(Output::Key(V, false));
                    }
                }
                Action::Key(symbol, down) if ok || !down => {
                    ok &= output(Output::Key(symbol, down));
                }
                Action::Text(text) if ok => ok = output(Output::Text(&text)),
                Action::Copied(started) if ok => on_copy(self.sequence, started),
                _ => {}
            }
        }
    }
}

impl RemoteInput {
    /// During the wait the event interpreter tracks future keys, but only
    /// the origin chord has actually reached the Mac. Release exactly that
    /// chord on blur, session teardown or a transition into view-only mode.
    pub(super) fn forget_deferred(&mut self) {
        if let Some(wait) = self.deferred.take() {
            self.pressed.clear();
            self.pressed.extend(wait.origin.held);
            self.mods = wait.origin.modifiers;
            if let Some(studio) = self.studio.as_mut() {
                studio.keys.forget_unsent();
            }
        }
    }
}

/// The two callbacks in process_events borrow this one dispatcher in turn.
/// It is used outside egui's context lock and only on clipboard frames.
pub(super) struct Route<'a> {
    pub ctx: &'a egui::Context,
    pub control: &'a SessionControl,
    pub clipboard: &'a mut Clipboard,
    pub pending: Option<Pending>,
    pub lost: bool,
}

impl Route<'_> {
    pub fn poll(&mut self, cancel: bool) {
        let Some(wait) = &self.pending else { return };
        if !wait.current() {
            // A same-sequence retry may already own the next completion.
            self.flush(false, false);
            return;
        }
        let now = Instant::now();
        let state = self
            .clipboard
            .image_paste_state(self.control, wait.sequence);
        match state {
            PasteState::Inactive => {
                self.lost = true;
                self.clipboard.cancel_image_paste();
            }
            _ if cancel || now >= wait.until => self.flush(false, true),
            PasteState::Ready => self.flush(true, false),
            PasteState::Failed => self.flush(false, false),
            PasteState::Waiting => self.ctx.request_repaint_after(wait.until - now),
        }
    }

    fn flush(&mut self, paste: bool, announce: bool) {
        if !self.clipboard.accepts_local_keys(self.control) {
            self.lost = true;
            self.clipboard.cancel_image_paste();
            return;
        }
        if let Some(mut wait) = self.pending.take() {
            let current = wait.current();
            let paste =
                paste && current && self.clipboard.image_authorized(self.control, wait.sequence);
            if !paste {
                // Revoke only this request. An async failure may have
                // already been followed by another paste of the same image.
                drop(wait.guard.take());
                if announce && current {
                    self.clipboard.image_paste_timeout();
                }
            }
            let ctx = self.ctx;
            let control = self.control;
            wait.replay(
                paste,
                |event| event.send(control),
                |sequence, started| {
                    self.clipboard
                        .copied_if_current(ctx, control, sequence, started);
                },
            );
        }
    }

    pub fn output(&mut self, output: Output<'_>) -> bool {
        if self.lost {
            return false;
        }
        if let Some(wait) = &mut self.pending {
            if matches!(output, Output::Pointer(_, _, 0)) {
                return output.send(self.control);
            }
            if wait.push(&output, Instant::now()) {
                return true;
            }
            // Respect pointer/gesture edges, including all preceding key
            // releases. Overflow also abandons only the unresolved paste.
            self.flush(false, true);
        }
        !self.lost && output.send(self.control)
    }

    pub fn sync(&mut self, action: ClipboardAction) -> bool {
        if self.lost {
            return false;
        }
        if let Some(wait) = &mut self.pending {
            if wait.current()
                && wait.room(Instant::now())
                && self.clipboard.image_pending(self.control) == Some(wait.sequence)
            {
                match action {
                    ClipboardAction::BeforePaste(origin) => {
                        wait.actions.push(Action::Paste {
                            held: origin.held.is_some(),
                        });
                        return false;
                    }
                    ClipboardAction::AfterCopy => {
                        wait.actions.push(Action::Copied(Instant::now()));
                        return true;
                    }
                }
            }
            self.flush(false, true);
            if self.lost {
                return false;
            }
        }
        match action {
            ClipboardAction::BeforePaste(origin) => {
                if self.clipboard.paste(self.control) {
                    return true;
                }
                if let Some(sequence) = self.clipboard.image_pending(self.control) {
                    let mut pending = Pending::new(sequence, origin, Instant::now());
                    pending.guard = self.clipboard.image_guard(sequence);
                    self.pending = Some(pending);
                    self.ctx.request_repaint_after(TIMEOUT);
                } else {
                    self.clipboard.cancel_image_paste();
                }
                false
            }
            ClipboardAction::AfterCopy => {
                self.clipboard.copied_on_mac(self.ctx, self.control);
                true
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn queued_image_fixture(
    control: &SessionControl,
    image: ard_core::PreparedClipboardImage,
) {
    use super::COMMAND;
    let now = Instant::now();
    let mut wait = Pending::new(
        12,
        Origin {
            modifiers: MacModifiers {
                command: true,
                ..Default::default()
            },
            held: None,
        },
        now,
    );
    control.key(COMMAND, true).unwrap();
    for event in [
        Output::Key(COMMAND, false),
        Output::Key(98, true),
        Output::Key(98, false),
    ] {
        assert!(wait.push(&event, now));
    }
    control.clipboard_image_prepared(image).unwrap();
    wait.replay(
        true,
        |event| {
            assert!(event.send(control));
            true
        },
        |_, _| unreachable!(),
    );
}

/// Stage a synthetic image without reading the clipboard. The future
/// interpretation (Command released, X held) must be discarded on teardown.
#[cfg(test)]
pub(super) fn pending_fixture(input: &mut RemoteInput, clipboard: &mut Clipboard) {
    let now = Instant::now();
    let mut wait = Pending::new(
        12,
        Origin {
            modifiers: MacModifiers {
                command: true,
                ..Default::default()
            },
            held: None,
        },
        now,
    );
    wait.guard = Some(clipboard.image_guard(12).unwrap());
    for output in [
        Output::Key(super::COMMAND, false),
        Output::Text("不应发出"),
        Output::Key(b'x' as u32, true),
    ] {
        assert!(wait.push(&output, now));
    }
    input.pressed.insert(Key::X, b'x' as u32);
    input.deferred = Some(wait);
}

#[cfg(test)]
pub(super) fn vector(success: bool, right: bool, hold: bool, letter: u32) -> Vec<(u32, bool)> {
    let now = Instant::now();
    let mut result = Vec::new();
    let mut input = RemoteInput {
        captured: true,
        ..Default::default()
    };
    let command = MacModifiers {
        command: !right,
        right: if right { 4 } else { 0 },
        ..Default::default()
    };
    let mut record = |event: Output<'_>| {
        let Output::Key(k, down) = event else {
            panic!("expected a key")
        };
        result.push((k, down));
        true
    };
    input.modifiers(&mut record, command);
    let mut pending = None;
    input.press(
        &mut record,
        &mut |action| {
            let ClipboardAction::BeforePaste(origin) = action else {
                panic!("not a paste")
            };
            pending = Some(Pending::new(32, origin, now));
            false
        },
        true,
        None,
        V,
    );
    let mut pending = pending.unwrap();
    let mut wait = |event: Output<'_>| pending.push(&event, now);
    if !hold {
        input.modifiers(&mut wait, MacModifiers::default());
    }
    input.press(
        &mut wait,
        &mut |_| panic!("not a clipboard key"),
        false,
        None,
        letter,
    );
    if hold {
        input.modifiers(&mut wait, MacModifiers::default());
    }
    assert_eq!(result, [(super::COMMAND + u32::from(right), true)]);
    pending.replay(
        success,
        |event| {
            let Output::Key(k, down) = event else {
                panic!("unexpected text")
            };
            result.push((k, down));
            true
        },
        |_, _| panic!("unexpected copy"),
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::COMMAND;

    fn origin() -> Origin {
        Origin {
            modifiers: MacModifiers {
                command: true,
                ..Default::default()
            },
            held: None,
        }
    }

    #[test]
    fn pending_paste_preserves_command_release_and_following_input_order() {
        for right in [false, true] {
            for hold in [false, true] {
                for ok in [false, true] {
                    let cmd = COMMAND + u32::from(right);
                    let mut expected = vec![(cmd, true)];
                    if ok {
                        expected.extend([(V, true), (V, false)]);
                    }
                    if !hold {
                        expected.push((cmd, false));
                    }
                    expected.extend([(98, true), (98, false)]);
                    if hold {
                        expected.push((cmd, false));
                    }
                    assert_eq!(vector(ok, right, hold, 98), expected);
                }
            }
        }
    }

    #[test]
    fn release_discards_queued_text_and_releases_only_the_actual_origin() {
        let now = Instant::now();
        for held in [None, Some((Key::V, V))] {
            let mut original = origin();
            original.held = held;
            let mut wait = Pending::new(32, original, now);
            assert!(wait.push(&Output::Key(COMMAND, false), now));
            assert!(wait.push(&Output::Text("synthetic"), now));
            assert!(wait.push(&Output::Key(120, true), now));
            let mut input = RemoteInput {
                captured: true,
                deferred: Some(wait),
                ..Default::default()
            };
            input.pressed.insert(Key::X, 120);
            let mut sent = Vec::new();
            for _ in 0..2 {
                input.release_with(&mut |event| {
                    let Output::Key(k, false) = event else {
                        panic!("unsent input escaped")
                    };
                    sent.push(k);
                    true
                });
            }
            let expected = if held.is_some() {
                vec![V, COMMAND]
            } else {
                vec![COMMAND]
            };
            assert_eq!(sent, expected);
            assert!(input.deferred.is_none() && input.pressed.is_empty() && !input.captured);
        }
    }

    #[test]
    fn queued_actions_are_bounded_and_cancellation_keeps_later_text_and_keyups() {
        let now = Instant::now();
        let mut pending = Pending::new(32, origin(), now);
        assert!(!pending.room(now + TIMEOUT));
        assert!(!pending.push(&Output::Pointer(5, 5, 1), now));
        assert!(!pending.push(&Output::Magnify(5, 5, 1, 1.0), now));
        assert!(!pending.push(&Output::Pixels(5, 5, 0.1, 0.1), now));
        assert!(pending.push(&Output::Key(COMMAND, false), now));
        let text = "测".repeat(MAX_TEXT / 3);
        assert!(pending.push(&Output::Text(&text), now));
        assert!(!pending.push(&Output::Text("abc"), now));
        pending.actions.push(Action::Copied(now));
        let mut sent = Vec::new();
        let mut copied = None;
        pending.replay(
            false,
            |event| {
                match event {
                    Output::Key(COMMAND, false) => sent.push("release"),
                    Output::Text(s) if s == text => sent.push("text"),
                    _ => panic!("failed paste must not insert V"),
                }
                true
            },
            |seq, started| copied = Some((seq, started)),
        );
        assert_eq!(sent, ["release", "text"]);
        assert_eq!(copied, Some((32, now)));
        let mut pending = Pending::new(33, origin(), now);
        for _ in 1..MAX_ACTIONS {
            assert!(pending.push(&Output::Key(32, true), now));
        }
        assert!(!pending.push(&Output::Key(32, true), now));
    }

    #[test]
    fn failed_repeated_paste_still_releases_the_held_key_and_failed_enqueue_stops_text() {
        let now = Instant::now();
        let mut repeated = origin();
        repeated.held = Some((Key::V, V));
        for success in [false, true] {
            let mut pending = Pending::new(32, repeated, now);
            pending.push(&Output::Key(V, false), now);
            pending.push(&Output::Key(COMMAND, false), now);
            pending.push(&Output::Text("late"), now);
            let mut sent = Vec::new();
            pending.replay(
                success,
                |event| {
                    let Output::Key(key, down) = event else {
                        panic!("unexpected late text")
                    };
                    sent.push((key, down));
                    key != V || down
                },
                |_, _| unreachable!(),
            );
            let mut expected = Vec::new();
            if success {
                expected.push((V, true));
            }
            expected.extend([(V, false), (COMMAND, false)]);
            assert_eq!(sent, expected);
        }
    }
}
