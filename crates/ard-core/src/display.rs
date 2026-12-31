// SPDX-License-Identifier: MPL-2.0
// Native counterpart of vendor/viewer/ard/display-info.js.
use crate::wire::{ReadWire, invalid};
use crate::{Event, StudioEvent};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

/// Low word = last authenticated display number. The revision in the
/// high word changes on an outgoing switch or a new number, including
/// round trips between two displays of exactly the same dimensions.
pub(crate) struct CurrentDisplay(AtomicU64);

impl Default for CurrentDisplay {
    fn default() -> Self {
        Self(AtomicU64::new(u64::from(u32::MAX)))
    }
}

impl CurrentDisplay {
    pub fn snapshot(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    pub fn id(&self) -> u32 {
        self.snapshot() as u32
    }

    pub fn switching(&self) {
        self.0.fetch_add(1 << 32, Ordering::AcqRel);
    }

    pub fn report(&self, id: u32) {
        let mut current = self.snapshot();
        while current as u32 != id {
            let next = ((current >> 32) as u32).wrapping_add(1);
            match self.0.compare_exchange_weak(
                current,
                u64::from(next) << 32 | u64::from(id),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(latest) => current = latest,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteDisplay {
    pub id: u32,
    pub main: bool,
    pub scale: f64,
    pub x: i16,
    pub y: i16,
    pub fb_x: i16,
    pub fb_y: i16,
    pub width: i32,
    pub height: i32,
}

/// Menu hints only. Never infer a physical side from a display ID or its
/// sequence number. Legacy display lists have neither a main nor a layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorSide {
    Left,
    Right,
    Above,
    Below,
}

impl RemoteDisplay {
    fn unique_main(displays: &[Self]) -> Option<&Self> {
        let mut mains = displays.iter().filter(|d| d.main);
        let main = mains.next()?;
        mains.next().is_none().then_some(main)
    }

    /// Preserve menu order. The combined framebuffer gives a common coordinate
    /// space even when the backing scales of two displays differ.
    pub fn menu(displays: &[Self]) -> impl Iterator<Item = (&Self, Option<MonitorSide>)> {
        let main = Self::unique_main(displays);
        displays
            .iter()
            .map(move |d| (d, main.and_then(|m| d.side_of(m))))
    }

    fn side_of(&self, main: &Self) -> Option<MonitorSide> {
        if self.id == main.id
            || [self.width, self.height, main.width, main.height]
                .into_iter()
                .any(|n| n <= 0)
        {
            return None;
        }
        let (x, y) = (i32::from(self.fb_x), i32::from(self.fb_y));
        let (mx, my) = (i32::from(main.fb_x), i32::from(main.fb_y));
        let left = x.saturating_add(self.width) <= mx;
        let right = mx.saturating_add(main.width) <= x;
        let above = y.saturating_add(self.height) <= my;
        let below = my.saturating_add(main.height) <= y;
        // A diagonal or overlapping layout has no single reliable direction.
        match (left, right, above, below) {
            (true, false, false, false) => Some(MonitorSide::Left),
            (false, true, false, false) => Some(MonitorSide::Right),
            (false, false, true, false) => Some(MonitorSide::Above),
            (false, false, false, true) => Some(MonitorSide::Below),
            _ => None,
        }
    }
}

pub(crate) struct DisplayInfo {
    pub version: u16,
    pub width: u16,
    pub height: u16,
    pub current: u32,
    pub flags: u32,
    pub displays: Vec<RemoteDisplay>,
}

impl DisplayInfo {
    /// Version 1 (1101) describes size and id only. Preserve server order
    /// when coordinates and the main-display bit are unavailable.
    pub fn legacy(reader: &mut impl io::Read, count: u16) -> io::Result<Vec<RemoteDisplay>> {
        let mut displays = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let id = reader.u32()?;
            let width = i32::from(reader.u16()?);
            let height = i32::from(reader.u16()?);
            reader.skip(20)?;
            displays.push(RemoteDisplay {
                id,
                main: false,
                scale: 1.,
                x: 0,
                y: 0,
                fb_x: 0,
                fb_y: 0,
                width,
                height,
            });
        }
        Ok(displays)
    }

    /// Input excludes the u16 frame length. A screen can vanish mid-report.
    /// Only complete entries in this record are meaningful.
    pub fn parse(mut data: &[u8]) -> io::Result<Self> {
        if data.len() < 20 {
            return Err(invalid("Mac 显示器信息不完整。"));
        }
        let version = data.u16()?;
        data.skip(4)?;
        let width = data.u16()?;
        let height = data.u16()?;
        let current = data.u32()?;
        let flags = data.u32()?;
        let count = data.u16()? as usize;
        let mut displays = Vec::with_capacity(count.min(data.len() / 56));
        for entry in data.as_chunks::<56>().0.iter().take(count) {
            let mut row = entry.as_slice();
            let scale = f64::from_be_bytes(row.array()?);
            row.skip(8)?;
            let id = row.u32()?;
            let y = row.u16()? as i16;
            let x = row.u16()? as i16;
            row.skip(4)?;
            let fb_y = row.u16()? as i16;
            let fb_x = row.u16()? as i16;
            let height = i32::from(row.u16()? as i16) - i32::from(fb_y);
            let width = i32::from(row.u16()? as i16) - i32::from(fb_x);
            let main = row.u32()? & 1 != 0;
            displays.push(RemoteDisplay {
                id,
                main,
                scale,
                x,
                y,
                fb_x,
                fb_y,
                width,
                height,
            });
        }
        Ok(Self {
            version,
            width,
            height,
            current,
            flags,
            displays,
        })
    }
}

pub(crate) fn select_message(id: Option<u32>) -> [u8; 8] {
    let mut data = [0x0d, u8::from(id.is_none()), 0, 0, 0, 0, 0, 0];
    data[4..].copy_from_slice(&id.unwrap_or_default().to_be_bytes());
    data
}

/// A local menu choice for redialing the same shared desktop. This is never
/// a grant or a wire request. Wait for the new authenticated display list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorChoice {
    /// None is an explicit choice of the combined desktop.
    pub id: Option<u32>,
    /// Main flag and spatial rank among displays with the same flag, if known.
    pub role: Option<(bool, usize)>,
}

impl MonitorChoice {
    fn peers(displays: &[RemoteDisplay], main: bool) -> Vec<&RemoteDisplay> {
        let mut peers: Vec<_> = displays.iter().filter(|d| d.main == main).collect();
        peers.sort_by_key(|d| (d.x, d.y));
        peers
    }

    fn capture(id: Option<u32>, displays: &[RemoteDisplay]) -> Self {
        let role = id.and_then(|id| {
            let main = displays.iter().find(|d| d.id == id)?.main;
            let rank = Self::peers(displays, main)
                .iter()
                .position(|d| d.id == id)?;
            Some((main, rank))
        });
        Self { id, role }
    }

    fn resolve(self, displays: &[RemoteDisplay]) -> Option<u32> {
        let id = self.id?;
        if displays.iter().any(|d| d.id == id) {
            return Some(id);
        }
        let (main, rank) = self.role?;
        Self::peers(displays, main).get(rank).map(|d| d.id)
    }
}

#[derive(Default)]
pub(crate) struct Selection {
    pub displays: Vec<RemoteDisplay>,
    pub selected: Option<u32>,
    pub prefer_main: bool,
    pub resume: Option<MonitorChoice>,
    explicit: bool,
    decided: bool,
    detailed: bool,
}

impl Selection {
    pub fn accepts_legacy(&self) -> bool {
        !self.detailed
    }

    /// Keep the wire order for role recovery. displayMenuEntries orders
    /// labels by the combined framebuffer, not by logical points or by id.
    pub fn event(&self) -> Event {
        let mut displays = self.displays.clone();
        displays.sort_by_key(|d| (d.fb_x, d.fb_y));
        Event::Studio(StudioEvent::Displays {
            displays,
            selected: self.selected,
        })
    }

    pub fn select(&mut self, id: Option<u32>) -> bool {
        if id.is_some_and(|id| !self.displays.iter().any(|d| d.id == id)) {
            return false;
        }
        self.selected = id;
        self.resume = None;
        self.explicit = true;
        self.decided = true;
        true
    }

    fn choice(&self) -> MonitorChoice {
        // A legacy list has no logical roles. Exact ID is the only match.
        let layout = if self.detailed {
            &self.displays[..]
        } else {
            &[]
        };
        MonitorChoice::capture(self.selected, layout)
    }

    pub fn monitor_choice(&self) -> Option<MonitorChoice> {
        self.resume.or_else(|| self.explicit.then(|| self.choice()))
    }

    /// Lock/unlock may renumber every display. Match the old position among
    /// main or secondary screens before deciding on a new default.
    pub fn update(&mut self, displays: Vec<RemoteDisplay>) -> bool {
        if displays.is_empty() {
            return false;
        }
        let before = self.selected;
        if before.is_some_and(|id| !displays.iter().any(|d| d.id == id)) {
            self.selected = self.choice().resolve(&displays);
            self.decided = self.selected.is_some();
            self.explicit &= self.decided;
        }
        self.detailed = true;
        // Wait out a temporary single-display login screen. Never send a
        // default main-screen switch before restoring the user's choice.
        if displays.len() > 1
            && let Some(choice) = self.resume.take()
        {
            self.selected = choice.resolve(&displays);
            self.explicit = choice.id.is_none() || self.selected.is_some();
            self.decided = self.explicit;
        }
        if !self.decided && displays.len() > 1 {
            self.decided = true;
            if self.prefer_main
                && let Some(display) = RemoteDisplay::unique_main(&displays)
            {
                self.selected = Some(display.id);
            }
        }
        self.displays = displays;
        self.selected != before
    }
}

#[test]
fn menu_sides_require_a_unique_main_and_do_not_follow_ids() {
    use MonitorSide::*;
    let monitor = |id, x, y| RemoteDisplay {
        id,
        main: id == 50,
        scale: 1.,
        x: 0,
        y: 0,
        fb_x: x,
        fb_y: y,
        width: 1920,
        height: 1080,
    };
    let mut rows = [
        monitor(23, -1920, -30),
        monitor(2, 240, -1080),
        monitor(50, 0, 0),
        monitor(3, 0, 1080),
        monitor(1, 1920, 5),
        monitor(41, 0, 0),
    ];
    rows[2].scale = 2.;
    let sides = |rows: &[RemoteDisplay]| {
        RemoteDisplay::menu(rows)
            .map(|(_, side)| side)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sides(&rows),
        [
            Some(Left),
            Some(Above),
            None,
            Some(Below),
            Some(Right),
            None
        ]
    );
    rows[4].main = true;
    assert!(sides(&rows).iter().all(Option::is_none));
    rows[2].main = false;
    rows[4].main = false;
    assert!(sides(&rows).iter().all(Option::is_none));
}
