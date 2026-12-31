// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Detect a second pointer painted by a Mac application. Learn from what
//! disappeared at the old position, then require the same contrasting
//! outline at a different position. Never modify any video pixels.

const SIDE: usize = 64;
const SAMPLES: usize = SIDE * SIDE;
const ORIGIN: u16 = 22;
const SETTLE: u64 = 115;
const RECHECK: u64 = 450;
const EXPIRY: u64 = 4000;
const FAIL_OPEN: u64 = 2400;
const FIRST_MAP: u64 = 16;
const RETRY_MAP: u64 = 12;
const READ_LIMIT: u64 = 300;

/// Nonblocking access to the last complete decoded image, in backing
/// pixels. The staging resource must exclude all local cursor layers.
/// Keep both calls on the decoder thread.
pub trait Readback {
    /// Copy a 64x64 luma patch starting at this top-left coordinate.
    fn sample(&mut self, x: u16, y: u16);
    /// Try to map the preceding copy. Return false when not ready.
    fn luma(&mut self, out: &mut Vec<u8>) -> bool;
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Point {
    x: u16,
    y: u16,
    serial: u64,
}

impl Point {
    fn away(self, other: Point) -> bool {
        usize::from(self.x.abs_diff(other.x).max(self.y.abs_diff(other.y))) >= SIDE
    }

    fn origin(self, (w, h): (u16, u16)) -> Option<(u16, u16)> {
        let x = self.x.checked_sub(ORIGIN)?;
        let y = self.y.checked_sub(ORIGIN)?;
        (usize::from(x) + SIDE <= usize::from(w) && usize::from(y) + SIDE <= usize::from(h))
            .then_some((x, y))
    }
}

#[derive(Clone, Copy)]
struct Reference {
    point: Point,
    time: u64,
}

#[derive(Clone, Copy)]
struct Copy {
    check: Reference,
    // The second copy samples the former position, after the pointer left.
    old: bool,
    retry: bool,
    expires: u64,
}

/// One detector per presented Windows HP generation. Call reset on a new
/// stream, disconnect or surface replacement. All times use one monotonic
/// millisecond clock. No frame readback occurs on the input path.
#[derive(Default)]
pub struct CursorOverlay {
    point: Option<Point>,
    moved_at: u64,
    last_drag: u64,
    confirmed: u64,
    deadline: Option<u64>,
    checked: Option<Point>,
    pending: Option<Copy>,
    previous: Option<Reference>,
    hidden: bool,
    missed: bool,
    picture: Vec<u8>,
    previous_picture: Vec<u8>,
    cleared: Vec<u8>,
    shape: Vec<i16>,
    learned: Vec<i16>,
}

impl CursorOverlay {
    pub fn moved(&mut self, x: u16, y: u16, dragging: bool, now_ms: u64) {
        if self.point.is_some_and(|p| (p.x, p.y) == (x, y)) {
            return;
        }
        if self.pending.is_none() && (self.deadline.is_none() || self.checked == self.point) {
            self.schedule(now_ms, SETTLE);
        }
        let serial = self.point.map_or(1, |p| p.serial.wrapping_add(1));
        self.point = Some(Point { x, y, serial });
        self.moved_at = now_ms;
        if dragging {
            self.last_drag = now_ms;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// Wake the decoder thread by this time even on an idle desktop.
    pub fn deadline(&self) -> Option<u64> {
        self.deadline
    }

    fn schedule(&mut self, now: u64, delay: u64) {
        self.deadline = Some(now.saturating_add(delay));
    }

    fn show_local(&mut self) {
        self.hidden = false;
        self.missed = false;
        self.shape.clear();
    }

    /// Returns true when the local cursor needs refreshing. Pass readable
    /// only for a visible, connected, controllable, confirmed surface with
    /// its server cursor enabled and no pending geometry change.
    pub fn poll(
        &mut self,
        now_ms: u64,
        size: (u16, u16),
        readable: bool,
        reader: &mut impl Readback,
    ) -> bool {
        if self.deadline.is_none_or(|deadline| now_ms < deadline) {
            return false;
        }
        self.deadline = None;
        let was_hidden = self.hidden;
        if let Some(copy) = self.pending.take() {
            self.map(copy, now_ms, size, readable, reader);
        } else if let Some(point) = self.point {
            self.check(point, now_ms, size, readable, reader);
        }
        was_hidden != self.hidden
    }

    fn check(
        &mut self,
        point: Point,
        now: u64,
        size: (u16, u16),
        readable: bool,
        reader: &mut impl Readback,
    ) {
        if self
            .previous
            .is_some_and(|p| now.saturating_sub(p.time) >= EXPIRY)
        {
            self.previous = None;
        }
        if self.hidden && now.saturating_sub(self.confirmed.max(self.last_drag)) > FAIL_OPEN {
            self.show_local();
        }
        let quiet = now.saturating_sub(self.moved_at);
        if quiet < SETTLE {
            self.schedule(now, SETTLE - quiet);
            return;
        }
        if !self.hidden && self.checked == Some(point) {
            self.previous = None;
            return;
        }
        let check = Reference { point, time: now };
        if let Some(origin) = point.origin(size).filter(|_| readable) {
            self.copy(check, origin, false, now, reader);
        } else {
            self.checked = Some(point);
            self.previous = None;
            self.show_local();
        }
    }

    fn copy(
        &mut self,
        check: Reference,
        (x, y): (u16, u16),
        old: bool,
        now: u64,
        reader: &mut impl Readback,
    ) {
        reader.sample(x, y);
        self.pending = Some(Copy {
            check,
            old,
            retry: true,
            expires: now.saturating_add(READ_LIMIT),
        });
        self.schedule(now, FIRST_MAP);
    }

    fn map(
        &mut self,
        mut copy: Copy,
        now: u64,
        size: (u16, u16),
        readable: bool,
        reader: &mut impl Readback,
    ) {
        let check = copy.check;
        let out = if copy.old {
            &mut self.cleared
        } else {
            &mut self.picture
        };
        out.clear();
        let can_read = readable && now < copy.expires;
        let ready = can_read && reader.luma(out);
        if !ready && can_read && copy.retry {
            copy.retry = false;
            self.pending = Some(copy);
            self.deadline = Some(now.saturating_add(RETRY_MAP).min(copy.expires));
            return;
        }
        // Complete the outstanding staging copy even if input moved. Its
        // result must never be applied to a later visit to the same point.
        if self.point != Some(check.point) {
            self.schedule(now, SETTLE);
            return;
        }
        let valid = ready && out.len() == SAMPLES;
        self.checked = Some(check.point);
        if copy.old {
            let found = valid
                && silhouette(&self.previous_picture, &self.cleared, &mut self.learned)
                && matches_patch(&self.learned, &self.picture);
            if found {
                std::mem::swap(&mut self.shape, &mut self.learned);
            }
            self.finish(check, now, true, found);
        } else if !valid {
            self.show_local();
            self.previous = None;
        } else {
            let away = self.previous.is_some_and(|p| check.point.away(p.point));
            let found = !self.shape.is_empty() && matches_patch(&self.shape, &self.picture);
            if !found
                && away
                && let Some(origin) = self.previous.and_then(|p| p.point.origin(size))
            {
                self.copy(check, origin, true, now, reader);
            } else {
                self.finish(check, now, away, found);
            }
        }
    }

    fn finish(&mut self, check: Reference, now: u64, away: bool, found: bool) {
        if away || self.previous.is_none() || self.hidden {
            self.previous = Some(check);
            std::mem::swap(&mut self.picture, &mut self.previous_picture);
        }
        if found {
            self.hidden = true;
            self.confirmed = check.time;
            self.missed = false;
        } else if self.hidden {
            if self.missed {
                self.show_local();
            } else {
                self.missed = true;
            }
        }
        if self.missed {
            self.schedule(now, SETTLE);
        } else if self.hidden {
            self.schedule(now, RECHECK);
        } else if self.previous.is_some() {
            self.schedule(now, EXPIRY);
        }
    }
}

fn silhouette(before: &[u8], after: &[u8], points: &mut Vec<i16>) -> bool {
    debug_assert_eq!(before.len(), SAMPLES);
    debug_assert_eq!(after.len(), SAMPLES);
    points.clear();
    let (mut left, mut top, mut right, mut bottom) = (SIDE, SIDE, 0, 0);
    let mut changed = 0;
    for (i, (&value, &new)) in before.iter().zip(after).enumerate() {
        if value.abs_diff(new) < 50 {
            continue;
        }
        let (x, y) = (i % SIDE, i / SIDE);
        if x < 4 || y < 4 || x >= SIDE - 4 || y >= SIDE - 4 {
            return false;
        }
        left = left.min(x);
        right = right.max(x);
        top = top.min(y);
        bottom = bottom.max(y);
        changed += 1;
        if value <= 80 {
            points.push(-(i as i16));
        } else if value >= 175 {
            points.push(i as i16);
        }
    }
    if points.len() < 24 {
        return false;
    }
    let (w, h) = (right - left + 1, bottom - top + 1);
    let origin = usize::from(ORIGIN);
    left <= origin + 4
        && top <= origin + 4
        && right >= origin - 4
        && bottom >= origin - 4
        && (4..=38).contains(&w)
        && (9..=44).contains(&h)
        && f64::from(changed) <= (w * h) as f64 * 0.84
        && points.len() as f64 >= f64::from(changed) * 0.55
}

fn matches_patch(points: &[i16], picture: &[u8]) -> bool {
    debug_assert_eq!(picture.len(), SAMPLES);
    let minimum = (points.len() as f64 * 0.78).ceil() as usize;
    let min_edges = (points.len() as f64 * 0.08).max(9.0);
    // silhouette requires four pixels of border. Each candidate shift is
    // at most two pixels, leaving room for the four-neighbour edge test.
    for dy in -2..=2 {
        for dx in -2..=2 {
            let mut hits = 0;
            let mut edges = 0;
            for (j, &p) in points.iter().enumerate() {
                if hits + points.len() - j < minimum {
                    break;
                }
                let k = (p.abs() + dy * SIDE as i16 + dx) as usize;
                let value = picture[k];
                if (p < 0 && value > 100) || (p >= 0 && value < 155) {
                    continue;
                }
                hits += 1;
                if value.abs_diff(picture[k - 1]) > 90
                    || value.abs_diff(picture[k + 1]) > 90
                    || value.abs_diff(picture[k - SIDE]) > 90
                    || value.abs_diff(picture[k + SIDE]) > 90
                {
                    edges += 1;
                }
            }
            if hits >= minimum && f64::from(edges) >= min_edges {
                return true;
            }
        }
    }
    false
}
