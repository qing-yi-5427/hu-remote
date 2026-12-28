use ard_links::window_size::{
    Display, FixedWindowSize, Geometry, MachineKey, Placement, WindowMemory, WindowSize,
};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    platform::windows::WindowExtWindows,
    window::{Fullscreen, ResizeDirection, Window},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

pub(super) const MINIMUM: LogicalSize<u32> = LogicalSize::new(440, 320);

pub(super) fn resize_direction(edge: &str) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    Some(match edge {
        "n" => North,
        "ne" => NorthEast,
        "e" => East,
        "se" => SouthEast,
        "s" => South,
        "sw" => SouthWest,
        "w" => West,
        "nw" => NorthWest,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
pub(super) struct FixedWindow {
    content: FixedWindowSize,
    title_height: f64,
}

impl FixedWindow {
    pub(super) fn before_page_load(content: FixedWindowSize) -> Self {
        // Same layout as the bundled title bar. The WebView measures the
        // actual value before committing a fixed session.
        Self {
            content,
            title_height: 38.0,
        }
    }

    pub(super) fn parse(request: &str) -> Option<Self> {
        let (content, title_height) = request.split_once(':')?;
        let (width, height) = content.split_once('x')?;
        let content = FixedWindowSize::from_dimensions(width, height)?;
        let title_height = title_height.parse().ok()?;
        if !(1.0..=128.0).contains(&title_height) {
            return None;
        }
        Some(Self {
            content,
            title_height,
        })
    }

    pub(super) fn client_size(self, dpi: f64) -> PhysicalSize<u32> {
        let title_pixels = (self.title_height * dpi).round() as u32;
        PhysicalSize::new(self.content.width, self.content.height + title_pixels)
    }

    fn minimum(size: PhysicalSize<u32>, dpi: f64) -> LogicalSize<f64> {
        // Tao evaluates a logical minimum against the current monitor in
        // WM_GETMINMAXINFO. A physical minimum would stick to the launch DPI
        // and could exceed the entire mini window after moving to 100%.
        let size = size.to_logical::<f64>(dpi);
        LogicalSize::new(
            size.width.min(f64::from(MINIMUM.width)),
            size.height.min(f64::from(MINIMUM.height)),
        )
    }

    pub(super) fn at_new_dpi(
        self,
        current: PhysicalSize<u32>,
        previous: f64,
        next: f64,
    ) -> PhysicalSize<u32> {
        // Keep the picture's current physical dimensions after a manual drag.
        let old_caption = self.client_size(previous).height - self.content.height;
        let new_caption = self.client_size(next).height - self.content.height;
        PhysicalSize::new(
            current.width,
            current.height.saturating_sub(old_caption) + new_caption,
        )
    }

    pub(super) fn apply(self, window: &Window) -> bool {
        // Fixed describes the Mac display and the initial picture area only.
        let scale = window.scale_factor();
        let size = self.client_size(scale);
        window.set_min_inner_size(Some(Self::minimum(size, scale)));
        window.set_inner_size(size);
        window.inner_size() == size
    }

    pub(super) fn correct_normal_size(window: &Window, size: PhysicalSize<u32>) {
        // Only a very small custom picture needs a lower limit on a denser
        // display. Tao's setter also restores maximized windows, so the caller
        // must check that the user is still in normal mode.
        let minimum = Self::minimum(size, window.scale_factor());
        if minimum != MINIMUM.cast::<f64>() {
            window.set_min_inner_size(Some(minimum));
        }
        if window.inner_size() != size {
            window.set_inner_size(size);
        }
    }
}

pub(super) struct FixedDpi {
    scale: f64,
    pending: Option<PhysicalSize<u32>>,
}

impl FixedDpi {
    pub(super) fn new(scale: f64) -> Self {
        Self {
            scale,
            pending: None,
        }
    }

    pub(super) fn changed(
        &mut self,
        event: f64,
        actual: f64,
        fixed: Option<FixedWindow>,
        client: PhysicalSize<u32>,
    ) -> Option<PhysicalSize<u32>> {
        // Tao queues WM_DPICHANGED events raised inside a fullscreen/mini
        // action. Its final HWND already has the restored size and DPI.
        if event != actual || self.scale == event {
            return None;
        }
        let previous = std::mem::replace(&mut self.scale, event);
        self.pending = fixed.map(|f| f.at_new_dpi(client, previous, event));
        self.pending
    }

    pub(super) fn correction(&mut self) -> Option<PhysicalSize<u32>> {
        // On Windows 11 Tao can apply the OS-suggested rectangle after the
        // callback. Check once after that message, never continuously resize.
        self.pending.take()
    }
}

pub(super) struct ViewerWindows {
    // Placement holds the normal rectangle, even when maximized. Keep the
    // visible frame too so an already successful Tao restore needs no resize.
    fullscreen_restore: Option<(Placement, Frame)>,
    normal: WindowMemory,
    fixed: WindowMemory,
    default_size: WindowSize,
}

impl ViewerWindows {
    pub(super) fn new(key: Option<MachineKey>) -> Self {
        let normal = WindowMemory::new(key.clone());
        let default_size = if normal.current().is_none() {
            key.as_ref().and_then(MachineKey::legacy_size)
        } else {
            None
        }
        .unwrap_or(WindowSize {
            width: 1120,
            height: 720,
        });
        let fixed = WindowMemory::new(key.map(|key| key.fixed()));
        Self {
            fullscreen_restore: None,
            normal,
            fixed,
            default_size,
        }
    }

    pub(super) fn geometry(&self, fixed: Option<FixedWindow>, hwnd: isize) -> Geometry {
        let preferred = if fixed.is_some() {
            self.fixed.current().or_else(|| self.normal.current())
        } else {
            self.normal.current()
        };
        let display = Display::target(preferred, hwnd);
        let exact = fixed.map(|f| f.client_size(display.scale()).into());
        display.geometry(
            preferred,
            self.default_size,
            WindowSize {
                width: MINIMUM.width,
                height: MINIMUM.height,
            },
            exact,
        )
    }

    pub(super) fn active(&mut self, fixed: bool) -> &mut WindowMemory {
        if fixed {
            &mut self.fixed
        } else {
            &mut self.normal
        }
    }

    pub(super) fn observe(&mut self, window: &Window, fixed: Option<FixedWindow>, mini: bool) {
        if !mini && window.fullscreen().is_none() {
            self.active(fixed.is_some())
                .observe_with_caption(window.hwnd(), fixed.map(|f| f.title_height));
        }
    }

    pub(super) fn save(&mut self, window: &Window, fixed: Option<FixedWindow>, mini: bool) {
        // A close request can precede the final queued move/size notification.
        self.observe(window, fixed, mini);
        self.active(fixed.is_some()).flush();
    }

    pub(super) fn toggle_fullscreen(
        &mut self,
        window: &Window,
        fixed: Option<FixedWindow>,
        mini: bool,
    ) {
        if window.fullscreen().is_none() {
            // Keep the maximized HWND on its monitor. An explicit SW_RESTORE
            // here would briefly show a smaller window before fullscreen.
            let monitor = window.current_monitor();
            self.save(window, fixed, mini);
            let saved = if mini {
                Placement::capture(window.hwnd())
            } else {
                self.active(fixed.is_some()).current().cloned()
            };
            self.fullscreen_restore = saved.map(|saved| (saved, Frame::capture(window)));
            window.set_fullscreen(Some(Fullscreen::Borderless(monitor)));
        } else {
            window.set_fullscreen(None);
            if let Some((saved, frame)) = self.fullscreen_restore.take() {
                if frame.restore_if_placed(window, &saved) {
                    return;
                }
                let geometry = temporary_bounds(&saved, window.hwnd(), fixed, mini);
                restore_bounds(window, geometry, fixed.is_some() && !mini);
            }
        }
    }

    pub(super) fn restore(&mut self, window: &Window, fixed: Option<FixedWindow>) {
        let geometry = self.geometry(fixed, window.hwnd());
        self.apply_geometry(window, fixed.is_some(), geometry);
    }

    pub(super) fn enter_mini(&mut self, window: &Window, fixed: Option<FixedWindow>) {
        // SW_RESTORE can put a moved maximized HWND back on the old monitor.
        // Select both the position and physical size before leaving maximized.
        let mut bounds = mini_bounds(window.scale_factor());
        bounds.position = match self.active(fixed.is_some()).current() {
            Some(saved) => saved.mini_position(window.hwnd(), bounds.client),
            None if window.is_maximized() => window.current_monitor().map(|m| m.position().into()),
            None => None,
        };
        window.set_maximized(false);
        apply_bounds(window, bounds);
        window.set_always_on_top(true);
    }

    pub(super) fn restore_from_mini(&mut self, window: &Window, fixed: Option<FixedWindow>) {
        // The configured pixel size is for new sessions. Restore the user's
        // last normal or maximized window from this session, including in fixed mode.
        if let Some(saved) = self.active(fixed.is_some()).current() {
            let geometry = temporary_bounds(saved, window.hwnd(), fixed, false);
            self.apply_geometry(window, fixed.is_some(), geometry);
        } else {
            self.restore(window, fixed);
        }
    }

    fn apply_geometry(&mut self, window: &Window, fixed: bool, geometry: Geometry) {
        restore_bounds(window, geometry, fixed);
        self.active(fixed).restored(window.hwnd());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Frame {
    position: Option<PhysicalPosition<i32>>,
    outer: PhysicalSize<u32>,
    client: PhysicalSize<u32>,
    maximized: bool,
}

impl Frame {
    fn capture(window: &Window) -> Self {
        Self {
            position: window.outer_position().ok(),
            outer: window.outer_size(),
            client: window.inner_size(),
            maximized: window.is_maximized(),
        }
    }

    fn restore_if_placed(self, window: &Window, saved: &Placement) -> bool {
        // Placement::capture rebases an old normal rectangle to the current
        // monitor. Check the raw Win32 placement too, or a later SW_RESTORE
        // could still jump back to the monitor the maximized window left.
        let placed = || {
            (!self.maximized || Placement::normal_on_current_monitor(window.hwnd()))
                && Placement::capture(window.hwnd()).as_ref() == Some(saved)
        };
        if !placed() {
            return false;
        }
        let current = Self::capture(window);
        if current == self {
            return true;
        }
        // Tao can restore WS_MAXIMIZE and the normal placement but leave
        // the outer frame at the monitor rectangle. Keep the HWND maximized
        // and put its invisible resize borders back without flashing a
        // normal window between fullscreen and maximize.
        let Some(position) = self.position else {
            return false;
        };
        if !self.maximized || !current.maximized {
            return false;
        }
        // SAFETY: the HWND is owned by this event loop. Size and position
        // came from this same window and its unchanged monitor placement.
        let applied = unsafe {
            SetWindowPos(
                window.hwnd() as _,
                std::ptr::null_mut(),
                position.x,
                position.y,
                self.outer.width as i32,
                self.outer.height as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
        applied != 0 && Self::capture(window) == self && placed()
    }
}

fn mini_bounds(scale: f64) -> Geometry {
    Geometry {
        position: None,
        client: LogicalSize::new(480., 330.)
            .to_physical::<u32>(scale)
            .into(),
        maximized: false,
    }
}

fn temporary_bounds(
    saved: &Placement,
    hwnd: isize,
    fixed: Option<FixedWindow>,
    mini: bool,
) -> Geometry {
    // A custom 4K picture plus its caption may exceed the desktop height.
    // Fit it to a work area only when the original layout is unavailable.
    saved.restore_exact(hwnd).unwrap_or_else(|| {
        if !mini && let Some(fixed) = fixed {
            return saved.restore_fixed(hwnd, fixed.title_height);
        }
        let minimum = if mini {
            WindowSize {
                width: 1,
                height: 1,
            }
        } else {
            WindowSize {
                width: MINIMUM.width,
                height: MINIMUM.height,
            }
        };
        saved.restore(hwnd, minimum)
    })
}

fn restore_bounds(window: &Window, geometry: Geometry, fixed: bool) {
    if window.is_maximized() {
        window.set_maximized(false);
    }
    set_normal_bounds(window, geometry, fixed);
    if geometry.maximized {
        window.set_maximized(true);
    }
}

pub(super) fn apply_bounds(window: &Window, geometry: Geometry) {
    set_normal_bounds(window, geometry, false);
}

fn set_normal_bounds(window: &Window, geometry: Geometry, fixed: bool) {
    if let Some(position) = geometry.position.map(PhysicalPosition::<i32>::from)
        && window.outer_position().ok() != Some(position)
    {
        window.set_outer_position(position);
    }
    let size = PhysicalSize::<u32>::from(geometry.client);
    if fixed {
        // Maximized moves skip the normal DPI callback. Recheck the minimum
        // on the destination before maximizing again, while Tao can resize.
        FixedWindow::correct_normal_size(window, size);
    } else if window.inner_size() != size {
        window.set_inner_size(size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_uses_the_entry_dpi_before_leaving_maximized() {
        let second = mini_bounds(1.5);
        assert_eq!(second.client, [720, 495]);
        assert!(!second.maximized);
        let first = mini_bounds(1.25);
        assert_eq!(first.client, [600, 413]);
        assert_eq!(mini_bounds(1.0).position, None);
    }

    #[test]
    fn studio_grips_cover_only_the_eight_native_resize_directions() {
        use ResizeDirection::*;
        assert_eq!(
            ["nw", "n", "ne", "w", "e", "sw", "s", "se"].map(resize_direction),
            [
                NorthWest, North, NorthEast, West, East, SouthWest, South, SouthEast
            ]
            .map(Some)
        );
        assert_eq!(resize_direction(""), None);
        assert_eq!(resize_direction("center"), None);
    }

    #[test]
    fn fixed_display_pixels_are_preserved_and_only_caption_height_changes_at_dpi_boundaries() {
        let fixed = FixedWindow::parse("2560x1440:38").unwrap();
        assert_eq!(fixed.client_size(1.0), PhysicalSize::new(2560, 1478));
        assert_eq!(fixed.client_size(1.25), PhysicalSize::new(2560, 1488));
        assert_eq!(fixed.client_size(1.5), PhysicalSize::new(2560, 1497));
        assert_eq!(fixed.client_size(2.0), PhysicalSize::new(2560, 1516));
        assert_eq!(
            fixed.at_new_dpi(fixed.client_size(1.5), 1.5, 1.25),
            fixed.client_size(1.25)
        );
        let dragged = PhysicalSize::new(1321, 923);
        let moved = fixed.at_new_dpi(dragged, 1.5, 2.0);
        assert_eq!(moved, PhysicalSize::new(1321, 942));
        assert_eq!(fixed.at_new_dpi(moved, 2.0, 1.5), dragged);
    }

    #[test]
    fn repeated_or_buffered_dpi_notifications_do_not_resize_a_restored_fixed_window() {
        let fixed = FixedWindow::parse("3840x2160:38");
        let restored = PhysicalSize::new(3840, 2217);
        let mut dpi = FixedDpi::new(1.5);
        assert_eq!(dpi.changed(1.0, 1.5, fixed, restored), None);
        assert_eq!(dpi.changed(1.5, 1.5, fixed, restored), None);
        assert_eq!(dpi.correction(), None);
    }

    #[test]
    fn moving_a_custom_window_retains_dragged_pixels_and_only_corrects_once() {
        let fixed = FixedWindow::parse("3840x2160:38");
        let dragged = PhysicalSize::new(1321, 923);
        let moved = PhysicalSize::new(1321, 942);
        let mut dpi = FixedDpi::new(1.0);
        assert_eq!(dpi.changed(1.5, 1.5, fixed, dragged), Some(moved));
        assert_eq!(dpi.correction(), Some(moved));
        assert_eq!(dpi.correction(), None);
        // No fixed-window resizing during a fullscreen or mini transition.
        assert_eq!(dpi.changed(2.0, 2.0, None, moved), None);
        assert_eq!(dpi.correction(), None);
    }

    #[test]
    fn fixed_minimum_never_enlarges_small_custom_dimensions() {
        let fixed = FixedWindow::parse("640x480:38").unwrap();
        let minimum =
            |dpi| FixedWindow::minimum(fixed.client_size(dpi), dpi).to_physical::<u32>(dpi);
        assert_eq!(minimum(1.0), PhysicalSize::new(440, 320));
        assert_eq!(minimum(1.5), PhysicalSize::new(640, 480));
        assert_eq!(minimum(2.0), fixed.client_size(2.0));
    }

    #[test]
    fn small_fixed_restore_after_a_maximized_move_needs_the_destination_minimum() {
        let fixed = FixedWindow::parse("640x480:38").unwrap();
        let source = fixed.client_size(1.0);
        let target = fixed.at_new_dpi(source, 1.0, 1.5);
        assert_eq!(target, PhysicalSize::new(640, 537));
        let stale = FixedWindow::minimum(source, 1.0).to_physical::<u32>(1.5);
        assert_eq!(stale.width, 660);
        assert!(stale.width > target.width);
        let updated = FixedWindow::minimum(target, 1.5).to_physical::<u32>(1.5);
        assert_eq!(updated, PhysicalSize::new(640, 480));
    }

    #[test]
    fn fixed_minimum_tracks_dpi_and_fits_the_mini_window_on_either_display() {
        let fixed = FixedWindow::parse("3840x2160:38").unwrap();
        let limit = FixedWindow::minimum(fixed.client_size(1.5), 1.5);
        assert_eq!(limit.to_physical::<u32>(1.5), PhysicalSize::new(660, 480));
        assert_eq!(limit.to_physical::<u32>(1.), PhysicalSize::new(440, 320));
        for scale in [1., 1.25, 1.5, 2.] {
            let min = limit.to_physical::<u32>(scale);
            let [width, height] = mini_bounds(scale).client;
            assert!(min.width <= width && min.height <= height);
        }
    }

    #[test]
    fn fixed_size_validation_has_no_monitor_or_encoder_cap() {
        assert!(FixedWindow::parse("5120x1440:38").is_some());
        assert!(FixedWindow::parse("1441x2561:37.5").is_some());
        assert!(FixedWindow::parse("16384x16384:38").is_some());
        for value in [
            "639x720:38",
            "640x479:38",
            "16385x720:38",
            "640x480:NaN",
            "640x480:0",
        ] {
            assert!(FixedWindow::parse(value).is_none(), "{value}");
        }
    }
}
