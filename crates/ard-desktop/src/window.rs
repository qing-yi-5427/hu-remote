use std::time::{Duration, Instant};

use ard_links::window_size::{
    Geometry, MachineKey, Placement as SavedPlacement, WindowMemory, WindowSize,
};
use eframe::egui::{self, Pos2, Rect, Vec2, ViewportCommand, pos2, vec2};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::UI::{
    HiDpi::GetDpiForWindow,
    Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
    WindowsAndMessaging::{
        GetWindowRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCLIENT, HTLEFT, HTRIGHT, HTTOP,
        HTTOPLEFT, HTTOPRIGHT, IsZoomed, WM_NCDESTROY, WM_NCHITTEST,
    },
};

const SETTLE: Duration = Duration::from_millis(225);

// Winit's undecorated window has no non-client border. Let Windows own
// sizing and cursor selection so a resize never becomes a press on the Mac.
pub fn set_resize_border(hwnd: isize, enabled: bool) {
    if hwnd == 0 {
        return;
    }
    // SAFETY: only the UI thread changes the subclass of its own root window.
    // The callback carries no application pointers or borrowed state.
    unsafe {
        if enabled {
            SetWindowSubclass(hwnd as _, Some(resize_proc), 1, 0);
        } else {
            RemoveWindowSubclass(hwnd as _, Some(resize_proc), 1);
        }
    }
}

unsafe extern "system" fn resize_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: the subclass runs synchronously for the registered HWND.
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(resize_proc), id);
        }
        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg == WM_NCHITTEST && result == HTCLIENT as LRESULT && IsZoomed(hwnd) == 0 {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) != 0 {
                return resize_hit(rect, lparam, GetDpiForWindow(hwnd)) as LRESULT;
            }
        }
        result
    }
}

fn resize_hit(rect: RECT, point: LPARAM, dpi: u32) -> u32 {
    // WM_NCHITTEST uses signed screen coordinates, including left/top monitors.
    let x = i32::from(point as i16);
    let y = i32::from((point >> 16) as i16);
    if !(rect.left..rect.right).contains(&x) || !(rect.top..rect.bottom).contains(&y) {
        return HTCLIENT;
    }
    let edge = (5 * dpi.clamp(48, 960) + 48) as i32 / 96;
    let side = |p, start, end| i32::from(p >= end - edge) - i32::from(p < start + edge);
    match (
        side(x, rect.left, rect.right),
        side(y, rect.top, rect.bottom),
    ) {
        (-1, -1) => HTTOPLEFT,
        (0, -1) => HTTOP,
        (1, -1) => HTTOPRIGHT,
        (-1, 0) => HTLEFT,
        (1, 0) => HTRIGHT,
        (-1, 1) => HTBOTTOMLEFT,
        (0, 1) => HTBOTTOM,
        (1, 1) => HTBOTTOMRIGHT,
        _ => HTCLIENT,
    }
}

pub fn set_double_click_time(ctx: &egui::Context, millis: u32) {
    ctx.options_mut(|options| {
        options.input_options.max_double_click_delay = f64::from(millis) / 1000.0;
    });
}

#[derive(Clone, Copy, PartialEq)]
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

#[derive(Clone)]
pub struct Snapshot {
    saved: Option<SavedPlacement>,
    normal: Option<NormalBounds>,
    maximized: bool,
}

impl Snapshot {
    pub fn enter_fullscreen(&self, ctx: &egui::Context) {
        // Winit clamps an undecorated, maximized HWND to rcWork during
        // WM_NCCALCSIZE, even when its outer bounds cover the entire monitor.
        // Leave maximized first and retain it in the restore snapshot.
        if self.maximized {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
        }
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
    }
}

#[derive(Default)]
pub struct Placement {
    after_fullscreen: Option<(Snapshot, Vec2)>,
    normal: Option<NormalBounds>,
    settle_until: Option<Instant>,
    remembered: Option<Remembered>,
}

struct Remembered {
    memory: WindowMemory,
    preferred: Option<Geometry>,
    last: Option<(Option<NormalBounds>, bool)>,
}

impl Remembered {
    fn new(machine: MachineKey, hwnd: isize, min: Vec2) -> Self {
        let mut memory = WindowMemory::new(Some(machine));
        let minimum = WindowSize {
            width: min.x.ceil() as u32,
            height: min.y.ceil() as u32,
        };
        let preferred = memory.restore_geometry(hwnd, minimum);
        Self {
            memory,
            preferred,
            last: None,
        }
    }

    // A drag can finish while the viewport is still settling. Read the HWND
    // once before temporarily replacing this window or leaving the session.
    fn capture_normal(&mut self, hwnd: isize) {
        if self.preferred.is_none() {
            self.memory.observe(hwnd);
        }
    }

    fn observe(&mut self, hwnd: isize, bounds: Option<NormalBounds>, max: bool) {
        // Drawing a remote frame does not normally change the window.
        if self.last != Some((bounds, max)) && (bounds.is_some() || max) {
            self.last = Some((bounds, max));
            self.memory.observe(hwnd);
        }
    }
}

impl Placement {
    pub fn snapshot(&mut self, ctx: &egui::Context, hwnd: isize) -> Snapshot {
        if let Some((snapshot, _)) = self.after_fullscreen.take() {
            return snapshot;
        }
        let saved = if let Some(viewer) = &mut self.remembered {
            viewer.capture_normal(hwnd);
            viewer.memory.current().cloned()
        } else {
            SavedPlacement::capture(hwnd)
        };
        let maximized = saved.as_ref().map_or_else(
            || ctx.input(|i| i.viewport().maximized == Some(true)),
            SavedPlacement::maximized,
        );
        Snapshot {
            saved,
            normal: self.normal,
            maximized,
        }
    }

    pub fn changed(&mut self, ctx: &egui::Context) {
        // The viewport can still describe the previous OS mode for an event-loop turn.
        self.settle_until = Some(Instant::now() + SETTLE);
        ctx.request_repaint_after(SETTLE);
    }

    pub fn enter_original(&mut self, machine: Option<MachineKey>, hwnd: isize, min: Vec2) {
        self.remembered = machine.map(|machine| Remembered::new(machine, hwnd, min));
    }

    pub fn leave_original(&mut self, hwnd: isize, special: bool) {
        let pending = self.after_fullscreen.take().is_some();
        if let Some(mut remembered) = self.remembered.take() {
            if !special && !pending {
                remembered.capture_normal(hwnd);
            }
            remembered.memory.flush();
        }
    }

    pub fn observe(&mut self, ctx: &egui::Context, hwnd: isize, special: bool) {
        if let Some((snapshot, min)) = self.after_fullscreen.take()
            && !special
        {
            if ctx.input(|i| i.viewport().fullscreen == Some(true)) {
                self.after_fullscreen = Some((snapshot, min));
                ctx.request_repaint_after(SETTLE);
            } else {
                self.restore(ctx, hwnd, &snapshot, min);
            }
            return;
        }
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
        let (bounds, maximized) = ctx.input(|i| {
            let view = i.viewport();
            (
                NormalBounds::from_viewport(view, zoom),
                view.maximized == Some(true),
            )
        });
        if !special && let Some(bounds) = bounds {
            self.normal = Some(bounds);
        }
        let Some(remembered) = &mut self.remembered else {
            return;
        };
        if !special {
            if let Some(preferred) = remembered.preferred.take() {
                self.apply_geometry(ctx, preferred);
                return;
            }
            remembered.observe(hwnd, bounds, maximized);
        }
        if let Some(save_at) = remembered.memory.settle() {
            ctx.request_repaint_after(save_at.saturating_duration_since(now));
        }
    }

    pub fn exit_fullscreen(
        &mut self,
        ctx: &egui::Context,
        hwnd: isize,
        snapshot: Snapshot,
        min: Vec2,
        mini: bool,
    ) {
        // egui-winit reads the HWND scale for every command. Leaving borderless
        // can change that scale before OuterPosition and InnerSize run. Wait for
        // a windowed frame and consume it before observing any temporary bounds.
        // Mini must get its own size last in the same command batch.
        if !mini && snapshot.saved.is_some() {
            self.after_fullscreen = Some((snapshot, min));
            ctx.request_repaint();
        } else {
            self.restore(ctx, hwnd, &snapshot, min);
        }
    }

    fn apply_geometry(&mut self, ctx: &egui::Context, geometry: Geometry) {
        // The client size and position are already in destination pixels.
        let pixels = ctx.pixels_per_point();
        let [w, h] = geometry.client;
        ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
        if let Some([x, y]) = geometry.position {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos2(
                x as f32 / pixels,
                y as f32 / pixels,
            )));
        }
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(
            vec2(w as f32, h as f32) / pixels,
        ));
        if geometry.maximized {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
        }
        self.changed(ctx);
    }

    pub fn restore(&mut self, ctx: &egui::Context, hwnd: isize, snapshot: &Snapshot, min: Vec2) {
        // Resolve the entry display again in case the desktop changed while
        // fullscreen. A queued initial viewer layout takes precedence when
        // the launcher was already fullscreen on connection.
        let minimum = WindowSize {
            width: min.x.ceil() as u32,
            height: min.y.ceil() as u32,
        };
        let preferred = self.remembered.as_mut().and_then(|viewer| {
            viewer.last = None;
            viewer.preferred.take()?;
            viewer.memory.restore_geometry(hwnd, minimum)
        });
        if let Some(geometry) =
            preferred.or_else(|| snapshot.saved.as_ref().map(|s| s.restore(hwnd, minimum)))
        {
            self.apply_geometry(ctx, geometry);
            return;
        }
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
        let (size_px, origin_px) = work_area(hwnd, bounds.origin_px).map_or_else(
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

fn work_area(hwnd: isize, origin: Pos2) -> Option<Rect> {
    if hwnd == 0 {
        return None;
    }
    let monitor = unsafe {
        MonitorFromPoint(
            POINT {
                x: origin.x.round() as i32,
                y: origin.y.round() as i32,
            },
            MONITOR_DEFAULTTONEAREST,
        )
    };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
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
    fn fullscreen_commands_preserve_the_secondary_origin_and_maximize_last() {
        let ctx = egui::Context::default();
        for dpi in [1.0, 1.25, 1.5, 2.0] {
            let mut input = egui::RawInput::default();
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpi);
            let mut placement = Placement::default();
            let output = ctx.run(input, |ctx| {
                Snapshot {
                    saved: None,
                    normal: None,
                    maximized: true,
                }
                .enter_fullscreen(ctx);
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                placement.apply_geometry(
                    ctx,
                    Geometry {
                        position: Some([-3301, -501]),
                        client: [1801, 1201],
                        maximized: true,
                    },
                );
            });
            assert_eq!(
                output.viewport_output[&egui::ViewportId::ROOT].commands,
                [
                    ViewportCommand::Maximized(false),
                    ViewportCommand::Fullscreen(true),
                    ViewportCommand::Fullscreen(false),
                    ViewportCommand::Maximized(false),
                    ViewportCommand::OuterPosition(pos2(-3301.0 / dpi, -501.0 / dpi)),
                    ViewportCommand::InnerSize(vec2(1801.0, 1201.0) / dpi),
                    ViewportCommand::Maximized(true),
                ]
            );
        }
    }

    #[test]
    fn frameless_resize_hits_all_edges_at_negative_screen_coordinates() {
        let rect = RECT {
            left: -1700,
            top: -950,
            right: -500,
            bottom: -50,
        };
        let hit = |x: i32, y: i32, dpi| {
            let packed = ((y as isize) << 16) | (x as isize & 0xffff);
            resize_hit(rect, packed, dpi)
        };
        for dpi in [96, 120, 144, 192] {
            let grid = [-950, -500, -51].map(|y| [-1700, -1100, -501].map(|x| hit(x, y, dpi)));
            assert_eq!(
                grid,
                [
                    [HTTOPLEFT, HTTOP, HTTOPRIGHT],
                    [HTLEFT, HTCLIENT, HTRIGHT],
                    [HTBOTTOMLEFT, HTBOTTOM, HTBOTTOMRIGHT],
                ]
            );
            assert_eq!(hit(-500, -51, dpi), HTCLIENT);
        }
        assert_eq!(hit(-1694, -300, 96), HTCLIENT);
        assert_eq!(hit(-1694, -300, 144), HTLEFT);
    }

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
}
