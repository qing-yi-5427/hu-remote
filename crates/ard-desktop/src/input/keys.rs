// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! egui's logical key set omits CapsLock, right/left identity, modifier
//! taps and several non-text keys. Observe only the captured HWND on its
//! own thread. The observer keeps no raw characters, VKs or scan codes.
//! egui lacks the keypad multiply key, so handle its mapped X11 action
//! directly and discard the optional in-frame Text echo.
use super::{
    CONTROL, ClipboardAction, Event, InputOptions, Key, MacModifiers, ModifierLayout, Modifiers,
    Output, RemoteInput, SessionControl, clipboard_keys, keysym, studio,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::*,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GetForegroundWindow, GetMessageTime, WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
            WM_NCDESTROY, WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

#[path = "language_keys.rs"]
mod language;

const CAPS: u32 = 0xffe5;
const KP_MULTIPLY: u32 = 0xffaa;
const MAX_EVENTS: usize = 128;
const SHIFT_BIT: u8 = 1;
const CTRL_BIT: u8 = 2;
const WIN_BIT: u8 = 4;
const ALT_BIT: u8 = 8;

#[derive(Default, Debug, Clone, Copy)]
pub(super) struct Side {
    left: u8,
    right: u8,
    altgr: bool,
    // After the Windows double-Shift workaround an egui aggregate
    // modifier snapshot may still report one physically held key.
    released_shifts: bool,
    caps: bool,
}

impl Side {
    fn read() -> Self {
        // SAFETY: bounded queries on the foreground viewer thread's key queue.
        let held = |vk: u16| unsafe { GetKeyState(i32::from(vk)) < 0 };
        let mask = |s, c, w, a| {
            u8::from(held(s))
                | (u8::from(held(c)) << 1)
                | (u8::from(held(w)) << 2)
                | (u8::from(held(a)) << 3)
        };
        Self {
            left: mask(VK_LSHIFT, VK_LCONTROL, VK_LWIN, VK_LMENU),
            right: mask(VK_RSHIFT, VK_RCONTROL, VK_RWIN, VK_RMENU),
            altgr: false,
            released_shifts: false,
            // SAFETY: read the initial Caps LED state, not another window's input.
            caps: unsafe { GetKeyState(i32::from(VK_CAPITAL)) & 1 != 0 },
        }
    }

    fn local(self) -> Modifiers {
        let all = self.left | self.right;
        Modifiers {
            shift: all & SHIFT_BIT != 0,
            ctrl: all & CTRL_BIT != 0,
            mac_cmd: all & WIN_BIT != 0,
            alt: all & ALT_BIT != 0,
            command: false,
        }
    }

    pub fn mapped(self, layout: ModifierLayout, mut local: Modifiers, win: bool) -> MacModifiers {
        local.mac_cmd |= win;
        if self.released_shifts {
            local.shift = false;
        }
        if self.altgr {
            local.ctrl = false;
            local.alt = false;
        }
        let mut m = MacModifiers::mapped(layout, local);
        m.altgr = self.altgr;
        if self.right == 0 {
            return m;
        }
        let mut assign = |bit, role, held: &mut bool| {
            if *held && self.right & bit != 0 {
                m.right |= role;
                *held = self.left & bit != 0;
            }
        };
        assign(SHIFT_BIT, 1, &mut m.shift);
        for (physical, role) in [CTRL_BIT, WIN_BIT, ALT_BIT]
            .into_iter()
            .zip(layout.as_str().bytes())
        {
            match role {
                b'c' => assign(physical, 2, &mut m.control),
                b'm' => assign(physical, 4, &mut m.command),
                b'o' => assign(physical, 8, &mut m.option),
                _ => {}
            }
        }
        m
    }

    pub fn normalize(self, symbol: u32, key: Key, shift: bool, pass_caps: bool) -> u32 {
        if !self.caps
            || pass_caps
            || !keysym(key, false).is_some_and(|n| (97..=122).contains(&n))
            || !matches!(symbol,65..=90 | 97..=122)
        {
            return symbol;
        }
        if shift { symbol & !32 } else { symbol | 32 }
    }
}

#[derive(Clone, Copy)]
enum Change {
    Modifier,
    Special { symbol: u32, down: bool, solo: bool },
    // Preserve the keypad location, direction and dead-key indication only.
    // The observer never retains its virtual key, scan code or character.
    Boundary { down: bool, location: Location },
    // Observe only the paste action. Its key and modifiers come from the
    // separate shortcut observer after both frames have been drained.
    PasteBoundary(Location),
    FoldedPaste(Key, Modifiers, Location),
}
#[derive(Clone, Copy)]
struct Step(Side, Change);

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Location {
    #[default]
    Main,
    Keypad,
    // With NumLock off, VK_CLEAR is forwarded as a special key. Winit
    // also reports its physical Numpad5 to egui as a second, printable 5.
    ClearEcho,
    // egui has no Key for KP_Multiply. An unmodified press can echo as
    // Text, while Ctrl prevents that Text event entirely.
    MultiplyEcho,
    // WM_(SYS)DEADCHAR supplies no printable text for this press. Ignore
    // egui's physical-key fallback and preserve the next composed text.
    DeadEcho,
    // VK_PROCESSKEY means the Windows IME owns the physical key.
    ProcessEcho,
}

#[derive(Default)]
pub(super) struct Frame {
    steps: VecDeque<Step>,
    pub side: Side,
    pub location: Location,
    pub matched: bool,
    overflow: bool,
}

impl Frame {
    /// egui-winit emits neither KeyDown nor Paste when Windows supplies
    /// no text. Pair the separate shortcut records with their original
    /// boundary so a later Ctrl/Shift release cannot overtake the press.
    pub fn recover_paste(&mut self, events: &[Event], shortcuts: &mut clipboard_keys::Frame) {
        if self.steps.is_empty()
            || events.iter().any(|event| {
                matches!(
                    event,
                    Event::Paste(_)
                        | Event::WindowFocused(false)
                        | Event::Ime(_)
                        | Event::Key {
                            key: Key::V | Key::Insert,
                            pressed: true,
                            ..
                        }
                )
            })
        {
            return;
        }
        for Step(_, change) in &mut self.steps {
            if let Change::PasteBoundary(location) = *change
                && let Some((key, local)) = shortcuts.take(Key::V)
            {
                *change = Change::FoldedPaste(key, local, location);
            }
        }
    }

    /// Match only the next optional echo. A real shortcut, a main-row
    /// key and an IME commit can produce the very same character.
    pub fn next_location(&self) -> Option<Location> {
        self.steps.iter().find_map(|Step(_, change)| match change {
            Change::Boundary { location, .. } => Some(*location),
            _ => None,
        })
    }
}

/// Only mark physical keys mapped by both winit 0.30 and egui-winit
/// 0.33. A process event with no fallback must not consume the next real
/// key. Classify the message in place, retaining neither scan nor text.
fn process_fallback(flags: isize) -> bool {
    let code = flags >> 16 & 0xff;
    if flags & (1 << 24) != 0 {
        // Extended Enter, divide and the navigation block.
        matches!(code, 0x1c | 0x35 | 0x47..=0x49 | 0x4b | 0x4d | 0x4f..=0x53)
    } else {
        // Printable area, editing keys, function keys and numeric keypad.
        matches!(code, 0x01..=0x1c | 0x1e..=0x29 | 0x2b..=0x35 | 0x39
            | 0x3b..=0x44 | 0x47..=0x52 | 0x57 | 0x58 | 0x64..=0x6e | 0x76)
    }
}

fn keypad_location(vk: u16, flags: isize) -> bool {
    let extended = flags & (1 << 24) != 0;
    match vk {
        VK_NUMPAD0..=VK_DIVIDE | VK_OEM_NEC_EQUAL => true,
        VK_RETURN => extended,
        VK_HOME | VK_END | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT
        | VK_INSERT | VK_DELETE => !extended && matches!(flags >> 16 & 0xff, 0x47..=0x53),
        _ => false,
    }
}

/// Match noVNC's DOMKeyTable at location 3. Use the layout-dependent
/// symbol already supplied by egui, including the locale's decimal mark.
pub(super) fn keypad_symbol(symbol: u32) -> Option<u32> {
    match symbol {
        0x2a..=0x39 | 0x3d => Some(0xff80 + symbol),
        0xff0d => Some(0xff8d),
        0xff50..=0xff57 => Some(symbol + 0x45),
        0xff63 => Some(0xff9e),
        0xffff => Some(0xff9f),
        _ => None,
    }
}

pub(super) fn keypad_key(key: Key) -> bool {
    // Reject location hints that cannot match this egui event. A hidden
    // system shortcut might have generated no egui event at all.
    matches!(
        key,
        Key::Num0
            | Key::Num1
            | Key::Num2
            | Key::Num3
            | Key::Num4
            | Key::Num5
            | Key::Num6
            | Key::Num7
            | Key::Num8
            | Key::Num9
            | Key::Plus
            | Key::Minus
            | Key::Period
            | Key::Comma
            | Key::Slash
            | Key::Equals
            | Key::Enter
            | Key::Insert
            | Key::Delete
            | Key::ArrowDown
            | Key::ArrowLeft
            | Key::ArrowRight
            | Key::ArrowUp
            | Key::Home
            | Key::End
            | Key::PageDown
            | Key::PageUp
    )
}

// egui may omit a physical identity for the keypad decimal key. NumLock
// can change before release. Keep this slot independent of the main keys.
fn keypad_slot(key: Key) -> Key {
    match key {
        Key::Insert => Key::Num0,
        Key::End => Key::Num1,
        Key::ArrowDown => Key::Num2,
        Key::PageDown => Key::Num3,
        Key::ArrowLeft => Key::Num4,
        Key::ArrowRight => Key::Num6,
        Key::Home => Key::Num7,
        Key::ArrowUp => Key::Num8,
        Key::PageUp => Key::Num9,
        Key::Delete | Key::Comma => Key::Period,
        other => other,
    }
}

#[derive(Default)]
struct Pending {
    owner: isize,
    // Bound to the captured viewer. All Win32 reads are gated again at
    // message delivery, even before the next egui update sees revocation.
    authority: Option<SessionControl>,
    frame: Frame,
    current: Side,
    ctrl_since: Option<u32>,
    // The IME may consume the paste down without producing an egui
    // event, then report an ordinary V release after composition.
    ime_paste: bool,
    layout_keys: language::LayoutKeys,
    // A WM_(SYS)KEYDOWN and the corresponding WM_(SYS)DEADCHAR can
    // straddle a repaint. Keep no identity or text across that boundary.
    awaiting_translation: bool,
}

impl Pending {
    fn push(&mut self, change: Change) {
        if self.frame.steps.len() >= MAX_EVENTS {
            // Recover by releasing all transient state; never leave a key down.
            self.frame.overflow = true;
        } else {
            self.frame.steps.push_back(Step(self.current, change));
        }
    }

    fn observe_captured(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM, time: u32) {
        if self
            .authority
            .as_ref()
            .is_some_and(SessionControl::accepts_keyboard_input)
        {
            self.message(msg, wparam, lparam, time);
        } else {
            // Do not carry earlier edges across a disabled interval.
            self.frame = Frame {
                overflow: true,
                ..Default::default()
            };
            self.ctrl_since = None;
            self.ime_paste = false;
            self.awaiting_translation = false;
            self.layout_keys = Default::default();
            self.current = Side::default();
        }
    }

    fn message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM, time: u32) {
        if matches!(msg, WM_DEADCHAR | WM_SYSDEADCHAR) {
            // Only the message type matters. Do not inspect the
            // translated accent, scan code or message flags.
            self.dead();
        } else {
            let vk = wparam as u16;
            let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            self.observe_layout(vk, down, lparam, time, language::current(vk, down));
        }
    }

    fn dead(&mut self) {
        if !std::mem::take(&mut self.awaiting_translation) {
            return;
        }
        if let Some(Step(
            _,
            Change::Boundary {
                down: true,
                location: location @ Location::Main,
            },
        )) = self.frame.steps.back_mut()
        {
            *location = Location::DeadEcho;
        } else if self.frame.steps.is_empty() {
            // Winit waits for WM_DEADCHAR before dispatching the event.
            self.push(Change::Boundary {
                down: true,
                location: Location::DeadEcho,
            });
        }
    }

    #[cfg(test)]
    fn observe(&mut self, vk: u16, down: bool, flags: isize, time: u32) {
        self.observe_layout(vk, down, flags, time, 0);
    }

    fn observe_layout(&mut self, vk: u16, down: bool, flags: isize, time: u32, language: u16) {
        self.awaiting_translation = false;
        let extended = flags & (1 << 24) != 0;
        let repeat = down && flags & (1 << 30) != 0;
        let ctrl_since = self.ctrl_since.take();
        let side = match vk {
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => {
                Some((SHIFT_BIT, vk == VK_RSHIFT || flags >> 16 & 0xff == 0x36))
            }
            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => {
                Some((CTRL_BIT, vk == VK_RCONTROL || extended))
            }
            VK_LWIN | VK_RWIN => Some((WIN_BIT, vk == VK_RWIN)),
            VK_MENU | VK_LMENU | VK_RMENU => Some((ALT_BIT, vk == VK_RMENU || extended)),
            _ => None,
        };
        if let Some((bit, right)) = side {
            if repeat {
                return;
            }
            if bit == CTRL_BIT && !right && down {
                self.ctrl_since = Some(time);
            }
            if bit == ALT_BIT && right {
                self.current.altgr = down && ctrl_since.is_some_and(|t| time.wrapping_sub(t) < 50);
                if self.current.altgr {
                    // Windows sends a fake LCtrl just before RAlt on AltGr.
                    self.current.left &= !CTRL_BIT;
                    if matches!(self.frame.steps.back(), Some(Step(_, Change::Modifier))) {
                        self.frame.steps.pop_back();
                    }
                }
            }
            let double_shift =
                bit == SHIFT_BIT && self.current.left & self.current.right & SHIFT_BIT != 0;
            if bit == SHIFT_BIT && down {
                self.current.released_shifts = false;
            }
            let bits = if right {
                &mut self.current.right
            } else {
                &mut self.current.left
            };
            if down {
                *bits |= bit;
            } else {
                *bits &= !bit;
            }
            self.push(Change::Modifier);
            if double_shift && !down {
                // Windows can omit one of two Shift releases. Preserve
                // the reported key's order, then release the other just
                // as the original viewer does on Windows.
                self.current.left &= !SHIFT_BIT;
                self.current.right &= !SHIFT_BIT;
                self.current.released_shifts = true;
                self.push(Change::Modifier);
            }
            return;
        }
        if self.conversion(vk, down, flags, language) {
            return;
        }
        let symbol = match vk {
            VK_PROCESSKEY => {
                // egui-winit falls back to physical V (scan 0x2f). In
                // combination with Ctrl it requests a local paste. Keep
                // only whether the IME handled that action.
                if !extended && flags >> 16 & 0xff == 0x2f {
                    self.ime_paste = down && self.current.local().ctrl;
                }
                if process_fallback(flags) {
                    self.push(Change::Boundary {
                        down,
                        location: Location::ProcessEcho,
                    });
                }
                return;
            }
            VK_CAPITAL => CAPS,
            VK_SCROLL => 0xff14,
            VK_NUMLOCK => 0xff7f,
            VK_APPS => 0xff67,
            VK_HELP => 0xff6a,
            VK_SELECT => 0xff60,
            VK_EXECUTE => 0xff62,
            // Browser Back already arrives as an egui Key.
            VK_BROWSER_FORWARD => 0x1008ff27,
            VK_BROWSER_REFRESH => 0x1008ff29,
            VK_BROWSER_STOP => 0x1008ff28,
            VK_BROWSER_SEARCH => 0x1008ff1b,
            VK_BROWSER_FAVORITES => 0x1008ff30,
            VK_BROWSER_HOME => 0x1008ff18,
            VK_LAUNCH_MAIL => 0x1008ff19,
            VK_LAUNCH_MEDIA_SELECT => 0x1008ff32,
            VK_LAUNCH_APP1 => 0x1008ff33,
            VK_LAUNCH_APP2 => 0x1008ff1d,
            VK_SNAPSHOT => 0xff61,
            VK_PAUSE => 0xff13,
            VK_CLEAR => 0xff9d,
            VK_MULTIPLY => KP_MULTIPLY,
            VK_CANCEL => 0xff69,
            VK_VOLUME_MUTE => 0x1008ff12,
            VK_VOLUME_DOWN => 0x1008ff11,
            VK_VOLUME_UP => 0x1008ff13,
            VK_MEDIA_PREV_TRACK => 0x1008ff16,
            VK_MEDIA_NEXT_TRACK => 0x1008ff17,
            VK_MEDIA_STOP => 0x1008ff15,
            _ => {
                let location = if vk == VK_V && std::mem::take(&mut self.ime_paste) && !down {
                    Location::ProcessEcho
                } else if keypad_location(vk, flags) {
                    Location::Keypad
                } else {
                    Location::Main
                };
                let local = self.current.local();
                if down
                    && ((vk == VK_V && local.ctrl)
                        || (vk == VK_INSERT && local.shift && !local.ctrl))
                {
                    self.push(Change::PasteBoundary(location));
                } else {
                    self.awaiting_translation = down && location == Location::Main;
                    self.push(Change::Boundary { down, location });
                }
                return;
            }
        };
        if !repeat || symbol == KP_MULTIPLY {
            if symbol == CAPS && down {
                self.current.caps = !self.current.caps;
            }
            self.push(Change::Special {
                symbol,
                down,
                solo: self.current.left | self.current.right == 0,
            });
        }
        if vk == VK_MULTIPLY && down {
            self.push(Change::Boundary {
                down,
                location: Location::MultiplyEcho,
            });
        } else if vk == VK_CLEAR && !extended && flags >> 16 & 0xff == 0x4c {
            self.push(Change::Boundary {
                down,
                location: Location::ClearEcho,
            });
        }
    }

    fn drain(&mut self) -> Frame {
        std::mem::replace(
            &mut self.frame,
            Frame {
                side: self.current,
                ..Frame::default()
            },
        )
    }
}

thread_local! {
    static PENDING:RefCell<Pending>=RefCell::new(Pending::default());
}

#[derive(Default)]
pub(super) struct Capture(isize, #[cfg(test)] Option<Box<RefCell<Pending>>>);

fn observed_message(msg: u32) -> bool {
    matches!(
        msg,
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP | WM_DEADCHAR | WM_SYSDEADCHAR
    )
}

fn focused(hwnd: HWND) -> bool {
    // SAFETY: query handles only. A child control is not the captured viewer.
    unsafe { GetForegroundWindow() == hwnd && GetFocus() == hwnd }
}

impl Capture {
    pub fn activate(&mut self, hwnd: isize, control: &SessionControl) {
        // SAFETY: this HWND belongs to the UI thread calling activate.
        if self.0 == 0
            && hwnd != 0
            && control.accepts_keyboard_input()
            && focused(hwnd as _)
            && unsafe { SetWindowSubclass(hwnd as _, Some(observer), 2, 0) != 0 }
        {
            let current = Side::read();
            PENDING.with(|slot| {
                *slot.borrow_mut() = Pending {
                    owner: hwnd,
                    authority: Some(control.clone()),
                    current,
                    frame: Frame {
                        side: current,
                        ..Frame::default()
                    },
                    ..Pending::default()
                }
            });
            self.0 = hwnd;
        }
    }
    #[cfg(test)]
    pub(super) fn accepts_multiply(control: &SessionControl) -> bool {
        let mut pending = Pending {
            authority: Some(control.clone()),
            ..Default::default()
        };
        pending.observe_captured(WM_KEYDOWN, WPARAM::from(VK_MULTIPLY), 0, 0);
        !pending.frame.steps.is_empty()
    }
    // Drive the same limited metadata reducer as the HWND callback,
    // with no hook, window handle or operating-system keystrokes.
    #[cfg(test)]
    pub(super) fn simulate(
        &mut self,
        vk: u16,
        down: bool,
        right: bool,
        repeat: bool,
        time: u32,
    ) -> Modifiers {
        let flags = (isize::from(right) << 24) | (isize::from(repeat) << 30);
        self.simulate_flags(vk, down, flags, time)
    }
    #[cfg(test)]
    pub(super) fn simulate_flags(
        &mut self,
        vk: u16,
        down: bool,
        flags: isize,
        time: u32,
    ) -> Modifiers {
        assert_eq!(self.0, 0);
        let mut pending = self.1.get_or_insert_with(Default::default).borrow_mut();
        pending.observe(vk, down, flags, time);
        pending.current.local()
    }
    #[cfg(test)]
    pub(super) fn simulate_layout(&mut self, vk: u16, down: bool, flags: isize, language: u16) {
        assert_eq!(self.0, 0);
        let mut pending = self.1.get_or_insert_with(Default::default).borrow_mut();
        pending.observe_layout(vk, down, flags, 0, language);
    }

    #[cfg(test)]
    pub(super) fn simulate_dead(&mut self, system: bool) {
        assert_eq!(self.0, 0);
        let msg = if system { WM_SYSDEADCHAR } else { WM_DEADCHAR };
        if observed_message(msg) {
            let mut pending = self.1.get_or_insert_with(Default::default).borrow_mut();
            pending.message(msg, 0, 0, 0);
        }
    }
    pub fn drain(&self) -> Frame {
        #[cfg(test)]
        if let Some(pending) = self.1.as_ref() {
            return pending.borrow_mut().drain();
        }
        if self.0 == 0 || !focused(self.0 as _) {
            return Frame::default();
        }
        PENDING.with(|slot| {
            let mut pending = slot.borrow_mut();
            if pending.owner == self.0 {
                pending.drain()
            } else {
                Frame::default()
            }
        })
    }
}

fn clear(owner: isize) {
    let _ = PENDING.try_with(|slot| {
        if let Ok(mut pending) = slot.try_borrow_mut()
            && pending.owner == owner
        {
            *pending = Pending::default();
        }
    });
}
impl Drop for Capture {
    fn drop(&mut self) {
        if self.0 != 0 {
            clear(self.0);
            // SAFETY: removing an observer already detached at focus loss is a no-op.
            unsafe {
                RemoveWindowSubclass(self.0 as _, Some(observer), 2);
            }
        }
    }
}

unsafe extern "system" fn observer(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: window-thread callback, no application pointers or global
    // interception. Always pass every message to the previous procedure.
    unsafe {
        if matches!(msg, WM_KILLFOCUS | WM_NCDESTROY) {
            clear(hwnd as isize);
            RemoveWindowSubclass(hwnd, Some(observer), id);
        } else if observed_message(msg) && focused(hwnd) {
            let _ = PENDING.try_with(|slot| {
                if let Ok(mut state) = slot.try_borrow_mut()
                    && state.owner == hwnd as isize
                {
                    state.observe_captured(msg, wparam, lparam, GetMessageTime() as u32);
                }
            });
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

#[derive(Default)]
pub(super) struct SpecialKeys {
    pub capture: Capture,
    pub composing: bool,
    // Studio counts a locally consumed Caps Lock as held for clipboard
    // eligibility, but never owes a Caps keyup to the remote host.
    consumed_caps: bool,
    // Only egui's active physical key slots. Studio counts a dead
    // accent as held for shortcut eligibility, but sends no keyup.
    pub(super) dead: BTreeSet<Key>,
    held: BTreeSet<u32>,
    keypad: BTreeMap<Key, u32>,
}

impl SpecialKeys {
    pub fn is_empty(&self) -> bool {
        !self.consumed_caps
            && self.dead.is_empty()
            && self.held.is_empty()
            && self.keypad.is_empty()
    }
    pub fn press_keypad(&mut self, identity: Key, symbol: u32) -> u32 {
        let mapped = keypad_symbol(symbol).unwrap_or(symbol);
        *self.keypad.entry(keypad_slot(identity)).or_insert(mapped)
    }
    pub fn release_keypad(&mut self, identity: Key) -> Option<u32> {
        let slot = keypad_slot(identity);
        self.keypad
            .remove(&slot)
            .or_else(|| (slot == Key::Num5 && self.held.remove(&0xff9d)).then_some(0xff9d))
    }
    pub fn forget_unsent(&mut self) {
        self.consumed_caps = false;
        self.dead.clear();
        self.keypad.clear();
        self.held.clear();
    }
    /// The IME may consume the physical keyup. Keep observing this HWND
    /// so the next shortcut after composition still has left/right identity.
    pub fn release_held(&mut self, send: &mut impl FnMut(Output<'_>) -> bool) {
        self.consumed_caps = false;
        self.dead.clear();
        for symbol in std::mem::take(&mut self.keypad).into_values() {
            send(Output::Key(symbol, false));
        }
        for symbol in std::mem::take(&mut self.held) {
            send(Output::Key(symbol, false));
        }
    }
    pub fn release(&mut self, send: &mut impl FnMut(Output<'_>) -> bool) {
        self.release_held(send);
        self.capture = Capture::default();
        self.composing = false;
    }
}

/// These logical shortcuts have no physical key in egui's folded event.
/// Distinguish them from a held physical C/X/V in another layout.
pub(super) fn folded_identity(key: Key) -> Key {
    match key {
        Key::C => Key::Copy,
        Key::X => Key::Cut,
        Key::V => Key::Paste,
        other => other,
    }
}

impl RemoteInput {
    pub(super) fn folded_press(
        &mut self,
        send: &mut impl FnMut(Output<'_>) -> bool,
        sync: &mut impl FnMut(ClipboardAction) -> bool,
        sync_clipboard: bool,
        key: Key,
        keypad: bool,
    ) {
        let Some(symbol) = keysym(key, self.mods.shift || self.mods.right & 1 != 0) else {
            return;
        };
        if keypad
            && matches!(key, Key::Insert | Key::Delete)
            && let Some(s) = self.studio.as_mut()
        {
            let mapped = s.keys.press_keypad(key, symbol);
            send(Output::Key(mapped, true));
            return;
        }
        if key == Key::V {
            self.paste_pending_release = true;
        }
        self.press(
            send,
            sync,
            sync_clipboard,
            Some(folded_identity(key)),
            symbol,
        );
    }

    pub(super) fn native_keys(
        &mut self,
        frame: &mut Frame,
        before: Option<(bool, Location)>,
        options: &InputOptions,
        send: &mut impl FnMut(Output<'_>) -> bool,
        sync: &mut impl FnMut(ClipboardAction) -> bool,
    ) -> Option<bool> {
        if frame.overflow {
            *frame = Frame::default();
            self.release_with(send);
            return None;
        }
        frame.location = Location::Main;
        frame.matched = false;
        while let Some(Step(side, change)) = frame.steps.pop_front() {
            frame.side = side;
            let change = match change {
                Change::PasteBoundary(location) => Change::Boundary {
                    down: true,
                    location,
                },
                other => other,
            };
            if let Change::Boundary { down, location } = change {
                if before.is_some_and(|(pressed, echo)| {
                    pressed == down
                        && (matches!(location, Location::Main | Location::Keypad)
                            || echo == location)
                }) {
                    frame.location = location;
                    frame.matched = true;
                    // egui does not carry Win. The frame-end key state may
                    // already describe a later shortcut in this same batch.
                    return Some(side.local().mac_cmd);
                }
                continue;
            }
            if !self.captured || self.studio.as_ref().is_none_or(|s| s.keys.composing) {
                continue;
            }
            if let Change::FoldedPaste(key, local, location) = change {
                self.modifiers(send, side.mapped(options.layout, local, false));
                self.folded_press(
                    send,
                    sync,
                    options.sync_clipboard,
                    key,
                    location == Location::Keypad,
                );
                continue;
            }
            if options.send_modifiers {
                self.modifiers(send, side.mapped(options.layout, side.local(), false));
            }
            let Some(s) = self.studio.as_mut() else {
                continue;
            };
            if let Change::Special { symbol, down, solo } = change {
                if down {
                    if s.keys.held.contains(&symbol)
                        && symbol != KP_MULTIPLY
                        && !language::repeats(symbol)
                    {
                        continue;
                    }
                    if symbol == CAPS && !s.config.caps_lock_passthrough {
                        if solo
                            && self.pressed.is_empty()
                            && s.keys.is_empty()
                            && s.waiting_paste_key.is_none()
                        {
                            studio::send_chord(&[CONTROL, 32], send);
                        }
                        s.keys.consumed_caps = true;
                    } else {
                        s.keys.held.insert(symbol);
                        send(Output::Key(symbol, true));
                    }
                } else if symbol == CAPS && s.keys.consumed_caps {
                    s.keys.consumed_caps = false;
                } else if s.keys.held.remove(&symbol) {
                    send(Output::Key(symbol, false));
                } else if symbol == 0xff9d
                    && let Some(held) = s.keys.release_keypad(Key::Num5)
                {
                    // NumLock changed between Numpad5 and Clear.
                    send(Output::Key(held, false));
                }
            }
        }
        None
    }
}

// Core queues bounded strings. Keep UTF-8, surrogate-sized codepoints and
// CRLF pairs intact, and stop on the first failed enqueue.
pub(super) fn text_chunks(mut text: &str, send: &mut impl FnMut(Output<'_>) -> bool) {
    while !text.is_empty() {
        let mut end = text.char_indices().nth(4096).map_or(text.len(), |(i, _)| i);
        if text[..end].ends_with('\r') && text[end..].starts_with('\n') {
            end -= 1;
        }
        if !send(Output::Text(&text[..end])) {
            break;
        }
        text = &text[end..];
    }
}

#[cfg(test)]
pub(super) fn special_edge(vk: u16, down: bool) -> Frame {
    let mut pending = Pending::default();
    pending.observe(vk, down, 0, 0);
    pending.drain()
}

#[cfg(test)]
pub(super) fn fixture(vk: u16, right: bool) -> Frame {
    let mut pending = Pending::default();
    let flags = if right { 1 << 24 } else { 0 };
    pending.observe(vk, true, flags, 0);
    pending.observe(vk, true, flags | (1 << 30), 35);
    pending.observe(vk, false, flags, 50);
    pending.drain()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{COMMAND, OPTION, SHIFT, StudioControls};
    fn input(pass: bool) -> RemoteInput {
        let mut input = RemoteInput {
            captured: true,
            ..RemoteInput::default()
        };
        input.set_studio(StudioControls {
            caps_lock_passthrough: pass,
            ..StudioControls::default()
        });
        input
    }
    fn events(
        input: &mut RemoteInput,
        frame: &mut Frame,
        layout: ModifierLayout,
    ) -> Vec<(u32, bool)> {
        let mut result = Vec::new();
        input.native_keys(
            frame,
            None,
            &InputOptions {
                read_only: false,
                blocked: false,
                layout,
                reverse_scroll: false,
                sync_clipboard: true,
                send_modifiers: true,
                fullscreen: false,
            },
            &mut |event| {
                let Output::Key(key, down) = event else {
                    panic!("unexpected event");
                };
                result.push((key, down));
                true
            },
            &mut |_| panic!("unexpected clipboard action"),
        );
        result
    }

    #[test]
    fn every_layout_preserves_both_sides_and_dual_shift_releases() {
        for layout in ModifierLayout::MAPPINGS {
            let mut input = input(false);
            for (vk, role) in [VK_CONTROL, VK_LWIN, VK_MENU]
                .into_iter()
                .zip(layout.as_str().bytes())
            {
                let mut p = Pending::default();
                let right = if vk == VK_LWIN { VK_RWIN } else { vk };
                p.observe(vk, true, 0, 0);
                p.observe(right, true, 1 << 24, 55);
                p.observe(vk, false, 0, 65);
                p.observe(right, false, 1 << 24, 75);
                let k = match role {
                    b'c' => CONTROL,
                    b'm' => COMMAND,
                    _ => OPTION,
                };
                assert_eq!(
                    events(&mut input, &mut p.drain(), layout),
                    [(k, true), (k + 1, true), (k, false), (k + 1, false)]
                );
            }
            let mut p = Pending::default();
            p.observe(VK_SHIFT, true, 0x36 << 16, 0);
            p.observe(VK_SHIFT, false, 0x36 << 16, 20);
            assert_eq!(
                events(&mut input, &mut p.drain(), layout),
                [(SHIFT + 1, true), (SHIFT + 1, false)]
            );
        }
    }

    #[test]
    fn altgr_merges_only_immediately_adjacent_ctrl_and_right_alt_under_fifty_ms() {
        for gap in [0_u32, 49, 50, 51] {
            let mut p = Pending::default();
            let mut input = input(false);
            p.observe(VK_CONTROL, true, 0, u32::MAX - 10);
            p.observe(VK_MENU, true, 1 << 24, (u32::MAX - 10).wrapping_add(gap));
            p.observe(VK_MENU, false, 1 << 24, 100);
            p.observe(VK_CONTROL, false, 0, 120);
            let out = events(&mut input, &mut p.drain(), ModifierLayout::WINDOWS);
            if gap < 50 {
                assert_eq!(out, [(0xfe03, true), (0xfe03, false)]);
            } else {
                assert_eq!(
                    out,
                    [
                        (COMMAND, true),
                        (OPTION + 1, true),
                        (OPTION + 1, false),
                        (COMMAND, false)
                    ]
                );
            }
        }
    }

    #[test]
    fn caps_lock_maps_only_a_solo_first_down_and_normalizes_the_local_led() {
        for pass in [true, false] {
            let mut input = input(pass);
            let mut p = Pending::default();
            p.observe(VK_CAPITAL, true, 0, 0);
            p.observe(VK_CAPITAL, true, 1 << 30, 100);
            p.observe(VK_CAPITAL, false, 0, 200);
            let out = events(&mut input, &mut p.drain(), ModifierLayout::WINDOWS);
            if pass {
                assert_eq!(out, [(CAPS, true), (CAPS, false)]);
            } else {
                assert_eq!(
                    out,
                    [(CONTROL, true), (32, true), (32, false), (CONTROL, false)]
                );
            }
            assert_eq!(
                p.current.normalize(65, Key::A, false, pass),
                if pass { 65 } else { 97 }
            );
            assert_eq!(
                p.current.normalize(97, Key::A, true, pass),
                if pass { 97 } else { 65 }
            );
            assert_eq!(p.current.normalize(65, Key::Num1, false, pass), 65);
        }
        let mut p = Pending::default();
        p.observe(VK_SHIFT, true, 0, 0);
        p.observe(VK_CAPITAL, true, 0, 50);
        p.observe(VK_CAPITAL, false, 0, 100);
        p.observe(VK_SHIFT, false, 0, 150);
        assert_eq!(
            events(&mut input(false), &mut p.drain(), ModifierLayout::WINDOWS),
            [(SHIFT, true), (SHIFT, false)]
        );
    }

    #[test]
    fn special_keys_remember_the_down_mapping_and_overflow_releases() {
        let mut input = input(true);
        let mut p = Pending::default();
        p.observe(VK_CAPITAL, true, 0, 0);
        p.observe(VK_APPS, true, 0, 1);
        assert_eq!(
            events(&mut input, &mut p.drain(), ModifierLayout::WINDOWS),
            [(CAPS, true), (0xff67, true)]
        );
        input.set_studio(StudioControls::default());
        p.observe(VK_CAPITAL, false, 0, 5);
        assert_eq!(
            events(&mut input, &mut p.drain(), ModifierLayout::WINDOWS),
            [(CAPS, false)]
        );
        for n in 0..150 {
            p.observe(VK_F6, true, 0, n);
        }
        assert_eq!(
            events(&mut input, &mut p.drain(), ModifierLayout::WINDOWS),
            [(0xff67, false)]
        );
        assert!(!input.captured);
    }

    #[test]
    fn composition_chunks_never_split_newlines_or_utf8_scalars_and_stop_on_error() {
        let text = format!("{}\r\n🙂{}", "汉".repeat(4095), "ä".repeat(5000));
        let mut chunks = Vec::new();
        text_chunks(&text, &mut |event| {
            let Output::Text(s) = event else { panic!() };
            chunks.push(s.to_owned());
            true
        });
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|s| s.chars().count() <= 4096));
        assert!(chunks[1].starts_with("\r\n🙂"));
        assert_eq!(chunks.concat(), text);
        let mut count = 0;
        text_chunks(&text, &mut |_| {
            count += 1;
            false
        });
        assert_eq!(count, 1);
    }
}
