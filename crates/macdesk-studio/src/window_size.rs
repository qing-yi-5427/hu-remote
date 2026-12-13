use ard_links::window_size::{
    Display, FixedWindowSize, Geometry, MachineKey, WindowMemory, WindowSize,
};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize, Size},
    platform::windows::WindowExtWindows,
    window::Window,
};

pub(super) const MINIMUM: LogicalSize<u32> = LogicalSize::new(440, 320);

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

    pub(super) fn apply(self, window: &Window) -> bool {
        window.set_resizable(false);
        window.set_maximizable(false);
        window.set_min_inner_size(None::<Size>);
        let size = self.client_size(window.scale_factor());
        window.set_inner_size(size);
        window.inner_size() == size
    }
}

pub(super) struct ViewerWindows {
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

    pub(super) fn restore(&mut self, window: &Window, fixed: Option<FixedWindow>) {
        let geometry = self.geometry(fixed, window.hwnd());
        apply_bounds(window, geometry);
        if geometry.maximized {
            window.set_maximized(true);
        }
        self.active(fixed.is_some()).restored(window.hwnd());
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
    fn fixed_display_pixels_are_preserved_and_only_caption_height_changes_at_dpi_boundaries() {
        let fixed = FixedWindow::parse("2560x1440:38").unwrap();
        assert_eq!(fixed.client_size(1.0), PhysicalSize::new(2560, 1478));
        assert_eq!(fixed.client_size(1.25), PhysicalSize::new(2560, 1488));
        assert_eq!(fixed.client_size(1.5), PhysicalSize::new(2560, 1497));
        assert_eq!(fixed.client_size(2.0), PhysicalSize::new(2560, 1516));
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
