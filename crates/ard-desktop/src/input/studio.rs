// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Studio-only input state. The original native viewer never allocates it.
//! Mouse movement measured by winit is in physical units. Touch, keyboard
//! motion and viewport coordinates are in points.
use super::{
    Key, Output, Pos2, Rect, RemoteInput, Screen, SessionControl, StudioControls, Vec2,
    clipboard_keys, controls, egui,
};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Studio {
    pub config: StudioControls,
    pub now: f64,
    pub locked: bool,
    pub backing: bool,
    lock: Option<Grab>,
    clear_hover: bool,
    pub virtual_active: bool,
    pointer: Option<(Pos2, Rect)>,
    enter: Option<f64>,
    pub keyboard_request: bool,
    pub zoom: Option<f32>,
    pub magnify: bool,
    pinch: Option<Pinch>,
    pub touch: super::touch::Touch,
    pub keys: super::keys::SpecialKeys,
    // Image-only Ctrl+V has no egui keydown or Paste. Keep its modifier
    // snapshot until V is released, never the clipboard contents.
    pub pending_paste: Option<super::Modifiers>,
    // A physical V may be released while its image is still preparing.
    // This slot never owns a remote key until the queued down succeeds.
    pub waiting_paste_key: Option<super::Key>,
}

struct Pinch {
    anchor: (u16, u16),
    deadline: Option<f64>,
}

// egui viewport commands must be sent outside ctx.input's read lock.
// On blur / Escape process_events drops only "locked", finish releases
// the OS confinement on the same update. Drop also covers viewer teardown.
struct Grab(egui::Context);
impl Drop for Grab {
    fn drop(&mut self) {
        self.0
            .send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
        self.0
            .send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
    }
}

impl Studio {
    pub(super) fn grab(&mut self, ctx: &egui::Context) {
        self.locked = true;
        self.clear_hover = true;
        self.lock = Some(Grab(ctx.clone()));
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::Locked));
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(false));
    }

    pub fn end_pinch(&mut self, cancel: bool, send: &mut impl FnMut(Output<'_>) -> bool) {
        if let Some(Pinch { anchor: (x, y), .. }) = self.pinch.take() {
            send(Output::Magnify(x, y, if cancel { 8 } else { 4 }, 1.0));
        }
    }

    pub fn pinch(
        &mut self,
        at: (u16, u16),
        ratio: f32,
        continuous: bool,
        send: &mut impl FnMut(Output<'_>) -> bool,
    ) {
        if !ratio.is_finite() || ratio <= 0.0 || ratio == 1.0 {
            return;
        }
        if self
            .pinch
            .as_ref()
            .is_some_and(|p| p.deadline.is_some() == continuous)
        {
            self.end_pinch(false, send);
        }
        let (x, y) = self.pinch.as_ref().map_or(at, |p| p.anchor);
        let phase = if self.pinch.is_some() { 2 } else { 1 };
        if send(Output::Magnify(x, y, phase, f64::from(ratio))) {
            self.pinch = Some(Pinch {
                anchor: (x, y),
                deadline: (!continuous).then_some(self.now + 0.15),
            });
        }
    }

    pub fn cancel(&mut self, send: &mut impl FnMut(Output<'_>) -> bool) {
        self.locked = false;
        self.clear_hover = false;
        self.virtual_active = false;
        self.enter = None;
        self.pending_paste = None;
        self.waiting_paste_key = None;
        self.touch = Default::default();
        self.keys.release(send);
        self.end_pinch(true, send);
    }

    pub fn tick(&mut self, send: &mut impl FnMut(Output<'_>) -> bool) {
        if !self.magnify
            || self
                .pinch
                .as_ref()
                .and_then(|p| p.deadline)
                .is_some_and(|t| t <= self.now)
        {
            self.end_pinch(!self.magnify, send);
        }
    }

    pub fn unlock_os(&mut self) {
        self.lock = None;
    }

    pub fn finish(&mut self, ctx: &egui::Context) {
        if self.locked {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        } else {
            self.lock = None;
        }
        self.touch.schedule(ctx, self.now);
        if let Some(deadline) = self.pinch.as_ref().and_then(|p| p.deadline) {
            ctx.request_repaint_after(Duration::from_secs_f64((deadline - self.now).max(0.0)));
        }
    }

    pub fn pointer(&self, screen: &Screen) -> Pos2 {
        let pos = match self.pointer {
            Some((pos, image)) if image == screen.image => pos,
            Some((pos, image)) => {
                screen.image.min + (pos - image.min) / image.size() * screen.image.size()
            }
            None => screen.clip.center(),
        };
        self.clamp(screen, pos)
    }

    fn clamp(&self, screen: &Screen, pos: Pos2) -> Pos2 {
        // desk-controls.js clamps relative motion to canvas.width-1 CSS
        // pixels, irrespective of the monitor's device pixel ratio.
        let max = screen.clip.max - Vec2::splat(1.0);
        pos.clamp(screen.clip.min, max.max(screen.clip.min))
    }

    pub fn offset(&mut self, screen: &Screen, delta: Vec2) -> (u16, u16) {
        let pos = self.clamp(screen, self.pointer(screen) + delta);
        self.pointer = Some((pos, screen.image));
        self.virtual_active = true;
        screen.map(pos)
    }
}

pub(super) fn pixels(unit: egui::MouseWheelUnit, delta: Vec2, reverse: bool) -> Vec2 {
    let factor = match unit {
        egui::MouseWheelUnit::Point => 1.0,
        egui::MouseWheelUnit::Line => 19.0,
        egui::MouseWheelUnit::Page => 19.0 * 24.0,
    };
    if !delta.is_finite() {
        return Vec2::ZERO;
    }
    delta * if reverse { factor } else { -factor }
}

pub(super) fn send_chord(chord: &[u32], send: &mut impl FnMut(Output<'_>) -> bool) -> bool {
    let mut success = true;
    for &key in chord {
        success &= send(Output::Key(key, true));
    }
    for &key in chord.iter().rev() {
        success &= send(Output::Key(key, false));
    }
    success
}

impl RemoteInput {
    pub fn set_studio(&mut self, config: StudioControls) {
        self.studio.get_or_insert_with(Default::default).config = config;
    }
    pub fn studio(&self) -> Option<&StudioControls> {
        self.studio.as_ref().map(|s| &s.config)
    }
    pub fn take_keyboard_request(&mut self) -> bool {
        self.studio
            .as_mut()
            .is_some_and(|s| std::mem::take(&mut s.keyboard_request))
    }
    pub fn take_zoom(&mut self) -> Option<f32> {
        self.studio.as_mut()?.zoom.take()
    }
    pub fn pointer_locked(&self) -> bool {
        self.studio.as_ref().is_some_and(|s| s.locked)
    }

    /// Call before egui hit-testing. Windows locks the hardware pointer
    /// at its current pixel, which can be the menu that requested capture.
    /// Preserve relative motion, button order, wheel deltas and Escape.
    pub(crate) fn mask_locked_pointer(&mut self, input: &mut egui::RawInput) {
        use egui::Event;

        let Some(s) = self.studio.as_mut().filter(|s| s.locked) else {
            return;
        };
        let mut clear_hover = std::mem::take(&mut s.clear_hover);
        let events = &mut input.events;
        let mut i = 0;
        while i < events.len() {
            if let Event::Touch { phase, pos, .. } = &events[i] {
                // Touch is disabled during capture. Match winit's echoes
                // before masking so an unrelated mouse button survives.
                let echoed = super::touch::echoes(&events[i + 1..], *phase, *pos);
                for event in &mut events[i..=i + echoed] {
                    *event = Event::PointerGone;
                }
                i += 1 + echoed;
                clear_hover = false;
                continue;
            }
            match &mut events[i] {
                Event::WindowFocused(false) => return,
                event @ Event::PointerMoved(_) => {
                    *event = Event::PointerGone;
                    clear_hover = false;
                }
                Event::PointerButton { pos, .. } => {
                    // A button updates egui's hit location independently of
                    // PointerMoved. Locked input maps it to s.pointer(screen).
                    *pos = Pos2::new(1_000_000.0, 1_000_000.0);
                    clear_hover = true;
                }
                Event::PointerGone => clear_hover = false,
                _ => {}
            }
            i += 1;
        }
        if clear_hover {
            events.push(Event::PointerGone);
        }
    }

    /// Last forwarded position in source pixels, suitable for the HP
    /// detector. Deliberately never scales against an unrelated client area.
    pub fn local_pointer(&self) -> Option<(u16, u16, bool)> {
        self.position.map(|(x, y)| (x, y, self.buttons & 7 != 0))
    }

    /// Egui location of the synthetic pointer. None means use the OS pointer.
    pub fn ui_pointer(&self, screen: &Screen) -> Option<Pos2> {
        let s = self.studio.as_ref()?;
        (s.locked || s.virtual_active).then(|| s.pointer(screen))
    }

    /// Invoke from the focused, writable viewer, outside ctx.input.
    pub fn set_pointer_lock(
        &mut self,
        ctx: &egui::Context,
        control: &SessionControl,
        enabled: bool,
    ) -> bool {
        if self.studio.is_none() {
            return false;
        }
        if enabled && !control.accepts_input() {
            self.release(control);
            return false;
        }
        if self.pointer_locked() == enabled {
            return true;
        }
        if enabled {
            use windows_sys::Win32::UI::{
                Input::KeyboardAndMouse::GetFocus, WindowsAndMessaging::GetForegroundWindow,
            };
            // SAFETY: query only the owning foreground window.
            if self.hwnd == 0
                || !ctx.input(|i| i.focused)
                || unsafe {
                    GetForegroundWindow() as isize != self.hwnd || GetFocus() as isize != self.hwnd
                }
            {
                return false;
            }
        }
        self.release(control);
        if enabled {
            self.capture();
            let s = self.studio.as_mut().unwrap();
            s.keys.capture.activate(self.hwnd, control);
            s.grab(ctx);
        }
        true
    }

    pub fn shortcut(&mut self, control: &SessionControl, label: &str) -> bool {
        if label == "Keyboard"
            && let Some(s) = self.studio.as_mut()
        {
            s.keyboard_request = true;
            return true;
        }
        let Some(keys) = controls::parse_shortcut(label) else {
            return false;
        };
        self.release(control);
        send_chord(&keys, &mut |e| e.send(control))
    }

    pub fn switch_input_source(&mut self, control: &SessionControl) {
        self.chord(control, &[super::CONTROL], u32::from(b' '));
    }

    pub(super) fn capture(&mut self) {
        if !self.captured {
            self.captured = true;
            self.shortcuts = clipboard_keys::Capture::start(self.hwnd);
        }
    }

    pub(super) fn finish_studio(
        &mut self,
        ctx: &egui::Context,
        screen: &Screen,
        control: &SessionControl,
    ) {
        if let Some(s) = self.studio.as_mut() {
            s.finish(ctx);
            if self.captured {
                s.keys.capture.activate(self.hwnd, control);
                let pos = if s.virtual_active || s.locked {
                    s.pointer(screen)
                } else {
                    ctx.input(|i| i.pointer.hover_pos())
                        .filter(|&p| screen.contains(p))
                        .unwrap_or_else(|| screen.clip.center())
                };
                ctx.output_mut(|o| {
                    o.ime.get_or_insert(egui::output::IMEOutput {
                        rect: screen.clip,
                        cursor_rect: Rect::from_min_size(pos, egui::vec2(1.0, 16.0)),
                    });
                });
            }
        }
    }

    pub(super) fn click(
        &mut self,
        screen: &Screen,
        bit: u8,
        send: &mut impl FnMut(Output<'_>) -> bool,
    ) {
        let Some(s) = self.studio.as_mut() else {
            return;
        };
        let (x, y) = s.offset(screen, Vec2::ZERO);
        self.position = Some((x, y));
        send(Output::Pointer(x, y, self.buttons | bit));
        send(Output::Pointer(x, y, self.buttons));
    }

    pub(super) fn keyboard_pointer(
        &mut self,
        screen: &Screen,
        key: Key,
        pressed: bool,
        repeat: bool,
        send: &mut impl FnMut(Output<'_>) -> bool,
    ) -> bool {
        let Some(s) = self.studio.as_mut().filter(|s| s.config.keyboard_pointer) else {
            return false;
        };
        let delta = match key {
            Key::ArrowUp => -Vec2::Y,
            Key::ArrowDown => Vec2::Y,
            Key::ArrowLeft => -Vec2::X,
            Key::ArrowRight => Vec2::X,
            Key::Enter => {
                if pressed {
                    if !repeat {
                        s.enter = Some(s.now);
                    }
                } else if let Some(start) = s.enter.take() {
                    let bit = if s.now - start > 0.55 { 4 } else { 1 };
                    self.click(screen, bit, send);
                }
                return true;
            }
            _ => return false,
        };
        if pressed {
            let position = s.offset(screen, delta * 12.0);
            self.set_pointer(send, position, false);
        }
        true
    }
}
