use std::collections::BTreeMap;

use crate::clipboard::Clipboard;
use crate::profiles::ModifierLayout;
use ard_core::SessionControl;
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};

#[path = "clipboard_keys.rs"]
mod clipboard_keys;
mod controls;
mod deferred;
#[cfg(test)]
pub(crate) use deferred::queued_image_fixture;
mod keys;
#[cfg(test)]
mod loopback;
mod releases;
mod studio;
#[cfg(test)]
mod studio_tests;
#[cfg(test)]
pub(crate) use studio_tests::interrupted_image_fixture;
mod touch;
pub use controls::StudioControls;

pub const SHIFT: u32 = 0xffe1;
pub const CONTROL: u32 = 0xffe3;
pub const OPTION: u32 = 0xffe9;
pub const COMMAND: u32 = 0xffeb;

// Keep the actual remote state so a release never depends on a later layout.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct MacModifiers {
    shift: bool,
    control: bool,
    command: bool,
    option: bool,
    right: u8,
    altgr: bool,
}

impl MacModifiers {
    fn mapped(layout: ModifierLayout, local: Modifiers) -> Self {
        let mut held = Self {
            shift: local.shift,
            ..Self::default()
        };
        let physical = [local.ctrl, local.mac_cmd, local.alt];
        for (down, key) in physical.into_iter().zip(layout.as_str().bytes()) {
            match key {
                b'c' => held.control = down,
                b'm' => held.command = down,
                b'o' => held.option = down,
                _ => unreachable!("validated modifier layout"),
            }
        }
        held
    }

    fn command_only(self) -> bool {
        self.command_held()
            && !self.shift
            && !self.control
            && !self.option
            && self.right & !4 == 0
            && !self.altgr
    }
    fn command_held(self) -> bool {
        self.command || self.right & 4 != 0
    }
    fn control_held(self) -> bool {
        self.control || self.right & 2 != 0
    }
}

#[derive(Debug, PartialEq)]
enum Output<'a> {
    Key(u32, bool),
    Pointer(u16, u16, u8),
    Scroll(u16, u16, i16, i16),
    Pixels(u16, u16, f32, f32),
    Magnify(u16, u16, u8, f64),
    Text(&'a str),
}

impl Output<'_> {
    fn send(self, control: &SessionControl) -> bool {
        match self {
            Self::Key(symbol, down) => control.key(symbol, down),
            Self::Pointer(x, y, buttons) => control.pointer(x, y, buttons),
            Self::Scroll(x, y, dx, dy) => control.scroll(x, y, dx, dy),
            Self::Pixels(x, y, dx, dy) => control.scroll_pixels(x, y, dx, dy),
            Self::Magnify(x, y, phase, ratio) => control.magnify(x, y, phase, ratio),
            Self::Text(text) => control.type_text(text),
        }
        .is_ok()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ClipboardAction {
    BeforePaste(deferred::Origin),
    // Queue bookkeeping only. Never requests a clipboard read.
    ReleasePaste,
    AfterCopy,
}

#[derive(Default)]
pub struct RemoteInput {
    pressed: BTreeMap<Key, u32>,
    mods: MacModifiers,
    hwnd: isize,
    buttons: u8,
    position: Option<(u16, u16)>,
    scroll: Vec2,
    // Win32 LineDelta counts wheel detents. Other sources (including the
    // legacy replay adapter) already provide logical scrolling units.
    wheel_lines: Option<Vec2>,
    captured: bool,
    composing: bool,
    shortcuts: clipboard_keys::Capture,
    releases: releases::Observer,
    suspended: releases::Suspended,
    paste_pending_release: bool,
    // egui may omit Paste. Carry only the physical modifier snapshot
    // across frames until V is released, never the clipboard contents.
    pending_paste: Option<Modifiers>,
    deferred: Option<deferred::Pending>,
    studio: Option<Box<studio::Studio>>,
}

impl RemoteInput {
    pub fn new(hwnd: isize) -> Self {
        Self {
            hwnd,
            wheel_lines: Some(windows_wheel_lines()),
            releases: releases::Observer::new(hwnd),
            ..Self::default()
        }
    }

    pub(crate) fn reconcile_buttons(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.suspended.refresh(ctx);
        self.releases.reconcile(ctx, input);
    }

    pub(crate) fn suspend_buttons(&mut self, ctx: &egui::Context) {
        self.suspended.capture(ctx);
    }

    // egui-winit sets mac_cmd only on macOS. Query only the two Win keys,
    // on this window's input queue, while it owns the foreground and capture.
    pub fn win_held(&self) -> bool {
        #[cfg(windows)]
        if self.captured && self.hwnd != 0 {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LWIN, VK_RWIN};
            use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
            // SAFETY: no pointers are dereferenced and both virtual keys are valid.
            return unsafe {
                GetForegroundWindow() as isize == self.hwnd
                    && (GetKeyState(i32::from(VK_LWIN)) < 0 || GetKeyState(i32::from(VK_RWIN)) < 0)
            };
        }
        false
    }

    pub fn release(&mut self, control: &SessionControl) {
        // The control writer releases keys and buttons on authorization
        // loss. Clear local state without replaying those releases against
        // a replacement session that may already be interactive.
        let revoked = self
            .deferred
            .as_ref()
            .is_some_and(|wait| wait.revoked(control));
        self.release_with(&mut |event| !revoked && event.send(control));
        if let Some(s) = self.studio.as_mut() {
            s.unlock_os();
        }
    }

    fn release_with(&mut self, send: &mut impl FnMut(Output<'_>) -> bool) {
        self.forget_deferred();
        for symbol in std::mem::take(&mut self.pressed).into_values() {
            send(Output::Key(symbol, false));
        }
        if self.buttons != 0 {
            self.buttons = 0;
            if let Some((x, y)) = self.position {
                send(Output::Pointer(x, y, 0));
            }
        }
        self.modifiers(send, MacModifiers::default());
        self.captured = false;
        self.composing = false;
        self.shortcuts = clipboard_keys::Capture::default();
        self.paste_pending_release = false;
        self.pending_paste = None;
        self.scroll = Vec2::ZERO;
        if let Some(s) = self.studio.as_mut() {
            s.cancel(send);
        }
    }

    fn modifiers(&mut self, send: &mut impl FnMut(Output<'_>) -> bool, next: MacModifiers) {
        let keys = [
            (self.mods.shift, next.shift, SHIFT),
            (self.mods.control, next.control, CONTROL),
            (self.mods.command, next.command, COMMAND),
            (self.mods.option, next.option, OPTION),
            (self.mods.right & 1 != 0, next.right & 1 != 0, SHIFT + 1),
            (self.mods.right & 2 != 0, next.right & 2 != 0, CONTROL + 1),
            (self.mods.right & 4 != 0, next.right & 4 != 0, COMMAND + 1),
            (self.mods.right & 8 != 0, next.right & 8 != 0, OPTION + 1),
            (self.mods.altgr, next.altgr, 0xfe03),
        ];
        for down in [false, true] {
            for (before, after, symbol) in keys {
                if before != after && after == down {
                    send(Output::Key(symbol, after));
                }
            }
        }
        self.mods = next;
    }

    pub fn chord(&mut self, control: &SessionControl, modifiers: &[u32], symbol: u32) {
        self.release(control);
        let mut edges = Vec::with_capacity(modifiers.len() * 2 + 2);
        edges.extend(modifiers.iter().map(|&m| m as i32));
        edges.extend([symbol as i32, -(symbol as i32)]);
        edges.extend(modifiers.iter().rev().map(|&m| -(m as i32)));
        let _ = control.key_batch(&edges);
    }

    pub fn process(
        &mut self,
        ctx: &egui::Context,
        control: &SessionControl,
        screen: &Screen,
        options: &InputOptions,
        clipboard: &mut Clipboard,
    ) {
        if options.read_only
            || options.blocked
            || self.studio.is_some() && !control.accepts_keyboard_input()
        {
            clipboard.cancel_image_paste();
            self.release(control);
            self.suspend_buttons(ctx);
            return;
        }
        let send = &mut |event: Output<'_>| event.send(control);
        if self.studio.is_some()
            && (!self.captured
                || !options.sync_clipboard
                || !ctx.input(|i| i.focused)
                || !control.accepts_input())
        {
            clipboard.cancel_image_paste();
            if self.deferred.is_some() {
                self.release(control);
                return;
            }
        }
        let shortcuts = self.shortcuts.drain();
        let observed_paste = options.sync_clipboard && {
            let mut probe = shortcuts;
            probe.take(Key::V).is_some()
        };
        let clipboard_frame = ctx.input(|input| {
            if !input.focused {
                self.release_with(send);
                return None;
            }
            // Native clipboard access and copy-triggered repaint must run outside
            // the Context lock. Leave the ordinary input burst borrowed.
            if let Some(s) = self.studio.as_mut() {
                s.now = input.time;
                s.backing = !control.rfb_active();
                s.magnify = control.supports_magnify();
            }
            let state = (input.modifiers, input.pointer.hover_pos());
            let events = &input.raw.events;
            if self.deferred.is_some()
                || observed_paste
                || options.sync_clipboard
                    && events.iter().any(|event| {
                        matches!(
                            event,
                            Event::Copy
                                | Event::Cut
                                | Event::Paste(_)
                                | Event::Key {
                                    key: Key::C | Key::V | Key::X,
                                    pressed: true,
                                    ..
                                }
                        ) || matches!(
                            event,
                            Event::Key {
                                key: Key::V,
                                pressed: false,
                                ..
                            }
                        )
                    })
            {
                // The application clipboard owns both sync directions. The
                // text carried by egui's Paste is never typed or retained.
                let owned: Vec<_> = events
                    .iter()
                    .map(|event| match event {
                        Event::Paste(_) => Event::Paste(String::new()),
                        _ => event.clone(),
                    })
                    .collect();
                return Some((owned, state));
            }
            // Every clipboard edge is handled outside this context lock.
            self.process_events(
                (events, state),
                shortcuts,
                screen,
                options,
                send,
                &mut |_| false,
            );
            None
        });
        if let Some((events, state)) = clipboard_frame {
            let blur = events
                .iter()
                .any(|event| matches!(event, Event::WindowFocused(false)));
            if blur && self.deferred.is_some() {
                clipboard.cancel_image_paste();
                self.release(control);
                return;
            }
            let composing = options.windows_ime
                && events.iter().any(|event| {
                    matches!(
                        event,
                        Event::Ime(egui::ImeEvent::Enabled | egui::ImeEvent::Preedit(_))
                    )
                });
            let mut route = deferred::Route {
                ctx,
                control,
                clipboard,
                pending: self.deferred.take(),
                lost: false,
            };
            if route.poll(composing) {
                self.promote_paste(send);
            }
            if !route.lost {
                let callbacks = std::cell::RefCell::new(route);
                self.process_events(
                    (&events, state),
                    shortcuts,
                    screen,
                    options,
                    &mut |event| callbacks.borrow_mut().output(event),
                    &mut |action| callbacks.borrow_mut().sync(action),
                );
                route = callbacks.into_inner();
            }
            if route.pending.is_some() && !route.lost && self.captured && composing {
                route.poll(true);
            }
            self.deferred = route.pending;
            if route.lost || self.deferred.is_some() && (!self.captured || blur) {
                clipboard.cancel_image_paste();
                self.release(control);
            }
        }
        self.finish_studio(ctx, control);
        self.update_ime(ctx, screen, options.windows_ime);
    }

    fn update_ime(&self, ctx: &egui::Context, screen: &Screen, windows_ime: bool) {
        if !self.captured || !windows_ime {
            return;
        }
        let point = self
            .ui_pointer(screen)
            .or_else(|| ctx.input(|i| i.pointer.hover_pos()))
            .filter(|&p| screen.contains(p))
            .unwrap_or_else(|| screen.clip.center());
        // egui-winit passes rect (not cursor_rect) to the Windows IME.
        // The remote protocol provides no caret. Anchor to the pointer,
        // keeping the candidate area inside the displayed desktop.
        let size = egui::vec2(1., 16.).min(screen.clip.size());
        let caret = Rect::from_min_size(point.min(screen.clip.max - size), size);
        ctx.output_mut(|o| {
            o.ime.get_or_insert(egui::output::IMEOutput {
                rect: caret,
                cursor_rect: caret,
            });
        });
    }

    // A confirmed down owns its release. When egui folded a command and
    // the native input frame has no matching key, use a tap instead.
    fn press(
        &mut self,
        send: &mut impl FnMut(Output<'_>) -> bool,
        sync: &mut impl FnMut(ClipboardAction) -> bool,
        sync_clipboard: bool,
        identity: Option<Key>,
        symbol: u32,
    ) {
        let held = identity.and_then(|key| self.pressed.get(&key).copied().map(|old| (key, old)));
        // Studio syncs a plain Command chord only. A second held letter or
        // native special key is part of the remote shortcut, not a copy.
        let command = sync_clipboard
            && self.mods.command_only()
            && self.studio.as_ref().is_none_or(|s| {
                s.keys.is_empty()
                    && s.waiting_paste_key.is_none_or(|key| identity == Some(key))
                    && self.pressed.len() == usize::from(held.is_some())
            });
        if command && symbol == u32::from(b'v') {
            let immediate = sync(ClipboardAction::BeforePaste(deferred::Origin {
                modifiers: self.mods,
                held,
                physical: identity.is_some(),
            }));
            if held.is_none()
                && let Some(s) = self.studio.as_mut()
            {
                s.waiting_paste_key = if immediate { None } else { identity };
            }
            if !immediate {
                return;
            }
        }
        if let Some(identity) = identity
            && let Some(previous) = self.pressed.insert(identity, symbol)
            && previous != symbol
        {
            send(Output::Key(previous, false));
        }
        let sent = send(Output::Key(symbol, true));
        if identity.is_none() {
            send(Output::Key(symbol, false));
        }
        if sent
            && command
            && (held.is_none() || self.studio.is_none())
            && (symbol == u32::from(b'c') || symbol == u32::from(b'x'))
        {
            sync(ClipboardAction::AfterCopy);
        }
    }

    fn process_events(
        &mut self,
        (events, (current_mods, hover)): (&[Event], (Modifiers, Option<Pos2>)),
        mut shortcuts: clipboard_keys::Frame,
        screen: &Screen,
        options: &InputOptions,
        send: &mut impl FnMut(Output<'_>) -> bool,
        sync: &mut impl FnMut(ClipboardAction) -> bool,
    ) {
        let mapped = self.studio.as_ref().map(|s| screen.studio(s.backing));
        let screen = mapped.as_ref().unwrap_or(screen);
        self.composing &= options.windows_ime;
        let mut win = self.win_held();
        let mut native = self
            .studio
            .as_ref()
            .map(|s| s.keys.capture.drain())
            .unwrap_or_default();
        let mut pointer_motion = None;
        let mut ignore_text = None;
        let mut pointer = None;
        if let Some(s) = self.studio.as_mut() {
            if !self.composing && self.captured {
                native.recover_paste(events, &mut shortcuts);
            }
            s.tick(send);
        }
        if self.composing {
            shortcuts = Default::default();
        }
        if !options.sync_clipboard || self.composing {
            self.pending_paste = None;
        }
        self.touch_tick(screen, options.reverse_scroll, send);
        let mut skip_before = 0;
        // Collapse sequential motion without moving a press, release, or wheel event out of order.
        for (index, event) in events.iter().enumerate() {
            if index < skip_before || self.suspended.consume(event) {
                continue;
            }
            if let Some(s) = self.studio.as_mut()
                && s.locked
            {
                match event {
                    Event::PointerMoved(_) | Event::PointerGone => continue,
                    Event::MouseMoved(delta) if delta.is_finite() => {
                        pointer_motion = Some(s.offset(screen, *delta / screen.pixels_per_point));
                        continue;
                    }
                    _ => {}
                }
            }
            // Real mouse events target their physical position. A click or
            // wheel need not be preceded by motion after keyboard/trackpad
            // movement. Keep the separate synthetic position for next time.
            if matches!(
                event,
                Event::PointerMoved(_) | Event::PointerButton { .. } | Event::MouseWheel { .. }
            ) && let Some(s) = self.studio.as_mut()
                && !s.locked
            {
                s.virtual_active = false;
            }
            if let Event::PointerMoved(pos) = event {
                pointer = Some(*pos);
                if screen.contains(*pos) || self.buttons != 0 {
                    pointer_motion = Some(screen.map(*pos));
                }
                continue;
            }
            if let Some(position) = pointer_motion.take() {
                self.set_pointer(send, position, false);
            }
            let mut key_win = win;
            let mut keypad = false;
            if self.captured && self.studio.is_some() {
                use keys::Location;
                let boundary = match event {
                    // IME startup can follow in a later repaint. Drop only
                    // the fallback event from this native Process message.
                    Event::Key {
                        key,
                        physical_key: Some(physical),
                        pressed,
                        ..
                    } if key == physical
                        && native.next_location() == Some(Location::ProcessEcho) =>
                    {
                        Some((*pressed, Location::ProcessEcho))
                    }
                    Event::Copy | Event::Cut | Event::Paste(_)
                        if native.next_location() == Some(Location::ProcessEcho) =>
                    {
                        Some((true, Location::ProcessEcho))
                    }
                    // A dead key has no logical character. Only winit's
                    // printable physical fallback can be its Key event.
                    Event::Key {
                        key,
                        physical_key: Some(physical),
                        pressed: true,
                        ..
                    } if key == physical
                        && native.next_location() == Some(Location::DeadEcho)
                        && !matches!(events.get(index + 1), Some(Event::Text(_)))
                        && matches!(keysym(*key, false), Some(0x20..=0x7e)) =>
                    {
                        Some((true, Location::DeadEcho))
                    }
                    Event::Key {
                        key: Key::Num5,
                        pressed,
                        ..
                    } => Some((*pressed, Location::ClearEcho)),
                    Event::Key { pressed, .. } => Some((*pressed, Location::Main)),
                    Event::Copy | Event::Cut | Event::Paste(_) => Some((true, Location::Main)),
                    Event::Text(text)
                        if ignore_text != Some(index)
                            && text == "*"
                            && native.next_location() == Some(Location::MultiplyEcho) =>
                    {
                        Some((true, Location::MultiplyEcho))
                    }
                    _ => None,
                };
                if boundary.is_some() {
                    key_win = self
                        .native_keys(&mut native, boundary, options, send, sync)
                        .unwrap_or(win);
                    if matches!(
                        native.location,
                        Location::ClearEcho | Location::MultiplyEcho
                    ) {
                        continue;
                    }
                    if native.location == Location::ProcessEcho {
                        if matches!(event, Event::Key { key: Key::V, .. } | Event::Paste(_)) {
                            // Do not infer a missing Ctrl+V on release.
                            self.paste_pending_release = true;
                        }
                        // A real down preceding IME startup still owns its up.
                        if !matches!(event, Event::Key { pressed: false, .. }) {
                            continue;
                        }
                    }
                    keypad = native.location == Location::Keypad
                        && match event {
                            Event::Key { key, .. } => keys::keypad_key(*key),
                            _ => true,
                        };
                }
            }
            let side = native.side;
            let mapped = |local, win| side.mapped(options.layout, local, win);
            let local_symbol = |key, shift| {
                keysym(key, shift).map(|sym| {
                    if keypad {
                        keys::keypad_symbol(sym).unwrap_or(sym)
                    } else {
                        sym
                    }
                })
            };
            match event {
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    let position = if let Some(s) = self.studio.as_mut()
                        && s.locked
                    {
                        s.pointer(screen)
                    } else {
                        *pos
                    };
                    let pos = &position;
                    pointer = Some(*pos);
                    let bit = match button {
                        PointerButton::Primary => 1,
                        PointerButton::Middle => 2,
                        PointerButton::Secondary => 4,
                        // ARD Studio does not negotiate extended pointer
                        // events. 0x80 would announce a seventh byte that
                        // the fixed-size message does not carry.
                        PointerButton::Extra1 if self.studio.is_some() => 0,
                        PointerButton::Extra1 => 128,
                        PointerButton::Extra2 => 0,
                    };
                    if *pressed && screen.contains(*pos) {
                        if !self.captured {
                            self.capture();
                            shortcuts = clipboard_keys::Frame::default();
                            win = self.win_held();
                        }
                        self.modifiers(send, mapped(*modifiers, win));
                        self.buttons |= bit;
                        self.set_pointer(send, screen.map(*pos), true);
                    } else if !pressed
                        && (self.buttons & bit != 0
                            || bit == 0 && self.studio.is_some() && self.captured)
                    {
                        self.modifiers(send, mapped(*modifiers, win));
                        self.buttons &= !bit;
                        self.set_pointer(send, screen.map(*pos), true);
                    } else if *pressed && !screen.contains(*pos) {
                        self.release_with(send);
                        native = Default::default();
                        shortcuts = Default::default();
                        win = false;
                    }
                }
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } => {
                    if let Some(pos) = self
                        .ui_pointer(screen)
                        .or(pointer)
                        .or(hover)
                        .filter(|&pos| screen.contains(pos))
                    {
                        self.modifiers(send, mapped(*modifiers, win));
                        let (px, py) = screen.map(pos);
                        let (unit, delta) = match (*unit, self.wheel_lines) {
                            (egui::MouseWheelUnit::Line, Some(lines)) => {
                                let steps =
                                    (*delta * lines).clamp(Vec2::splat(-48.), Vec2::splat(48.));
                                if self.studio.is_some() {
                                    // ARD encodes a full line as 45 points.
                                    (egui::MouseWheelUnit::Point, steps * 45.)
                                } else {
                                    (*unit, steps)
                                }
                            }
                            _ => (*unit, *delta),
                        };
                        if self.studio.is_some() {
                            let p = studio::pixels(unit, delta, options.reverse_scroll);
                            if p != Vec2::ZERO {
                                send(Output::Pixels(px, py, p.x, p.y));
                            }
                        } else {
                            let (x, y) =
                                wheel_steps(&mut self.scroll, unit, delta, options.reverse_scroll);
                            if x != 0 || y != 0 {
                                send(Output::Scroll(px, py, x, y));
                            }
                        }
                        if !self.captured {
                            self.modifiers(send, MacModifiers::default());
                        }
                    }
                }
                Event::Touch { phase, pos, .. } if self.studio.is_some() => {
                    skip_before = index + 1 + touch::echoes(&events[index + 1..], *phase, *pos);
                    self.touch_event(event, screen, options.reverse_scroll, send);
                }
                Event::Zoom(ratio) if self.studio.is_some() => {
                    if let Some(pos) = self
                        .ui_pointer(screen)
                        .or(pointer)
                        .or(hover)
                        .filter(|&pos| screen.contains(pos))
                    {
                        let s = self.studio.as_mut().unwrap();
                        if s.magnify && !s.config.trackpad {
                            s.pinch(screen.map(pos), *ratio, false, send);
                        } else if ratio.is_finite() && *ratio > 0.0 {
                            s.zoom = Some(
                                (s.zoom.unwrap_or(screen.scale().x) * *ratio).clamp(0.25, 6.0),
                            );
                        }
                    }
                }
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    modifiers,
                    repeat,
                } if self.captured => {
                    if self.composing
                        || options.windows_ime
                            && *pressed
                            && matches!(
                                events.get(index + 1),
                                Some(Event::Ime(
                                    egui::ImeEvent::Enabled
                                        | egui::ImeEvent::Preedit(_)
                                        | egui::ImeEvent::Commit(_)
                                ))
                            )
                    {
                        if !*pressed
                            && let Some(symbol) = self.pressed.remove(&physical_key.unwrap_or(*key))
                        {
                            send(Output::Key(symbol, false));
                        }
                        continue;
                    }
                    if !keypad
                        && let Some(physical) = *physical_key
                        && let Some(s) = self.studio.as_mut()
                    {
                        if native.location == keys::Location::DeadEcho {
                            if !self.pressed.contains_key(&physical) {
                                s.keys.dead.insert(physical);
                            }
                            continue;
                        }
                        // A missing release must not swallow a new down.
                        if s.keys.dead.remove(&physical) && !*pressed {
                            continue;
                        }
                    }
                    if *pressed && *key == Key::Escape && self.pointer_locked() {
                        self.release_with(send);
                        native = Default::default();
                        shortcuts = Default::default();
                        win = false;
                        continue;
                    }
                    let win = key_win;
                    if self.keyboard_pointer(screen, *key, *pressed, *repeat, send) {
                        continue;
                    }
                    if *pressed
                        && (*key == Key::F11 || (*key == Key::F10 && options.fullscreen))
                        && modifiers.is_none()
                        && !win
                    {
                        continue;
                    }
                    let folded = keys::folded_identity(*key);
                    let identity = if !pressed
                        && folded != *key
                        && self.studio.is_some()
                        && self.pressed.contains_key(&folded)
                    {
                        folded
                    } else {
                        physical_key.unwrap_or(*key)
                    };
                    let pending_paste = if *key == Key::V {
                        self.pending_paste.take()
                    } else {
                        None
                    };
                    // egui emits no Paste at all when Windows has no text.
                    // An observed keyup still confirms this was a real chord,
                    // even if Ctrl/Shift was released first. In Studio the
                    // observed chord may intentionally paste a local image.
                    if !pressed
                        && matches!(key, Key::V | Key::Insert)
                        && !self.paste_pending_release
                        && !self.pressed.contains_key(&identity)
                        && let Some((original, local)) = shortcuts
                            .take(Key::V)
                            .or_else(|| pending_paste.map(|m| (Key::V, m)))
                        && original == *key
                    {
                        self.modifiers(send, mapped(local, false));
                        if let Some(symbol) = local_symbol(original, local.shift) {
                            let paste = options.sync_clipboard && original == Key::V;
                            self.press(send, sync, paste, None, symbol);
                        }
                        self.modifiers(send, mapped(*modifiers, win));
                        continue;
                    }
                    self.modifiers(send, mapped(*modifiers, win));
                    if *pressed {
                        let following_text = events.get(index + 1).and_then(|event| match event {
                            Event::Text(text) => Some(text.as_str()),
                            _ => None,
                        });
                        let single_symbol = following_text.and_then(|text| {
                            let mut chars = text.chars();
                            match (chars.next(), chars.next()) {
                                (Some(ch), None) if !ch.is_control() => Some(ch),
                                _ => None,
                            }
                        });
                        // Win/Alt can produce a Text event even when the Mac
                        // receives a shortcut. Use its actual key, exactly once.
                        let shortcut = if self.mods.command_held() || self.mods.control_held() {
                            keysym(*key, modifiers.shift)
                        } else {
                            None
                        };
                        if single_symbol.is_some() || shortcut.is_some() && following_text.is_some()
                        {
                            ignore_text = Some(index + 1);
                        }
                        let symbol = shortcut.or_else(|| match following_text {
                            Some(_) => single_symbol.map(unicode),
                            None => keysym(*key, modifiers.shift),
                        });
                        if let Some(symbol) = symbol {
                            if keypad
                                && let Some(mapped) = self
                                    .studio
                                    .as_mut()
                                    .map(|s| s.keys.press_keypad(identity, symbol))
                            {
                                send(Output::Key(mapped, true));
                                continue;
                            }
                            let symbol = if let Some(s) = self.studio.as_ref() {
                                self.pressed.get(&identity).copied().unwrap_or_else(|| {
                                    side.normalize(
                                        symbol,
                                        identity,
                                        modifiers.shift,
                                        s.config.caps_lock_passthrough,
                                    )
                                })
                            } else {
                                symbol
                            };
                            if *key == Key::V {
                                self.paste_pending_release = true;
                            }
                            let clipboard_key = matches!(key, Key::C | Key::V | Key::X);
                            self.press(
                                send,
                                sync,
                                options.sync_clipboard && clipboard_key,
                                Some(identity),
                                symbol,
                            );
                        }
                    } else {
                        let released = if keypad {
                            self.studio
                                .as_mut()
                                .and_then(|s| s.keys.release_keypad(identity))
                        } else {
                            self.pressed.remove(&identity)
                        };
                        if let Some(symbol) = released {
                            send(Output::Key(symbol, false));
                        } else if *key == Key::V && modifiers.ctrl && !self.paste_pending_release {
                            // The desktop integration omits Paste when Windows has no text.
                            self.press(send, sync, false, None, u32::from(b'v'));
                        }
                        if *key == Key::V {
                            self.release_waiting_paste(sync);
                            self.paste_pending_release = false;
                        }
                    }
                }
                Event::Text(text)
                    if self.captured && !self.composing && ignore_text != Some(index) =>
                {
                    keys::text_chunks(text, send);
                }
                Event::Ime(ime) if self.captured => match ime {
                    egui::ImeEvent::Enabled | egui::ImeEvent::Preedit(_) => {
                        if !options.windows_ime || self.composing {
                            continue;
                        }
                        self.composing = true;
                        if let Some(s) = self.studio.as_mut() {
                            s.keys.release_held(send);
                            s.waiting_paste_key = None;
                        }
                        self.pending_paste = None;
                        self.paste_pending_release = false;
                        shortcuts = Default::default();
                        for symbol in std::mem::take(&mut self.pressed).into_values() {
                            send(Output::Key(symbol, false));
                        }
                        self.modifiers(send, MacModifiers::default());
                    }
                    egui::ImeEvent::Commit(text) => {
                        self.composing = false;
                        if options.windows_ime {
                            keys::text_chunks(text, send);
                        }
                        // Ignore a repeated Text even if the local IME was
                        // just turned off while a commit was in flight.
                        let next = index
                            + 1
                            + usize::from(matches!(
                                events.get(index + 1),
                                Some(Event::Ime(egui::ImeEvent::Disabled))
                            ));
                        if matches!(events.get(next), Some(Event::Text(t)) if t == text) {
                            ignore_text = Some(next);
                        }
                    }
                    egui::ImeEvent::Disabled => self.composing = false,
                },
                Event::Copy | Event::Cut | Event::Paste(_) if self.captured => {
                    let letter = match event {
                        Event::Copy => Key::C,
                        Event::Cut => Key::X,
                        _ => Key::V,
                    };
                    let observed = shortcuts.take(letter);
                    let confirmed = self.studio.is_some() && native.matched && observed.is_some();
                    let pending = self.pending_paste.take();
                    if self.composing {
                        continue;
                    }
                    let observed = observed
                        .or_else(|| pending.filter(|_| letter == Key::V).map(|m| (Key::V, m)));
                    let original = observed.map_or(letter, |(key, _)| key);
                    let after = match events.get(index + 1) {
                        Some(Event::Key {
                            key,
                            pressed: false,
                            modifiers,
                            ..
                        }) if *key == original => *modifiers,
                        _ => current_mods,
                    };
                    // Keyup and frame-end modifiers can already lack Shift/Alt.
                    // Keep the old copy fallback when no keydown was observed
                    // (e.g. the click that enabled capture was in this frame).
                    let local = observed.map_or(
                        Modifiers {
                            ctrl: true,
                            ..after
                        },
                        |(_, mods)| mods,
                    );
                    self.modifiers(send, mapped(local, observed.is_none() && key_win));
                    if confirmed {
                        // Keep the original key down until its own release.
                        // Frame-end modifiers can belong to a later action.
                        self.folded_press(send, sync, options.sync_clipboard, original, keypad);
                        continue;
                    }
                    if original == Key::V {
                        self.paste_pending_release = true;
                    }
                    if let Some(symbol) = local_symbol(original, local.shift) {
                        let sync_chord =
                            options.sync_clipboard && (observed.is_some() || letter != Key::V);
                        self.press(send, sync, sync_chord, None, symbol);
                    }
                    self.modifiers(send, mapped(after, win));
                }
                Event::WindowFocused(false) => {
                    self.release_with(send);
                    native = Default::default();
                    shortcuts = Default::default();
                    win = false;
                }
                _ => {}
            }
        }
        if let Some(position) = pointer_motion {
            self.set_pointer(send, position, false);
        }
        if self.captured && self.studio.is_some() {
            self.native_keys(&mut native, None, options, send, sync);
        }
        if self.captured
            && options.sync_clipboard
            && !self.paste_pending_release
            && !self.composing
            && let Some((Key::V, mods)) = shortcuts.take(Key::V)
        {
            self.pending_paste = Some(mods);
        }
        if self.captured && options.send_modifiers && !self.composing {
            self.modifiers(send, native.side.mapped(options.layout, current_mods, win));
        }
    }

    fn set_pointer(
        &mut self,
        send: &mut impl FnMut(Output<'_>) -> bool,
        position: (u16, u16),
        force: bool,
    ) {
        if force || self.position != Some(position) {
            self.position = Some(position);
            send(Output::Pointer(position.0, position.1, self.buttons));
        }
    }
}

fn windows_wheel_lines() -> Vec2 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
    };
    let amount = |setting| {
        let mut count = 0u32;
        // SAFETY: both read-only settings write a single UINT.
        if unsafe { SystemParametersInfoW(setting, 0, (&raw mut count).cast(), 0) } == 0 {
            3.
        } else if count == u32::MAX {
            6. // Same page convention as wheel_steps.
        } else {
            count.min(48) as f32
        }
    };
    egui::vec2(
        amount(SPI_GETWHEELSCROLLCHARS),
        amount(SPI_GETWHEELSCROLLLINES),
    )
}

fn wheel_steps(
    remainder: &mut Vec2,
    unit: egui::MouseWheelUnit,
    delta: Vec2,
    reverse: bool,
) -> (i16, i16) {
    let multiplier = match unit {
        egui::MouseWheelUnit::Point => 1.0 / 24.0,
        egui::MouseWheelUnit::Line => 1.0,
        egui::MouseWheelUnit::Page => 6.0,
    };
    *remainder += delta * multiplier;
    let ticks = |n: f32| n.trunc().clamp(-48.0, 48.0) as i16;
    let (x, y) = (ticks(remainder.x), ticks(remainder.y));
    *remainder = Vec2::new(remainder.x.fract(), remainder.y.fract());
    if reverse { (-x, -y) } else { (x, y) }
}

pub struct InputOptions {
    pub read_only: bool,
    pub blocked: bool,
    pub layout: ModifierLayout,
    pub reverse_scroll: bool,
    pub windows_ime: bool,
    pub sync_clipboard: bool,
    pub send_modifiers: bool,
    pub fullscreen: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum PointerSpace {
    Original,
    Studio,
    Backing,
}

#[derive(Clone)]
pub struct Screen {
    pub image: Rect,
    pub clip: Rect,
    image_px: Rect,
    clip_px: Rect,
    pixels_per_point: f32,
    source: [u16; 2],
    pointer_space: PointerSpace,
    // Studio keeps its chosen scale and pan in fractional coordinates.
    // Device-pixel snapping belongs to painting and original-screen input.
    view: Rect,
    view_clip_px: Rect,
    view_scale: f32,
}

impl Screen {
    pub fn place(
        canvas: Rect,
        [width, height]: [u16; 2],
        pixels_per_point: f32,
        actual_size: bool,
        pan_px: &mut Vec2,
    ) -> Option<Self> {
        Self::place_inner(
            canvas,
            [width, height],
            pixels_per_point,
            actual_size.then_some(1.0),
            pan_px,
        )
    }

    /// Trackpad zoom is an absolute CSS scale. Pan is in physical pixels.
    pub fn place_zoomed(
        canvas: Rect,
        source: [u16; 2],
        pixels_per_point: f32,
        scale: f32,
        pan_px: &mut Vec2,
    ) -> Option<Self> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        Self::place_inner(
            canvas,
            source,
            pixels_per_point,
            Some(scale.clamp(0.25, 6.0) * pixels_per_point),
            pan_px,
        )
    }

    fn place_inner(
        canvas: Rect,
        [width, height]: [u16; 2],
        pixels_per_point: f32,
        scale_px: Option<f32>,
        pan_px: &mut Vec2,
    ) -> Option<Self> {
        if !pixels_per_point.is_finite()
            || pixels_per_point <= 0.0
            || !canvas.is_finite()
            || !pan_px.is_finite()
        {
            return None;
        }
        // Glow rounds its clip edges to device pixels. Fit and hit-test the same area.
        let origin_px = (canvas.min.to_vec2() * pixels_per_point).round();
        let end_px = (canvas.max.to_vec2() * pixels_per_point).round();
        let available_px = end_px - origin_px;
        if available_px.x <= 0.0 || available_px.y <= 0.0 || width == 0 || height == 0 {
            return None;
        }
        let source = egui::vec2(f32::from(width), f32::from(height));
        let fit = (available_px.x / source.x).min(available_px.y / source.y);
        let size_px = if let Some(scale) = scale_px {
            (source * scale).round().max(Vec2::splat(1.0))
        } else {
            (source * fit).round().clamp(Vec2::splat(1.0), available_px)
        };
        if !size_px.is_finite() || !fit.is_finite() {
            return None;
        }
        let excess = (size_px - available_px).max(Vec2::ZERO) * 0.5;
        *pan_px = pan_px.clamp(-excess, excess);
        let view_scale = scale_px.unwrap_or(fit);
        if !view_scale.is_finite() || view_scale <= 0. {
            return None;
        }
        let visible = if scale_px.is_some() {
            (canvas.size() * pixels_per_point / view_scale).min(source)
        } else {
            source
        };
        let hidden = source - visible;
        let view_origin = (hidden * 0.5 - *pan_px / view_scale).clamp(Vec2::ZERO, hidden);
        let image_origin = origin_px + ((available_px - size_px) * 0.5 + *pan_px).round();
        let image_px = Rect::from_min_size(image_origin.to_pos2(), size_px);
        let clip_px = image_px.intersect(Rect::from_min_max(origin_px.to_pos2(), end_px.to_pos2()));
        let to_points = |rect: Rect| {
            Rect::from_min_max(
                (rect.min.to_vec2() / pixels_per_point).to_pos2(),
                (rect.max.to_vec2() / pixels_per_point).to_pos2(),
            )
        };
        Some(Self {
            image: to_points(image_px),
            clip: to_points(clip_px),
            image_px,
            clip_px,
            pixels_per_point,
            source: [width, height],
            pointer_space: PointerSpace::Original,
            view: Rect::from_min_size(view_origin.to_pos2(), visible),
            view_clip_px: clip_px,
            view_scale,
        })
    }

    pub fn scale(&self) -> Vec2 {
        let [width, height] = self.source.map(f32::from);
        self.image_px.size() / egui::vec2(width, height) / self.pixels_per_point
    }

    /// Keep the fitted desktop and its coordinate transform fixed while local UI covers it.
    pub fn clipped_to(mut self, canvas: Rect) -> Option<Self> {
        let clip_px = Rect::from_min_max(self.pointer_px(canvas.min), self.pointer_px(canvas.max));
        self.clip_px = self.clip_px.intersect(clip_px);
        self.clip = Rect::from_min_max(
            (self.clip_px.min.to_vec2() / self.pixels_per_point).to_pos2(),
            (self.clip_px.max.to_vec2() / self.pixels_per_point).to_pos2(),
        );
        self.clip_px.is_positive().then_some(self)
    }

    fn pointer_px(&self, pos: Pos2) -> Pos2 {
        // Windows mouse events start at integer device positions. Recover them after egui's DPI conversion.
        (pos.to_vec2() * self.pixels_per_point).round().to_pos2()
    }

    pub fn contains(&self, pos: Pos2) -> bool {
        let pos = self.pointer_px(pos);
        pos.x >= self.clip_px.min.x
            && pos.y >= self.clip_px.min.y
            && pos.x < self.clip_px.max.x
            && pos.y < self.clip_px.max.y
    }

    fn studio(&self, backing: bool) -> Self {
        Self {
            pointer_space: if backing {
                PointerSpace::Backing
            } else {
                PointerSpace::Studio
            },
            ..self.clone()
        }
    }

    fn map_studio(&self, pos: Pos2) -> (u16, u16) {
        // Match clientToElement + Display.absX/Y. Preserve fractional
        // CSS coordinates until converting into framebuffer pixels.
        // Outside an ordinary viewport noVNC clips one CSS pixel back.
        // HP instead clamps to the last *backing* pixel of the crop.
        // The toolbar may conceal part of an otherwise unchanged image.
        // Keep the original projection origin so showing the toolbar
        // cannot move an existing hit by one source pixel.
        let mut location = (pos.to_vec2() * self.pixels_per_point).to_pos2();
        if self.view_clip_px != self.clip_px {
            location = location.max(self.clip_px.min);
            if self.clip_px.max.x < self.view_clip_px.max.x {
                location.x = location.x.min(self.clip_px.max.x - 1.);
            }
            if self.clip_px.max.y < self.view_clip_px.max.y {
                location.y = location.y.min(self.clip_px.max.y - 1.);
            }
        }
        let offset = location - self.view_clip_px.min;
        let clip = |value: f32, span: f32| {
            f64::from(
                if self.pointer_space == PointerSpace::Studio && value >= span {
                    (span - self.pixels_per_point).max(0.)
                } else {
                    value.clamp(0., span)
                },
            )
        };
        // The native surface size already includes the Retina factor.
        let view = ard_core::hp_control::DisplayView {
            x: f64::from(self.view.min.x),
            y: f64::from(self.view.min.y),
            width: f64::from(self.view.width()),
            height: f64::from(self.view.height()),
            fb_width: f64::from(self.source[0]),
            fb_height: f64::from(self.source[1]),
        };
        view.pointer(
            clip(offset.x, self.view.width() * self.view_scale),
            clip(offset.y, self.view.height() * self.view_scale),
            f64::from(self.view_scale),
            self.source.into(),
        )
    }

    pub fn map(&self, pos: Pos2) -> (u16, u16) {
        if self.pointer_space != PointerSpace::Original {
            return self.map_studio(pos);
        }
        let closest = self
            .pointer_px(pos)
            .clamp(self.clip_px.min, self.clip_px.max - Vec2::splat(1.0));
        let local_px = closest - self.image_px.min;
        let extent = self.image_px.size();
        let to_remote = |offset: f32, display: f32, source: u16| {
            // A source's last pixel is still clickable when several source pixels share an output pixel.
            let last_output = display as u64 - 1;
            (offset as u64 * u64::from(source - 1) + last_output / 2)
                .checked_div(last_output)
                .map_or(source / 2, |index| index as u16)
        };
        (
            to_remote(local_px.x, extent.x, self.source[0]),
            to_remote(local_px.y, extent.y, self.source[1]),
        )
    }
}

fn unicode(ch: char) -> u32 {
    if ch <= '\u{ff}' {
        ch as u32
    } else {
        0x0100_0000 | ch as u32
    }
}

fn keysym(key: Key, shift: bool) -> Option<u32> {
    use Key::*;
    const FUNCTIONS: [Key; 35] = [
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
        F21, F22, F23, F24, F25, F26, F27, F28, F29, F30, F31, F32, F33, F34, F35,
    ];
    if let Some(index) = FUNCTIONS.iter().position(|&candidate| candidate == key) {
        return Some(0xffbe + index as u32);
    }
    let command = match key {
        Backspace => 0xff08,
        Tab => 0xff09,
        Enter => 0xff0d,
        Escape => 0xff1b,
        Home => 0xff50,
        ArrowLeft => 0xff51,
        ArrowUp => 0xff52,
        ArrowRight => 0xff53,
        ArrowDown => 0xff54,
        PageUp => 0xff55,
        PageDown => 0xff56,
        End => 0xff57,
        Insert => 0xff63,
        Delete => 0xffff,
        BrowserBack => 0x1008ff26,
        _ => 0,
    };
    if command != 0 {
        return Some(command);
    }
    let letters = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    if let Some(index) = letters.iter().position(|&candidate| candidate == key) {
        let first = if shift { b'A' } else { b'a' };
        return Some(u32::from(first + index as u8));
    }
    let ascii = match key {
        Space => ' ',
        Num0 => '0',
        Num1 => '1',
        Num2 => '2',
        Num3 => '3',
        Num4 => '4',
        Num5 => '5',
        Num6 => '6',
        Num7 => '7',
        Num8 => '8',
        Num9 => '9',
        Colon => ':',
        Comma => ',',
        Backslash => '\\',
        Slash => '/',
        Pipe => '|',
        Questionmark => '?',
        Exclamationmark => '!',
        OpenBracket => '[',
        CloseBracket => ']',
        OpenCurlyBracket => '{',
        CloseCurlyBracket => '}',
        Backtick => '`',
        Minus => '-',
        Period => '.',
        Plus => '+',
        Equals => '=',
        Semicolon => ';',
        Quote => '\'',
        _ => return None,
    };
    Some(ascii as u32)
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug, PartialEq, Eq)]
    enum Sent {
        Down(u32),
        Up(u32),
        Buttons(u8),
        Wheel,
        Paste,
        Copied,
    }
    use Sent::*;

    fn captured() -> RemoteInput {
        RemoteInput {
            captured: true,
            ..RemoteInput::default()
        }
    }

    fn key(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            modifiers,
            repeat: false,
        }
    }

    // No OS clipboard, live window or session. Exercise the actual event
    // sequence, including when clipboard work precedes or follows a key.
    fn frame(
        input: &mut RemoteInput,
        code: &str,
        modifiers: Modifiers,
        events: &[Event],
        clipboard: Option<bool>,
    ) -> Vec<Sent> {
        let mut shortcuts = clipboard_keys::Frame::default();
        for event in events {
            let key = match event {
                Event::Copy => Key::C,
                Event::Cut => Key::X,
                Event::Paste(_) => Key::V,
                _ => continue,
            };
            shortcuts.push(key, modifiers | Modifiers::CTRL);
        }
        frame_with(input, code, modifiers, events, clipboard, shortcuts)
    }

    fn frame_with(
        input: &mut RemoteInput,
        code: &str,
        modifiers: Modifiers,
        events: &[Event],
        clipboard: Option<bool>,
        shortcuts: clipboard_keys::Frame,
    ) -> Vec<Sent> {
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.0));
        let mut pan = Vec2::ZERO;
        let screen = Screen::place(canvas, [100, 100], 1.0, false, &mut pan).unwrap();
        let options = InputOptions {
            read_only: false,
            blocked: false,
            layout: ModifierLayout::from_code(code).unwrap(),
            reverse_scroll: false,
            windows_ime: true,
            sync_clipboard: clipboard.is_some(),
            send_modifiers: true,
            fullscreen: true,
        };
        let output = RefCell::new(Vec::new());
        input.process_events(
            (events, (modifiers, Some(canvas.center()))),
            shortcuts,
            &screen,
            &options,
            &mut |event| {
                output.borrow_mut().push(match event {
                    Output::Key(symbol, true) => Down(symbol),
                    Output::Key(symbol, false) => Up(symbol),
                    Output::Pointer(_, _, buttons) => Buttons(buttons),
                    Output::Scroll(..) | Output::Pixels(..) | Output::Magnify(..) => Wheel,
                    Output::Text(_) => panic!("shortcut text leaked"),
                });
                true
            },
            &mut |event| {
                output.borrow_mut().push(match event {
                    ClipboardAction::BeforePaste(_) => Paste,
                    ClipboardAction::AfterCopy => Copied,
                    ClipboardAction::ReleasePaste => panic!("no Studio paste here"),
                });
                clipboard.unwrap()
            },
        );
        output.into_inner()
    }

    const META: Modifiers = Modifiers {
        mac_cmd: true,
        ..Modifiers::NONE
    };
    const PHYSICAL: [Modifiers; 3] = [Modifiers::CTRL, META, Modifiers::ALT];
    const LAYOUTS: [(&str, [u32; 3]); 6] = [
        ("cmo", [CONTROL, COMMAND, OPTION]),
        ("com", [CONTROL, OPTION, COMMAND]),
        ("mco", [COMMAND, CONTROL, OPTION]),
        ("moc", [COMMAND, OPTION, CONTROL]),
        ("ocm", [OPTION, CONTROL, COMMAND]),
        ("omc", [OPTION, COMMAND, CONTROL]),
    ];

    #[test]
    fn all_layouts_translate_ctrl_win_alt_and_release_the_actual_remote_key() {
        for (code, targets) in LAYOUTS {
            for (local, remote) in PHYSICAL.into_iter().zip(targets) {
                let mut input = captured();
                assert_eq!(frame(&mut input, code, local, &[], None), [Down(remote)]);
                assert_eq!(
                    frame(&mut input, "mco", Modifiers::NONE, &[], None),
                    [Up(remote)]
                );
            }
        }
    }

    #[test]
    fn all_modifier_pairs_press_and_release_independently() {
        for (code, targets) in LAYOUTS {
            for (i, a) in PHYSICAL.into_iter().enumerate() {
                for (j, b) in PHYSICAL.into_iter().enumerate() {
                    if i == j {
                        continue;
                    }
                    let mut input = captured();
                    let mut update = |mods| frame(&mut input, code, mods, &[], None);
                    assert_eq!(update(a), [Down(targets[i])]);
                    assert_eq!(update(a | b), [Down(targets[j])]);
                    assert_eq!(update(b), [Up(targets[i])]);
                    assert_eq!(update(Modifiers::NONE), [Up(targets[j])]);
                }
            }
        }
    }

    #[test]
    fn egui_clipboard_events_restore_physical_ctrl_even_after_fast_release() {
        for (code, [target, _, _]) in LAYOUTS {
            for (event, letter, symbol) in [
                (Event::Copy, Key::C, b'c'),
                (Event::Cut, Key::X, b'x'),
                (Event::Paste("local".into()), Key::V, b'v'),
            ] {
                let events = [event, key(letter, false, Modifiers::NONE)];
                let actual = frame(&mut captured(), code, Modifiers::NONE, &events, Some(true));
                let mut expected = vec![Down(target)];
                if target == COMMAND && symbol == b'v' {
                    expected.push(Paste);
                }
                expected.extend([Down(symbol.into()), Up(symbol.into())]);
                if target == COMMAND && symbol != b'v' {
                    expected.push(Copied);
                }
                expected.push(Up(target));
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn fast_release_uses_clipboard_keydown_not_keyup_or_frame_end() {
        for (event, letter, symbol) in [
            (Event::Copy, Key::C, b'C'),
            (Event::Cut, Key::X, b'X'),
            (Event::Paste(String::new()), Key::V, b'V'),
        ] {
            let mut seen = clipboard_keys::Frame::default();
            seen.push(letter, Modifiers::CTRL | Modifiers::SHIFT);
            for released in [Modifiers::CTRL, Modifiers::NONE] {
                let events = [event.clone(), key(letter, false, released)];
                assert_eq!(
                    frame_with(
                        &mut captured(),
                        "mco",
                        Modifiers::NONE,
                        &events,
                        Some(true),
                        seen
                    ),
                    [
                        Down(SHIFT),
                        Down(COMMAND),
                        Down(symbol.into()),
                        Up(symbol.into()),
                        Up(SHIFT),
                        Up(COMMAND)
                    ]
                );
            }
        }
    }

    #[test]
    fn two_pastes_in_one_frame_preserve_modifiers_and_only_plain_command_syncs() {
        let mut seen = clipboard_keys::Frame::default();
        seen.push(Key::V, Modifiers::CTRL | META);
        seen.push(Key::V, Modifiers::CTRL);
        let events = [Event::Paste(String::new()), Event::Paste(String::new())];
        let v = u32::from(b'v');
        assert_eq!(
            frame_with(
                &mut captured(),
                "mco",
                Modifiers::NONE,
                &events,
                Some(true),
                seen
            ),
            [
                Down(CONTROL),
                Down(COMMAND),
                Down(v),
                Up(v),
                Up(CONTROL),
                Up(COMMAND),
                Down(COMMAND),
                Paste,
                Down(v),
                Up(v),
                Up(COMMAND)
            ]
        );
    }

    #[test]
    fn fast_ctrl_release_sends_one_chord_and_respects_sync() {
        let mut seen = clipboard_keys::Frame::default();
        seen.push(Key::V, Modifiers::CTRL);
        let release = key(Key::V, false, Modifiers::NONE);
        for sync in [None, Some(true)] {
            let mut input = captured();
            let mut expected = vec![Down(COMMAND)];
            if sync.is_some() {
                expected.push(Paste);
            }
            expected.extend([Down(b'v'.into()), Up(b'v'.into()), Up(COMMAND)]);
            assert_eq!(
                frame_with(
                    &mut input,
                    "mco",
                    Modifiers::NONE,
                    std::slice::from_ref(&release),
                    sync,
                    seen
                ),
                expected
            );
            assert!(
                frame(
                    &mut input,
                    "mco",
                    Modifiers::NONE,
                    std::slice::from_ref(&release),
                    sync
                )
                .is_empty()
            );
        }
    }

    #[test]
    fn insert_delete_preserve_their_keys_and_unmatched_copy_keeps_sync() {
        let mut seen = clipboard_keys::Frame::default();
        seen.push(Key::Insert, Modifiers::SHIFT);
        seen.push(Key::Delete, Modifiers::SHIFT);
        seen.push(Key::Insert, Modifiers::CTRL);
        let events = [
            Event::Paste(String::new()),
            Event::Cut,
            Event::Copy,
            Event::Copy,
        ];
        assert_eq!(
            frame_with(
                &mut captured(),
                "mco",
                Modifiers::NONE,
                &events,
                Some(true),
                seen
            ),
            [
                Down(SHIFT),
                Down(0xff63),
                Up(0xff63),
                Up(SHIFT),
                Down(SHIFT),
                Down(0xffff),
                Up(0xffff),
                Up(SHIFT),
                Down(COMMAND),
                Down(0xff63),
                Up(0xff63),
                Up(COMMAND),
                Down(COMMAND),
                Down(b'c'.into()),
                Up(b'c'.into()),
                Copied,
                Up(COMMAND)
            ]
        );
    }

    #[test]
    fn releasing_ctrl_just_after_copy_does_not_repress_the_remote_modifier() {
        let events = [Event::Copy, key(Key::C, false, Modifiers::CTRL)];
        for (code, [target, _, _]) in LAYOUTS {
            let mut expected = vec![Down(target), Down(b'c'.into()), Up(b'c'.into())];
            if target == COMMAND {
                expected.push(Copied);
            }
            expected.push(Up(target));
            assert_eq!(
                frame(&mut captured(), code, Modifiers::NONE, &events, Some(true)),
                expected
            );
        }
    }

    #[test]
    fn command_on_alt_or_win_synchronizes_ordinary_key_events_without_echoing_text() {
        for (code, local) in [
            ("com", Modifiers::ALT),
            ("ocm", Modifiers::ALT),
            ("cmo", META),
            ("omc", META),
        ] {
            for (letter, symbol) in [(Key::V, b'v'), (Key::C, b'c'), (Key::X, b'x')] {
                let events = [
                    key(letter, true, local),
                    Event::Text("ç".into()),
                    key(letter, false, local),
                ];
                let mut expected = vec![Down(COMMAND)];
                if letter == Key::V {
                    expected.push(Paste);
                }
                expected.push(Down(symbol.into()));
                if letter != Key::V {
                    expected.push(Copied);
                }
                expected.push(Up(symbol.into()));
                assert_eq!(
                    frame(&mut captured(), code, local, &events, Some(true)),
                    expected
                );
                assert_eq!(
                    frame(&mut captured(), code, local, &events, None),
                    [Down(COMMAND), Down(symbol.into()), Up(symbol.into())]
                );
            }
        }
    }

    #[test]
    fn original_screen_confirmed_ctrl_v_checks_local_text_before_the_key() {
        // The native observer saw keydown. egui can omit Paste if the
        // clipboard was briefly busy, leaving just the key release.
        let mut keys = clipboard_keys::Frame::default();
        keys.push(Key::V, Modifiers::CTRL);
        for accepted in [false, true] {
            let actual = frame_with(
                &mut captured(),
                "mco",
                Modifiers::CTRL,
                &[key(Key::V, false, Modifiers::CTRL)],
                Some(accepted),
                keys,
            );
            let mut expected = vec![Down(COMMAND), Paste];
            if accepted {
                expected.extend([Down(b'v'.into()), Up(b'v'.into())]);
            }
            assert_eq!(actual, expected);
            let mut input = captured();
            let mut split = frame_with(
                &mut input,
                "mco",
                Modifiers::CTRL,
                &[],
                Some(accepted),
                keys,
            );
            split.extend(frame(
                &mut input,
                "mco",
                Modifiers::CTRL,
                &[key(Key::V, false, Modifiers::CTRL)],
                Some(accepted),
            ));
            assert_eq!(split, expected);
        }
    }

    #[test]
    fn ctrl_paste_without_sync_or_windows_text_still_sends_exactly_one_chord() {
        let ctrl = Modifiers::CTRL;
        let release = key(Key::V, false, ctrl);
        let events = [Event::Paste("local".into()), release.clone()];
        for (code, [target, _, _]) in LAYOUTS {
            let expected = [Down(target), Down(b'v'.into()), Up(b'v'.into())];
            assert_eq!(frame(&mut captured(), code, ctrl, &events, None), expected);
            assert_eq!(
                frame(
                    &mut captured(),
                    code,
                    ctrl,
                    std::slice::from_ref(&release),
                    None
                ),
                expected
            );
        }
        // A rejected clipboard write must not trigger the empty-clipboard
        // fallback on keyup and paste stale content from the Mac.
        assert_eq!(
            frame(&mut captured(), "mco", ctrl, &events, Some(false)),
            [Down(COMMAND), Paste]
        );
    }

    #[test]
    fn extra_remote_modifiers_never_request_clipboard_sync() {
        let local = Modifiers::CTRL | Modifiers::ALT;
        let events = [Event::Copy, Event::Paste("local".into())];
        assert_eq!(
            frame(&mut captured(), "mco", local, &events, Some(false)),
            [
                Down(COMMAND),
                Down(OPTION),
                Down(b'c'.into()),
                Up(b'c'.into()),
                Down(b'v'.into()),
                Up(b'v'.into())
            ]
        );
        let shifted = Modifiers::SHIFT | META;
        let events = [key(Key::C, true, shifted), key(Key::C, false, shifted)];
        assert_eq!(
            frame(&mut captured(), "cmo", shifted, &events, Some(false)),
            [
                Down(SHIFT),
                Down(COMMAND),
                Down(b'C'.into()),
                Up(b'C'.into())
            ]
        );
    }

    #[test]
    fn pointer_wheel_and_focus_loss_share_the_mapped_keyboard_state() {
        let local = META | Modifiers::ALT;
        let mut input = RemoteInput::default();
        let events = [
            Event::PointerButton {
                pos: egui::pos2(10.0, 10.0),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: local,
            },
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, 1.0),
                modifiers: local,
            },
            key(Key::A, true, local),
            Event::WindowFocused(false),
            Event::Copy,
        ];
        assert_eq!(
            frame(&mut input, "ocm", local, &events, Some(true)),
            [
                Down(CONTROL),
                Down(COMMAND),
                Buttons(1),
                Wheel,
                Down(b'a'.into()),
                Up(b'a'.into()),
                Buttons(0),
                Up(CONTROL),
                Up(COMMAND)
            ]
        );
        assert!(!input.captured);
        assert_eq!(input.mods, MacModifiers::default());
    }

    #[test]
    fn plain_toolbar_keys_stay_local_and_modified_keyup_survives_win_release() {
        for function in [Key::F10, Key::F11] {
            let mut input = captured();
            let none = Modifiers::NONE;
            let local = [key(function, true, none), key(function, false, none)];
            assert!(frame(&mut input, "mco", none, &local, None).is_empty());
            let modified = [key(function, true, META), key(function, false, none)];
            let symbol = keysym(function, false).unwrap();
            assert_eq!(
                frame(&mut input, "mco", none, &modified, None),
                [Down(CONTROL), Down(symbol), Up(CONTROL), Up(symbol)]
            );
        }
    }
}

#[cfg(test)]
mod screen_tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn reversing_both_wheel_axes_keeps_precision_and_burst_limits() {
        use egui::MouseWheelUnit::{Line, Page, Point};
        for reverse in [false, true] {
            let direction = if reverse { -1 } else { 1 };
            let mut remainder = Vec2::ZERO;
            let mut scroll = |unit, delta| wheel_steps(&mut remainder, unit, delta, reverse);
            assert_eq!(scroll(Line, vec2(1.0, -2.0)), (direction, -2 * direction));
            assert_eq!(scroll(Point, vec2(-12.0, 6.0)), (0, 0));
            assert_eq!(scroll(Point, vec2(-12.0, 18.0)), (-direction, direction));
            assert_eq!(
                scroll(Page, vec2(1.0, -10.0)),
                (6 * direction, -48 * direction)
            );
            assert_eq!(remainder, Vec2::ZERO);
        }
    }

    #[test]
    fn fit_centers_and_snaps_the_shared_draw_and_mouse_rect_at_fractional_dpi() {
        let canvas = Rect::from_min_size(pos2(0.0, 65.25), vec2(791.37, 464.18));
        for dpi in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let mut pan = Vec2::splat(40.0);
            let screen = Screen::place(canvas, [3840, 2160], dpi, false, &mut pan).unwrap();
            assert_eq!(pan, Vec2::ZERO);
            assert_eq!(screen.clip, screen.image);
            for edge in [
                screen.image.min.x,
                screen.image.min.y,
                screen.image.max.x,
                screen.image.max.y,
            ] {
                let physical = edge * dpi;
                assert!((physical - physical.round()).abs() < 0.001);
            }
            let displayed_px = screen.image.size() * dpi;
            assert!((displayed_px.x * 2160.0 / 3840.0 - displayed_px.y).abs() <= 0.51);
            assert!(screen.contains(screen.image.min));
            assert_eq!(screen.map(screen.image.min), (0, 0));
            let (center_x, center_y) = screen.map(screen.image.center() - Vec2::splat(0.5 / dpi));
            assert!(center_x.abs_diff(1920) <= 3 && center_y.abs_diff(1080) <= 3);
            assert!(!screen.contains(screen.image.max));
            let last_pixel = screen.image.max - Vec2::splat(dpi.recip());
            assert!(screen.contains(last_pixel));
            assert_eq!(screen.map(last_pixel), (3839, 2159));
        }
    }

    #[test]
    fn actual_pixels_and_pan_limits_survive_dpi_and_canvas_changes() {
        let dimensions = [2560, 1440];
        let mut pan = vec2(70.0, 45.0);
        for (dpi, canvas_width) in [(1.0, 801.0), (1.25, 802.0), (1.5, 802.0), (2.0, 814.0)] {
            let canvas = Rect::from_min_size(pos2(0.0, 66.2), vec2(canvas_width, 503.0));
            let screen = Screen::place(canvas, dimensions, dpi, true, &mut pan).unwrap();
            assert_eq!(pan, vec2(70.0, 45.0));
            assert!((screen.image.size() * dpi - vec2(2560.0, 1440.0)).length() < 0.001);
            let point = screen.clip.center();
            let source = screen.pointer_px(point) - screen.image_px.min;
            let (x, y) = screen.map(point);
            assert_eq!((x, y), (source.x as u16, source.y as u16));

            let mut limit = Vec2::splat(-10_000.0);
            let corner = Screen::place(canvas, dimensions, dpi, true, &mut limit).unwrap();
            assert_eq!(corner.clip.max, corner.image.max);
            assert_eq!(corner.map(corner.clip.max), (2559, 1439));
        }
        assert!(Screen::place(Rect::ZERO, dimensions, 1.5, false, &mut pan).is_none());
    }

    #[test]
    fn remote_edges_remain_clickable_at_quarter_scale_and_drags_stop_at_the_crop() {
        let dimensions = [3840, 2160];
        let canvas = Rect::from_min_size(pos2(0.0, 72.0), vec2(640.0, 360.0));
        let mut pan = Vec2::ZERO;
        let fit = Screen::place(canvas, dimensions, 1.5, false, &mut pan).unwrap();
        let last = fit.clip.max - Vec2::splat(1.5_f32.recip());
        assert!(fit.contains(last));
        assert_eq!(fit.map(last), (3839, 2159));
        assert!(!fit.contains(fit.clip.max));
        assert!(!fit.contains(pos2(400.0, 71.0)));
        assert_eq!(fit.map(pos2(-100.0, 650.0)), (0, 2159));

        let actual = Screen::place(canvas, dimensions, 1.5, true, &mut pan).unwrap();
        assert_eq!(actual.map(pos2(-100.0, 71.0)), (1440, 810));
        assert_eq!(actual.map(pos2(700.0, 450.0)), (2399, 1349));
    }
}
