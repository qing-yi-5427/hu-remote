// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Keep later keyboard input behind an asynchronous image paste, as in
//! studio-text.js. Pointer motion stays live. A paused transfer cannot hold
//! even one modifier indefinitely, move a key to another viewer, or insert
//! delayed text into a window that no longer owns input.
use super::{ClipboardAction, Key, MacModifiers, Output, RemoteInput};
use crate::clipboard::{Clipboard, PasteState};
use crate::studio::exchange::{PASTE_TIMEOUT as TIMEOUT, PasteGuard};
use ard_core::{ExchangePermit, SessionControl};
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
    pub physical: bool,
}

enum Action {
    Paste { held: bool, physical: bool },
    ReleasePaste,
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
    // A clipboard sequence can be superseded without losing input authority.
    // Keep this separate from the guard, which only governs Command-V.
    permit: Option<ExchangePermit>,
}

impl Pending {
    fn new(sequence: u32, origin: Origin, now: Instant) -> Self {
        Self {
            sequence,
            origin,
            until: now + TIMEOUT,
            actions: vec![Action::Paste {
                held: origin.held.is_some(),
                physical: origin.physical,
            }],
            text_bytes: 0,
            guard: None,
            permit: None,
        }
    }
    pub(super) fn revoked(&self, control: &SessionControl) -> bool {
        self.permit
            .as_ref()
            .is_none_or(|permit| !permit.valid_for(control))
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

    fn queue_clipboard(&mut self, action: ClipboardAction) -> bool {
        match action {
            ClipboardAction::BeforePaste(origin) => {
                self.actions.push(Action::Paste {
                    held: origin.held.is_some(),
                    physical: origin.physical,
                });
                false
            }
            ClipboardAction::ReleasePaste => {
                self.actions.push(Action::ReleasePaste);
                true
            }
            ClipboardAction::AfterCopy => {
                self.actions.push(Action::Copied(Instant::now()));
                true
            }
        }
    }

    /// True means a physical V is now down on the remote and the local
    /// key has not yet been released.
    fn replay(
        self,
        paste: bool,
        mut output: impl FnMut(Output<'_>) -> bool,
        mut on_copy: impl FnMut(u32, Instant),
    ) -> bool {
        let mut ok = true;
        let mut owes_v = false;
        for action in self.actions {
            match action {
                Action::Paste { held, physical } if paste && ok => {
                    ok = output(Output::Key(V, true));
                    // A successful earlier physical keydown owns its release.
                    if !held && physical {
                        owes_v |= ok;
                    } else if !held {
                        ok &= output(Output::Key(V, false));
                    }
                }
                Action::ReleasePaste if owes_v => {
                    ok &= output(Output::Key(V, false));
                    owes_v = false;
                }
                Action::Key(symbol, down) if ok || !down => {
                    if symbol == V && !down {
                        owes_v = false;
                    }
                    ok &= output(Output::Key(symbol, down));
                }
                Action::Text(text) if ok => ok = output(Output::Text(&text)),
                Action::Copied(started) if ok => on_copy(self.sequence, started),
                _ => {}
            }
        }
        owes_v
    }
}

impl RemoteInput {
    pub(super) fn release_waiting_paste(&mut self, sync: &mut impl FnMut(ClipboardAction) -> bool) {
        if self
            .studio
            .as_mut()
            .and_then(|s| s.waiting_paste_key.take())
            .is_some()
        {
            sync(ClipboardAction::ReleasePaste);
        }
    }

    /// Called only after a successful delayed down that did not yet have a
    /// corresponding up in the queue. Blur and IME can now release it too.
    pub(super) fn promote_paste(&mut self, send: &mut impl FnMut(Output<'_>) -> bool) {
        if let Some(key) = self
            .studio
            .as_mut()
            .and_then(|s| s.waiting_paste_key.take())
        {
            if !self.pressed.values().any(|symbol| *symbol == V) {
                self.pressed.insert(key, V);
            }
        } else {
            send(Output::Key(V, false));
        }
    }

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
    fn active(&mut self) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|wait| wait.revoked(self.control))
        {
            self.lost = true;
        }
        !self.lost
    }

    /// True transfers ownership of a delivered, still-held physical V
    /// back to RemoteInput, before any events from this frame run.
    pub fn poll(&mut self, cancel: bool) -> bool {
        if !self.active() {
            return false;
        }
        let Some(wait) = &self.pending else {
            return false;
        };
        if !wait.current() {
            // A same-sequence retry may already own the next completion.
            return self.flush(false, false);
        }
        let now = Instant::now();
        let state = self
            .clipboard
            .image_paste_state(self.control, wait.sequence);
        match state {
            PasteState::Inactive => {
                self.lost = true;
                self.clipboard.cancel_image_paste();
                false
            }
            _ if cancel || now >= wait.until => self.flush(false, true),
            PasteState::Ready => self.flush(true, false),
            PasteState::Failed => self.flush(false, false),
            PasteState::Waiting => {
                self.ctx.request_repaint_after(wait.until - now);
                false
            }
        }
    }

    fn flush(&mut self, paste: bool, announce: bool) -> bool {
        if !self.active() || !self.clipboard.accepts_local_keys(self.control) {
            self.lost = true;
            self.clipboard.cancel_image_paste();
            return false;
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
            let Some(permit) = wait.permit.take() else {
                self.lost = true;
                return false;
            };
            let owes_key = wait.replay(
                paste,
                |event| permit.valid_for(control) && event.send(control),
                |sequence, started| {
                    if permit.valid_for(control) {
                        self.clipboard
                            .copied_if_current(ctx, control, sequence, started);
                    }
                },
            );
            self.lost = !permit.valid_for(control);
            !self.lost && owes_key
        } else {
            false
        }
    }

    pub fn output(&mut self, output: Output<'_>) -> bool {
        if !self.active() {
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
        if !self.active() {
            return false;
        }
        if let Some(wait) = &mut self.pending {
            if wait.current()
                && wait.room(Instant::now())
                && (action == ClipboardAction::ReleasePaste
                    || self.clipboard.image_pending(self.control) == Some(wait.sequence))
            {
                return wait.queue_clipboard(action);
            }
            self.flush(false, true);
            if self.lost {
                return false;
            }
        }
        match action {
            ClipboardAction::ReleasePaste => false,
            ClipboardAction::BeforePaste(origin) => {
                if self.clipboard.paste(self.control) {
                    return true;
                }
                if let Some(sequence) = self.clipboard.image_pending(self.control)
                    && let Some(permit) = self.clipboard.image_grant(self.control)
                {
                    let mut pending = Pending::new(sequence, origin, Instant::now());
                    pending.permit = Some(permit);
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
            physical: false,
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
    assert!(!wait.replay(
        true,
        |event| {
            assert!(event.send(control));
            true
        },
        |_, _| unreachable!(),
    ));
    // Reuse the same prepared image. Only the image availability signal
    // is synthetic here; exercise the real shortcut and queue interpreters.
    for late in [false, true] {
        queued_physical_fixture(control, late);
    }
}

#[cfg(test)]
fn queued_physical_fixture(control: &SessionControl, late: bool) {
    use super::{Event, Modifiers, clipboard_keys, studio_tests::Harness};
    use std::cell::RefCell;
    let mut h = Harness::default();
    h.options.sync_clipboard = true;
    let capture = &mut h.input.studio.as_mut().unwrap().keys.capture;
    capture.simulate(17, true, false, false, 0);
    capture.simulate(86, true, false, false, 1);
    capture.simulate(17, false, false, false, 2);
    let key = |key, pressed| Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    let mut first = vec![];
    if !late {
        capture.simulate(86, false, false, false, 3);
        first.push(key(Key::V, false));
    }
    capture.simulate(66, true, false, false, 4);
    capture.simulate(66, false, false, false, 5);
    first.extend([key(Key::B, true), key(Key::B, false)]);
    let mut shortcuts = clipboard_keys::Frame::default();
    shortcuts.push(Key::V, Modifiers::CTRL);
    let pending = RefCell::new(None::<Pending>);
    let mut send = |event: Output<'_>| {
        assert!(event.send(control));
        true
    };
    h.input.process_events(
        (&first, (Modifiers::NONE, None)),
        shortcuts,
        &h.screen,
        &h.options,
        &mut |event| {
            if let Some(wait) = pending.borrow_mut().as_mut() {
                assert!(wait.push(&event, Instant::now()));
                true
            } else {
                send(event)
            }
        },
        &mut |action| {
            let mut slot = pending.borrow_mut();
            if let Some(wait) = slot.as_mut() {
                return wait.queue_clipboard(action);
            }
            let ClipboardAction::BeforePaste(origin) = action else {
                panic!("expected image paste")
            };
            assert!(origin.physical);
            *slot = Some(Pending::new(12, origin, Instant::now()));
            false
        },
    );
    let owed = pending
        .into_inner()
        .unwrap()
        .replay(true, &mut send, |_, _| unreachable!());
    assert_eq!(owed, late);
    if late {
        h.input.promote_paste(&mut send);
        h.input
            .studio
            .as_mut()
            .unwrap()
            .keys
            .capture
            .simulate(86, false, false, false, 6);
        h.input.process_events(
            (&[key(Key::V, false)], (Modifiers::NONE, None)),
            Default::default(),
            &h.screen,
            &h.options,
            &mut send,
            &mut |_| panic!("duplicate paste"),
        );
    }
    assert!(h.input.pressed.is_empty() && h.input.mods == MacModifiers::default());
}

/// Stage a synthetic image without reading the clipboard. The future
/// interpretation (Command released, X held) must be discarded on teardown.
#[cfg(test)]
pub(super) fn pending_fixture(
    input: &mut RemoteInput,
    clipboard: &mut Clipboard,
    c: &SessionControl,
) {
    let now = Instant::now();
    let mut wait = Pending::new(
        12,
        Origin {
            modifiers: MacModifiers {
                command: true,
                ..Default::default()
            },
            held: None,
            physical: true,
        },
        now,
    );
    input.studio.as_mut().unwrap().waiting_paste_key = Some(Key::Paste);
    wait.guard = Some(clipboard.image_guard(12).unwrap());
    wait.permit = Some(c.exchange_permit().unwrap());
    assert!(wait.queue_clipboard(ClipboardAction::AfterCopy));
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
    key_vector(success, right, hold, letter, None)
}

#[cfg(test)]
pub(super) fn physical_vector(
    success: bool,
    right: bool,
    after_image: bool,
    letter: u32,
) -> Vec<(u32, bool)> {
    key_vector(success, right, false, letter, Some(after_image))
}

#[cfg(test)]
fn key_vector(
    success: bool,
    right: bool,
    hold: bool,
    letter: u32,
    physical: Option<bool>,
) -> Vec<(u32, bool)> {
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
    input.set_studio(super::StudioControls::default());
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
        physical.map(|_| Key::Paste),
        V,
    );
    let mut pending = pending.unwrap();
    if !hold {
        input.modifiers(
            &mut |event| pending.push(&event, now),
            MacModifiers::default(),
        );
    }
    if physical == Some(false) {
        input.release_waiting_paste(&mut |action| pending.queue_clipboard(action));
    }
    let mut wait = |event: Output<'_>| pending.push(&event, now);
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
    let mut record = |event: Output<'_>| {
        let Output::Key(k, down) = event else {
            panic!("unexpected text")
        };
        result.push((k, down));
        true
    };
    let owed = pending.replay(success, &mut record, |_, _| panic!("unexpected copy"));
    assert_eq!(owed, success && physical == Some(true));
    if owed {
        input.promote_paste(&mut record);
    }
    if physical == Some(true) {
        input.release_waiting_paste(&mut |_| false);
        if let Some(symbol) = input.pressed.remove(&Key::Paste) {
            record(Output::Key(symbol, false));
        }
    }
    assert!(input.pressed.is_empty() && input.studio.as_ref().unwrap().waiting_paste_key.is_none());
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
            physical: false,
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
    fn delayed_physical_repeat_owns_only_a_successfully_enqueued_down() {
        let now = Instant::now();
        for release in [false, true] {
            for ready in [false, true] {
                for accepted in [false, true] {
                    let mut source = origin();
                    source.physical = true;
                    let mut wait = Pending::new(33, source, now);
                    assert!(!wait.queue_clipboard(ClipboardAction::BeforePaste(source)));
                    assert!(wait.push(&Output::Key(COMMAND, false), now));
                    if release {
                        assert!(wait.queue_clipboard(ClipboardAction::ReleasePaste));
                    }
                    let mut sent = Vec::new();
                    let owed = wait.replay(
                        ready,
                        |event| {
                            let Output::Key(sym, down) = event else {
                                panic!("expected key")
                            };
                            sent.push((sym, down));
                            !down || accepted
                        },
                        |_, _| unreachable!(),
                    );
                    let mut expected = Vec::new();
                    if ready {
                        expected.push((V, true));
                        if accepted {
                            expected.push((V, true));
                        }
                    }
                    expected.push((COMMAND, false));
                    if ready && accepted && release {
                        expected.push((V, false));
                    }
                    assert_eq!(sent, expected);
                    assert_eq!(owed, ready && accepted && !release);
                }
            }
        }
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
