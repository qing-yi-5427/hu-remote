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
        if options.read_only || options.blocked {
            self.release(control, options.mac_shortcuts);
            return;
        }
        let clipboard_frame = ctx.input(|input| {
            if !input.focused {
                self.release(control, options.mac_shortcuts);
                return None;
            }
            // Native clipboard access and copy-triggered repaint must run outside
            // the Context lock. Leave the ordinary input burst borrowed.
            let state = (input.modifiers, input.pointer.hover_pos());
            let events = &input.raw.events;
            if events
                .iter()
                .any(|event| matches!(event, Event::Copy | Event::Cut | Event::Paste(_)))
            {
                return Some((events.clone(), state));
            }
            self.process_events(ctx, (events, state), control, screen, options, clipboard);
            None
        });
        if let Some((events, state)) = clipboard_frame {
            self.process_events(ctx, (&events, state), control, screen, options, clipboard);
        }
    }

    fn process_events(
        &mut self,
        ctx: &egui::Context,
        (events, (current_mods, hover)): (&[Event], (Modifiers, Option<Pos2>)),
        control: &SessionControl,
        screen: &Screen,
        options: &InputOptions,
        clipboard: &mut Clipboard,
    ) {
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
                        let (x, y) =
                            wheel_steps(&mut self.scroll, *unit, *delta, options.reverse_scroll);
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
                        if options.sync_clipboard
                            && options.mac_shortcuts
                            && !clipboard.paste(control)
                        {
                            continue;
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
    pub mac_shortcuts: bool,
    pub reverse_scroll: bool,
    pub sync_clipboard: bool,
    pub send_modifiers: bool,
    pub fullscreen: bool,
}

pub struct Screen {
    pub image: Rect,
    pub clip: Rect,
    image_px: Rect,
    clip_px: Rect,
    pixels_per_point: f32,
    source: [u16; 2],
}

impl Screen {
    pub fn place(
        canvas: Rect,
        [width, height]: [u16; 2],
        pixels_per_point: f32,
        actual_size: bool,
        pan_px: &mut Vec2,
    ) -> Option<Self> {
        // Glow rounds its clip edges to device pixels. Fit and hit-test the same area.
        let origin_px = (canvas.min.to_vec2() * pixels_per_point).round();
        let end_px = (canvas.max.to_vec2() * pixels_per_point).round();
        let available_px = end_px - origin_px;
        if available_px.x <= 0.0 || available_px.y <= 0.0 || width == 0 || height == 0 {
            return None;
        }
        let source = egui::vec2(f32::from(width), f32::from(height));
        let size_px = if actual_size {
            source
        } else {
            let fit = (available_px.x / source.x).min(available_px.y / source.y);
            (source * fit).round().clamp(Vec2::splat(1.0), available_px)
        };
        let excess = (size_px - available_px).max(Vec2::ZERO) * 0.5;
        *pan_px = pan_px.clamp(-excess, excess);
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

    pub fn map(&self, pos: Pos2) -> (u16, u16) {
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
