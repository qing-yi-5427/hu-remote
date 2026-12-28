use ard_links::window_size::{
    Display, FixedWindowSize, Geometry, MachineKey, Placement, WindowMemory, WindowSize,
};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    platform::windows::WindowExtWindows,
    window::{Fullscreen, ResizeDirection, Window},
};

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

    fn minimum(self, dpi: f64) -> PhysicalSize<u32> {
        let size = self.client_size(dpi);
        let min = MINIMUM.to_physical::<u32>(dpi);
        PhysicalSize::new(min.width.min(size.width), min.height.min(size.height))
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
        window.set_min_inner_size(Some(self.minimum(window.scale_factor())));
        let size = self.client_size(window.scale_factor());
        window.set_inner_size(size);
        window.inner_size() == size
    }
}

pub(super) struct ViewerWindows {
    fullscreen_restore: Option<Placement>,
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

    pub(super) fn observe(&mut self, window: &Window, fixed: bool, mini: bool) {
        if !mini && window.fullscreen().is_none() {
            self.active(fixed).observe(window.hwnd());
        }
    }

    pub(super) fn save(&mut self, window: &Window, fixed: bool, mini: bool) {
        // A close request can precede the final queued move/size notification.
        self.observe(window, fixed, mini);
        self.active(fixed).flush();
    }

    pub(super) fn toggle_fullscreen(&mut self, window: &Window, fixed: bool, mini: bool) {
        if window.fullscreen().is_none() {
            // Choose the monitor while the original (possibly maximized)
            // HWND still identifies it, before any restore/WM_DPICHANGED.
            let monitor = window.current_monitor();
            self.save(window, fixed, mini);
            self.fullscreen_restore = if mini {
                Placement::capture(window.hwnd())
            } else {
                self.active(fixed).current().cloned()
            };
            if window.is_maximized() && self.fullscreen_restore.is_some() {
                window.set_maximized(false);
            }
            window.set_fullscreen(Some(Fullscreen::Borderless(monitor)));
        } else {
            window.set_fullscreen(None);
            if let Some(saved) = self.fullscreen_restore.take() {
                // A fixed desktop can have been manually resized since launch.
                // Restore its actual window, without reapplying the Mac preset.
                let minimum = if fixed || mini {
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
                let geometry = saved.restore(window.hwnd(), minimum);
                apply_bounds(window, geometry);
                if geometry.maximized {
                    window.set_maximized(true);
                }
            }
        }
    }

    pub(super) fn restore(&mut self, window: &Window, fixed: Option<FixedWindow>) {
        let geometry = self.geometry(fixed, window.hwnd());
        self.apply_geometry(window, fixed.is_some(), geometry);
    }

    pub(super) fn restore_from_mini(&mut self, window: &Window, fixed: Option<FixedWindow>) {
        // The configured pixel size is for new sessions. Restore the user's
        // last normal or maximized window from this session, including in fixed mode.
        if fixed.is_some()
            && let Some(geometry) = self.fixed.restore_geometry(
                window.hwnd(),
                WindowSize {
                    width: 1,
                    height: 1,
                },
            )
        {
            self.apply_geometry(window, true, geometry);
        } else {
            self.restore(window, fixed);
        }
    }

    fn apply_geometry(&mut self, window: &Window, fixed: bool, geometry: Geometry) {
        apply_bounds(window, geometry);
        if geometry.maximized {
            window.set_maximized(true);
        }
        self.active(fixed).restored(window.hwnd());
    }
}

pub(super) fn apply_bounds(window: &Window, geometry: Geometry) {
    if let Some(position) = geometry.position.map(PhysicalPosition::<i32>::from)
        && window.outer_position().ok() != Some(position)
    {
        window.set_outer_position(position);
    }
    let size = PhysicalSize::<u32>::from(geometry.client);
    if window.inner_size() != size {
        window.set_inner_size(size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn fixed_minimum_never_enlarges_small_custom_dimensions() {
        let fixed = FixedWindow::parse("640x480:38").unwrap();
        assert_eq!(fixed.minimum(1.0), PhysicalSize::new(440, 320));
        assert_eq!(fixed.minimum(1.5), PhysicalSize::new(640, 480));
        assert_eq!(fixed.minimum(2.0), fixed.client_size(2.0));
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
