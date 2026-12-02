use ard_links::window_size::{FixedWindowSize, MachineKey, WindowSize};
use std::time::{Duration, Instant};
use tao::{
    dpi::{LogicalSize, PhysicalSize, Size},
    event_loop::ControlFlow,
    monitor::MonitorHandle,
    platform::windows::MonitorHandleExtWindows,
    window::Window,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};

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

pub(super) fn initial_size(
    key: Option<&MachineKey>,
    monitor: Option<MonitorHandle>,
) -> LogicalSize<u32> {
    let size = key.and_then(MachineKey::load).unwrap_or(WindowSize {
        width: 1120,
        height: 720,
    });
    let work_area = monitor.and_then(|monitor| {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The monitor handle comes from Tao. The structure is writable for this call.
        unsafe { GetMonitorInfoW(HMONITOR(monitor.hmonitor() as _), &mut info) }
            .as_bool()
            .then(|| {
                PhysicalSize::new(
                    (info.rcWork.right - info.rcWork.left) as u32,
                    (info.rcWork.bottom - info.rcWork.top) as u32,
                )
                .to_logical::<u32>(monitor.scale_factor())
            })
    });
    fit_size(size, work_area)
}

fn fit_size(size: WindowSize, work_area: Option<LogicalSize<u32>>) -> LogicalSize<u32> {
    let mut width = size.width.max(MINIMUM.width);
    let mut height = size.height.max(MINIMUM.height);
    if let Some(area) = work_area {
        width = width.min(area.width.max(MINIMUM.width));
        height = height.min(area.height.max(MINIMUM.height));
    }
    LogicalSize::new(width, height)
}

fn logical_size(size: PhysicalSize<u32>, scale: f64) -> Option<WindowSize> {
    let size = size.to_logical::<f64>(scale);
    WindowSize::new(size.width, size.height)
}

pub(super) struct RememberedSize {
    key: Option<MachineKey>,
    normal: Option<WindowSize>,
    save_at: Option<Instant>,
}

impl RememberedSize {
    pub(super) fn new(key: Option<MachineKey>, window: &Window) -> Self {
        Self {
            key,
            normal: logical_size(window.inner_size(), window.scale_factor()),
            save_at: None,
        }
    }

    pub(super) fn observe(&mut self, window: &Window, size: PhysicalSize<u32>, mini: bool) {
        let restored = !mini
            && !window.is_minimized()
            && !window.is_maximized()
            && window.fullscreen().is_none()
            && size == window.inner_size();
        self.record(size, window.scale_factor(), restored);
    }

    fn record(&mut self, size: PhysicalSize<u32>, scale: f64, restored: bool) {
        if self.key.is_some()
            && restored
            && let Some(size) = logical_size(size, scale)
            && self.normal != Some(size)
        {
            self.normal = Some(size);
            self.save_at = Some(Instant::now() + Duration::from_millis(350));
        }
    }

    pub(super) fn settle(&mut self, flow: &mut ControlFlow) {
        if let Some(save_at) = self.save_at {
            if save_at <= Instant::now() {
                self.save();
            } else {
                *flow = ControlFlow::WaitUntil(save_at);
            }
        }
    }

    pub(super) fn save(&mut self) {
        if self.save_at.take().is_some()
            && let (Some(key), Some(size)) = (&self.key, self.normal)
        {
            let _ = key.save(size);
        }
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

    #[test]
    fn restored_size_is_bounded_by_monitor_work_area_and_viewer_minimum() {
        let area = Some(LogicalSize::new(1280, 680));
        let stored = WindowSize::new(2200.0, 50.0).unwrap();
        assert_eq!(fit_size(stored, area), LogicalSize::new(1280, 320));
    }

    #[test]
    fn dpi_change_and_nonnormal_sizes_do_not_replace_restored_size() {
        let mut remembered = RememberedSize {
            key: MachineKey::new("fixture.local", 5900),
            normal: None,
            save_at: None,
        };
        remembered.record(PhysicalSize::new(1500, 900), 1.5, true);
        let expected = WindowSize::new(1000.0, 600.0);
        assert_eq!(remembered.normal, expected);
        let pending = remembered.save_at;

        remembered.record(PhysicalSize::new(1920, 1080), 1.5, false);
        remembered.record(PhysicalSize::new(480, 330), 1.0, false);
        remembered.record(PhysicalSize::new(0, 0), 1.5, true);
        remembered.record(PhysicalSize::new(2000, 1200), 2.0, true);
        assert_eq!(remembered.normal, expected);
        assert_eq!(remembered.save_at, pending);

        remembered.record(PhysicalSize::new(1440, 960), 1.5, true);
        assert_eq!(remembered.normal, WindowSize::new(960.0, 640.0));
    }
}
