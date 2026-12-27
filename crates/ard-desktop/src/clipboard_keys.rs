//! egui-winit folds several Windows keydowns into Copy/Cut/Paste without
//! modifiers. Keep only those shortcuts, for one frame of the captured viewer.
use eframe::egui::{Key, Modifiers};
use std::cell::Cell;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{
        GetFocus, GetKeyState, VK_C, VK_CONTROL, VK_DELETE, VK_INSERT, VK_LWIN, VK_MENU, VK_RWIN,
        VK_SHIFT, VK_V, VK_X,
    },
    Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
    WindowsAndMessaging::{
        GetForegroundWindow, WM_KEYDOWN, WM_KILLFOCUS, WM_NCDESTROY, WM_SYSKEYDOWN,
    },
};

// One focused viewer on this UI thread. No application pointers, global
// hooks, text, or general keystroke history.
thread_local! {
    static PENDING: Cell<(isize, Frame)> = Cell::new((0, Frame::default()));
}

#[derive(Clone, Copy, Default)]
pub(super) struct Frame([Option<(Key, Key, Modifiers)>; 8]);

impl Frame {
    pub(super) fn push(&mut self, key: Key, mods: Modifiers) {
        let action = match key {
            Key::C | Key::X | Key::V if mods.ctrl => key,
            Key::Insert if mods.ctrl => Key::C,
            Key::Delete if mods.shift => Key::X,
            Key::Insert if mods.shift => Key::V,
            _ => return,
        };
        if let Some(slot) = self.0.iter_mut().find(|s| s.is_none()) {
            *slot = Some((action, key, mods));
        }
    }

    pub(super) fn take(&mut self, letter: Key) -> Option<(Key, Modifiers)> {
        self.0
            .iter_mut()
            .find(|s| s.is_some_and(|(action, _, _)| action == letter))?
            .take()
            .map(|(_, key, mods)| (key, mods))
    }
}

#[derive(Default)]
pub(super) struct Capture(isize);

impl Capture {
    pub(super) fn start(hwnd: isize) -> Self {
        // SAFETY: the viewer calls this on its own window thread after capture.
        unsafe {
            if hwnd != 0
                && focused(hwnd as _)
                && SetWindowSubclass(hwnd as _, Some(observer), 1, 0) != 0
            {
                PENDING.with(|slot| slot.set((hwnd, Frame::default())));
                return Self(hwnd);
            }
        }
        Self::default()
    }

    pub(super) fn drain(&self) -> Frame {
        if self.0 == 0 {
            return Frame::default();
        }
        PENDING.with(|slot| {
            if slot.get().0 != self.0 {
                return Frame::default();
            }
            let (_, frame) = slot.replace((self.0, Frame::default()));
            if focused(self.0 as _) {
                frame
            } else {
                Frame::default()
            }
        })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.0 != 0 {
            clear(self.0);
            // SAFETY: removing an already detached subclass is a no-op.
            unsafe {
                RemoveWindowSubclass(self.0 as _, Some(observer), 1);
            }
        }
    }
}

fn clear(hwnd: isize) {
    let _ = PENDING.try_with(|slot| {
        if slot.get().0 == hwnd {
            slot.set((0, Frame::default()));
        }
    });
}

fn focused(hwnd: HWND) -> bool {
    // SAFETY: queries only, both handles must be the captured viewer itself.
    unsafe { GetForegroundWindow() == hwnd && GetFocus() == hwnd }
}

#[cfg(test)]
#[test]
fn only_the_captured_window_owns_pending_shortcuts_until_focus_loss() {
    let mut frame = Frame::default();
    frame.push(Key::V, Modifiers::NONE);
    frame.push(Key::C, Modifiers::ALT);
    frame.push(Key::A, Modifiers::CTRL);
    assert!(frame.0.iter().all(Option::is_none));
    frame.push(Key::V, Modifiers::CTRL | Modifiers::SHIFT);
    PENDING.with(|slot| {
        slot.set((1, frame));
        clear(2);
        assert!(slot.get().1.take(Key::V).unwrap().1.shift);
        clear(1);
        assert_eq!(slot.get().0, 0);
        assert!(slot.get().1.take(Key::V).is_none());
    });
}

unsafe extern "system" fn observer(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: called synchronously on the registered window's thread. Never
    // consume, rewrite or inject a message, including on focus loss.
    unsafe {
        if matches!(msg, WM_KILLFOCUS | WM_NCDESTROY) {
            clear(hwnd as isize);
            RemoveWindowSubclass(hwnd, Some(observer), id);
        } else if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
            let key = match wparam as u16 {
                VK_C => Key::C,
                VK_X => Key::X,
                VK_V => Key::V,
                VK_INSERT => Key::Insert,
                VK_DELETE => Key::Delete,
                _ => return DefSubclassProc(hwnd, msg, wparam, lparam),
            };
            if focused(hwnd) {
                let _ = PENDING.try_with(|slot| {
                    let (owner, mut frame) = slot.get();
                    if owner == hwnd as isize {
                        let held = |vk: u16| GetKeyState(i32::from(vk)) < 0;
                        frame.push(
                            key,
                            Modifiers {
                                ctrl: held(VK_CONTROL),
                                shift: held(VK_SHIFT),
                                alt: held(VK_MENU),
                                mac_cmd: held(VK_LWIN) || held(VK_RWIN),
                                ..Modifiers::NONE
                            },
                        );
                        slot.set((owner, frame));
                    }
                });
            }
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}
