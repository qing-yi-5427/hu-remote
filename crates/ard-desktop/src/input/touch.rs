// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Two independent policies share a bounded contact tracker. Trackpad
//! settings come from desk-controls.js. Direct touch uses the tap, drag,
//! long-press and pinch thresholds in noVNC/core/input/gesturehandler.js
//! and noVNC/core/rfb.js (MPL-2.0, vendor/viewer/LICENSE).
use super::{
    CONTROL, Event, Output, PointerButton, Pos2, RemoteInput, Screen, Vec2, controls, egui, studio,
};
use egui::{MouseWheelUnit, TouchPhase};
use std::time::Duration;

type ContactId = (egui::TouchDeviceId, egui::TouchId);
struct Contact {
    id: ContactId,
    start: Pos2,
    point: Pos2,
}

#[derive(Default)]
pub(super) struct Touch {
    contacts: Vec<Contact>,
    path: Option<Path>,
    inertia: Option<(Vec2, f64)>,
    tap: Option<(f64, u8, Pos2)>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Pending,
    Drag(u8),
    Scroll,
    Pinch,
    Cancelled,
}

struct Path {
    trackpad: bool,
    count: usize,
    start: Pos2,
    last: Pos2,
    start_distance: f32,
    distance: f32,
    initial_scale: f32,
    delta: Vec2,
    began: f64,
    last_at: f64,
    mode: Mode,
    moved: bool,
    classify_at: Option<f64>,
    first_up: Option<f64>,
    fallback_pixels: f32,
}

enum Action {
    Move(Vec2),
    Click(u8),
    Scroll(Option<Pos2>, Vec2),
    Zoom(f32),
    Gesture(usize),
    Tap(Pos2, u8),
    Press(Pos2, u8, Pos2),
    Drag(Pos2),
    Release,
    Pinch(Pos2, f32, i16),
    Finish(bool),
    None,
}

fn centroid(contacts: &[Contact]) -> Pos2 {
    (contacts
        .iter()
        .map(|f| f.point.to_vec2())
        .fold(Vec2::ZERO, |sum, v| sum + v)
        / contacts.len() as f32)
        .to_pos2()
}
fn distance(contacts: &[Contact]) -> f32 {
    if let [a, b] = contacts {
        a.point.distance(b.point)
    } else {
        0.0
    }
}

// egui-winit emits an adjacent synthetic mouse sequence only for the
// primary contact. Ignore that sequence, never the next unrelated click.
pub(super) fn echoes(rest: &[Event], phase: TouchPhase, pos: Pos2) -> usize {
    use TouchPhase::*;
    match (phase, rest) {
        (
            Start,
            [
                Event::PointerMoved(a),
                Event::PointerButton {
                    button: PointerButton::Primary,
                    pressed: true,
                    pos: b,
                    ..
                },
                ..,
            ],
        ) if *a == pos && *b == pos => 2,
        (Move, [Event::PointerMoved(a), ..]) if *a == pos => 1,
        (
            End,
            [
                Event::PointerButton {
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                },
                Event::PointerGone,
                ..,
            ],
        ) => 2,
        (Cancel, [Event::PointerGone, ..]) => 1,
        _ => 0,
    }
}

impl Touch {
    pub fn schedule(&self, ctx: &egui::Context, now: f64) {
        let timer = self.inertia.map(|(_, t)| t).or_else(|| {
            let p = self.path.as_ref()?;
            if p.trackpad || p.mode != Mode::Pending {
                return None;
            }
            if p.count == 1 {
                Some(p.began + 1.0)
            } else {
                p.classify_at
            }
        });
        if let Some(t) = timer {
            ctx.request_repaint_after(Duration::from_secs_f64((t - now).max(0.0)));
        }
    }

    fn tick(&mut self, now: f64) -> Action {
        if let Some((velocity, at)) = self.inertia
            && at <= now
        {
            let delta = velocity * 0.82;
            if delta.length() > 1.0 {
                self.inertia = Some((delta, now + 1.0 / 60.0));
                return Action::Scroll(None, delta);
            }
            self.inertia = None;
        }
        let Some(path) = self.path.as_mut() else {
            return Action::None;
        };
        if path.trackpad || path.mode != Mode::Pending || path.first_up.is_some() {
            return Action::None;
        }
        if path.count == 1 && now >= path.began + 1.0 {
            path.mode = Mode::Drag(4);
            return Action::Press(path.start, 4, path.start);
        }
        if path.classify_at.is_some_and(|deadline| now >= deadline) {
            return path.direct(&self.contacts, now, true);
        }
        Action::None
    }

    fn start(&mut self, id: ContactId, pos: Pos2, now: f64, trackpad: bool, scale: f32) {
        self.inertia = None;
        if self.contacts.iter().any(|f| f.id == id) {
            return;
        }
        if let Some(path) = self.path.as_mut() {
            if path.first_up.is_some()
                || !path.trackpad && (now - path.began > 0.25 || path.mode != Mode::Pending)
            {
                return;
            }
            if self.contacts.len() >= 3 {
                path.mode = Mode::Cancelled;
                return;
            }
        }
        self.contacts.push(Contact {
            id,
            start: pos,
            point: pos,
        });
        let start = centroid(&self.contacts);
        let distance = distance(&self.contacts);
        self.path = Some(Path {
            trackpad,
            count: self.contacts.len(),
            start,
            last: start,
            start_distance: distance,
            distance,
            initial_scale: scale,
            delta: Vec2::ZERO,
            began: self.path.as_ref().map_or(now, |p| p.began),
            last_at: now,
            mode: Mode::Pending,
            moved: false,
            classify_at: None,
            first_up: None,
            fallback_pixels: 0.0,
        });
    }

    fn moved(&mut self, id: ContactId, pos: Pos2, now: f64) -> Action {
        let Some(contact) = self.contacts.iter_mut().find(|f| f.id == id) else {
            return Action::None;
        };
        contact.point = pos;
        let Some(path) = self.path.as_mut() else {
            return Action::None;
        };
        if path.first_up.is_some() || path.mode == Mode::Cancelled {
            return Action::None;
        }
        if path.trackpad {
            path.relative(&self.contacts, now)
        } else {
            path.direct(&self.contacts, now, false)
        }
    }

    fn end(&mut self, id: ContactId, cancel: bool, now: f64) -> Action {
        let Some(index) = self.contacts.iter().position(|f| f.id == id) else {
            return Action::None;
        };
        self.contacts.swap_remove(index);
        let Some(path) = self.path.as_mut() else {
            return Action::None;
        };
        path.first_up.get_or_insert(now);
        path.classify_at = None;
        let finish = match path.mode {
            Mode::Drag(_) => Action::Release,
            Mode::Pinch if !path.trackpad => Action::Finish(cancel),
            _ => Action::None,
        };
        if cancel || !path.trackpad && path.mode != Mode::Pending {
            path.mode = Mode::Cancelled;
        }
        if !self.contacts.is_empty() {
            return finish;
        }
        let p = self.path.take().unwrap();
        if p.mode == Mode::Cancelled {
            return finish;
        }
        if !p.trackpad {
            if p.moved || now - p.began > 1.0 || now - p.first_up.unwrap() > 0.25 {
                return Action::None;
            }
            let bit = match p.count {
                1 => 1,
                2 => 4,
                3 => 2,
                _ => return Action::None,
            };
            let pos = match self.tap {
                Some((last, b, prev))
                    if bit == b && now - last < 1.0 && prev.distance(p.start) < 50.0 =>
                {
                    prev
                }
                _ => p.start,
            };
            self.tap = Some((now, bit, pos));
            return Action::Tap(pos, bit);
        }
        if p.count == 3 {
            let d = p.last - p.start;
            let i = if d.abs().max_elem() < 22.0 {
                4
            } else if d.x.abs() > d.y.abs() {
                if d.x > 0.0 { 3 } else { 2 }
            } else if d.y > 0.0 {
                1
            } else {
                0
            };
            return Action::Gesture(i);
        }
        if !p.moved && p.mode != Mode::Pinch {
            return Action::Click(if p.count == 2 { 4 } else { 1 });
        }
        if p.count == 2 && p.mode != Mode::Pinch && now - p.last_at < 0.075 {
            self.inertia = Some((p.delta, now + 1.0 / 60.0));
        }
        Action::None
    }
}

impl Path {
    fn relative(&mut self, contacts: &[Contact], now: f64) -> Action {
        let point = centroid(contacts);
        self.delta = point - self.last;
        self.last = point;
        self.last_at = now;
        self.moved |= point.distance(self.start) > 5.0;
        match self.count {
            1 => Action::Move(self.delta),
            2 => {
                let ratio = distance(contacts) / self.start_distance.max(1.0);
                if (ratio - 1.0).abs() > 0.09 {
                    self.mode = Mode::Pinch;
                }
                if self.mode == Mode::Pinch {
                    Action::Zoom((self.initial_scale * ratio).clamp(0.25, 6.0))
                } else if self.moved {
                    Action::Scroll(None, self.delta)
                } else {
                    Action::None
                }
            }
            _ => Action::None,
        }
    }

    fn direct(&mut self, contacts: &[Contact], now: f64, timeout: bool) -> Action {
        let point = centroid(contacts);
        let dist = distance(contacts);
        if self.mode == Mode::Pending {
            if !timeout && !contacts.iter().any(|f| f.start.distance(f.point) >= 50.0) {
                return Action::None;
            }
            self.moved = true;
            match contacts {
                [_] => {
                    self.mode = Mode::Drag(1);
                    return Action::Press(self.start, 1, point);
                }
                [a, b] => {
                    let va = a.point - a.start;
                    let vb = b.point - b.start;
                    let pinch = if timeout {
                        (point - self.start).abs().max_elem() < (dist - self.start_distance).abs()
                    } else if va.length() >= 50.0 && vb.length() >= 50.0 {
                        va.dot(vb) < 0.0
                    } else {
                        self.classify_at.get_or_insert(now + 0.05);
                        return Action::None;
                    };
                    self.classify_at = None;
                    self.mode = if pinch { Mode::Pinch } else { Mode::Scroll };
                }
                _ => {
                    self.mode = Mode::Cancelled;
                    return Action::None;
                }
            }
        }
        let action = match self.mode {
            Mode::Drag(_) => Action::Drag(point),
            Mode::Scroll => Action::Scroll(Some(self.start), point - self.last),
            Mode::Pinch => {
                self.fallback_pixels += dist - self.distance;
                let ticks = (self.fallback_pixels / 75.0).trunc().clamp(-32.0, 32.0) as i16;
                self.fallback_pixels -= f32::from(ticks) * 75.0;
                Action::Pinch(self.start, dist.max(1.0) / self.distance.max(1.0), ticks)
            }
            _ => Action::None,
        };
        self.last = point;
        self.distance = dist;
        action
    }
}

impl RemoteInput {
    pub(super) fn touch_tick(
        &mut self,
        screen: &Screen,
        reverse: bool,
        send: &mut impl FnMut(Output<'_>) -> bool,
    ) {
        let Some(s) = self.studio.as_mut() else {
            return;
        };
        let action = s.touch.tick(s.now);
        self.touch_action(action, screen, reverse, send);
    }

    pub(super) fn touch_event(
        &mut self,
        event: &Event,
        screen: &Screen,
        reverse: bool,
        send: &mut impl FnMut(Output<'_>) -> bool,
    ) {
        let Event::Touch {
            device_id,
            id,
            phase,
            pos,
            ..
        } = *event
        else {
            return;
        };
        if !pos.is_finite() || self.pointer_locked() {
            return;
        }
        let contact = (device_id, id);
        if phase == TouchPhase::Start && !self.captured {
            if !screen.contains(pos) {
                return;
            }
            self.capture();
        }
        let Some(s) = self.studio.as_mut() else {
            return;
        };
        let action = match phase {
            TouchPhase::Start => {
                if !screen.contains(pos) {
                    if s.touch.contacts.is_empty() {
                        self.release_with(send);
                    }
                    return;
                }
                if s.touch.contacts.is_empty() {
                    s.end_pinch(false, send);
                    if self.buttons != 0 {
                        return;
                    }
                    if !s.config.trackpad {
                        s.virtual_active = false;
                    }
                }
                s.touch
                    .start(contact, pos, s.now, s.config.trackpad, screen.scale().x);
                Action::None
            }
            TouchPhase::Move => s.touch.moved(contact, pos, s.now),
            TouchPhase::End | TouchPhase::Cancel => {
                s.touch.end(contact, phase == TouchPhase::Cancel, s.now)
            }
        };
        self.touch_action(action, screen, reverse, send);
    }

    fn touch_action(
        &mut self,
        action: Action,
        screen: &Screen,
        reverse: bool,
        send: &mut impl FnMut(Output<'_>) -> bool,
    ) {
        let Some(s) = self.studio.as_mut() else {
            return;
        };
        match action {
            Action::Move(d) => {
                let point = s.offset(screen, d);
                self.set_pointer(send, point, false);
            }
            Action::Click(bit) => self.click(screen, bit, send),
            Action::Scroll(anchor, d) => {
                let delta = studio::pixels(MouseWheelUnit::Point, d, reverse);
                let (x, y) = match anchor {
                    Some(pos) => screen.map(pos),
                    None => s.offset(screen, Vec2::ZERO),
                };
                if delta != Vec2::ZERO {
                    send(Output::Pixels(x, y, delta.x, delta.y));
                }
            }
            Action::Zoom(scale) => s.zoom = Some(scale),
            Action::Gesture(index) => {
                let label = &s.config.bindings[index];
                if label == "Keyboard" {
                    s.keyboard_request = true;
                } else if let Some(keys) = controls::parse_shortcut(label) {
                    studio::send_chord(&keys, send);
                }
            }
            Action::Tap(pos, bit) => {
                let (x, y) = screen.map(pos);
                self.set_pointer(send, (x, y), false);
                send(Output::Pointer(x, y, bit));
                send(Output::Pointer(x, y, 0));
            }
            Action::Press(pos, bit, point) => {
                let start = screen.map(pos);
                self.set_pointer(send, start, false);
                self.buttons = bit;
                self.set_pointer(send, start, true);
                self.set_pointer(send, screen.map(point), false);
            }
            Action::Drag(pos) => self.set_pointer(send, screen.map(pos), false),
            Action::Release => {
                self.buttons = 0;
                if let Some(pos) = self.position {
                    self.set_pointer(send, pos, true);
                }
            }
            Action::Pinch(pos, ratio, ticks) => {
                let (x, y) = screen.map(pos);
                if s.magnify {
                    s.pinch((x, y), ratio, true, send);
                } else if ticks != 0 {
                    if !self.mods.control_held() {
                        send(Output::Key(CONTROL, true));
                    }
                    send(Output::Scroll(x, y, 0, -ticks));
                    if !self.mods.control_held() {
                        send(Output::Key(CONTROL, false));
                    }
                }
            }
            Action::Finish(cancel) => s.end_pinch(cancel, send),
            Action::None => {}
        }
    }
}
