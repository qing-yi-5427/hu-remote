use std::time::{Duration, Instant};

use ard_links::window_size::{MachineKey, WindowSize};
use eframe::egui::{self, Pos2, Rect, Vec2, ViewportCommand, pos2, vec2};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};

const SETTLE: Duration = Duration::from_millis(225);
const SAVE_DELAY: Duration = Duration::from_millis(360);

pub fn set_double_click_time(ctx: &egui::Context, millis: u32) {
    ctx.options_mut(|options| {
        options.input_options.max_double_click_delay = f64::from(millis) / 1000.0;
    });
}

#[derive(Clone, Copy)]
struct NormalBounds {
    origin_px: Pos2,
    client_dip: Vec2,
}

impl NormalBounds {
    fn from_viewport(viewport: &egui::ViewportInfo, zoom: f32) -> Option<Self> {
        if viewport.maximized != Some(false)
            || viewport.minimized != Some(false)
            || viewport.fullscreen != Some(false)
        {
            return None;
        }
        let native_dpi = viewport.native_pixels_per_point?;
        let pixels_per_point = native_dpi * zoom;
        let origin_px = (viewport.outer_rect?.min.to_vec2() * pixels_per_point).to_pos2();
        let client_dip = viewport.inner_rect?.size() * zoom;
        (pixels_per_point > 0.0
            && origin_px.is_finite()
            && client_dip.is_finite()
            && client_dip.min_elem() > 0.0)
            .then_some(Self {
                origin_px,
                client_dip,
            })
    }
}

#[derive(Clone, Copy)]
pub struct Snapshot {
    normal: Option<NormalBounds>,
    maximized: bool,
}

#[derive(Default)]
pub struct Placement {
    normal: Option<NormalBounds>,
    settle_until: Option<Instant>,
    remembered: Option<Remembered>,
}

struct Remembered {
    machine: MachineKey,
    preferred: Option<WindowSize>,
    baseline: Option<WindowSize>,
    pending: Option<(WindowSize, Instant)>,
}

impl Placement {
    pub fn snapshot(&self, ctx: &egui::Context) -> Snapshot {
        Snapshot {
            normal: self.normal,
            maximized: ctx.input(|i| i.viewport().maximized == Some(true)),
        }
    }

    pub fn changed(&mut self, ctx: &egui::Context) {
        // The viewport can still describe the previous OS mode for an event-loop turn.
        self.settle_until = Some(Instant::now() + SETTLE);
        ctx.request_repaint_after(SETTLE);
    }

    pub fn enter_original(&mut self, machine: Option<MachineKey>) {
        self.remembered = machine.map(|machine| Remembered {
            preferred: machine.load(),
            machine,
            baseline: None,
            pending: None,
        });
    }

    pub fn leave_original(&mut self) {
        if let Some(mut remembered) = self.remembered.take() {
            remembered.save();
        }
    }

    pub fn observe(&mut self, ctx: &egui::Context, hwnd: isize, special: bool, min: Vec2) {
        let now = Instant::now();
        if let Some(delay) = self
            .settle_until
            .and_then(|until| until.checked_duration_since(now))
        {
            ctx.request_repaint_after(delay);
            return;
        }
        self.settle_until = None;
        let zoom = ctx.zoom_factor();
        let bounds = (!special)
            .then(|| ctx.input(|i| NormalBounds::from_viewport(i.viewport(), zoom)))
            .flatten();
        let mut preferred = None;
        if let Some(bounds) = bounds {
            self.normal = Some(bounds);
            if let Some(remembered) = &mut self.remembered {
                preferred = remembered.preferred.take();
                if preferred.is_none()
                    && let Some(size) = as_size(bounds.client_dip)
                {
                    remembered.observe(size, now);
                }
            }
        }
        if let Some(preferred) = preferred
            && let Some(mut bounds) = bounds
        {
            bounds.client_dip = vec2(preferred.width as f32, preferred.height as f32);
            self.place(ctx, hwnd, bounds, min);
            return;
        }
        if let Some(remembered) = &mut self.remembered
            && let Some((_, time)) = remembered.pending
        {
            if now >= time {
                remembered.save();
            } else {
                ctx.request_repaint_after(time - now);
            }
        }
    }

    pub fn restore(&mut self, ctx: &egui::Context, hwnd: isize, snapshot: Snapshot, min: Vec2) {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
        if let Some(bounds) = snapshot.normal {
            self.place(ctx, hwnd, bounds, min);
        }
        if snapshot.maximized {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
        }
        self.changed(ctx);
    }

    fn place(&mut self, ctx: &egui::Context, hwnd: isize, bounds: NormalBounds, min: Vec2) {
        let (native_dpi, frame, monitor_size) = ctx.input(|input| {
            let view = input.viewport();
            let frame = view
                .outer_rect
                .zip(view.inner_rect)
                .map_or(Vec2::ZERO, |(outer, inner)| {
                    (outer.size() - inner.size()).max(Vec2::ZERO)
                });
            (
                view.native_pixels_per_point.unwrap_or(1.0),
                frame,
                view.monitor_size,
            )
        });
        let zoom = ctx.zoom_factor();
        let pixels_per_point = native_dpi * zoom;
        let frame_px = frame * pixels_per_point;
        let desired_dip = bounds.client_dip.max(min * zoom);
        let (size_px, origin_px) = work_area(hwnd).map_or_else(
            || {
                let max_px = monitor_size.map_or(Vec2::INFINITY, |size| size * pixels_per_point);
                (
                    (desired_dip * native_dpi).min((max_px - frame_px).max(Vec2::splat(1.0))),
                    bounds.origin_px,
                )
            },
            |area| fit_in_work_area(area, bounds.origin_px, desired_dip * native_dpi, frame_px),
        );
        self.normal = Some(NormalBounds {
            origin_px,
            client_dip: size_px / native_dpi,
        });
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(size_px / pixels_per_point));
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(
            (origin_px.to_vec2() / pixels_per_point).to_pos2(),
        ));
        self.changed(ctx);
    }
}

impl Remembered {
    fn observe(&mut self, size: WindowSize, now: Instant) {
        let baseline = *self.baseline.get_or_insert(size);
        // Moving across DPI scales can round the actual client size by one DIP.
        if baseline.width.abs_diff(size.width) <= 1 && baseline.height.abs_diff(size.height) <= 1 {
            self.pending = None;
        } else if !self.pending.is_some_and(|(pending, _)| pending == size) {
            self.pending = Some((size, now + SAVE_DELAY));
        }
    }

    fn save(&mut self) {
        if let Some((size, _)) = self.pending.take()
            && self.machine.save(size).is_ok()
        {
            self.baseline = Some(size);
        }
    }
}

fn as_size(size: Vec2) -> Option<WindowSize> {
    WindowSize::new(f64::from(size.x), f64::from(size.y))
}

fn work_area(hwnd: isize) -> Option<Rect> {
    if hwnd == 0 {
        return None;
    }
    // SAFETY: MonitorFromWindow takes the HWND by value and returns null for an
    // invalid window; it has no pointer arguments.
    let monitor = unsafe { MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: monitor is non-null here, and info is a local MONITORINFO with
    // cbSize set that outlives the synchronous call.
    if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let work = info.rcWork;
    Some(Rect::from_min_max(
        pos2(work.left as f32, work.top as f32),
        pos2(work.right as f32, work.bottom as f32),
    ))
}

fn fit_in_work_area(work: Rect, origin: Pos2, size: Vec2, frame: Vec2) -> (Vec2, Pos2) {
    let size = size.min((work.size() - frame).max(Vec2::splat(1.0)));
    let upper = (work.max - size - frame).max(work.min);
    let origin = if Rect::from_min_size(origin, size + frame).intersects(work) {
        origin.clamp(work.min, upper)
    } else {
        work.center() - (size + frame) * 0.5
    };
    (size, origin)
}

pub fn fullscreen_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|input| input.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::F11, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_geometry_is_in_windows_dips_regardless_of_application_zoom() {
        let mut view = egui::ViewportInfo {
            native_pixels_per_point: Some(1.5),
            inner_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 500.0))),
            outer_rect: Some(Rect::from_min_size(pos2(-400.0, 60.0), vec2(700.0, 500.0))),
            fullscreen: Some(false),
            maximized: Some(false),
            minimized: Some(false),
            ..Default::default()
        };
        let bounds = NormalBounds::from_viewport(&view, 1.25).unwrap();
        assert_eq!(bounds.client_dip, vec2(875.0, 625.0));
        assert_eq!(bounds.origin_px, pos2(-750.0, 112.5));
        view.maximized = Some(true);
        assert!(NormalBounds::from_viewport(&view, 1.25).is_none());
        view.maximized = Some(false);
        view.fullscreen = Some(true);
        assert!(NormalBounds::from_viewport(&view, 1.25).is_none());
        view.fullscreen = Some(false);
        view.minimized = Some(true);
        assert!(NormalBounds::from_viewport(&view, 1.25).is_none());
    }

    #[test]
    fn restored_window_fits_the_current_work_area_after_a_monitor_is_removed() {
        let work = Rect::from_min_max(pos2(-1920.0, 40.0), pos2(0.0, 1080.0));
        let frame = vec2(16.0, 14.0);
        let (size, position) =
            fit_in_work_area(work, pos2(2600.0, 600.0), vec2(1440.0, 960.0), frame);
        assert_eq!(size, vec2(1440.0, 960.0));
        assert_eq!(
            Rect::from_min_size(position, size + frame).center(),
            work.center()
        );
        let (size, position) =
            fit_in_work_area(work, pos2(-1530.0, -60.0), vec2(2400.0, 1600.0), frame);
        assert_eq!(size, vec2(1904.0, 1026.0));
        assert_eq!(position, work.min);
    }

    #[test]
    fn a_clamped_restore_and_dpi_rounding_do_not_replace_saved_size() {
        let now = Instant::now();
        let mut saved = Remembered {
            machine: MachineKey::new("fixture.example", 5900).unwrap(),
            preferred: None,
            baseline: None,
            pending: None,
        };
        let from_current_display = WindowSize::new(1280.0, 690.0).unwrap();
        saved.observe(from_current_display, now);
        saved.observe(WindowSize::new(1279.0, 691.0).unwrap(), now);
        assert_eq!(saved.baseline, Some(from_current_display));
        assert!(saved.pending.is_none());
        let resized = WindowSize::new(1100.0, 620.0).unwrap();
        saved.observe(resized, now);
        assert_eq!(saved.pending, Some((resized, now + SAVE_DELAY)));
        saved.observe(from_current_display, now);
        assert!(saved.pending.is_none());
    }
}
