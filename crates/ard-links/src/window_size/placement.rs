use super::{MachineKey, WindowSize};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
        MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromPoint, MonitorFromRect,
        MonitorFromWindow,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{
            GetClientRect, GetSystemMetrics, GetWindowPlacement, GetWindowRect, IsIconic, IsZoomed,
            SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, WINDOWPLACEMENT,
        },
    },
};

/// Client size and outer origin in physical pixels at the recorded DPI.
/// The offset is relative to the display's work area, not the desktop origin.
/// Rounding through whole DIPs would move an odd-sized window at 125/150%.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    display: String,
    work: [u32; 2],
    desktop: [u32; 2],
    dpi: u32,
    offset: [i32; 2],
    client: [u32; 2],
    maximized: bool,
}

impl Placement {
    pub(super) fn valid(&self) -> bool {
        !self.display.is_empty()
            && self.display.len() <= 96
            && (48..=960).contains(&self.dpi)
            && self.offset.iter().all(|x| x.unsigned_abs() <= 131072)
            && self.client.iter().all(|n| (1..=65535).contains(n))
    }

    /// Freeze the live window independently of the per-machine layout. Nothing
    /// from a temporary fullscreen or mini window belongs in that layout.
    pub fn capture(hwnd: isize) -> Option<Self> {
        Self::read(hwnd as _, None, None)
    }

    pub fn restore(&self, hwnd: isize, minimum: WindowSize) -> Geometry {
        Display::target(Some(self), hwnd).geometry(Some(self), minimum, minimum, None)
    }

    /// Only for a live session's temporary modes. A fixed 4K picture plus
    /// its title bar can legitimately be taller than a 4K desktop.
    pub fn restore_exact(&self, hwnd: isize) -> Option<Geometry> {
        Display::target(Some(self), hwnd).exact_geometry(self)
    }

    /// Restore the current custom picture, independent of its launch preset.
    /// Only the measured title bar is expressed in logical pixels.
    pub fn restore_fixed(&self, hwnd: isize, caption: f64) -> Geometry {
        let screen = Display::target(Some(self), hwnd);
        let client = self.fixed_client(caption, screen.dpi);
        let minimum = WindowSize {
            width: 1,
            height: 1,
        };
        Geometry {
            maximized: self.maximized,
            ..screen.geometry(Some(self), minimum, minimum, Some(client))
        }
    }

    fn fixed_client(&self, caption: f64, dpi: u32) -> [u32; 2] {
        let height = |dpi| (caption * (f64::from(dpi) / 96.)).round() as u32;
        let picture = self.client[1].saturating_sub(height(self.dpi));
        [self.client[0], picture.saturating_add(height(dpi))]
    }

    pub fn maximized(&self) -> bool {
        self.maximized
    }

    /// Shrinking a straddling window in place can put its entire title bar
    /// in a desktop gap. Keep the small window on the entry display without
    /// changing the original normal rectangle or the per-machine layout.
    pub fn mini_position(&self, hwnd: isize, client: [u32; 2]) -> Option<[i32; 2]> {
        Display::target(Some(self), hwnd).mini_position(self, client)
    }

    fn read(hwnd: HWND, previous: Option<&Self>, fixed_caption: Option<f64>) -> Option<Self> {
        // SAFETY: these APIs query the viewer's HWND and write only to local
        // rectangles. A destroyed or minimized window has no usable geometry.
        if hwnd.is_null() || unsafe { IsIconic(hwnd) } != 0 {
            return None;
        }
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let screen = Display::from_monitor(monitor)?;
        if unsafe { IsZoomed(hwnd) } != 0 {
            // Maximizing can race the final normal move/resize notification.
            // Prefer Windows' actual restore rectangle to the last observed
            // one, and never interpret another monitor's origin at this DPI.
            let live = Self::normal_placement(hwnd);
            return screen.maximized(live.as_ref(), previous, fixed_caption);
        }
        let (mut outer, mut client) = (RECT::default(), RECT::default());
        if unsafe { GetWindowRect(hwnd, &mut outer) } == 0
            || unsafe { GetClientRect(hwnd, &mut client) } == 0
        {
            return None;
        }
        let placed = screen.placement(
            [outer.left, outer.top],
            [
                client.right.try_into().ok()?,
                client.bottom.try_into().ok()?,
            ],
            false,
        );
        placed.valid().then_some(placed)
    }

    /// Win+Shift+Arrow and programmatic moves can leave a maximized window's
    /// normal rectangle on the old monitor. Inspect the raw placement before
    /// deciding whether the native fullscreen restore can be used unchanged.
    pub fn normal_on_current_monitor(hwnd: isize) -> bool {
        let handle = hwnd as HWND;
        let Some((normal, _)) = Self::normal_rect(handle) else {
            return false;
        };
        // SAFETY: the monitor queries only read the validated HWND and RECT.
        unsafe {
            let current = MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST);
            !current.is_null() && (IsZoomed(handle) == 0 || current == normal)
        }
    }

    fn normal_rect(hwnd: HWND) -> Option<(HMONITOR, RECT)> {
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: the supplied rectangle and placement are local, writable
        // values, and Windows does not retain either pointer.
        if hwnd.is_null() || unsafe { GetWindowPlacement(hwnd, &mut wp) } == 0 {
            return None;
        }
        // WINDOWPLACEMENT uses workspace coordinates for both viewer HWNDs.
        // A top/left app bar shifts the midpoint of a straddling rectangle.
        // Resolve against the current monitor before testing the previous one.
        let raw = wp.rcNormalPosition;
        let current = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let to_screen = |monitor: HMONITOR| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: monitor came from Windows, info lives through this call.
            if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0
            {
                return None;
            }
            Some(workspace_to_screen(
                raw,
                info.monitorInfo.rcMonitor,
                info.monitorInfo.rcWork,
            ))
        };
        let here = to_screen(current)?;
        // SAFETY: these calls only read the supplied rectangle.
        let target = unsafe { MonitorFromRect(&here, MONITOR_DEFAULTTONEAREST) };
        if target == current {
            return Some((current, here));
        }
        Some((target, to_screen(target)?))
    }

    fn normal_placement(hwnd: HWND) -> Option<Self> {
        let (monitor, r) = Self::normal_rect(hwnd)?;
        let screen = Display::from_monitor(monitor)?;
        let position = [r.left, r.top];
        let size = [
            (r.right - r.left).try_into().ok()?,
            (r.bottom - r.top).try_into().ok()?,
        ];
        let placed = screen.placement(position, size, true);
        placed.valid().then_some(placed)
    }
}

fn workspace_to_screen(r: RECT, monitor: RECT, work: RECT) -> RECT {
    let dx = work.left - monitor.left;
    let dy = work.top - monitor.top;
    RECT {
        left: r.left + dx,
        right: r.right + dx,
        top: r.top + dy,
        bottom: r.bottom + dy,
    }
}

#[derive(Debug)]
pub struct Display {
    name: String,
    origin: [i32; 2],
    area: [u32; 2],
    // The window and its title bar can be on different monitors.
    other_work_areas: Vec<[i32; 4]>,
    desktop: [u32; 2],
    dpi: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub position: Option<[i32; 2]>,
    pub client: [u32; 2],
    pub maximized: bool,
}

impl Display {
    fn from_monitor(monitor: HMONITOR) -> Option<Self> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: MONITORINFO is the first field of the extended structure.
        if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0 {
            return None;
        }
        let work = info.monitorInfo.rcWork;
        let (mut dpi, mut y) = (0, 0);
        // SAFETY: monitor came from Windows. Both outputs are writable.
        if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y) } < 0 || dpi == 0
        {
            dpi = 96;
        }
        let n = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        Some(Self {
            name: String::from_utf16_lossy(&info.szDevice[..n]),
            // SAFETY: these system metrics take no pointers.
            desktop: unsafe {
                [
                    GetSystemMetrics(SM_CXVIRTUALSCREEN) as u32,
                    GetSystemMetrics(SM_CYVIRTUALSCREEN) as u32,
                ]
            },
            origin: [work.left, work.top],
            other_work_areas: Vec::new(),
            area: [
                (work.right - work.left).try_into().ok()?,
                (work.bottom - work.top).try_into().ok()?,
            ],
            dpi,
        })
    }

    /// Falling back to the launcher's monitor (or the primary display for
    /// Studio) keeps the title bar reachable after undocking.
    pub fn target(saved: Option<&Placement>, hwnd: isize) -> Self {
        unsafe extern "system" fn visit(
            monitor: HMONITOR,
            _: HDC,
            _: *mut RECT,
            data: LPARAM,
        ) -> i32 {
            // SAFETY: EnumDisplayMonitors calls us synchronously on this thread.
            let screens = unsafe { &mut *(data as *mut Vec<Display>) };
            if let Some(screen) = Display::from_monitor(monitor) {
                screens.push(screen);
            }
            1
        }
        if let Some(saved) = saved {
            let mut screens = Vec::<Self>::new();
            // SAFETY: the vector lives through the enumeration, with no other borrows.
            unsafe {
                EnumDisplayMonitors(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    Some(visit),
                    std::ptr::from_mut(&mut screens) as LPARAM,
                );
            }
            if let Some(index) = screens.iter().position(|s| s.name == saved.display) {
                let mut target = screens.swap_remove(index);
                target.other_work_areas = screens.iter().map(Self::bounds).collect();
                return target;
            }
        }
        // SAFETY: querying a monitor does not retain the HWND.
        let monitor = unsafe {
            if hwnd == 0 {
                MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
            } else {
                MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST)
            }
        };
        Self::from_monitor(monitor).unwrap_or(Self {
            name: String::new(),
            origin: [0, 0],
            area: [16384, 16384],
            other_work_areas: Vec::new(),
            desktop: [16384, 16384],
            dpi: 96,
        })
    }

    fn placement(self, [left, top]: [i32; 2], client: [u32; 2], maximized: bool) -> Placement {
        Placement {
            display: self.name,
            work: self.area,
            desktop: self.desktop,
            dpi: self.dpi,
            offset: [left - self.origin[0], top - self.origin[1]],
            client,
            maximized,
        }
    }

    fn maximized(
        self,
        live: Option<&Placement>,
        previous: Option<&Placement>,
        fixed_caption: Option<f64>,
    ) -> Option<Placement> {
        let normal = live
            .filter(|p| p.display == self.name)
            .or(previous)
            .or(live)?;
        // A maximized cross-monitor move may leave rcNormalPosition on
        // the old display, or Windows may already have scaled it in DIPs.
        // Keep a current on-screen origin, but scale only the caption for
        // custom content. Repeated move/resize events must not scale twice.
        let fixed = fixed_caption.map(|caption| {
            let source = previous
                .filter(|p| p.maximized || p.display != self.name || p.dpi != self.dpi)
                .unwrap_or(normal);
            source.fixed_client(caption, self.dpi)
        });
        Some(self.maximized_from(normal, fixed))
    }

    fn maximized_from(self, previous: &Placement, fixed: Option<[u32; 2]>) -> Placement {
        if self.name == previous.display
            && fixed.is_none_or(|size| size == previous.client && self.dpi == previous.dpi)
        {
            // Retain the original DPI so geometry() can adapt on restore.
            return Placement {
                maximized: true,
                ..previous.clone()
            };
        }
        // Win+Shift+Arrow can move a maximized HWND without ever reporting
        // normal bounds. Convert *before* changing the display identity.
        let minimum = WindowSize {
            width: 1,
            height: 1,
        };
        let fit = self.geometry(Some(previous), minimum, minimum, fixed);
        let position = fit.position.unwrap_or(self.origin);
        self.placement(position, fit.client, true)
    }

    fn bounds(&self) -> [i32; 4] {
        let [x, y] = self.origin;
        [x, y, x + self.area[0] as i32, y + self.area[1] as i32]
    }

    fn title_visible(&self, saved: &Placement) -> bool {
        let px = |dip: i32| (f64::from(dip) * self.scale()).round() as i32;
        let x = self.origin[0] + saved.offset[0];
        let y = self.origin[1] + saved.offset[1];
        let end = x + saved.client[0] as i32;
        std::iter::once(self.bounds())
            .chain(self.other_work_areas.iter().copied())
            .any(|[left, top, right, bottom]| {
                end.min(right) - x.max(left) >= px(120) && y >= top - px(12) && y <= bottom - px(32)
            })
    }

    pub fn scale(&self) -> f64 {
        f64::from(self.dpi) / 96.0
    }

    fn mini_position(&self, saved: &Placement, client: [u32; 2]) -> Option<[i32; 2]> {
        let same = saved.display == self.name && saved.dpi == self.dpi;
        let offset = std::array::from_fn(|i| {
            let limit = self.area[i].saturating_sub(client[i]) as i32;
            if same {
                saved.offset[i].clamp(0, limit)
            } else {
                limit / 2
            }
        });
        // SW_RESTORE may still use a maximized window's old monitor. A
        // regular window with a usable position needs no extra move.
        (!same || saved.maximized || offset != saved.offset)
            .then(|| [self.origin[0] + offset[0], self.origin[1] + offset[1]])
    }

    fn exact_geometry(&self, saved: &Placement) -> Option<Geometry> {
        (saved.valid()
            && saved.display == self.name
            && saved.dpi == self.dpi
            && saved.work == self.area
            && saved.desktop == self.desktop
            && self.title_visible(saved))
        .then(|| Geometry {
            position: Some([
                self.origin[0] + saved.offset[0],
                self.origin[1] + saved.offset[1],
            ]),
            client: saved.client,
            maximized: saved.maximized,
        })
    }

    /// Use the actual current display scale, including when opening on a
    /// different monitor from the launcher. Fixed content pixels never shrink.
    pub fn geometry(
        &self,
        saved: Option<&Placement>,
        default: WindowSize,
        minimum: WindowSize,
        fixed: Option<[u32; 2]>,
    ) -> Geometry {
        let logical = |n| (f64::from(n) * self.scale()).round() as u32;
        let scale = saved.map_or(1.0, |s| f64::from(self.dpi) / f64::from(s.dpi));
        let min = [logical(minimum.width), logical(minimum.height)];
        let border = logical(12) as i32;
        // A user can deliberately straddle two monitors or leave part of
        // a window outside the work area. Only fit it back to one display
        // when the layout changes or no usable title bar would be left.
        if let Some(s) = saved
            && fixed.is_none_or(|size| size == s.client)
            && (0..2).all(|i| {
                s.client[i] <= self.desktop[i] && (fixed.is_some() || s.client[i] >= min[i])
            })
            && let Some(mut geometry) = self.exact_geometry(s)
        {
            geometry.maximized &= fixed.is_none();
            return geometry;
        }
        let client = fixed.unwrap_or_else(|| {
            let size = saved.map_or([logical(default.width), logical(default.height)], |s| {
                s.client.map(|n| (f64::from(n) * scale).round() as u32)
            });
            [
                size[0].min(self.area[0]).max(min[0]),
                size[1].min(self.area[1]).max(min[1]),
            ]
        });
        let position = saved.map(|s| {
            let mut offset = s.offset.map(|v| (f64::from(v) * scale).round() as i32);
            for i in 0..2 {
                let space = self.area[i].saturating_sub(client[i]) as i32;
                // Keep the small negative offsets of Windows' invisible resize
                // borders when snapped against the left or top of a work area.
                offset[i] = self.origin[i]
                    + if s.display != self.name {
                        space / 2
                    } else if offset[i] < -border || offset[i] > space + border {
                        offset[i].clamp(0, space)
                    } else {
                        offset[i]
                    };
            }
            offset
        });
        Geometry {
            position,
            client,
            maximized: fixed.is_none() && saved.is_some_and(|s| s.maximized),
        }
    }
}

/// Track actual normal window geometry, separate from temporary mini/fullscreen
/// modes. Persistence is debounced during a drag and flushed on every exit.
#[derive(Default)]
pub struct WindowMemory {
    key: Option<MachineKey>,
    current: Option<Placement>,
    baseline: Option<Placement>,
    save_at: Option<Instant>,
}

impl WindowMemory {
    pub fn new(key: Option<MachineKey>) -> Self {
        let current = key.as_ref().and_then(MachineKey::load);
        Self {
            key,
            baseline: current.clone(),
            current,
            save_at: None,
        }
    }

    pub fn current(&self) -> Option<&Placement> {
        self.current.as_ref()
    }

    /// The embedded viewer issues its window commands at the end of the
    /// current frame. Establish the fitted baseline now, without ignoring
    /// real user moves while waiting for the next frame.
    pub fn restore_geometry(&mut self, hwnd: isize, minimum: WindowSize) -> Option<Geometry> {
        let fallback = if self.current.is_some() {
            minimum
        } else {
            self.key.as_ref()?.legacy_size()?
        };
        let display = Display::target(self.current(), hwnd);
        let target = display.geometry(self.current(), fallback, minimum, None);
        if self.current == self.baseline
            && let Some(position) = target.position
        {
            self.current = Some(display.placement(position, target.client, target.maximized));
            self.baseline = self.current.clone();
        }
        Some(target)
    }

    pub fn observe(&mut self, hwnd: isize) {
        self.observe_with_caption(hwnd, None);
    }

    /// Only a custom fixed-content session provides a measured caption.
    /// A fixed *remote* desktop (including the 4K preset) still uses DIPs.
    pub fn observe_with_caption(&mut self, hwnd: isize, fixed_caption: Option<f64>) {
        if let Some(placement) = Placement::read(hwnd as _, self.current(), fixed_caption) {
            self.record(placement, Instant::now());
        }
    }

    /// A restored window may have been fitted to a temporary, smaller display.
    /// Simply opening and closing it must not erase the user's original layout.
    pub fn restored(&mut self, hwnd: isize) {
        if let Some(placement) = Placement::read(hwnd as _, self.current(), None) {
            if self.baseline.is_some() {
                self.baseline = Some(placement.clone());
            }
            self.record(placement, Instant::now());
        }
    }

    fn record(&mut self, placement: Placement, now: Instant) {
        if self.current.as_ref() != Some(&placement) {
            self.current = Some(placement);
            self.save_at = (self.key.is_some() && self.current != self.baseline)
                .then_some(now + Duration::from_millis(350));
        }
    }

    pub fn settle(&mut self) -> Option<Instant> {
        if self.save_at.is_some_and(|time| Instant::now() >= time) {
            self.flush();
        }
        self.save_at
    }

    pub fn flush(&mut self) {
        self.save_at = None;
        if self.current != self.baseline
            && let (Some(key), Some(current)) = (&self.key, &self.current)
            && key.save(current).is_ok()
        {
            self.baseline = self.current.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_workspace_before_selecting_a_screen_near_a_seam() {
        let monitor = RECT {
            left: 1920,
            top: -651,
            right: 4080,
            bottom: 3189,
        };
        let raw = RECT {
            left: 1292,
            top: -652,
            right: 2492,
            bottom: 248,
        };
        let work = RECT {
            left: 1968,
            top: -611,
            ..monitor
        };
        let screen = workspace_to_screen(raw, monitor, work);
        assert!((raw.left + raw.right) / 2 < monitor.left);
        assert!((screen.left + screen.right) / 2 > monitor.left);
        assert_eq!(
            [screen.left, screen.top, screen.right, screen.bottom],
            [1340, -612, 2540, 288]
        );
        let bottom_bar = RECT {
            bottom: 3149,
            ..monitor
        };
        let same = workspace_to_screen(raw, monitor, bottom_bar);
        assert_eq!(
            [same.left, same.top, same.right, same.bottom],
            [1292, -652, 2492, 248]
        );
    }

    const DEFAULT: WindowSize = WindowSize {
        width: 1120,
        height: 720,
    };
    const MIN: WindowSize = WindowSize {
        width: 440,
        height: 320,
    };

    fn sample() -> (Display, Placement) {
        (
            Display {
                name: "second".into(),
                origin: [3840, -651],
                area: [2160, 3840],
                other_work_areas: Vec::new(),
                desktop: [6000, 3840],
                dpi: 144,
            },
            Placement {
                display: "second".into(),
                work: [2160, 3840],
                desktop: [6000, 3840],
                dpi: 144,
                offset: [172, 374],
                client: [1321, 923],
                maximized: false,
            },
        )
    }

    fn secondary(dpi: u32) -> Display {
        Display {
            name: "4K".into(),
            origin: [-3840, -720],
            area: [3840, 2080],
            other_work_areas: vec![[0, 0, 1920, 1040]],
            desktop: [5760, 2160],
            dpi,
        }
    }

    #[test]
    fn same_screen_maximize_uses_the_live_restore_rectangle_not_a_debounced_move() {
        assert!(!Placement::normal_on_current_monitor(0));
        let previous = secondary(144).placement([-3320, -450], [1743, 952], false);
        let live = secondary(144).placement([-3251, -333], [1801, 1201], true);
        assert_eq!(
            secondary(144).maximized(Some(&live), Some(&previous), None),
            Some(live.clone())
        );
        assert_eq!(
            secondary(144).maximized(Some(&live), None, None),
            Some(live)
        );
        assert_eq!(
            secondary(144).maximized(None, Some(&previous), None),
            Some(Placement {
                maximized: true,
                ..previous
            })
        );
        assert_eq!(secondary(144).maximized(None, None, None), None);
    }

    #[test]
    fn exact_session_restore_keeps_an_oversize_picture_but_rejects_an_unusable_layout() {
        let saved = secondary(144).placement([-3840, -720], [3840, 2217], false);
        let expected = Geometry {
            position: Some([-3840, -720]),
            client: [3840, 2217],
            maximized: false,
        };
        assert_eq!(secondary(144).exact_geometry(&saved), Some(expected));
        // Startup fitting remains bounded by the work area.
        assert_eq!(
            secondary(144)
                .geometry(Some(&saved), DEFAULT, MIN, None)
                .client,
            [3840, 2080]
        );
        assert_eq!(secondary(192).exact_geometry(&saved), None);
        let mut moved = secondary(144);
        moved.area[1] -= 32;
        assert_eq!(moved.exact_geometry(&saved), None);
        let removed = Placement {
            display: "missing".into(),
            ..saved.clone()
        };
        assert_eq!(secondary(144).exact_geometry(&removed), None);
        let hidden = Placement {
            offset: [0, -9000],
            ..saved
        };
        assert_eq!(secondary(144).exact_geometry(&hidden), None);
    }

    #[test]
    fn maximized_move_rebases_normal_bounds_before_freezing_fullscreen() {
        let hd = Display {
            name: "HD".into(),
            origin: [0, 0],
            area: [1920, 1040],
            other_work_areas: Vec::new(),
            desktop: [5760, 2160],
            dpi: 96,
        };
        let normal = hd.placement([50, 35], [1200, 800], false);
        for dpi in [96, 120, 144, 192] {
            let saved = secondary(dpi).maximized_from(&normal, None);
            assert_eq!(
                secondary(dpi).maximized(Some(&normal), None, None),
                Some(saved.clone())
            );
            assert_eq!(
                secondary(dpi).maximized(Some(&normal), Some(&saved), None),
                Some(saved.clone())
            );
            let client = [1200 * dpi / 96, 800 * dpi / 96];
            assert_eq!(saved.dpi, dpi);
            assert_eq!(saved.work, [3840, 2080]);
            assert_eq!(saved.client, client);
            assert_eq!(saved.display, "4K");
            assert!(saved.maximized());
            let [w, h] = client.map(|v| v as i32);
            let target = secondary(dpi).geometry(Some(&saved), DEFAULT, MIN, None);
            assert_eq!(
                target.position,
                Some([-3840 + (3840 - w) / 2, -720 + (2080 - h) / 2])
            );
            assert_eq!(target.client, client);
            assert!(target.maximized);
            assert_eq!(secondary(dpi).maximized_from(&saved, None), saved);
        }
    }

    #[test]
    fn custom_maximized_move_keeps_picture_pixels_when_normal_rectangle_stays_behind() {
        let hd = || Display {
            name: "HD".into(),
            origin: [0, 0],
            area: [1920, 1040],
            other_work_areas: Vec::new(),
            desktop: [5760, 2160],
            dpi: 96,
        };
        let source = hd().placement([50, 35], [1321, 923], true);
        let ordinary = secondary(144)
            .maximized(Some(&source), Some(&source), None)
            .unwrap();
        assert_eq!(ordinary.client, [1982, 1385]);
        let custom = secondary(144)
            .maximized(Some(&source), Some(&source), Some(38.))
            .unwrap();
        assert_eq!(custom.client, [1321, 942]);
        assert_eq!(custom.offset, [(3840 - 1321) / 2, (2080 - 942) / 2]);
        assert!(custom.maximized);
        assert_eq!(
            secondary(144).maximized(Some(&source), Some(&custom), Some(38.)),
            Some(custom.clone())
        );
        let back = hd()
            .maximized(Some(&custom), Some(&custom), Some(38.))
            .unwrap();
        assert_eq!(back.client, source.client);
        assert!(back.maximized);
    }

    #[test]
    fn custom_maximized_move_accepts_a_new_origin_but_rejects_windows_scaled_pixels() {
        let source = Placement {
            display: "HD".into(),
            dpi: 96,
            client: [1321, 923],
            maximized: true,
            ..sample().1
        };
        let scaled = secondary(144).placement([-3613, -403], [1982, 1385], true);
        let expected = Placement {
            client: [1321, 942],
            ..scaled.clone()
        };
        for previous in [&source, &expected] {
            assert_eq!(
                secondary(144).maximized(Some(&scaled), Some(previous), Some(38.)),
                Some(expected.clone())
            );
        }
        // A normal user resize immediately followed by maximize still wins.
        let dragged = Placement {
            maximized: false,
            ..expected
        };
        assert_eq!(
            secondary(144).maximized(Some(&scaled), Some(&dragged), Some(38.)),
            Some(scaled)
        );
    }

    #[test]
    fn fullscreen_round_trip_preserves_odd_pixels_and_refits_only_on_layout_change() {
        let saved = secondary(144).placement([-3301, -501], [1801, 1201], false);
        let restore = |screen: Display| screen.geometry(Some(&saved), DEFAULT, MIN, None);
        let exact = Geometry {
            position: Some([-3301, -501]),
            client: [1801, 1201],
            maximized: false,
        };
        assert_eq!(restore(secondary(144)), exact);
        assert_eq!(restore(secondary(192)).client, [2401, 1601]);
        let mut only = secondary(96);
        only.name = "HD".into();
        only.origin = [0, 0];
        only.area = [1920, 1040];
        only.desktop = [1920, 1080];
        only.other_work_areas.clear();
        assert_eq!(restore(only).position, Some([359, 119]));
        assert_eq!(restore(secondary(144)), exact);
    }

    #[test]
    fn same_monitor_round_trips_every_physical_pixel_and_negative_desktop_coordinates() {
        let (mut display, mut saved) = sample();
        let normal = display.geometry(Some(&saved), DEFAULT, MIN, None);
        assert_eq!(
            normal,
            Geometry {
                position: Some([4012, -277]),
                client: [1321, 923],
                maximized: false
            }
        );
        saved.maximized = true;
        display.origin = [-2160, 36];
        let moved = display.geometry(Some(&saved), DEFAULT, MIN, None);
        assert_eq!(
            moved,
            Geometry {
                position: Some([-1988, 410]),
                maximized: true,
                ..normal
            }
        );
        saved.offset = [-11, 0];
        assert_eq!(
            display.geometry(Some(&saved), DEFAULT, MIN, None).position,
            Some([-2171, 36])
        );
    }

    #[test]
    fn preserve_a_window_spanning_a_landscape_and_a_portrait_display() {
        let (mut display, mut saved) = sample();
        saved.offset = [-729, 852];
        saved.client = [2876, 1746];
        let kept = display.geometry(Some(&saved), DEFAULT, MIN, None);
        assert_eq!(kept.position, Some([3111, 201]));
        assert_eq!(kept.client, saved.client);
        display.desktop = display.area;
        let single = display.geometry(Some(&saved), DEFAULT, MIN, None);
        assert_eq!(single.position, Some([3840, 201]));
        assert_eq!(single.client, [2160, 1746]);
    }

    #[test]
    fn mini_keeps_both_viewers_out_of_a_desktop_gap_without_moving_the_restore_target() {
        let (mut display, mut saved) = sample();
        display.other_work_areas = vec![[0, 0, 3840, 2160]];
        saved.offset = [-990, 41];
        saved.client = [2000, 1000];
        let original = display.exact_geometry(&saved).unwrap();
        assert_eq!(original.position, Some([2850, -610]));
        for size in [[720, 495], [825, 551]] {
            assert_eq!(display.mini_position(&saved, size), Some([3840, -610]));
            assert_eq!(display.exact_geometry(&saved), Some(original));
        }
        saved.offset = [172, 374];
        assert_eq!(display.mini_position(&saved, [720, 495]), None);
        saved.maximized = true;
        assert_eq!(
            display.mini_position(&saved, [720, 495]),
            Some([4012, -277])
        );
        saved.offset = [1990, 3610];
        assert_eq!(
            display.mini_position(&saved, [720, 495]),
            Some([5280, 2694])
        );
        let other = secondary(96);
        assert_eq!(other.mini_position(&saved, [480, 330]), Some([-2160, 155]));
    }

    #[test]
    fn title_on_a_higher_adjacent_monitor_is_accessible_but_a_gap_is_not() {
        let (mut display, mut saved) = sample();
        display.origin = [0, 0];
        display.area = [3840, 2160];
        display.other_work_areas = vec![[3840, -651, 6000, 3189]];
        saved.work = display.area;
        saved.offset = [2201, -221];
        saved.client = [2456, 1327];
        assert_eq!(
            display.geometry(Some(&saved), DEFAULT, MIN, None).position,
            Some([2201, -221])
        );
        saved.offset = [200, -221];
        assert_eq!(
            display.geometry(Some(&saved), DEFAULT, MIN, None).position,
            Some([200, 0])
        );
    }

    #[test]
    fn rescale_from_original_pixels_and_never_rescale_fixed_content() {
        let (mut display, mut saved) = sample();
        display.dpi = 120;
        saved.maximized = true;
        let target = display.geometry(Some(&saved), DEFAULT, MIN, None);
        assert_eq!(target.position, Some([3983, -339]));
        assert_eq!(target.client, [1101, 769]);
        let fixed = display.geometry(Some(&saved), DEFAULT, MIN, Some([2560, 1488]));
        assert!(!fixed.maximized);
        assert_eq!(fixed.client, [2560, 1488]);
        assert_eq!(fixed.position, Some([3840, -339]));
    }

    #[test]
    fn display_removed_or_shrunk_fits_without_losing_the_preferred_layout() {
        let (mut display, mut saved) = sample();
        display.name = "primary".into();
        display.origin = [0, 40];
        display.area = [1920, 1040];
        let fit = display.geometry(Some(&saved), DEFAULT, MIN, None);
        assert_eq!(fit.position, Some([299, 98]));
        assert_eq!(fit.client, saved.client);
        display.name = saved.display.clone();
        saved.offset = [5000, -800];
        saved.client = [2560, 500];
        let fit = display.geometry(Some(&saved), DEFAULT, MIN, None);
        assert_eq!(fit.client, [1920, 500]);
        assert_eq!(fit.position, Some([0, 40]));
        let small = display.geometry(
            None,
            WindowSize {
                width: 50,
                height: 5000,
            },
            MIN,
            None,
        );
        assert_eq!(small.client, [660, 1040]);
        assert_eq!(small.position, None);
    }

    #[test]
    fn separate_records_for_machines_and_fixed_windows_reject_corruption() {
        let temp = tempfile::tempdir().unwrap();
        let local = MachineKey::new("fixture.local", 5900).unwrap();
        let (_, mut saved) = sample();
        for x in [181, 333] {
            saved.offset[0] = x;
            local.save_at(temp.path(), &saved).unwrap();
            assert_eq!(local.load_at(temp.path()).as_ref(), Some(&saved));
        }
        for key in [
            local.fixed(),
            MachineKey::new("fixture.local", 5901).unwrap(),
            MachineKey::new("other.local", 5900).unwrap(),
        ] {
            assert!(key.load_at(temp.path()).is_none());
            let mut other = saved.clone();
            other.maximized = true;
            key.save_at(temp.path(), &other).unwrap();
            assert_eq!(key.load_at(temp.path()), Some(other));
            assert_eq!(local.load_at(temp.path()).as_ref(), Some(&saved));
        }
        let file = temp.path().join(format!("{}.json", local.0));
        for data in ["{".into(), "[]".into(), " ".repeat(1025)] {
            std::fs::write(&file, data).unwrap();
            assert!(local.load_at(temp.path()).is_none());
        }
        saved.dpi = 0;
        assert!(local.save_at(temp.path(), &saved).is_err());
        std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(local.load_at(temp.path()).is_none());
    }

    #[test]
    fn a_move_without_resize_is_dirty_and_repeated_notifications_do_not_delay_saving() {
        let (_, saved) = sample();
        let mut memory = WindowMemory {
            key: MachineKey::new("fixture.local", 5900),
            current: Some(saved.clone()),
            baseline: Some(saved.clone()),
            save_at: None,
        };
        let now = Instant::now();
        let mut moved = saved.clone();
        moved.offset[1] += 1;
        memory.record(moved.clone(), now);
        let deadline = memory.save_at.unwrap();
        memory.record(moved, now + Duration::from_millis(200));
        assert_eq!(memory.save_at, Some(deadline));
        memory.record(saved.clone(), now + Duration::from_millis(250));
        assert!(memory.save_at.is_none());
        memory.record(
            Placement {
                maximized: true,
                ..saved
            },
            now,
        );
        assert!(memory.save_at.is_some());
    }
}
