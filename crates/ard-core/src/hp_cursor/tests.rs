// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

use super::*;

fn stream(capture: Capture) -> StreamConfig {
    StreamConfig {
        capture_without_cursor: capture.without_cursor,
        capture_on_virtual_display: capture.on_virtual_display,
        ..StreamConfig::default()
    }
}

#[test]
fn virtual_login_uses_intended_control_and_only_visible_capture_owns_cursor() {
    let mut p = CursorPolicy::new(true, true, false);
    p.reported(false);
    let initial = p.offer();
    assert!(initial.overlay_enabled());
    assert!(!initial.hide_local(true, false));
    assert!(initial.hide_local(false, false));
    assert!(initial.hide_local(true, true));
    assert!(!initial.allow_remote_position());
    p.presented(&stream(initial));
    assert_eq!(p.offer(), Capture::default());
    p.set_local(false);
    assert_eq!(p.take_reoffer(true, false), None);
    p.reported(true);
    p.set_local(true);
    assert_eq!(p.take_reoffer(true, false), None);
    p.set_read_only(true);
    let next = p.take_reoffer(true, false).unwrap();
    assert!(next.on_virtual_display && !next.without_cursor);
    assert!(next.hide_local(true, false));
    assert_eq!(p.take_reoffer(true, false), None);
    p.presented(&stream(next));
    p.set_control(false);
    p.set_read_only(false);
    assert_eq!(p.take_reoffer(true, false), None);
    p.set_control(true);
    assert_eq!(p.take_reoffer(true, false), Some(initial));
    let normal = CursorPolicy::new(false, true, false).offer();
    assert_eq!(normal, Capture::default());
    assert!(normal.allow_remote_position());
    assert!(!normal.hide_local(true, true));
}

#[test]
fn repeated_changes_while_busy_produce_at_most_one_follow_up() {
    let mut p = CursorPolicy::new(true, true, false);
    let original = p.offer();
    p.set_local(false);
    assert_eq!(p.take_reoffer(true, false), None);
    p.presented(&stream(original));
    assert_eq!(p.take_reoffer(false, false), None);
    let changed = p.take_reoffer(true, false).unwrap();
    assert!(!changed.without_cursor);
    for enabled in [true, false, true] {
        p.set_local(enabled);
        assert_eq!(p.take_reoffer(true, true), None);
    }
    p.presented(&stream(changed));
    assert_eq!(p.take_reoffer(true, false), Some(original));
    assert_eq!(p.take_reoffer(true, false), None);
    p.set_local(false);
    p.closed();
    assert_eq!(p.take_reoffer(true, false), None);
}

struct Surface {
    x: u16,
    copies: Vec<(u16, u16)>,
    maps: usize,
    image: Vec<u8>,
    skip: usize,
    outline: bool,
    size: (u16, u16),
    readable: bool,
}

impl Default for Surface {
    fn default() -> Self {
        Self {
            x: 100,
            copies: Vec::new(),
            maps: 0,
            image: Vec::new(),
            skip: 0,
            outline: true,
            size: (1280, 720),
            readable: true,
        }
    }
}

impl Surface {
    fn poll(&mut self, m: &mut CursorOverlay, at: u64) -> bool {
        let old = m.hidden();
        let refresh = m.poll(at, self.size, self.readable, self);
        assert_eq!(refresh, old != m.hidden());
        refresh
    }

    fn advance(&mut self, m: &mut CursorOverlay, end: u64) {
        while let Some(now) = m.deadline().filter(|&now| now <= end) {
            self.poll(m, now);
            assert!(m.deadline().is_none_or(|next| next > now));
        }
    }

    fn move_to(&mut self, m: &mut CursorOverlay, x: u16, drag: bool, now: u64) {
        self.x = x;
        m.moved(x, 130, drag, now);
    }
}

impl Readback for Surface {
    fn sample(&mut self, x: u16, y: u16) {
        self.copies.push((x, y));
        self.image = vec![128; 4096];
        if self.outline && self.x == x + 22 {
            for row in 0..20 {
                let width = 1 + row / 2;
                for col in 0..width {
                    self.image[(21 + row) * 64 + 21 + col] = if col == 0 || col + 1 == width {
                        235
                    } else {
                        15
                    };
                }
            }
        }
    }
    fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        self.maps += 1;
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        out.extend_from_slice(&self.image);
        true
    }
}

fn detected() -> (CursorOverlay, Surface) {
    let mut m = CursorOverlay::default();
    let mut s = Surface::default();
    s.move_to(&mut m, 100, false, 1000);
    s.advance(&mut m, 1114);
    assert!(s.copies.is_empty());
    s.advance(&mut m, 1115);
    assert_eq!(s.maps, 0);
    s.advance(&mut m, 1131);
    assert!(!m.hidden());
    s.move_to(&mut m, 200, false, 1200);
    s.advance(&mut m, 1346);
    assert!(!m.hidden());
    assert!(s.poll(&mut m, 1347));
    assert!(m.hidden());
    assert_eq!(s.copies, [(78, 108), (178, 108), (78, 108)]);
    assert_eq!(m.deadline(), Some(1797));
    (m, s)
}

#[test]
fn detection_two_misses_and_expiry() {
    let (mut m, mut s) = detected();
    s.outline = false;
    s.advance(&mut m, 1813);
    assert!(m.hidden());
    assert_eq!(m.deadline(), Some(1928));
    s.advance(&mut m, 1944);
    assert!(!m.hidden());
    s.advance(&mut m, 6110);
    assert_eq!(m.deadline(), None);
}

#[test]
fn dragging_defers_motion_fail_open_but_not_settled_checks() {
    for dragging in [true, false] {
        let (mut m, mut s) = detected();
        for i in 0..360 {
            let now = 1400 + u64::from(i) * 10;
            s.move_to(&mut m, 300 + i, dragging, now);
            s.advance(&mut m, now);
        }
        assert_eq!(m.hidden(), dragging);
        assert_eq!(s.copies.len(), 3);
        s.outline = false;
        s.advance(&mut m, 6100);
        assert!(!m.hidden());
    }
}

#[test]
fn busy_maps_retry_once_timeout_or_loss_restores_local() {
    let (mut m, mut s) = detected();
    s.skip = 1;
    s.advance(&mut m, 1813);
    assert_eq!(m.deadline(), Some(1825));
    s.advance(&mut m, 1825);
    assert!(m.hidden());
    s.skip = 2;
    s.advance(&mut m, 2303);
    assert!(!m.hidden());
    assert_eq!(m.deadline(), None);
    let (mut m, mut s) = detected();
    s.advance(&mut m, 1797);
    let count = s.maps;
    assert!(s.poll(&mut m, 2097));
    assert!(!m.hidden());
    assert_eq!(s.maps, count);
    let (mut m, mut s) = detected();
    s.readable = false;
    s.advance(&mut m, 1797);
    assert!(!m.hidden());
    assert_eq!(s.copies.len(), 3);
}

#[test]
fn bounds_no_duplicate_reads_and_no_stale_position_reuse() {
    let mut m = CursorOverlay::default();
    let mut s = Surface::default();
    for (x, y) in [(21, 22), (22, 21), (1239, 130), (300, 679), (65535, 65535)] {
        m.moved(x, y, false, 10);
        s.advance(&mut m, 200);
        assert!(s.copies.is_empty());
    }
    m.moved(1238, 678, false, 300);
    m.moved(1238, 678, false, 350);
    s.advance(&mut m, 415);
    assert_eq!(s.copies, [(1216, 656)]);
    m.moved(100, 130, false, 420);
    m.moved(1238, 678, false, 429);
    s.advance(&mut m, 431);
    assert_eq!(m.deadline(), Some(546));
    m.reset();
    s.advance(&mut m, 10_000);
    assert_eq!(s.copies.len(), 1);
    assert!(!m.hidden());
}

#[test]
fn invalid_luma_length_fails_open_without_indexing_pixels() {
    for len in [0, 1, 4095, 4097] {
        let (mut m, mut s) = detected();
        s.advance(&mut m, 1797);
        s.image.resize(len, 0);
        s.advance(&mut m, 1813);
        assert!(!m.hidden());
    }
}
