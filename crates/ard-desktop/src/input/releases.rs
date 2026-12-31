//! winit emits CursorLeft while a button is captured. egui-winit clears
//! its last position and ignores button messages until the next CursorMoved.
//! A release on the viewer HWND must still end the original drag. A return
//! to the same device pixel can also leave egui without a cursor position.
use eframe::egui::{Context, Event, PointerButton, RawInput, pos2};
use std::cell::RefCell;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
            WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_RBUTTONDOWN, WM_RBUTTONUP,
            WM_XBUTTONDOWN, WM_XBUTTONUP,
        },
    },
};

const BUTTONS: [PointerButton; 5] = [
    PointerButton::Primary,
    PointerButton::Secondary,
    PointerButton::Middle,
    PointerButton::Extra1,
    PointerButton::Extra2,
];

/// A local canvas suspension has released the remote state. Keep the
/// remainder of the physical gesture local until every button is up.
/// In particular a second button is not a fresh click on the new frame.
#[derive(Default)]
pub(super) struct Suspended(u8);

impl Suspended {
    pub(super) fn capture(&mut self, ctx: &Context) {
        self.0 = ctx.input(|i| {
            BUTTONS.iter().fold(0, |mask, &b| {
                mask | (u8::from(i.pointer.button_down(b)) << (b as u8))
            })
        });
    }

    // A modal window or a lost focus can have consumed the final release
    // without calling RemoteInput::process. Read the last completed egui
    // frame, before new edges are dispatched, only while draining a chord.
    pub(super) fn refresh(&mut self, ctx: &Context) {
        if self.0 != 0 {
            self.capture(ctx);
        }
    }

    pub(super) fn consume(&mut self, event: &Event) -> bool {
        if self.0 == 0 {
            return false;
        }
        match event {
            Event::PointerButton {
                button, pressed, ..
            } => {
                let bit = 1 << (*button as u8);
                if *pressed {
                    self.0 |= bit;
                } else {
                    self.0 &= !bit;
                }
                true
            }
            Event::PointerMoved(_)
            | Event::MouseMoved(_)
            | Event::MouseWheel { .. }
            | Event::Zoom(_)
            | Event::Rotate(_)
            | Event::Touch { .. } => true,
            _ => false,
        }
    }
}

#[derive(Default)]
struct Releases {
    points: [Option<LPARAM>; 5],
    counts: [u16; 5],
    moved_after_up: [bool; 5],
    movement: Option<LPARAM>,
    down: Option<(PointerButton, LPARAM)>,
    wheels_during_press: usize,
    wheel_screen: Option<LPARAM>,
    ambiguous: bool,
}

fn position(point: LPARAM, scale: f32) -> eframe::egui::Pos2 {
    pos2(f32::from(point as i16), f32::from((point >> 16) as i16)) / scale
}

impl Releases {
    fn note(&mut self, message: u32, parameter: WPARAM, point: LPARAM) {
        let button = match message {
            WM_MOUSEMOVE => {
                self.ambiguous |= self.down.is_some();
                self.movement = Some(point);
                self.moved_after_up = self.points.map(|p| p.is_some());
                return;
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if self.wheels_during_press == 0 {
                    self.wheel_screen = Some(point);
                } else if self.wheel_screen != Some(point) {
                    self.wheel_screen = None;
                }
                self.ambiguous |= self.down.is_none() || self.points.iter().any(Option::is_some);
                self.wheels_during_press = self.wheels_during_press.saturating_add(1);
                return;
            }
            WM_LBUTTONUP | WM_LBUTTONDOWN => PointerButton::Primary,
            WM_RBUTTONUP | WM_RBUTTONDOWN => PointerButton::Secondary,
            WM_MBUTTONUP | WM_MBUTTONDOWN => PointerButton::Middle,
            WM_XBUTTONUP | WM_XBUTTONDOWN if parameter >> 16 == 1 => PointerButton::Extra1,
            WM_XBUTTONUP | WM_XBUTTONDOWN if parameter >> 16 == 2 => PointerButton::Extra2,
            _ => return,
        };
        if matches!(
            message,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        ) {
            self.ambiguous |= self.down.is_some() || self.points.iter().any(Option::is_some);
            self.down = Some((button, point));
        } else {
            let i = button as usize;
            self.ambiguous |=
                self.down.is_some_and(|d| d != (button, point)) || self.counts[i] != 0;
            self.counts[i] = self.counts[i].saturating_add(1);
            self.points[i] = Some(point);
            self.moved_after_up[i] = false;
        }
    }

    // A wheel message has its own screen position even if winit has
    // forgotten a stationary cursor after CursorLeft. Only recover a
    // focused wheel-only batch with a single unambiguous position.
    fn stationary_wheel(
        &self,
        ctx: &Context,
        input: &mut RawInput,
        client: impl FnOnce(LPARAM) -> Option<eframe::egui::Pos2>,
    ) {
        let Some(point) = self.wheel_screen else {
            return;
        };
        if !input.focused
            || self.down.is_some()
            || self.points.iter().any(Option::is_some)
            || input.events.len() != self.wheels_during_press
            || !input
                .events
                .iter()
                .all(|e| matches!(e, Event::MouseWheel { .. }))
            || ctx.input(|i| i.pointer.any_down() || i.pointer.latest_pos().is_some())
        {
            return;
        }
        if let Some(pos) = client(point) {
            input.events.insert(0, Event::PointerMoved(pos));
            input.events.push(Event::PointerGone);
        }
    }

    fn finish(mut self, ctx: &Context, input: &mut RawInput) {
        if self.down.is_none() && self.points.iter().all(Option::is_none) {
            return;
        }
        let scale = ctx.pixels_per_point();
        if !scale.is_finite() || scale <= 0. {
            return;
        }
        let (mut held, mut absent) = ctx.input(|i| {
            (
                BUTTONS.map(|b| i.pointer.button_down(b)),
                i.pointer.latest_pos().is_none(),
            )
        });
        // winit filters identical consecutive WM_MOUSEMOVE positions even
        // across CursorLeft. Preserve only an explicit move + matching
        // client down on a focused window. Wheel events may follow that
        // down only if their count and order match in both event streams.
        // A release, button mask, stale coordinate or touch never implies a press.
        if absent
            && input.focused
            && !self.ambiguous
            && !held.iter().any(|&v| v)
            && input
                .events
                .iter()
                .all(|e| matches!(e, Event::PointerGone | Event::MouseWheel { .. }))
            && input
                .events
                .iter()
                .filter(|e| matches!(e, Event::MouseWheel { .. }))
                .count()
                == self.wheels_during_press
            && let Some((button, point)) = self.down
            && self.movement == Some(point)
        {
            let at = input
                .events
                .iter()
                .position(|e| matches!(e, Event::MouseWheel { .. }))
                .unwrap_or(input.events.len());
            input.events.insert(
                at,
                Event::PointerButton {
                    pos: position(point, scale),
                    button,
                    pressed: true,
                    modifiers: input.modifiers,
                },
            );
            if self.points[button as usize].is_none() {
                if !matches!(input.events.last(), Some(Event::PointerGone)) {
                    input.events.push(Event::PointerGone);
                }
                return;
            }
        }
        let mut reentry = None;
        for (index, event) in input.events.iter().enumerate() {
            match event {
                Event::PointerGone => absent = true,
                Event::PointerMoved(_) => {
                    if absent {
                        reentry = Some((index, held));
                    }
                    absent = false;
                }
                Event::PointerButton {
                    button, pressed, ..
                } => {
                    let i = *button as usize;
                    held[i] = *pressed;
                    if !pressed {
                        self.counts[i] = self.counts[i].saturating_sub(1);
                    }
                }
                _ => {}
            }
        }
        // Release before a re-entry in the same frame only if both message
        // streams establish that order. Otherwise leave a present cursor
        // alone. Keep the signed client coordinates from WM_*BUTTONUP.
        let mut recovered = false;
        for button in BUTTONS {
            let i = button as usize;
            let Some(point) = self.points[i].filter(|_| self.counts[i] != 0) else {
                continue;
            };
            let up = Event::PointerButton {
                pos: position(point, scale),
                button,
                pressed: false,
                modifiers: input.modifiers,
            };
            if let Some((at, before)) = &mut reentry
                && before[i]
                && self.moved_after_up[i]
            {
                input.events.insert(*at, up);
                *at += 1;
            } else if absent && held[i] {
                input.events.push(up);
                recovered = true;
            }
        }
        if recovered {
            input.events.push(Event::PointerGone);
        }
    }
}

// Each viewer lives on its UI thread. The callback owns no pointers to
// viewer state. Observe only client messages delivered to this specific HWND.
thread_local! {
    static PENDING: RefCell<(isize, Releases)> = RefCell::default();
}

#[derive(Default)]
pub(super) struct Observer(isize);

impl Observer {
    pub(super) fn new(hwnd: isize) -> Self {
        // SAFETY: created on the UI thread for its own root window.
        if hwnd != 0 && unsafe { SetWindowSubclass(hwnd as _, Some(observe), 3, 0) } != 0 {
            PENDING.with(|p| p.replace((hwnd, Releases::default())));
            Self(hwnd)
        } else {
            Self::default()
        }
    }

    pub(crate) fn reconcile(&self, ctx: &Context, input: &mut RawInput) {
        if self.0 == 0 {
            return;
        }
        let pending = PENDING.with(|p| {
            let mut slot = p.borrow_mut();
            (slot.0 == self.0).then(|| std::mem::take(&mut slot.1))
        });
        if let Some(releases) = pending {
            releases.stationary_wheel(ctx, input, |point| {
                use windows_sys::Win32::{
                    Foundation::{POINT, RECT},
                    Graphics::Gdi::ScreenToClient,
                    UI::WindowsAndMessaging::GetClientRect,
                };
                let mut pt = POINT {
                    x: point as i16 as i32,
                    y: (point >> 16) as i16 as i32,
                };
                let mut rect = RECT::default();
                let hwnd = self.0 as HWND;
                // SAFETY: UI thread owns the observed HWND and both output buffers.
                let valid = unsafe {
                    ScreenToClient(hwnd, &mut pt) != 0 && GetClientRect(hwnd, &mut rect) != 0
                };
                (valid && pt.x >= 0 && pt.x < rect.right && pt.y >= 0 && pt.y < rect.bottom)
                    .then(|| pos2(pt.x as f32, pt.y as f32) / ctx.pixels_per_point())
            });
            releases.finish(ctx, input);
        }
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: remove exactly the subclass installed on this thread.
            unsafe {
                RemoveWindowSubclass(self.0 as _, Some(observe), 3);
            }
            PENDING.with(|p| {
                let mut slot = p.borrow_mut();
                if slot.0 == self.0 {
                    *slot = Default::default();
                }
            });
        }
    }
}

unsafe extern "system" fn observe(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if matches!(
        msg,
        WM_MOUSEMOVE
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
            | WM_LBUTTONDOWN
            | WM_RBUTTONDOWN
            | WM_MBUTTONDOWN
            | WM_XBUTTONDOWN
            | WM_LBUTTONUP
            | WM_MBUTTONUP
            | WM_RBUTTONUP
            | WM_XBUTTONUP
    ) {
        // A native callback must also tolerate reentrancy and TLS teardown.
        let _ = PENDING.try_with(|p| {
            if let Ok(mut slot) = p.try_borrow_mut()
                && slot.0 == hwnd as isize
            {
                slot.1.note(msg, w, l);
            }
        });
    }
    // SAFETY: keep normal window dispatch, including capture and cursor state.
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(observe), id);
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}

#[cfg(test)]
mod tests;
