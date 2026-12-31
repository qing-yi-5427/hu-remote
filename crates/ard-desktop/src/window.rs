use std::time::{Duration, Instant};

use ard_links::window_size::{
    Display, FixedWindowSize, Geometry, MachineKey, Placement as SavedPlacement, WindowMemory,
    WindowSize,
};
use eframe::egui::{self, Pos2, Rect, Vec2, ViewportCommand, pos2, vec2};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
    MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow,
};
use windows_sys::Win32::UI::{
    HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
    Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
    WindowsAndMessaging::{
        GWL_STYLE, GetClientRect, GetWindowLongW, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT,
        HTBOTTOMRIGHT, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsIconic, IsZoomed,
        STYLESTRUCT, SW_RESTORE, SW_SHOWMAXIMIZED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowPos, ShowWindow, WINDOWPOS, WM_CANCELMODE, WM_ENTERSIZEMOVE,
        WM_EXITSIZEMOVE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_STYLECHANGING,
        WM_WINDOWPOSCHANGING, WS_BORDER, WS_CHILD, WS_MAXIMIZE, WS_MINIMIZE, WS_OVERLAPPEDWINDOW,
        WS_POPUP,
    },
};

/// Wait only for the unused part of the UI budget. Include posted events
/// (e.g. IME and window commands) and leave dispatch entirely to winit.
pub(crate) fn wait_for_input(remaining: Duration) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_INPUT, QS_POSTMESSAGE,
    };
    // SAFETY: no handles are supplied. Round down to avoid adding a full
    // millisecond to short waits. Timeout and wake both resume the UI.
    unsafe {
        MsgWaitForMultipleObjectsEx(
            0,
            std::ptr::null(),
            remaining.as_millis() as u32,
            QS_INPUT | QS_POSTMESSAGE,
            MWMO_INPUTAVAILABLE,
        );
    }
}

const SETTLE: Duration = Duration::from_millis(225);
pub const FULLSCREEN_PREF: &str = "windowed-fullscreen.json";

pub fn windowed_fullscreen(profiles: Option<&std::path::Path>) -> bool {
    profiles
        .and_then(|p| std::fs::read(p.with_file_name(FULLSCREEN_PREF)).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(false)
}

// A screen-sized, unframed WGL surface can get special presentation treatment
// even without a request for exclusive fullscreen. Keep the windowed border
// bit through winit's style change, before the first fullscreen swap. Winit's
// undecorated WM_NCCALCSIZE still gives the client the entire monitor.
fn fullscreen_style(old: u32, new: u32) -> u32 {
    if old & WS_BORDER != 0 && new & (WS_OVERLAPPEDWINDOW | WS_CHILD | WS_POPUP) == 0 {
        new | WS_BORDER
    } else {
        new
    }
}

pub fn guard_fullscreen(hwnd: isize) {
    if hwnd != 0 && !set_guard_monitor(hwnd, std::ptr::null_mut()) {
        eprintln!("Could not install the native fullscreen guard");
    }
}

fn set_guard_monitor(hwnd: isize, monitor: HMONITOR) -> bool {
    // SAFETY: same root HWND and UI thread. Reuse the subclass ID to update
    // the optional monitor handle without retaining any borrowed data.
    unsafe { SetWindowSubclass(hwnd as HWND, Some(fullscreen_proc), 2, monitor as usize) != 0 }
}

// After monitor re-enumeration Windows may propose rcMonitor plus a standard
// non-client border. The frameless viewer draws into that border itself. Only
// strip this exact expansion. Never redirect a move to a different monitor.
fn fit_fullscreen_border(hwnd: HWND, pos: &mut WINDOWPOS) {
    if pos.flags & (SWP_NOMOVE | SWP_NOSIZE) != 0 {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: read-only queries of our own root HWND and local buffers.
    unsafe {
        let mask = WS_OVERLAPPEDWINDOW | WS_CHILD | WS_POPUP | WS_MAXIMIZE | WS_MINIMIZE;
        if GetWindowLongW(hwnd, GWL_STYLE) as u32 & mask != WS_BORDER {
            return;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
        let m = info.rcMonitor;
        let mut frame = m;
        if AdjustWindowRectExForDpi(&mut frame, WS_BORDER, 0, 0, GetDpiForWindow(hwnd)) != 0
            && [pos.x, pos.y, pos.cx, pos.cy] == rect_xywh(frame)
        {
            [pos.x, pos.y, pos.cx, pos.cy] = rect_xywh(m);
        }
    }
}

fn rect_xywh(rect: RECT) -> [i32; 4] {
    [
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    ]
}

fn monitor_rect(monitor: HMONITOR) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the handle can become invalid on undock. Never use a stale rect.
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info.rcMonitor)
}

// PR #9: avoid an outer window that exactly matches a display on affected
// drivers. Check the entire one-pixel strip, including partial neighbours.
fn windowed_frame(m: RECT, mut occupied: impl FnMut(RECT) -> bool) -> RECT {
    for (dx, dy) in [(0, 1), (0, -1), (1, 0), (-1, 0)] {
        let outer = RECT {
            left: m.left + dx.min(0),
            top: m.top + dy.min(0),
            right: m.right + dx.max(0),
            bottom: m.bottom + dy.max(0),
        };
        let strip = RECT {
            left: if dx > 0 { m.right } else { outer.left },
            top: if dy > 0 { m.bottom } else { outer.top },
            right: if dx < 0 { m.left } else { outer.right },
            bottom: if dy < 0 { m.top } else { outer.bottom },
        };
        if !occupied(strip) {
            return outer;
        }
    }
    m
}

fn outer_frame(m: RECT) -> RECT {
    // SAFETY: only query the proposed strip in desktop coordinates.
    windowed_frame(m, |strip| unsafe {
        !MonitorFromRect(&strip, MONITOR_DEFAULTTONULL).is_null()
    })
}

fn fill_monitor(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    // SAFETY: capture the target before unmaximizing onto another monitor.
    let monitor = unsafe { MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONEAREST) };
    let Some(m) = monitor_rect(monitor) else {
        return false;
    };
    let [x, y, w, h] = rect_xywh(m);
    let bounds = Geometry {
        position: Some([x, y]),
        client: [w as u32, h as u32],
        maximized: false,
    };
    let outer = rect_xywh(outer_frame(m));
    if outer != rect_xywh(m) && set_guard_monitor(hwnd, monitor) {
        if apply_frame(hwnd, bounds, outer) {
            return true;
        }
        guard_fullscreen(hwnd);
    }
    apply_windowed_bounds(hwnd, bounds)
}

unsafe extern "system" fn fullscreen_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    monitor: usize,
) -> LRESULT {
    // SAFETY: the handled change messages supply writable data until the handler
    // returns. Let winit select its target monitor first.
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(fullscreen_proc), id);
        }
        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg == WM_STYLECHANGING && wparam as i32 == GWL_STYLE && lparam != 0 {
            let style = &mut *(lparam as *mut STYLESTRUCT);
            style.styleNew = fullscreen_style(style.styleOld, style.styleNew);
        } else if msg == WM_WINDOWPOSCHANGING && lparam != 0 {
            fit_fullscreen_border(hwnd, &mut *(lparam as *mut WINDOWPOS));
        } else if msg == WM_NCCALCSIZE
            && monitor != 0
            && lparam != 0
            && let Some(m) = monitor_rect(monitor as HMONITOR)
        {
            // Both RECT and NCCALCSIZE_PARAMS begin with the proposed rect.
            // Only the extra offscreen pixel is non-client. The video and
            // pointer coordinate space stay exactly the size of the screen.
            let client = &mut *(lparam as *mut RECT);
            if rect_xywh(*client) == rect_xywh(outer_frame(m)) {
                *client = m;
                return 0;
            }
        }
        result
    }
}

// This attribute is write-only and scoped to our root HWND. We own its
// default (FALSE). Leave the user's system-wide animation settings alone.
fn suppress_transitions(hwnd: isize, suppress: bool) -> bool {
    if hwnd == 0 {
        return false;
    }
    let value = i32::from(suppress);
    // SAFETY: DWM copies the BOOL during the call on the window's UI thread.
    unsafe {
        DwmSetWindowAttribute(
            hwnd as HWND,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            (&raw const value).cast(),
            size_of::<i32>() as u32,
        ) >= 0
    }
}

// Winit's undecorated window has no non-client border. Let Windows own
// sizing and cursor selection so a resize never becomes a press on the Mac.
thread_local! {
    // A Win32 thread has only one interactive move/size loop at a time.
    static SIZING: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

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
            end_size_move(hwnd);
            RemoveWindowSubclass(hwnd as _, Some(resize_proc), 1);
        }
    }
}

/// The native border and keyboard sizing loop bypass egui pointer events.
pub fn in_size_move(hwnd: isize) -> bool {
    hwnd != 0 && SIZING.get() == hwnd
}

fn end_size_move(hwnd: isize) {
    if in_size_move(hwnd) {
        SIZING.set(0);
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
        match msg {
            WM_ENTERSIZEMOVE => SIZING.set(hwnd as isize),
            WM_EXITSIZEMOVE | WM_CANCELMODE => end_size_move(hwnd as isize),
            WM_NCDESTROY => {
                end_size_move(hwnd as isize);
                RemoveWindowSubclass(hwnd, Some(resize_proc), id);
            }
            _ => {}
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
    mini: bool,
}

impl Snapshot {
    pub fn place_mini(&self, ctx: &egui::Context, hwnd: isize, size: Vec2, from_fullscreen: bool) {
        // Fullscreen(false) restores the entry monitor before egui-winit
        // converts OuterPosition. The fullscreen monitor may have another DPI.
        let restored_scale = (from_fullscreen && self.saved.is_some())
            .then(|| Display::target(self.saved.as_ref(), hwnd).scale() as f32);
        queue_mini(ctx, size, restored_scale, |client| {
            self.saved.as_ref()?.mini_position(hwnd, client)
        });
    }

    pub fn unmaximize(&self, ctx: &egui::Context, hwnd: isize) {
        // Both Borderless(None) and mini select a monitor *after* leaving
        // maximized. The saved normal rectangle can still be on the old one.
        if self.maximized
            && hwnd != 0
            && !SavedPlacement::normal_on_current_monitor(hwnd)
            && let Some(saved) = &self.saved
            && let Some(mut bounds) = saved.restore_exact(hwnd)
        {
            bounds.maximized = false;
            apply_windowed_bounds(hwnd, bounds);
        }
        ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
    }
}

fn queue_mini(
    ctx: &egui::Context,
    size: Vec2,
    restored_scale: Option<f32>,
    position: impl FnOnce([u32; 2]) -> Option<[i32; 2]>,
) {
    let pixels =
        restored_scale.map_or_else(|| ctx.pixels_per_point(), |dpi| dpi * ctx.zoom_factor());
    let client = [size.x, size.y].map(|n| (n * pixels).round() as u32);
    if let Some([x, y]) = position(client) {
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos2(
            x as f32 / pixels,
            y as f32 / pixels,
        )));
    }
    ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
}

// SetWindowPos can succeed even when a size constraint or a DPI transition
// changed the requested rectangle. Always read back the last attempt too.
fn position_verified(mut matches: impl FnMut() -> bool, mut set: impl FnMut() -> bool) -> bool {
    if matches() {
        return true;
    }
    for _ in 0..2 {
        if !set() {
            return false;
        }
        if matches() {
            return true;
        }
    }
    false
}

// egui-winit converts each command with the *current* scale. An OuterPosition
// can synchronously trigger WM_DPICHANGED before InnerSize is processed. Keep
// both in physical pixels on this frameless window and correct a DPI-induced
// adjustment once, without any display mode or global setting changes.
fn apply_windowed_bounds(hwnd: isize, geometry: Geometry) -> bool {
    let Some([x, y]) = geometry.position else {
        return false;
    };
    let [w, h] = geometry.client.map(|d| d as i32);
    apply_frame(hwnd, geometry, [x, y, w, h])
}

fn apply_frame(hwnd: isize, geometry: Geometry, frame: [i32; 4]) -> bool {
    let handle = hwnd as HWND;
    let [x, y, width, height] = frame;
    let [w, h] = geometry.client.map(|d| d as i32);
    // SAFETY: the handle belongs to this UI thread, all coordinates come
    // from validated monitor geometry and rect is a local output buffer.
    unsafe {
        if handle.is_null() || IsIconic(handle) != 0 {
            return false;
        }
        if IsZoomed(handle) != 0 {
            ShowWindow(handle, SW_RESTORE);
        }
        if !position_verified(
            || {
                let mut r = RECT::default();
                let mut client = RECT::default();
                let mut origin = POINT::default();
                IsZoomed(handle) == 0
                    && IsIconic(handle) == 0
                    && GetWindowRect(handle, &mut r) != 0
                    && rect_xywh(r) == frame
                    && GetClientRect(handle, &mut client) != 0
                    && [client.right, client.bottom] == [w, h]
                    && ClientToScreen(handle, &mut origin) != 0
                    && geometry.position == Some([origin.x, origin.y])
            },
            || {
                SetWindowPos(
                    handle,
                    std::ptr::null_mut(),
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                ) != 0
            },
        ) {
            return false;
        }
        if geometry.maximized {
            ShowWindow(handle, SW_SHOWMAXIMIZED);
            return IsZoomed(handle) != 0
                && IsIconic(handle) == 0
                && SavedPlacement::normal_on_current_monitor(hwnd);
        }
    }
    true
}

#[derive(Default)]
pub struct Placement {
    pub windowed_fullscreen: bool,
    // Changing the preference in a fullscreen launcher affects the next
    // entry only. Always undo the transition we actually made.
    windowed_entry: bool,
    after_fullscreen: Option<(Snapshot, Vec2)>,
    transition_frame: Option<u64>,
    minimum_scale: Option<f32>,
    normal: Option<NormalBounds>,
    settle_until: Option<Instant>,
    remembered: Option<Remembered>,
}

struct Remembered {
    memory: WindowMemory,
    fixed_caption: Option<f64>,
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
            fixed_caption: None,
            preferred,
            last: None,
        }
    }

    // A drag can finish while the viewport is still settling. Read the HWND
    // once before temporarily replacing this window or leaving the session.
    fn capture_normal(&mut self, hwnd: isize) {
        if self.preferred.is_none() {
            self.memory.observe_with_caption(hwnd, self.fixed_caption);
        }
    }

    fn observe(&mut self, hwnd: isize, bounds: Option<NormalBounds>, max: bool) {
        // Drawing a remote frame does not normally change the window.
        if self.last != Some((bounds, max)) && (bounds.is_some() || max) {
            self.last = Some((bounds, max));
            self.memory.observe_with_caption(hwnd, self.fixed_caption);
        }
    }
}

impl Placement {
    fn skip_maximize_animation(&mut self, ctx: &egui::Context, hwnd: isize) {
        // Avoid animating through a temporary ordinary window on the way
        // to/from borderless. eframe applies commands after painting, so
        // restore normal animations on the next frame, not in this call.
        if self.transition_frame.is_some() || suppress_transitions(hwnd, true) {
            self.transition_frame = Some(ctx.cumulative_frame_nr());
            ctx.request_repaint();
        }
    }

    pub fn enter_fullscreen(&mut self, ctx: &egui::Context, hwnd: isize, snapshot: &Snapshot) {
        self.windowed_entry = self.windowed_fullscreen;
        if self.windowed_entry {
            if snapshot.maximized {
                self.skip_maximize_animation(ctx, hwnd);
            }
            // Keep the frameless HWND's normal styles and z-order. In
            // particular, never ask winit to mark it fullscreen. If there
            // is no restorable placement, maximize as an ordinary window.
            if snapshot.saved.is_none() || !fill_monitor(hwnd) {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
            return;
        }
        // Winit clamps an undecorated maximized HWND to rcWork during
        // WM_NCCALCSIZE. Leave maximized before entering borderless.
        if snapshot.maximized {
            self.skip_maximize_animation(ctx, hwnd);
            snapshot.unmaximize(ctx, hwnd);
        }
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
    }

    pub fn leave_fullscreen(&mut self, ctx: &egui::Context, hwnd: isize) {
        if std::mem::take(&mut self.windowed_entry) {
            guard_fullscreen(hwnd);
        } else {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
    }

    pub fn snapshot(&mut self, ctx: &egui::Context, hwnd: isize, mini: bool) -> Snapshot {
        if let Some((snapshot, _)) = self.after_fullscreen.take() {
            return snapshot;
        }
        // A pending per-machine layout is not the actual HWND. In particular
        // it must not select a monitor when the launcher is still fullscreen.
        let saved = if !mini
            && let Some(viewer) = &mut self.remembered
            && viewer.preferred.is_none()
        {
            viewer
                .memory
                .observe_with_caption(hwnd, viewer.fixed_caption);
            viewer.memory.current().cloned()
        } else {
            SavedPlacement::capture(hwnd)
        };
        let maximized = saved.as_ref().map_or_else(
            || ctx.input(|i| i.viewport().maximized == Some(true)),
            SavedPlacement::maximized,
        );
        let normal = if mini {
            let zoom = ctx.zoom_factor();
            ctx.input(|i| NormalBounds::from_viewport(i.viewport(), zoom))
        } else {
            self.normal
        };
        Snapshot {
            saved,
            normal,
            maximized,
            mini,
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

    /// A custom Studio frame has a separate saved location. The content
    /// size is always the requested physical extent, even if it is smaller
    /// than the ordinary logical minimum at the current scale.
    pub(crate) fn enter_studio(
        &mut self,
        machine: Option<MachineKey>,
        hwnd: isize,
        min: Vec2,
        fixed: Option<FixedWindowSize>,
        caption_dip: f32,
    ) {
        let Some(size) = fixed else {
            self.enter_original(machine, hwnd, min);
            return;
        };
        let memory = WindowMemory::new(machine.as_ref().map(MachineKey::fixed));
        let normal = machine.as_ref().and_then(MachineKey::load);
        let last = memory.current().or(normal.as_ref());
        let display = Display::target(last, hwnd);
        let margin = (f64::from(caption_dip) * display.scale()).round() as u32;
        let minimum = WindowSize {
            width: min.x.ceil() as u32,
            height: min.y.ceil() as u32,
        };
        let target = display.geometry(
            last,
            minimum,
            minimum,
            Some([size.width, size.height + margin]),
        );
        self.remembered = Some(Remembered {
            memory,
            fixed_caption: Some(f64::from(caption_dip)),
            preferred: Some(target),
            last: None,
        });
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

    pub fn observe(&mut self, ctx: &egui::Context, hwnd: isize, special: bool, min: Vec2) {
        if self
            .transition_frame
            .is_some_and(|start| start != ctx.cumulative_frame_nr())
        {
            suppress_transitions(hwnd, false);
            self.transition_frame = None;
        }
        // egui-winit stores the initial minimum in physical pixels. Reissue
        // it once after a move to a different scale. Its setter touches the
        // client size, so defer it while minimized, maximized or fullscreen.
        let (dpi, windowed) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.native_pixels_per_point,
                v.fullscreen == Some(false)
                    && v.maximized == Some(false)
                    && v.minimized == Some(false),
            )
        });
        if let Some(scale) = dpi
            && *self.minimum_scale.get_or_insert(scale) != scale
            && windowed
            && !self.windowed_entry
        {
            self.minimum_scale = Some(scale);
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(min));
        }
        if let Some((snapshot, min)) = self.after_fullscreen.take() {
            if ctx.input(|i| i.viewport().minimized == Some(true)) {
                // A restore event will repaint. Do not poll a minimized HWND.
                self.after_fullscreen = Some((snapshot, min));
            } else if ctx.input(|i| i.viewport().fullscreen == Some(true)) {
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
                self.apply_geometry(ctx, hwnd, preferred, min);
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
    ) {
        let windowed = self.windowed_entry;
        self.leave_fullscreen(ctx, hwnd);
        if windowed {
            // No queued winit transition to wait for. Restore the normal
            // rectangle *before* maximizing, so Restore Down still works.
            self.restore(ctx, hwnd, &snapshot, min);
            return;
        }
        if snapshot.maximized {
            self.skip_maximize_animation(ctx, hwnd);
        }
        // winit restores its saved WINDOWPLACEMENT on Fullscreen(false).
        // Maximize in the same batch so no ordinary window frame is painted.
        // Check on the first windowed frame, before processing another F11.
        if snapshot.saved.is_some() {
            if snapshot.maximized {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
            self.after_fullscreen = Some((snapshot, min));
            ctx.request_repaint();
        } else {
            self.restore(ctx, hwnd, &snapshot, min);
        }
    }

    fn apply_geometry(&mut self, ctx: &egui::Context, hwnd: isize, geometry: Geometry, min: Vec2) {
        let mut pixels = ctx.pixels_per_point();
        if hwnd != 0
            && geometry.position.is_some()
            && ctx.input(|i| i.viewport().fullscreen == Some(false))
        {
            if apply_windowed_bounds(hwnd, geometry) {
                self.changed(ctx);
                return;
            }
            // The move may have changed DPI even when the size was rejected.
            // Use the live scale for one fallback batch and update the minimum
            // before applying the size. Never retry on each subsequent frame.
            // SAFETY: read-only query of our UI thread's window.
            let dpi = unsafe { GetDpiForWindow(hwnd as HWND) };
            if dpi > 0 {
                pixels = (dpi as f32 / 96.0) * ctx.zoom_factor();
            }
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(min));
        }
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
        let preferred = self
            .remembered
            .as_mut()
            .filter(|_| !snapshot.mini)
            .and_then(|viewer| {
                viewer.last = None;
                let preferred = viewer.preferred.take()?;
                if viewer.fixed_caption.is_some() {
                    Some(preferred)
                } else {
                    viewer.memory.restore_geometry(hwnd, minimum)
                }
            });
        if let Some(geometry) = preferred {
            self.apply_geometry(ctx, hwnd, geometry, min);
            return;
        }
        if let Some(saved) = &snapshot.saved {
            // capture() rebases a maximized window's normal placement to its
            // monitor. Verify Windows' raw restore monitor before skipping.
            if SavedPlacement::capture(hwnd).as_ref() == Some(saved)
                && (!snapshot.maximized || SavedPlacement::normal_on_current_monitor(hwnd))
            {
                self.changed(ctx);
                return;
            }
            let geometry = if let Some(caption) = self
                .remembered
                .as_ref()
                .and_then(|s| s.fixed_caption)
                .filter(|_| !snapshot.mini)
            {
                saved.restore_fixed(hwnd, caption)
            } else {
                saved
                    .restore_exact(hwnd)
                    .unwrap_or_else(|| saved.restore(hwnd, minimum))
            };
            if snapshot.maximized {
                // A stale restore monitor requires a windowed move and
                // re-maximize on this later frame. Hide the intermediate step.
                self.skip_maximize_animation(ctx, hwnd);
            }
            self.apply_geometry(ctx, hwnd, geometry, min);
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
    fn fullscreen_preserves_only_the_root_border_bit() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
        };
        let bare = WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
        let ordinary = bare | WS_OVERLAPPEDWINDOW;
        let full = bare | WS_BORDER;
        assert_eq!(fullscreen_style(ordinary, bare), full);
        assert_eq!(fullscreen_style(full, bare), full);
        assert_eq!(
            fullscreen_style(full, bare | WS_MINIMIZE),
            full | WS_MINIMIZE
        );
        assert_eq!(fullscreen_style(full, ordinary), ordinary);
        assert_eq!(fullscreen_style(bare, bare), bare);
        for flag in [WS_CHILD, WS_POPUP, WS_OVERLAPPEDWINDOW] {
            assert_eq!(fullscreen_style(ordinary, bare | flag), bare | flag);
        }
    }

    #[test]
    fn windowed_frame_skips_partial_neighbours_and_stays_put_when_surrounded() {
        let m = RECT {
            left: -1920,
            top: -100,
            right: 0,
            bottom: 980,
        };
        let neighbours = [
            [-80, 980, 0, 1080],
            [-1920, -200, -1900, -100],
            [0, 0, 3840, 2160],
            [-3000, 0, -1920, 1080],
        ];
        for (count, expected) in [
            [-1920, -100, 1920, 1081],
            [-1920, -101, 1920, 1081],
            [-1920, -100, 1921, 1080],
            [-1921, -100, 1921, 1080],
            rect_xywh(m),
        ]
        .into_iter()
        .enumerate()
        {
            let outer = windowed_frame(m, |s| {
                neighbours[..count]
                    .iter()
                    .any(|&[l, t, r, b]| s.left < r && s.right > l && s.top < b && s.bottom > t)
            });
            assert_eq!(rect_xywh(outer), expected);
        }
    }

    #[test]
    fn window_subclasses_track_native_sizing_and_guard_fullscreen_borders() {
        use std::ptr::null_mut;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GWL_EXSTYLE, SendMessageW, SetWindowLongW,
            WS_CLIPSIBLINGS, WS_EX_TOOLWINDOW,
        };

        // A hidden, thread-owned HWND exercises comctl32 subclass dispatch.
        // It has no presentation surface and is never shown.
        struct Hidden(HWND);
        impl Drop for Hidden {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }
        unsafe {
            let window = Hidden(CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null_mut(),
                WS_OVERLAPPEDWINDOW,
                40,
                40,
                250,
                160,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            ));
            let h = window.0;
            assert!(!h.is_null());
            guard_fullscreen(h as isize);
            set_resize_border(h as isize, true);
            for end in [WM_EXITSIZEMOVE, WM_CANCELMODE] {
                assert!(!in_size_move(h as isize));
                SendMessageW(h, WM_ENTERSIZEMOVE, 0, 0);
                assert!(in_size_move(h as isize));
                SendMessageW(h, end, 0, 0);
                assert!(!in_size_move(h as isize));
            }
            set_resize_border(h as isize, false);
            let old = GetWindowLongW(h, GWL_STYLE);
            let bare = WS_CLIPSIBLINGS;
            SetWindowLongW(h, GWL_STYLE, bare as i32);
            assert_eq!(GetWindowLongW(h, GWL_STYLE) as u32, bare | WS_BORDER);
            SetWindowLongW(h, GWL_EXSTYLE, WS_EX_TOOLWINDOW as i32);
            assert_eq!(GetWindowLongW(h, GWL_EXSTYLE) as u32, WS_EX_TOOLWINDOW);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONULL);
            assert_ne!(GetMonitorInfoW(monitor, &mut info), 0);
            let mut frame = info.rcMonitor;
            assert_ne!(
                AdjustWindowRectExForDpi(&mut frame, WS_BORDER, 0, 0, GetDpiForWindow(h)),
                0
            );
            let [x, y, cx, cy] = rect_xywh(frame);
            let requested = WINDOWPOS {
                hwnd: h,
                x,
                y,
                cx,
                cy,
                ..Default::default()
            };
            let apply = |mut pos: WINDOWPOS| {
                SendMessageW(h, WM_WINDOWPOSCHANGING, 0, (&raw mut pos) as LPARAM);
                [pos.x, pos.y, pos.cx, pos.cy]
            };
            assert_ne!(rect_xywh(frame), rect_xywh(info.rcMonitor));
            assert_eq!(apply(requested), rect_xywh(info.rcMonitor));
            for flags in [SWP_NOSIZE, SWP_NOMOVE] {
                assert_eq!(apply(WINDOWPOS { flags, ..requested }), rect_xywh(frame));
            }
            assert_eq!(
                apply(WINDOWPOS {
                    x: x + 1,
                    ..requested
                }),
                [x + 1, y, cx, cy]
            );
            SetWindowLongW(h, GWL_STYLE, old);
            assert_eq!(GetWindowLongW(h, GWL_STYLE), old);
            assert_eq!(apply(requested), rect_xywh(frame));
        }
    }

    #[test]
    fn window_position_requires_a_matching_read_after_the_last_attempt() {
        let wanted = [900, 600];
        let clamped = [1110, 795];
        for (reads, success, writes) in [
            ([wanted, wanted, wanted], true, 0),
            ([clamped, wanted, wanted], true, 1),
            ([clamped, clamped, wanted], true, 2),
            ([clamped, clamped, clamped], false, 2),
        ] {
            let mut replies = reads.into_iter();
            let mut attempts = 0;
            assert_eq!(
                position_verified(
                    || replies.next().unwrap() == wanted,
                    || {
                        attempts += 1;
                        true
                    }
                ),
                success
            );
            assert_eq!(attempts, writes);
            assert_eq!(replies.len(), 2 - writes);
        }
        let mut attempts = 0;
        assert!(!position_verified(
            || false,
            || {
                attempts += 1;
                false
            }
        ));
        assert_eq!(attempts, 1);
    }

    #[test]
    fn window_minimum_follows_monitor_dpi_once_per_windowed_transition() {
        let ctx = egui::Context::default();
        let mut placement = Placement::default();
        let home = vec2(740., 530.);
        let mini = vec2(440., 270.);
        let mut frame = |scale, full, max, minimized, min| {
            let mut input = egui::RawInput::default();
            let view = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            view.native_pixels_per_point = Some(scale);
            view.fullscreen = Some(full);
            view.maximized = Some(max);
            view.minimized = Some(minimized);
            let output = ctx.run(input, |ctx| {
                placement.observe(ctx, 0, full || min == mini, min);
            });
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .clone()
        };
        assert!(frame(1.5, false, false, false, home).is_empty());
        assert!(frame(1., true, false, false, home).is_empty());
        assert!(frame(1., false, true, false, home).is_empty());
        assert!(frame(1., false, false, true, home).is_empty());
        assert_eq!(
            frame(1., false, false, false, home),
            [ViewportCommand::MinInnerSize(home)]
        );
        assert!(frame(1., false, false, false, home).is_empty());
        assert_eq!(
            frame(1.25, false, false, false, mini),
            [ViewportCommand::MinInnerSize(mini)]
        );
        assert!(frame(1.25, false, false, false, mini).is_empty());
        assert_eq!(
            frame(2., false, false, false, mini),
            [ViewportCommand::MinInnerSize(mini)]
        );
    }

    #[test]
    fn fullscreen_animation_scope_ends_after_the_viewport_command_batch() {
        let ctx = egui::Context::default();
        let mut placement = Placement::default();
        let minimum = vec2(740., 530.);
        // Inject a successful pause on an earlier frame. A second toggle
        // must extend it through all passes of the new command batch.
        placement.transition_frame = Some(u64::MAX);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            placement.skip_maximize_animation(ctx, 0);
            placement.observe(ctx, 0, true, minimum);
            assert_eq!(placement.transition_frame, Some(ctx.cumulative_frame_nr()));
        });
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            placement.observe(ctx, 0, true, minimum);
            assert!(placement.transition_frame.is_none());
            placement.skip_maximize_animation(ctx, 0);
            assert!(placement.transition_frame.is_none(), "no HWND to update");
        });
    }

    #[test]
    fn mini_coordinates_use_the_monitor_restored_by_the_preceding_command() {
        let size = vec2(550., 367.);
        // Scaling the first origin by the old fullscreen DPI would land the
        // title at (3900, 1950), below the portrait screen and right of 4K.
        for (current, restored, zoom, expected, origin) in [
            (1.0, Some(1.5), 1.0, [825, 551], [2600, 1300]),
            (1.5, Some(1.0), 1.0, [550, 367], [4000, -550]),
            (1.0, Some(1.5), 1.25, [1031, 688], [-2100, -400]),
            (1.25, None, 1.0, [688, 459], [4170, -350]),
        ] {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(zoom);
            let mut input = egui::RawInput::default();
            let view = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            view.native_pixels_per_point = Some(current);
            let output = ctx.run(input, |ctx| {
                queue_mini(ctx, size, restored, |client| {
                    assert_eq!(client, expected);
                    Some(origin)
                });
            });
            let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
            let [
                ViewportCommand::OuterPosition(pos),
                ViewportCommand::InnerSize(inner),
            ] = commands.as_slice()
            else {
                panic!("unexpected mini commands: {commands:?}");
            };
            let pixels = restored.unwrap_or(current) * zoom;
            assert_eq!([pos.x, pos.y].map(|n| (n * pixels).round() as i32), origin);
            assert_eq!(*inner, size);
        }
    }

    #[test]
    fn fullscreen_mini_roundtrip_does_not_consume_a_pending_viewer_layout() {
        let preferred = Geometry {
            position: Some([-2400, 80]),
            client: [1700, 1080],
            maximized: true,
        };
        let mut placement = Placement {
            remembered: Some(Remembered {
                memory: WindowMemory::default(),
                fixed_caption: None,
                preferred: Some(preferred),
                last: None,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut input = egui::RawInput::default();
        let view = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
        view.fullscreen = Some(false);
        view.maximized = Some(false);
        view.minimized = Some(false);
        view.native_pixels_per_point = Some(1.5);
        view.inner_rect = Some(Rect::from_min_size(pos2(10., 20.), vec2(550., 367.)));
        view.outer_rect = view.inner_rect;
        let _ = ctx.run(input, |ctx| {
            let mini = placement.snapshot(ctx, 0, true);
            assert_eq!(mini.normal.unwrap().client_dip, vec2(550., 367.));
            placement.restore(ctx, 0, &mini, vec2(440., 270.));
            assert_eq!(
                placement.remembered.as_ref().unwrap().preferred,
                Some(preferred)
            );
            let normal = placement.snapshot(ctx, 0, false);
            placement.restore(ctx, 0, &normal, vec2(740., 530.));
            assert_eq!(placement.remembered.as_ref().unwrap().preferred, None);
        });
    }

    #[test]
    fn fullscreen_maximize_is_immediate_and_the_next_f11_reuses_the_original_snapshot() {
        // Simulate a still-pending fullscreen exit without consulting a real
        // monitor. A second toggle must not snapshot the intermediate HWND.
        let saved: SavedPlacement = serde_json::from_value(serde_json::json!({
            "display":"secondary", "work":[3840,2100], "desktop":[5760,2160],
            "dpi":144, "offset":[117,75], "client":[1801,1201], "maximized":true
        }))
        .unwrap();
        let ctx = egui::Context::default();
        let mut placement = Placement::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            placement.exit_fullscreen(
                ctx,
                0,
                Snapshot {
                    saved: Some(saved.clone()),
                    normal: None,
                    maximized: true,
                    mini: false,
                },
                vec2(740., 530.),
            );
            let next = placement.snapshot(ctx, 0, false);
            assert_eq!(next.saved.as_ref(), Some(&saved));
            assert!(placement.after_fullscreen.is_none());
            placement.enter_fullscreen(ctx, 0, &next);
        });
        assert_eq!(
            output.viewport_output[&egui::ViewportId::ROOT].commands,
            [
                ViewportCommand::Fullscreen(false),
                ViewportCommand::Maximized(true),
                ViewportCommand::Maximized(false),
                ViewportCommand::Fullscreen(true),
            ]
        );
    }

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
                let snapshot = Snapshot {
                    saved: None,
                    normal: None,
                    maximized: true,
                    mini: false,
                };
                placement.enter_fullscreen(ctx, 0, &snapshot);
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                placement.apply_geometry(
                    ctx,
                    0,
                    Geometry {
                        position: Some([-3301, -501]),
                        client: [1801, 1201],
                        maximized: true,
                    },
                    vec2(740., 530.),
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
