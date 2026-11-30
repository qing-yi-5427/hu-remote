use std::collections::BTreeMap;

use crate::clipboard::Clipboard;
use ard_core::SessionControl;
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};

pub const SHIFT: u32 = 0xffe1;
pub const CONTROL: u32 = 0xffe3;
pub const OPTION: u32 = 0xffe9;
pub const COMMAND: u32 = 0xffeb;

#[derive(Default)]
pub struct RemoteInput {
    pressed: BTreeMap<Key, u32>,
    mods: Modifiers,
    buttons: u8,
    position: Option<(u16, u16)>,
    scroll: Vec2,
    captured: bool,
    paste_pending_release: bool,
}

impl RemoteInput {
    pub fn release(&mut self, control: &SessionControl, mac_shortcuts: bool) {
        for symbol in std::mem::take(&mut self.pressed).into_values() {
            let _ = control.key(symbol, false);
        }
        if self.buttons != 0 {
            self.buttons = 0;
            if let Some((x, y)) = self.position {
                let _ = control.pointer(x, y, 0);
            }
        }
        self.modifiers(control, Modifiers::NONE, mac_shortcuts);
        self.captured = false;
        self.paste_pending_release = false;
        self.scroll = Vec2::ZERO;
    }

    fn modifiers(&mut self, control: &SessionControl, next: Modifiers, mac_shortcuts: bool) {
        for (before, after, symbol) in [
            (self.mods.shift, next.shift, SHIFT),
            (
                self.mods.ctrl,
                next.ctrl,
                if mac_shortcuts { COMMAND } else { CONTROL },
            ),
            (self.mods.alt, next.alt, OPTION),
            (
                self.mods.mac_cmd && !self.mods.ctrl,
                next.mac_cmd && !next.ctrl,
                COMMAND,
            ),
        ] {
            if before != after {
                let _ = control.key(symbol, after);
            }
        }
        self.mods = next;
    }

    pub fn chord(
        &mut self,
        control: &SessionControl,
        mac_shortcuts: bool,
        modifiers: &[u32],
        symbol: u32,
    ) {
        self.release(control, mac_shortcuts);
        for &modifier in modifiers {
            let _ = control.key(modifier, true);
        }
        tap(control, symbol);
        for &modifier in modifiers.iter().rev() {
            let _ = control.key(modifier, false);
        }
    }

    pub fn process(
        &mut self,
        ctx: &egui::Context,
        control: &SessionControl,
        screen: &Screen,
        options: &InputOptions,
        clipboard: &mut Clipboard,
    ) {
        let (events, current_mods, focused, hover) = ctx.input(|input| {
            (
                input.raw.events.clone(),
                input.modifiers,
                input.focused,
                input.pointer.hover_pos(),
            )
        });
        if !focused || options.read_only || options.blocked {
            self.release(control, options.mac_shortcuts);
            return;
        }
        let mut pointer_motion = None;
        let mut ignore_text = None;
        let mut pointer = None;
        // Collapse sequential motion without moving a press, release, or wheel event out of order.
        for (index, event) in events.iter().enumerate() {
            if let Event::PointerMoved(pos) = event {
                pointer = Some(*pos);
                if screen.contains(*pos) || self.buttons != 0 {
                    pointer_motion = Some(screen.map(*pos));
                }
                continue;
            }
            if let Some(position) = pointer_motion.take() {
                self.set_pointer(control, position, false);
            }
            match event {
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    pointer = Some(*pos);
                    let bit = match button {
                        PointerButton::Primary => 1,
                        PointerButton::Middle => 2,
                        PointerButton::Secondary => 4,
                        PointerButton::Extra1 => 128,
                        PointerButton::Extra2 => 0,
                    };
                    if *pressed && screen.contains(*pos) {
                        self.captured = true;
                        self.modifiers(control, *modifiers, options.mac_shortcuts);
                        self.buttons |= bit;
                        self.set_pointer(control, screen.map(*pos), true);
                    } else if !pressed && self.buttons & bit != 0 {
                        self.buttons &= !bit;
                        self.set_pointer(control, screen.map(*pos), true);
                    } else if *pressed && !screen.contains(*pos) {
                        self.release(control, options.mac_shortcuts);
                    }
                }
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } => {
                    if let Some(pos) = pointer.or(hover).filter(|&pos| screen.contains(pos)) {
                        self.modifiers(control, *modifiers, options.mac_shortcuts);
                        let multiplier = match unit {
                            egui::MouseWheelUnit::Point => 1.0 / 24.0,
                            egui::MouseWheelUnit::Line => 1.0,
                            egui::MouseWheelUnit::Page => 6.0,
                        };
                        self.scroll += *delta * multiplier;
                        let x = self.scroll.x.trunc().clamp(-48.0, 48.0) as i16;
                        let y = self.scroll.y.trunc().clamp(-48.0, 48.0) as i16;
                        self.scroll = Vec2::new(self.scroll.x.fract(), self.scroll.y.fract());
                        if x != 0 || y != 0 {
                            let (px, py) = screen.map(pos);
                            let _ = control.scroll(px, py, x, y);
                        }
                    }
                }
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    modifiers,
                    ..
                } if self.captured => {
                    if (*key == Key::F11 || (*key == Key::F10 && options.fullscreen))
                        && modifiers.is_none()
                    {
                        continue;
                    }
                    self.modifiers(control, *modifiers, options.mac_shortcuts);
                    let identity = physical_key.unwrap_or(*key);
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
                        if single_symbol.is_some() {
                            ignore_text = Some(index + 1);
                        }
                        let symbol = match following_text {
                            Some(_) => single_symbol.map(unicode),
                            None => keysym(*key, modifiers.shift),
                        };
                        if let Some(symbol) = symbol {
                            if let Some(previous) = self
                                .pressed
                                .insert(identity, symbol)
                                .filter(|&previous| previous != symbol)
                            {
                                let _ = control.key(previous, false);
                            }
                            let _ = control.key(symbol, true);
                        }
                    } else {
                        if let Some(symbol) = self.pressed.remove(&identity) {
                            let _ = control.key(symbol, false);
                        } else if *key == Key::V && modifiers.ctrl && !self.paste_pending_release {
                            // The desktop integration omits Paste when Windows has no text.
                            tap(control, u32::from(b'v'));
                        }
                        if *key == Key::V {
                            self.paste_pending_release = false;
                        }
                    }
                }
                Event::Text(text) if self.captured && ignore_text != Some(index) => {
                    let _ = control.type_text(text);
                }
                Event::Ime(egui::ImeEvent::Commit(text)) if self.captured => {
                    let _ = control.type_text(text);
                }
                Event::Copy | Event::Cut | Event::Paste(_) if self.captured => {
                    self.modifiers(control, current_mods, options.mac_shortcuts);
                    let symbol = match event {
                        Event::Copy => b'c',
                        Event::Cut => b'x',
                        _ => b'v',
                    };
                    if symbol == b'v' {
                        self.paste_pending_release = true;
                        if options.sync_clipboard && options.mac_shortcuts {
                            clipboard.paste(control);
                        }
                    }
                    let modifier = if options.mac_shortcuts {
                        COMMAND
                    } else {
                        CONTROL
                    };
                    let temporary = !self.mods.ctrl;
                    if temporary {
                        let _ = control.key(modifier, true);
                    }
                    tap(control, u32::from(symbol));
                    if temporary {
                        let _ = control.key(modifier, false);
                    }
                    if symbol != b'v'
                        && options.sync_clipboard
                        && options.mac_shortcuts
                        && !current_mods.alt
                        && !current_mods.shift
                    {
                        clipboard.copied_on_mac(ctx, control);
                    }
                }
                Event::WindowFocused(false) => self.release(control, options.mac_shortcuts),
                _ => {}
            }
        }
        if let Some(position) = pointer_motion {
            self.set_pointer(control, position, false);
        }
        if self.captured && options.send_modifiers {
            self.modifiers(control, current_mods, options.mac_shortcuts);
        }
    }

    fn set_pointer(&mut self, control: &SessionControl, position: (u16, u16), force: bool) {
        if force || self.position != Some(position) {
            self.position = Some(position);
            let _ = control.pointer(position.0, position.1, self.buttons);
        }
    }
}

pub struct InputOptions {
    pub read_only: bool,
    pub blocked: bool,
    pub mac_shortcuts: bool,
    pub sync_clipboard: bool,
    pub send_modifiers: bool,
    pub fullscreen: bool,
}

pub struct Screen {
    pub image: Rect,
    pub clip: Rect,
    pub width: u16,
    pub height: u16,
}

impl Screen {
    pub fn contains(&self, pos: Pos2) -> bool {
        self.clip.contains(pos)
    }

    pub fn map(&self, pos: Pos2) -> (u16, u16) {
        let relative = (pos - self.image.min) / self.image.size();
        (
            (relative.x * f32::from(self.width))
                .floor()
                .clamp(0.0, f32::from(self.width.saturating_sub(1))) as u16,
            (relative.y * f32::from(self.height))
                .floor()
                .clamp(0.0, f32::from(self.height.saturating_sub(1))) as u16,
        )
    }
}

fn tap(control: &SessionControl, symbol: u32) {
    let _ = control.key(symbol, true);
    let _ = control.key(symbol, false);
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
