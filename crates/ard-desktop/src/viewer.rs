mod cursor;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ard_core::{Cursor, DesktopInfo, Event, Frame, Rect as Damage, SessionControl};
use eframe::egui::{
    self, Color32, ColorImage, ImageData, PointerButton, Pos2, Rect, Sense, TextureFilter,
    TextureHandle, TextureOptions, Vec2, pos2, vec2,
};

use crate::clipboard::{Clipboard, ClipboardReply};
use crate::i18n::t;
use crate::input::{self, InputOptions, RemoteInput, Screen};
use crate::profiles::Profile;
use crate::theme::{self, Glyph};
use ard_links::appearance::Appearance;

fn password_modal(ctx: &egui::Context) -> egui::ModalResponse<(egui::Response, egui::Response)> {
    egui::Modal::new(egui::Id::new("verified-type")).show(ctx, |ui| {
        theme::modal_body(ui, 350., t("在 Mac 上输入密码"), |ui| {
            theme::hint(ui, t("先在 Mac 画面中选中密码输入框。通过 Windows Hello 后，互会把本次连接使用的 Mac 账户密码输入到当前焦点位置。"));
        });
        theme::modal_actions(ui, |ui| {
            let confirm = theme::button(ui, t("验证并输入"), true);
            let cancel = theme::button(ui, t("取消"), false);
            (confirm, cancel)
        })
    })
}

pub(crate) fn confirm_password(ctx: &egui::Context) -> (bool, bool) {
    let dialog = password_modal(ctx);
    (
        dialog.inner.0.clicked(),
        dialog.inner.1.clicked() || dialog.should_close(),
    )
}

#[test]
fn modal_password_actions_stay_distinct_after_dpi_changes() {
    theme::modal_tests::check([true, true], |ctx| {
        let panel = password_modal(ctx);
        (panel.response.rect, [panel.inner.0, panel.inner.1])
    });
}

pub enum Action {
    Return,
    Fullscreen,
    Mini,
    Pin,
    Unlock,
    Studio,
    Appearance(Appearance),
    InputPreferences {
        reverse_scroll: bool,
        windows_ime: bool,
    },
}

/// A viewer can change either setting without disconnecting.
pub(crate) fn input_preferences(ui: &mut egui::Ui, profile: &mut Profile) -> bool {
    let before = (profile.reverse_scroll, profile.windows_ime);
    for (title, value, labels) in [
        (
            t("滚轮方向"),
            &mut profile.reverse_scroll,
            [t("Mac 习惯"), t("Windows 习惯")],
        ),
        (
            t("输入法"),
            &mut profile.windows_ime,
            [t("Mac 输入法"), t("Windows 输入法")],
        ),
    ] {
        ui.menu_button(title, |ui| {
            for (choice, label) in [false, true].into_iter().zip(labels) {
                if ui.radio_value(value, choice, label).clicked() {
                    ui.close();
                }
            }
        });
    }
    before != (profile.reverse_scroll, profile.windows_ime)
}

/// Time the user's wait through all automatic attempts, including backoff.
/// Login, a partial framebuffer and a new media offer are not pictures.
#[derive(Clone, Copy)]
pub(crate) struct SessionClock {
    started: Instant,
    pub ready_since: Option<Instant>,
    first: Option<Duration>,
    restored: Option<Duration>,
}

impl SessionClock {
    pub fn begin() -> Self {
        Self {
            started: Instant::now(),
            ready_since: None,
            first: None,
            restored: None,
        }
    }

    pub fn presented(&mut self, now: Instant) {
        if self.ready_since.is_some() {
            return;
        }
        self.ready_since = Some(now);
        let wait = now.saturating_duration_since(self.started);
        if self.first.is_some() {
            self.restored = Some(wait);
        } else {
            self.first = Some(wait);
        }
    }

    pub fn interrupted(mut self, now: Instant) -> Self {
        if self.ready_since.take().is_some() {
            self.started = now;
        }
        self
    }

    pub fn diagnostics(&self, ui: &mut egui::Ui) {
        for (key, elapsed) in [("首次画面", self.first), ("最近一次恢复", self.restored)]
        {
            if let Some(d) = elapsed {
                ui.label(format!("{} · {} ms", t(key), d.as_millis()));
            }
        }
    }
}

#[test]
fn waits_include_failed_attempts_and_ignore_subsequent_frames() {
    let mut timer = SessionClock::begin();
    let now = timer.started;
    let at = |ms| now + Duration::from_millis(ms);
    timer = timer.interrupted(at(900));
    timer.presented(at(2000));
    timer.presented(at(2500));
    assert_eq!(timer.ready_since, Some(at(2000)));
    timer = timer.interrupted(at(3000)).interrupted(at(4200));
    assert!(timer.ready_since.is_none());
    timer.presented(at(6100));
    assert_eq!(timer.first, Some(Duration::from_secs(2)));
    assert_eq!(timer.restored, Some(Duration::from_millis(3100)));
    assert_eq!(timer.ready_since, Some(at(6100)));
}

pub struct Viewer {
    pub(crate) clock: SessionClock,
    pub control: SessionControl,
    pub(crate) player: Option<crate::studio::media::Player>,
    pub(crate) studio: bool,
    pub(crate) exchange: Option<Box<crate::studio::exchange::Exchange>>,
    pub(crate) monitors: Vec<ard_core::RemoteDisplay>,
    pub(crate) selected: Option<u32>,
    pub(crate) video_position: Option<macdesk_studio::native_video::Position>,
    info: DesktopInfo,
    pub(crate) profile: Profile,
    pub(crate) password_enabled: bool,
    label: String,
    texture: Option<DesktopTexture>,
    wait_cancel: Option<Rect>,
    cursor: Option<CursorImage>,
    cursor_icon: egui::CursorIcon,
    system_shape: cursor::System,
    pub(crate) input: RemoteInput,
    scale: Scale,
    clipboard: Clipboard,
    pub(crate) full_toolbar: FullscreenToolbar,
    pan: Pan,
    text_entry: bool,
    text: String,
    notice: Option<(String, Instant)>,
    updates: std::collections::VecDeque<Instant>,
    #[cfg(feature = "qa")]
    qa: crate::qa::Frames,
}

struct CursorImage {
    source: Cursor,
    bitmap: Option<Arc<macdesk_studio::native_video::PointerImage>>,
    texture: Option<TextureHandle>,
    hotspot: Vec2,
    minimum_scale: f32,
}

struct DesktopTexture {
    handle: TextureHandle,
    options: TextureOptions,
    first_pixel: Color32,
    uploads: UploadCache,
}

#[derive(Default)]
pub(crate) struct FullscreenToolbar {
    pinned: bool,
    hovered: bool,
    pub(crate) bounds: Option<Rect>,
}

impl FullscreenToolbar {
    pub(crate) fn visible(&mut self, ctx: &egui::Context, forced: bool) -> bool {
        let viewport = ctx.content_rect();
        let popup = egui::Popup::is_any_open(ctx);
        self.hovered = ctx.input(|input| {
            if !input.focused {
                return false;
            }
            let pointer = &input.pointer;
            let edge = |pos: Pos2| viewport.contains(pos) && pos.y < viewport.top() + 4.0;
            let local = |pos| edge(pos) || self.bounds.is_some_and(|r| r.contains(pos));
            // Keep the panel for a local press even if the pointer leaves it
            // or Windows delivers movement, press and release in one batch.
            pointer.press_origin().is_some_and(local) && self.hovered
                // A stationary wheel may have a position for just this
                // batch and no remaining hover. Keep its original target.
                || !pointer.any_down() && input.raw.events.windows(2).any(|pair| {
                    matches!(pair, [egui::Event::PointerMoved(pos), egui::Event::MouseWheel { .. }] if local(*pos))
                })
                || input.raw.events.iter().any(|event| {
                    matches!(event, egui::Event::PointerButton { pos, pressed: true, .. } if local(*pos))
                })
                || pointer.hover_pos().is_some_and(|pos| {
                    self.hovered && (popup || local(pos))
                        || !pointer.any_down() && !pointer.any_released() && edge(pos)
                })
        });
        let visible = self.pinned || self.hovered || forced || popup;
        if !visible {
            self.bounds = None;
        }
        visible
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Scale {
    #[default]
    Fit,
    Actual,
    Zoom(f32),
}

impl Scale {
    // A pinch is neither Fit nor Actual, even at 100% logical scale on a HiDPI screen.
    fn menu_actions(self) -> &'static [(Self, &'static str)] {
        const FIT: (Scale, &str) = (Scale::Fit, "适应窗口");
        const ACTUAL: (Scale, &str) = (Scale::Actual, "显示原始像素 (1∶1)");
        match self {
            Self::Fit => &[ACTUAL],
            Self::Actual => &[FIT],
            Self::Zoom(_) => &[FIT, ACTUAL],
        }
    }
}

/// Local view preferences for retrying this connection only. Never
/// transfer a drag, pending input, clipboard data or remote pixels.
#[derive(Clone, Copy, Default)]
pub(crate) struct ViewPosition {
    scale: Scale,
    dimensions: [u16; 2],
    offset_px: Vec2,
    pinned: bool,
}

impl ViewPosition {
    fn pan(self, dimensions: [u16; 2]) -> Pan {
        // Screen::place also bounds the offset against the new window.
        Pan {
            offset_px: if self.dimensions == dimensions {
                self.offset_px
            } else {
                Vec2::ZERO
            },
            ..Default::default()
        }
    }
}

#[derive(Default)]
struct Pan {
    offset_px: Vec2,
    last_pos_px: Option<Vec2>,
    pixels_per_point: f32,
    dragging: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Mode {
    pub fullscreen: bool,
    pub mini: bool,
    pub pin: bool,
}

impl Viewer {
    pub fn new(info: DesktopInfo, control: SessionControl, profile: Profile, hwnd: isize) -> Self {
        let title = profile.title();
        let label = if title.is_empty() {
            info.name.clone()
        } else {
            title.to_owned()
        };
        Self {
            clock: SessionClock::begin(),
            info,
            control,
            player: None,
            studio: false,
            exchange: None,
            monitors: Vec::new(),
            selected: None,
            video_position: None,
            clipboard: Clipboard::new(hwnd)
                .directions(profile.clipboard_to_mac, profile.clipboard_to_windows),
            password_enabled: profile.auth == crate::profiles::Auth::Mac,
            profile,
            label,
            texture: None,
            wait_cancel: None,
            cursor: None,
            cursor_icon: egui::CursorIcon::Default,
            system_shape: cursor::System::default(),
            input: RemoteInput::new(hwnd),
            scale: Scale::Fit,
            pan: Pan::default(),
            full_toolbar: FullscreenToolbar::default(),
            text_entry: false,
            text: String::new(),
            notice: None,
            updates: Default::default(),
            #[cfg(feature = "qa")]
            qa: crate::qa::Frames::default(),
        }
    }

    pub(crate) fn bind_exchange(&mut self, exchange: &crate::studio::exchange::Exchange) {
        self.clipboard.bind_images(exchange.images());
    }

    pub(crate) fn enable_exchange(&mut self, hwnd: isize) {
        if self.profile.read_only {
            return;
        }
        let exchange = Box::new(crate::studio::exchange::Exchange::new(hwnd));
        // The main original-screen viewer has always synced text only.
        // Offer image transfers explicitly, without opting users into sync.
        if !self.studio {
            exchange.images().manual_images_only();
        }
        self.bind_exchange(&exchange);
        self.exchange = Some(exchange);
    }

    pub(crate) fn exchanging(&self) -> bool {
        self.exchange.as_ref().is_some_and(|e| e.blocking())
    }

    pub(crate) fn tick_exchange(&mut self, ctx: &egui::Context, blocked: bool) {
        if self.exchange.is_none() {
            return;
        }
        let blocked =
            blocked || !self.has_frame() || self.editing_text() || egui::Popup::is_any_open(ctx);
        if let Some(exchange) = &mut self.exchange {
            exchange.tick(ctx, &self.control, &self.profile, blocked);
        }
    }

    pub(crate) fn editing_text(&self) -> bool {
        self.text_entry
    }

    pub fn stop(&mut self) -> Option<crate::studio::media::Retiring> {
        self.prepare_dialog();
        self.control.disconnect();
        self.player.take().map(|player| player.retire())
    }

    fn notice(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        self.notice_for(ctx, message, Duration::from_secs(3));
    }

    pub(crate) fn notice_for(
        &mut self,
        ctx: &egui::Context,
        message: impl Into<String>,
        duration: Duration,
    ) {
        let message = message.into();
        self.notice = Some((t(&message).to_owned(), Instant::now() + duration));
        ctx.request_repaint_after(duration);
    }

    pub fn show_notice(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        self.notice(ctx, message);
    }

    pub fn event(&mut self, ctx: &egui::Context, event: Event) {
        match event {
            Event::Studio(ard_core::StudioEvent::Displays { displays, selected }) => {
                self.monitors = displays;
                self.selected = selected;
            }
            Event::Studio(other) => {
                if let Some(exchange) = &mut self.exchange {
                    exchange.event(ctx, &self.control, other);
                }
            }
            Event::ClipboardChanged => {
                self.update_clipboard_focus(ctx);
                self.clipboard.changed();
            }
            Event::ClipboardDataNeeded => {
                self.update_clipboard_focus(ctx);
                self.clipboard.supply_previous(&self.control);
            }
            Event::Cursor(cursor) => self.cursor = Some(self.system_shape.remote(ctx, cursor)),
            Event::SystemCursor(cursor) => {
                self.cursor = None;
                self.cursor_icon = standard_cursor(cursor);
            }
            Event::Bell => self.notice(ctx, t("Mac 发出提示音")),
            _ => {}
        }
    }

    pub fn receive_clipboard(&mut self, ctx: &egui::Context, reply: ClipboardReply) {
        self.update_clipboard_focus(ctx);
        if let Some(notice) = self.clipboard.incoming(&self.control, reply) {
            self.notice(ctx, notice);
        }
    }

    fn update_clipboard_focus(&mut self, ctx: &egui::Context) {
        let active = self.profile.clipboard && self.can_type();
        self.clipboard.update_focus(ctx, &self.control, active);
    }

    fn next_frame(&mut self) -> Option<Frame> {
        // FrameReady schedules a redraw. A redraw already in progress can also take the newest frame.
        let frame = self.control.take_frame()?;
        let width = usize::from(frame.width);
        let height = usize::from(frame.height);
        if width == 0 || height == 0 || frame.bgra.len() != width * height * 4 {
            return None;
        }
        if (self.info.width, self.info.height) != (frame.width, frame.height) {
            self.info.width = frame.width;
            self.info.height = frame.height;
            self.pan = Pan::default();
        }
        Some(frame)
    }

    fn paint_frame(&mut self, ctx: &egui::Context, frame: Option<Frame>, options: TextureOptions) {
        let Some(frame) = frame else {
            if let Some(texture) = &mut self.texture {
                texture.set_filter(options);
            }
            return;
        };
        let now = Instant::now();
        while self.updates.len() >= 4096
            || self
                .updates
                .front()
                .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(10))
        {
            self.updates.pop_front();
        }
        self.updates.push_back(now);
        let first_pixel = opaque(frame.bgra.first_chunk::<4>().expect("validated frame"));
        match &mut self.texture {
            Some(texture) => texture.update(&frame, options, first_pixel),
            None => {
                let mut uploads = UploadCache::default();
                let size = frame_size(&frame);
                let image = uploads.copy(&frame.bgra, size, [0, 0], size);
                self.texture = Some(DesktopTexture {
                    handle: ctx.load_texture("macdesk-desktop", image, options),
                    options,
                    first_pixel,
                    uploads,
                })
            }
        }
        #[cfg(feature = "qa")]
        self.qa.observe(frame.width, frame.height);
        self.control.recycle_frame(frame);
    }

    fn select_scale(&mut self, scale: Scale) {
        self.scale = scale;
        self.pan = Pan::default();
    }

    pub(crate) fn toggle_actual(&mut self) {
        self.select_scale(if self.scale == Scale::Actual {
            Scale::Fit
        } else {
            Scale::Actual
        });
    }

    pub(crate) fn scale_menu(&mut self, ui: &mut egui::Ui) {
        for &(target, label) in self.scale.menu_actions() {
            let mut item = ui.button(t(label));
            if target == Scale::Actual {
                item = item.on_hover_text(Pan::hint(&self.profile));
            }
            if item.clicked() {
                self.select_scale(target);
                ui.close();
                break;
            }
        }
    }

    pub fn has_frame(&self) -> bool {
        // An older RFB texture cannot stand in for a failed HP presentation.
        self.player.as_ref().map_or_else(
            || self.texture.is_some() && self.control.rfb_active(),
            |player| player.status.lock().unwrap().has_frame(),
        )
    }
    pub(crate) fn view_position(&self) -> ViewPosition {
        ViewPosition {
            scale: self.scale,
            dimensions: [self.info.width, self.info.height],
            offset_px: self.pan.offset_px,
            pinned: self.full_toolbar.pinned,
        }
    }

    pub(crate) fn restore_view(&mut self, view: ViewPosition) {
        self.scale = view.scale;
        self.pan = view.pan([self.info.width, self.info.height]);
        self.full_toolbar.pinned = view.pinned;
    }

    pub fn clipboard_enabled(&self) -> bool {
        self.profile.clipboard
    }

    pub fn can_type(&self) -> bool {
        !self.profile.read_only && self.has_frame() && self.control.accepts_keyboard_input()
    }

    #[cfg(feature = "qa")]
    pub fn qa_frames(&self) -> &crate::qa::Frames {
        &self.qa
    }

    pub fn prepare_dialog(&mut self) {
        self.pan.cancel_drag();
        self.clipboard.cancel_image_paste();
        self.input.release(&self.control);
    }

    fn suspend_canvas(&mut self, ctx: &egui::Context) {
        // These paths do not reach RemoteInput::process. A pending paste or
        // held button must not be replayed against a replacement picture.
        self.prepare_dialog();
        self.input.suspend_buttons(ctx);
        self.clipboard.update_focus(ctx, &self.control, false);
    }

    pub fn type_verified_password(&mut self, value: &str, permit: &ard_core::TypingPermit) -> bool {
        self.prepare_dialog();
        self.control.type_text_with_permit(value, permit).is_ok()
    }

    pub fn ui(&mut self, ctx: &egui::Context, mode: Mode, modal_open: bool) -> Option<Action> {
        // Drawing the toolbar can close a popup. The dismissing press
        // still belongs to the local window for this entire input batch.
        let modal_open = modal_open || egui::Popup::is_any_open(ctx);
        let mut action = None;
        self.video_position = None;
        if self.player.is_some()
            && let Some(c) = self.control.video_config()
        {
            let v = c.answer.video;
            if (self.info.width, self.info.height) != (v.width, v.height) {
                (self.info.width, self.info.height) = (v.width, v.height);
                self.pan = Pan::default();
            }
        }
        let frame = self.next_frame();
        let pointer = ctx.input(|input| input.pointer.hover_pos());
        if !self.studio
            && mode.fullscreen
            && ctx.input(|input| input.key_pressed(egui::Key::F10) && input.modifiers.is_none())
            && !modal_open
            && !self.text_entry
            && !self.input.win_held()
        {
            self.full_toolbar.pinned = !self.full_toolbar.pinned;
        }
        if crate::window::fullscreen_pressed(ctx)
            && !modal_open
            && !self.text_entry
            && !self.input.win_held()
        {
            action = Some(Action::Fullscreen);
        }
        // Both title bars reserve panel space for hit testing only. Keep the
        // desktop fitted to the whole viewport and clip the covered pixels.
        let fullscreen_extent = mode.fullscreen.then(|| ctx.content_rect());
        if !self.studio
            && (!mode.fullscreen
                || self
                    .full_toolbar
                    .visible(ctx, self.text_entry || modal_open))
        {
            self.full_toolbar.bounds = Some(self.toolbar(ctx, mode, &mut action));
        }
        let blocked =
            egui::Popup::is_any_open(ctx) || self.text_entry || modal_open || self.exchanging();
        if self.canvas(
            ctx,
            blocked,
            pointer,
            mode.fullscreen,
            fullscreen_extent,
            frame,
        ) {
            action = Some(Action::Return);
        }
        if self.text_entry {
            self.text_window(ctx);
        }
        if let Some(exchange) = &mut self.exchange {
            exchange.panel(ctx, &self.control);
        }
        if let Some(notice) = self.clipboard.poll(ctx, &self.control) {
            self.notice(ctx, notice);
        }
        if let Some((message, until)) = &self.notice {
            if Instant::now() <= *until {
                egui::Area::new(egui::Id::new("viewer-notice"))
                    .anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -23.0))
                    .interactable(false)
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(ui.visuals().window_fill)
                            .corner_radius(8)
                            .inner_margin(10)
                            .show(ui, |ui| {
                                ui.set_max_width(
                                    (ctx.content_rect().width() - 46.).clamp(110., 500.),
                                );
                                ui.add(egui::Label::new(message).wrap());
                            });
                    });
            } else {
                self.notice = None;
            }
        }
        action
    }

    pub(crate) fn server_name(&self) -> &str {
        &self.info.name
    }

    pub(crate) fn diagnostics(&self, ui: &mut egui::Ui) {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        let stats = self.control.stats();
        let now = Instant::now();
        let mut points = self
            .updates
            .iter()
            .filter(|x| now.duration_since(**x) <= Duration::from_secs(10));
        let mut previous = points.next();
        let mut gaps = Vec::new();
        for point in points {
            if let Some(prev) = previous {
                gaps.push(point.duration_since(*prev).as_micros());
            }
            previous = Some(point);
        }
        gaps.sort_unstable();
        ui.separator();
        ui.strong(format!(
            "{} · {} × {}",
            if self.studio && self.profile.virtual_display {
                t("专用虚拟屏幕")
            } else {
                t("原屏")
            },
            self.info.width,
            self.info.height
        ));
        self.clock.diagnostics(ui);
        if gaps.is_empty() {
            ui.label(t("等待更多画面更新以统计间隔"));
        } else {
            let p95 = gaps[(gaps.len() * 95).div_ceil(100) - 1];
            ui.label(format!(
                "{} · p95 {:.1} ms",
                t("10 秒更新间隔"),
                p95 as f64 / 1000.
            ));
        }
        ui.label(format!(
            "{:.1} MiB · {} {} · {} {}",
            stats.received_bytes as f64 / 1048576.,
            stats.decoded_updates,
            t("次更新"),
            stats.coalesced_frames,
            t("次合并")
        ));
        let n = stats.decoded_updates.max(1);
        ui.label(format!(
            "{} · {} / {} µs",
            t("平均解码 / 快照"),
            stats.framebuffer.decode_micros / n,
            stats.snapshot_micros / n
        ));
    }

    pub(crate) fn monitor_menu(
        &mut self,
        ui: &mut egui::Ui,
        toolbar: bool,
        mut target: impl FnMut(&'static str, &egui::Response),
    ) {
        if self.monitors.len() <= 1 {
            return;
        }
        let contents = |ui: &mut egui::Ui| {
            let all = ui.selectable_label(self.selected.is_none(), t("所有显示器"));
            target("monitor-all", &all);
            if all.clicked() {
                ui.close();
                return Some(None);
            }
            for (i, (monitor, side)) in ard_core::RemoteDisplay::menu(&self.monitors).enumerate() {
                use ard_core::MonitorSide::*;
                let position = match side {
                    Some(Left) => Some(t("主显示器左侧")),
                    Some(Right) => Some(t("主显示器右侧")),
                    Some(Above) => Some(t("主显示器上方")),
                    Some(Below) => Some(t("主显示器下方")),
                    None if monitor.main => Some(t("主显示器")),
                    None => None,
                };
                let name = format!(
                    "{} {} · {} × {}{}",
                    t("显示器"),
                    i + 1,
                    monitor.width,
                    monitor.height,
                    position.map(|p| format!(" · {p}")).unwrap_or_default()
                );
                // A hot-plug can replace a row between pointer down and
                // pointer up. Keep the widget bound to its display ID.
                let row = ui
                    .push_id(("monitor", monitor.id), |ui| {
                        ui.selectable_label(self.selected == Some(monitor.id), name)
                    })
                    .inner;
                if let Some(name) = ["monitor-left", "monitor-main", "monitor-right"].get(i) {
                    target(name, &row);
                }
                if row.clicked() {
                    ui.close();
                    return Some(Some(monitor.id));
                }
            }
            None
        };
        let menu = if toolbar {
            theme::command_menu(ui, Glyph::Monitor, t("显示器"), contents)
        } else {
            ui.menu_button(t("显示器"), contents)
        };
        target("monitors", &menu.response);
        if let Some(id) = menu.inner.flatten()
            && let Err(error) = self.control.select_display(id)
        {
            self.notice(ui.ctx(), error.to_string());
        }
    }

    pub(crate) fn view_only_option(&mut self, ui: &mut egui::Ui) {
        if !self.control.can_toggle_view_only() {
            return;
        }
        let mut view = self.profile.read_only;
        if theme::menu_check(ui, &mut view, t("仅查看"))
            .on_hover_text(t("暂停键鼠控制和剪贴板同步。取消勾选即可恢复。"))
            .changed()
        {
            self.change_view_only(ui, view);
        }
    }

    // Only a temporary pause is actionable. A second, explicit click
    // inside the popup keeps a stray toolbar click from granting input.
    pub(crate) fn view_only_status(&mut self, ui: &mut egui::Ui) {
        if self.control.can_toggle_view_only() {
            ui.menu_button(t("仅查看"), |ui| {
                if self.profile.clipboard
                    && (self.profile.clipboard_to_mac || self.profile.clipboard_to_windows)
                {
                    theme::hint(ui, t("恢复控制后，剪贴板将按原设置同步。"));
                }
                if ui.button(t("恢复键鼠控制")).clicked() {
                    self.change_view_only(ui, false);
                }
            });
        } else {
            theme::hint(ui, t("仅查看"));
        }
    }

    fn change_view_only(&mut self, ui: &mut egui::Ui, view: bool) {
        self.suspend_canvas(ui.ctx());
        match self.control.set_view_only(view) {
            Ok(()) => self.profile.read_only = view,
            Err(error) => self.show_notice(ui.ctx(), error.to_string()),
        }
        ui.close();
    }

    fn window_options(
        &mut self,
        ui: &mut egui::Ui,
        mode: Mode,
        quick_monitors: bool,
        action: &mut Option<Action>,
    ) {
        if ui
            .button(if mode.mini {
                t("恢复窗口")
            } else {
                t("小窗模式")
            })
            .clicked()
        {
            *action = Some(Action::Mini);
            ui.close();
        }
        if ui
            .button(if mode.pin {
                t("取消置顶")
            } else {
                t("窗口置顶")
            })
            .clicked()
        {
            *action = Some(Action::Pin);
            ui.close();
        }
        if !quick_monitors {
            self.monitor_menu(ui, false, |_, _| {});
        }
        self.quality_menu(ui);
        if ui.button(t("刷新画面")).clicked() {
            let _ = self.control.refresh();
            ui.close();
        }
        ui.separator();
        self.view_only_option(ui);
        if !self.profile.read_only && input_preferences(ui, &mut self.profile) {
            *action = Some(Action::InputPreferences {
                reverse_scroll: self.profile.reverse_scroll,
                windows_ime: self.profile.windows_ime,
            });
        }
        if let Some(choice) = ui
            .menu_button(t("外观"), theme::appearance_choices)
            .inner
            .flatten()
        {
            *action = Some(Action::Appearance(choice));
        }
        self.diagnostics(ui);
    }

    fn toolbar(&mut self, ctx: &egui::Context, mode: Mode, action: &mut Option<Action>) -> Rect {
        toolbar_panel(ctx)
            .show(ctx, |ui| {
                let icon_only = mode.mini || ui.available_width() < 795.0;
                let compact = ui.available_width() < 605.0 || mode.mini;
                let primary = |label: &'static str| if compact { "" } else { label };
                let label_for = |label: &'static str| if icon_only { "" } else { label };
                ui.horizontal(|ui| {
                    if theme::command(ui, Glyph::Back, primary(t("断开")))
                        .on_hover_text(t("断开并返回连接列表"))
                        .clicked()
                    {
                        *action = Some(Action::Return);
                    }
                    if !mode.mini {
                        ui.separator();
                        let (rect, _) = ui.allocate_exact_size(vec2(8.0, 24.0), Sense::hover());
                        theme::status_dot(ui, rect.center(), theme::palette(ui).good);
                        let device_width = (ui.available_width()
                            - if icon_only { 360. } else { 480. })
                        .clamp(70.0, 174.0);
                        ui.allocate_ui_with_layout(
                            vec2(device_width, 25.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&self.label).size(14.0).strong(),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        if !icon_only && ui.available_width() >= 590.0 {
                            theme::hint(ui, format!("{} × {}", self.info.width, self.info.height));
                        }
                    }
                    // Reserve space after the device name and resolution,
                    // including the longer English labels and fullscreen exit.
                    let quick_monitors = !icon_only
                        && ui.available_width() >= if mode.fullscreen { 735.0 } else { 605.0 };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if mode.fullscreen && fullscreen_exit(ui, icon_only).clicked() {
                            *action = Some(Action::Fullscreen);
                        }
                        theme::command_menu(ui, Glyph::Window, label_for(t("窗口")), |ui| {
                            let bounds = ui.ctx().content_rect().size();
                            ui.set_width((bounds.x - 30.).clamp(135., 266.));
                            theme::menu_scroll(ui);
                            egui::ScrollArea::vertical()
                                .id_salt("window-menu")
                                .max_height((bounds.y - 98.).max(60.))
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    self.window_options(ui, mode, quick_monitors, action)
                                });
                        })
                        .response
                        .on_hover_text(t("窗口选项"));
                        if theme::command(
                            ui,
                            Glyph::Fit,
                            primary(if self.scale == Scale::Actual {
                                "1∶1"
                            } else {
                                t("适应窗口")
                            }),
                        )
                        .on_hover_text(if self.scale == Scale::Actual {
                            Pan::hint(&self.profile)
                        } else {
                            t("单击切换为原始像素尺寸。")
                        })
                        .clicked()
                        {
                            self.toggle_actual();
                        }
                        if self.profile.read_only {
                            self.view_only_status(ui);
                        } else {
                            self.clipboard_menu(ui, ctx, label_for(t("剪贴板")));
                            self.keys_menu(ui, action, label_for(t("按键")));
                            let files = label_for(t("文件工具"));
                            if let Some(exchange) = &mut self.exchange {
                                theme::command_menu(ui, Glyph::Folder, files, |ui| {
                                    exchange.menu(ui, &self.control, &self.profile);
                                    ui.separator();
                                    if ui.button(t("单独打开文件会话")).clicked() {
                                        *action = Some(Action::Studio);
                                        ui.close();
                                    }
                                })
                                .response
                                .on_hover_text(t("打开文件发送与接收工具"));
                            } else if theme::command(ui, Glyph::Folder, files)
                                .on_hover_text(t("打开文件发送与接收工具"))
                                .clicked()
                            {
                                *action = Some(Action::Studio);
                            }
                        }
                        if quick_monitors {
                            self.monitor_menu(ui, true, |_, _| {});
                        }
                    });
                });
            })
            .response
            .rect
    }

    fn wait_for_picture(&mut self, ui: &mut egui::Ui, rect: Rect, blocked: bool) -> bool {
        self.suspend_canvas(ui.ctx());
        let text = |offset, size, color, label| {
            ui.painter().text(
                rect.center() + vec2(0., offset),
                egui::Align2::CENTER_CENTER,
                t(label),
                egui::FontId::proportional(size),
                color,
            );
        };
        // A surface can disappear briefly on restore. Do not turn Escape
        // into a disconnect shortcut in an already interactive session.
        if self.clock.ready_since.is_some() || rect.height() < 125. || rect.width() < 296. {
            text(0., 16., Color32::WHITE, "正在等待 Mac 画面…");
            return false;
        }
        let title = if self.clock.first.is_some() {
            "已重新连接到 Mac"
        } else {
            "已连接到 Mac"
        };
        let stage = if self.player.is_some() && self.control.video_config().is_none() {
            "正在启动高性能虚拟屏…"
        } else if self.player.is_some() {
            "正在等待第一帧视频…"
        } else if self.profile.virtual_display {
            "正在等待虚拟屏画面…"
        } else {
            "正在等待 Mac 画面…"
        };
        text(-39., 18., Color32::WHITE, title);
        text(-11., 14., Color32::from_gray(192), stage);
        let button = Rect::from_center_size(rect.center() + vec2(0., 33.), vec2(142., 34.));
        let response = ui
            .put(button, egui::Button::new(t("取消连接")))
            .on_hover_text("Esc");
        self.wait_cancel = Some(response.rect);
        !blocked
            && (response.clicked()
                || ui.input(|i| {
                    i.focused && i.modifiers.is_none() && i.key_pressed(egui::Key::Escape)
                }))
    }

    fn canvas(
        &mut self,
        ctx: &egui::Context,
        blocked: bool,
        pointer: Option<Pos2>,
        fullscreen: bool,
        fullscreen_extent: Option<Rect>,
        frame: Option<Frame>,
    ) -> bool {
        let mut cancel = false;
        let previous_cancel = self.wait_cancel.take();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::VIEW))
            .show(ctx, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
                if self.player.is_none() && self.texture.is_none() && frame.is_none() {
                    cancel = self.wait_for_picture(ui, rect, blocked);
                    return;
                }
                let dimensions = [self.info.width, self.info.height];
                let pixels_per_point = ctx.pixels_per_point();
                let place = |pan_px: &mut Vec2| {
                    let canvas = fullscreen_extent.unwrap_or(rect);
                    let screen = if let Scale::Zoom(zoom) = self.scale {
                        Screen::place_zoomed(canvas, dimensions, pixels_per_point, zoom, pan_px)
                    } else {
                        Screen::place(
                            canvas,
                            dimensions,
                            pixels_per_point,
                            self.scale == Scale::Actual,
                            pan_px,
                        )
                    }?;
                    if fullscreen_extent.is_some() {
                        screen.clipped_to(rect)
                    } else {
                        Some(screen)
                    }
                };
                let Some(mut screen) = place(&mut self.pan.offset_px) else {
                    let options = self
                        .texture
                        .as_ref()
                        .map_or(TextureOptions::LINEAR, |tex| tex.options);
                    self.paint_frame(ctx, frame, options);
                    if self.has_frame() && !ctx.input(|i| i.focused) {
                        // Minimizing can briefly leave no drawable canvas.
                        // Pause like Alt+Tab so a Windows copy made while
                        // away is still new when the user returns.
                        self.prepare_dialog();
                        self.input.suspend_buttons(ctx);
                        self.update_clipboard_focus(ctx);
                    } else {
                        self.suspend_canvas(ctx);
                    }
                    return;
                };
                let shortcut = Pan::shortcut(&self.profile);
                let pannable =
                    self.scale != Scale::Fit && screen.clip.size() != screen.image.size();
                let mut panning = false;
                if pannable && !blocked {
                    panning = ctx
                        .input(|input| self.pan.update(input, &screen, pixels_per_point, shortcut));
                    if panning {
                        screen = place(&mut self.pan.offset_px).expect("drawable canvas");
                    }
                } else {
                    self.pan.cancel_drag();
                }
                let scale = screen.scale();
                self.paint_frame(
                    ctx,
                    frame,
                    desktop_filter(
                        self.scale == Scale::Actual,
                        scale.min_elem() * pixels_per_point,
                    ),
                );
                let painter = ui.painter().with_clip_rect(screen.clip);
                let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                if let Some(player) = &self.player {
                    self.video_position = crate::studio::media::position(&screen, pixels_per_point);
                    if !self.has_frame() {
                        cancel = self.wait_for_picture(ui, rect, blocked);
                        return;
                    }
                    if !blocked && !self.profile.read_only && ctx.input(|i| !i.events.is_empty()) {
                        player
                            .playback
                            .note_input(ctx.input(|i| i.pointer.any_down()));
                    }
                } else if let Some(texture) = &self.texture
                    && self.control.rfb_active()
                {
                    painter.image(texture.handle.id(), screen.image, uv, Color32::WHITE);
                    if self.clock.ready_since.is_none() {
                        self.clock.presented(Instant::now());
                    }
                } else {
                    self.suspend_canvas(ctx);
                    return;
                }
                // On the first frame the last visible button can still be the
                // target of this input batch. Never click through it to the Mac.
                let blocked = blocked
                    || previous_cancel
                        .is_some_and(|area| ctx.input(|i| wait_action(&i.raw.events, area)));
                self.update_clipboard_focus(ctx);
                // During resize the last picture is still valid. The writer
                // blocks stale pointer coordinates but permits ordinary typing.
                let blocked = blocked || panning || !self.control.accepts_keyboard_input();
                self.input.process(
                    ctx,
                    &self.control,
                    &screen,
                    &InputOptions {
                        read_only: self.profile.read_only,
                        blocked,
                        layout: self.profile.modifier_layout(),
                        reverse_scroll: self.profile.reverse_scroll,
                        windows_ime: self.profile.windows_ime,
                        sync_clipboard: self.profile.clipboard,
                        fullscreen,
                        send_modifiers: !(pannable
                            && ctx.input(|input| input.modifiers.contains(shortcut))),
                    },
                    &mut self.clipboard,
                );
                // Position the cursor after consuming this input batch. In
                // relative and trackpad modes the OS pointer is elsewhere.
                let focused = ctx.input(|i| i.focused);
                let synthetic = self.input.ui_pointer(&screen).filter(|_| focused);
                let hovered = synthetic
                    .or(pointer)
                    .filter(|&pos| !blocked && !self.profile.read_only && screen.contains(pos));
                let server_visible = self.cursor.as_ref().is_none_or(|c| c.texture.is_some());
                let mut overlay = None;
                if let Some(pos) = hovered {
                    let hidden = self.player.as_ref().is_some_and(|player| {
                        let detected = player.status.lock().unwrap().cursor_hidden;
                        self.control
                            .cursor_capture()
                            .hide_local(server_visible, detected)
                    });
                    let shape = if let Some(cursor) = &mut self.cursor {
                        Some((cursor, scale))
                    } else if synthetic.is_some() || self.cursor_icon == egui::CursorIcon::Default {
                        let cursor = self.system_shape.get(ctx, self.cursor_icon);
                        let scale = Vec2::splat(cursor.minimum_scale);
                        Some((cursor, scale))
                    } else {
                        None
                    };
                    if hidden || !server_visible {
                        ctx.set_cursor_icon(egui::CursorIcon::None);
                    } else if let Some((cursor, scale)) = shape {
                        ctx.set_cursor_icon(egui::CursorIcon::None);
                        cursor.prepare(ctx, scale, pixels_per_point);
                        if self.player.is_some() {
                            overlay = cursor.overlay(pos, scale, pixels_per_point);
                        } else if let (Some(texture), Some(bounds)) =
                            (cursor.texture.as_ref(), cursor.bounds(pos, scale))
                        {
                            let min = (bounds.min * pixels_per_point).round() / pixels_per_point;
                            let size = (bounds.size() * pixels_per_point)
                                .round()
                                .max(Vec2::splat(1.))
                                / pixels_per_point;
                            painter.image(
                                texture.id(),
                                Rect::from_min_size(min, size),
                                uv,
                                Color32::WHITE,
                            );
                        }
                    } else {
                        ctx.set_cursor_icon(self.cursor_icon);
                    }
                }
                if let Some(player) = &self.player {
                    let readable = server_visible && hovered.is_some() && focused;
                    let sample = if readable {
                        self.input.local_pointer()
                    } else {
                        None
                    };
                    player.playback.pointer_with_image(sample, overlay);
                }
                if let Some(scale) = self.input.take_zoom() {
                    self.scale = Scale::Zoom(scale);
                    ctx.request_repaint();
                }
            });
        cancel
    }

    pub(crate) fn clipboard_menu(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, label: &str) {
        theme::command_menu(ui, Glyph::Clipboard, label, |ui| {
            if theme::menu_check(ui, &mut self.profile.clipboard, t("同步剪贴板")).changed() {
                self.update_clipboard_focus(ctx);
                self.notice(
                    ctx,
                    if self.profile.clipboard {
                        t("剪贴板同步已开启")
                    } else {
                        t("剪贴板同步已暂停")
                    },
                );
            }
            let available = self.profile.clipboard && self.can_type();
            if ui
                .add_enabled(
                    available && self.profile.clipboard_to_mac,
                    egui::Button::new(t("发送 Windows 剪贴板")),
                )
                .clicked()
            {
                let message = self.clipboard.send(&self.control, true);
                self.notice(
                    ctx,
                    message
                        .err()
                        .unwrap_or_else(|| t("已发送剪贴板文本").into()),
                );
                ui.close();
            }
            if ui
                .add_enabled(
                    available && self.profile.clipboard_to_windows,
                    egui::Button::new(t("接收 Mac 剪贴板")),
                )
                .clicked()
            {
                let result = self.clipboard.request(ctx, &self.control);
                self.notice(
                    ctx,
                    result.map_or_else(|err| err.to_string(), |_| t("已请求 Mac 剪贴板").into()),
                );
                ui.close();
            }
        })
        .response
        .on_hover_text(t("剪贴板"));
    }

    pub(crate) fn keys_menu(
        &mut self,
        ui: &mut egui::Ui,
        action: &mut Option<Action>,
        label: &str,
    ) {
        theme::command_menu(ui, Glyph::Keyboard, label, |ui| {
            if !self.can_type() {
                ui.disable();
            }
            let bounds = ui.ctx().content_rect().size();
            ui.set_width((bounds.x - 30.).clamp(135., 280.));
            theme::menu_scroll(ui);
            egui::ScrollArea::vertical()
                .id_salt("keys-menu")
                .max_height((bounds.y - 70.).clamp(70., 590.))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if ui.button(t("输入文字…")).clicked() {
                        self.text_entry = true;
                        ui.close();
                    }
                    if self.password_enabled
                        && ui
                            .add_enabled(self.can_type(), egui::Button::new(t("输入 Mac 密码…")))
                            .clicked()
                    {
                        *action = Some(Action::Unlock);
                        ui.close();
                    }
                    if let Some(pref) = self.input.studio() {
                        let labels = pref.shortcuts.clone();
                        if ui.button(t("切换输入源")).clicked() {
                            self.input.switch_input_source(&self.control);
                            ui.close();
                        }
                        ui.separator();
                        for label in labels {
                            if ui.button(&label).clicked() {
                                if !self.input.shortcut(&self.control, &label) {
                                    self.notice(ui.ctx(), t("无法发送快捷键。"));
                                }
                                ui.close();
                            }
                        }
                        ui.separator();
                    }
                    for (label, modifiers, symbol) in [
                        (t("⌘ + 空格    Spotlight"), &[input::COMMAND][..], 0x20),
                        (t("⌘ + Tab    切换应用"), &[input::COMMAND][..], 0xff09),
                        (t("⌘ + 反引号    切换窗口"), &[input::COMMAND][..], 0x60),
                        (
                            t("⌘ + Option + Esc    强制退出"),
                            &[input::COMMAND, input::OPTION][..],
                            0xff1b,
                        ),
                        (
                            t("⌘ + Control + Q    锁定屏幕"),
                            &[input::COMMAND, input::CONTROL][..],
                            u32::from(b'q'),
                        ),
                    ] {
                        if ui.button(label).clicked() {
                            self.input.chord(&self.control, modifiers, symbol);
                            ui.close();
                        }
                    }
                });
        })
        .response
        .on_hover_text(t("Mac 快捷键与文字输入"));
    }

    fn text_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut send = false;
        egui::Window::new(t("向 Mac 输入文字"))
            .id(egui::Id::new("remote-text-entry"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                theme::hint(ui, t("把文字输入到 Mac 当前焦点位置。"));
                let field = ui.add(
                    egui::TextEdit::multiline(&mut self.text)
                        .desired_rows(4)
                        .desired_width(350.0)
                        .char_limit(4096),
                );
                if !ctx.memory(|memory| memory.focused().is_some()) {
                    field.request_focus();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    send = ui
                        .add_enabled_ui(!self.text.is_empty() && self.can_type(), |ui| {
                            theme::button(ui, t("输入到 Mac"), true)
                        })
                        .inner
                        .clicked();
                });
            });
        // Keep the draft open if the picture disappeared after the click.
        let send = send && self.can_type();
        if send {
            self.prepare_dialog();
            if let Err(error) = self.control.type_text(&self.text) {
                self.notice(ctx, error.to_string());
                return;
            }
            self.text.clear();
        }
        self.text_entry = open && !send;
    }

    pub fn fullscreen_changed(&mut self, ctx: &egui::Context, fullscreen: bool) {
        self.full_toolbar = FullscreenToolbar::default();
        if fullscreen {
            self.notice(ctx, t("移到顶部或按 F10 显示工具栏 · F11 退出全屏"));
        }
    }
}

fn wait_action(events: &[egui::Event], area: Rect) -> bool {
    events.iter().any(|event| match event {
        egui::Event::PointerButton { pos, .. } | egui::Event::Touch { pos, .. } => {
            area.contains(*pos)
        }
        egui::Event::Key {
            key: egui::Key::Escape | egui::Key::Enter | egui::Key::Space,
            ..
        } => true,
        _ => false,
    })
}

fn toolbar_panel(ctx: &egui::Context) -> egui::TopBottomPanel {
    egui::TopBottomPanel::top("viewer-toolbar")
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(ctx.style().visuals.panel_fill)
                .inner_margin(egui::Margin::symmetric(10, 4)),
        )
}

fn fullscreen_exit(ui: &mut egui::Ui, icon_only: bool) -> egui::Response {
    let label = t("退出全屏");
    theme::command(ui, Glyph::Fullscreen, if icon_only { "" } else { label })
        .on_hover_text(format!("{label} (F11)"))
}

impl Pan {
    fn hint(profile: &Profile) -> &'static str {
        if Self::shortcut(profile).ctrl {
            t("原始像素尺寸。按住 Ctrl+Alt 并拖动可平移。")
        } else {
            t("原始像素尺寸。按住 Alt 并拖动可平移。")
        }
    }

    fn shortcut(profile: &Profile) -> egui::Modifiers {
        // Alt-click must reach the Mac when it means Command or Control.
        if profile.read_only || profile.modifier_layout().as_str().ends_with('o') {
            egui::Modifiers::ALT
        } else {
            egui::Modifiers::CTRL | egui::Modifiers::ALT
        }
    }

    fn cancel_drag(&mut self) {
        self.dragging = false;
        self.last_pos_px = None;
    }

    fn update(
        &mut self,
        input: &egui::InputState,
        screen: &Screen,
        pixels_per_point: f32,
        shortcut: egui::Modifiers,
    ) -> bool {
        if !input.focused {
            self.cancel_drag();
            return false;
        }
        if self.pixels_per_point != pixels_per_point {
            self.pixels_per_point = pixels_per_point;
            self.last_pos_px = None;
        }
        let mut captured = self.dragging;
        for event in &input.raw.events {
            match event {
                egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers,
                } if modifiers.contains(shortcut) && screen.contains(*pos) => {
                    self.dragging = true;
                    self.last_pos_px = Some(pos.to_vec2() * pixels_per_point);
                    captured = true;
                }
                egui::Event::PointerMoved(pos) if self.dragging => self.move_to(*pos),
                egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } if self.dragging => {
                    self.move_to(*pos);
                    self.cancel_drag();
                }
                egui::Event::PointerGone => self.last_pos_px = None,
                egui::Event::WindowFocused(false) => self.cancel_drag(),
                _ => {}
            }
        }
        captured
    }

    fn move_to(&mut self, pos: Pos2) {
        let position_px = pos.to_vec2() * self.pixels_per_point;
        if let Some(previous) = self.last_pos_px.replace(position_px) {
            self.offset_px += position_px - previous;
        }
    }
}

fn desktop_filter(actual_size: bool, scale_px: f32) -> TextureOptions {
    if actual_size {
        TextureOptions::NEAREST
    } else if scale_px < 0.5 {
        TextureOptions::LINEAR.with_mipmap_mode(Some(TextureFilter::Linear))
    } else {
        TextureOptions::LINEAR
    }
}

impl DesktopTexture {
    fn set_filter(&mut self, options: TextureOptions) {
        if options != self.options {
            // A resize can change the filter while the remote screen is idle. Reuse
            // its current top-left pixel to set the sampler without a full upload.
            self.handle.set_partial(
                [0, 0],
                ColorImage::filled([1, 1], self.first_pixel),
                options,
            );
            self.options = options;
        }
    }

    fn update(&mut self, frame: &Frame, options: TextureOptions, first_pixel: Color32) {
        let size = frame_size(frame);
        let resized = self.handle.size() != size;
        if resized {
            self.uploads = UploadCache::default();
        }
        let damage = &frame.damage;
        let area: usize = damage
            .iter()
            .map(|rect| usize::from(rect.width) * usize::from(rect.height))
            .sum();
        if resized
            || damage.is_empty()
            || full_upload(area, damage.len(), size)
            || !damage
                .iter()
                .all(|rect| valid_damage(rect, size[0], size[1]))
        {
            let image = self.uploads.copy(&frame.bgra, size, [0, 0], size);
            if resized {
                self.handle.set(image, options);
            } else {
                self.handle.set_partial([0, 0], image, options);
            }
        } else {
            for (index, rect) in damage.iter().enumerate() {
                let [x, y, w, h] = [rect.x, rect.y, rect.width, rect.height].map(usize::from);
                let image = self.uploads.copy(&frame.bgra, size, [x, y], [w, h]);
                // Glow applies every patch before drawing. Rebuild mipmaps only after the final patch.
                let patch_options = if index + 1 == damage.len() {
                    options
                } else {
                    options.with_mipmap_mode(None)
                };
                self.handle.set_partial([x, y], image, patch_options);
            }
        }
        self.options = options;
        self.first_pixel = first_pixel;
    }
}

fn full_upload(area: usize, patches: usize, size: [usize; 2]) -> bool {
    // Charge a fixed call cost per patch as well as the pixels actually touched.
    area.saturating_add(patches.saturating_mul(2048)) > size[0] * size[1] / 2
}

#[cfg(test)]
#[test]
fn sparse_desktop_upload_cost() {
    for n in [24, 25, 32, 33, 96] {
        assert!(!full_upload(32 * 32 * n, n, [3840, 2160]));
    }
    assert!(full_upload(3840 * 1500, 1, [3840, 2160]));
}

fn opaque(pixel: &[u8; 4]) -> Color32 {
    Color32::from_rgb(pixel[2], pixel[1], pixel[0])
}

fn frame_size(frame: &Frame) -> [usize; 2] {
    [usize::from(frame.width), usize::from(frame.height)]
}

#[derive(Default)]
struct UploadCache {
    buffers: VecDeque<Arc<ColorImage>>,
    retained_pixels: usize,
}

impl UploadCache {
    fn copy(
        &mut self,
        source: &[u8],
        raster: [usize; 2],
        origin: [usize; 2],
        size: [usize; 2],
    ) -> ImageData {
        let [width, height] = size;
        let [source_width, source_height] = raster;
        let [x, y] = origin;
        let count = width * height;
        let best = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, image)| {
                Arc::strong_count(image) == 1
                    && (count..=count * 2).contains(&image.pixels.capacity())
            })
            .min_by_key(|(_, image)| image.pixels.capacity())
            .map(|(index, _)| index);
        let mut buffer = match best.and_then(|index| self.buffers.remove(index)) {
            Some(image) => {
                self.retained_pixels -= image.pixels.capacity();
                image
            }
            None => Arc::new(ColorImage::new([0, 0], Vec::with_capacity(count))),
        };
        let image = Arc::get_mut(&mut buffer).expect("only reclaim unqueued uploads");
        image.size = size;
        image.source_size = vec2(width as f32, height as f32);
        image.pixels.clear();
        if width == source_width {
            let offset = y * source_width * 4;
            let source = &source[offset..offset + count * 4];
            image
                .pixels
                .extend(source.as_chunks::<4>().0.iter().map(opaque));
        } else {
            for row in y..y + height {
                let offset = (row * source_width + x) * 4;
                let source = &source[offset..offset + width * 4];
                image
                    .pixels
                    .extend(source.as_chunks::<4>().0.iter().map(opaque));
            }
        }

        // Retain one full raster and at most a half raster of disjoint patches.
        // Busy uploads own independent references and remain safe after eviction.
        let budget = source_width * source_height * 3 / 2;
        let capacity = image.pixels.capacity();
        while self.retained_pixels + capacity > budget || self.buffers.len() >= 25 {
            let Some(evicted) = self.buffers.pop_front() else {
                break;
            };
            self.retained_pixels -= evicted.pixels.capacity();
        }
        self.buffers.push_back(Arc::clone(&buffer));
        self.retained_pixels += capacity;
        ImageData::Color(buffer)
    }
}

fn valid_damage(rect: &Damage, width: usize, height: usize) -> bool {
    rect.width != 0
        && rect.height != 0
        && usize::from(rect.x) + usize::from(rect.width) <= width
        && usize::from(rect.y) + usize::from(rect.height) <= height
}

fn cursor_texture(ctx: &egui::Context, cursor: Cursor, minimum_scale: f32) -> CursorImage {
    let width = usize::from(cursor.width);
    let height = usize::from(cursor.height);
    let texture = if width == 0 || height == 0 || cursor.bgra.len() != width * height * 4 {
        None
    } else {
        let pixels = cursor
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| Color32::from_rgba_unmultiplied(pixel[2], pixel[1], pixel[0], pixel[3]))
            .collect();
        Some(ctx.load_texture(
            "macdesk-cursor",
            ColorImage::new([width, height], pixels),
            TextureOptions::LINEAR,
        ))
    };
    CursorImage {
        bitmap: macdesk_studio::native_video::PointerImage::from_bgra(
            cursor.width,
            cursor.height,
            cursor.bgra.clone(),
        ),
        texture,
        hotspot: vec2(f32::from(cursor.hotspot_x), f32::from(cursor.hotspot_y)),
        minimum_scale,
        source: cursor,
    }
}

fn standard_cursor(id: u8) -> egui::CursorIcon {
    use egui::CursorIcon::*;
    match id {
        1 => Text,
        2 => Crosshair,
        3 => Grabbing,
        4 => Grab,
        5 => PointingHand,
        6 => Wait,
        7 => Help,
        8 => NotAllowed,
        9 => Move,
        10 => ResizeVertical,
        11 => ResizeHorizontal,
        _ => Default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_cache_preserves_queued_patches_and_reuses_released_pixels_within_budget() {
        let mut uploads = UploadCache::default();
        let first = [1, 2, 3, 14].repeat(32);
        let second = [7, 8, 9, 15].repeat(32);
        let ImageData::Color(full) = uploads.copy(&first, [8, 4], [0, 0], [8, 4]);
        let pixels = full.pixels.as_ptr();
        let mut queued = Vec::new();
        for _ in 0..16 {
            queued.push(uploads.copy(&second, [8, 4], [1, 1], [4, 2]));
            assert!(uploads.retained_pixels <= 48);
        }
        assert!(
            full.pixels
                .iter()
                .all(|&color| color == Color32::from_rgb(3, 2, 1))
        );
        let ImageData::Color(patch) = &queued[0];
        assert!(
            patch
                .pixels
                .iter()
                .all(|&color| color == Color32::from_rgb(9, 8, 7))
        );

        let mut uploads = UploadCache::default();
        let ImageData::Color(initial) = uploads.copy(&first, [8, 4], [0, 0], [8, 4]);
        let reusable = initial.pixels.as_ptr();
        assert_ne!(pixels, reusable);
        drop(initial);
        let ImageData::Color(next) = uploads.copy(&second, [8, 4], [0, 0], [8, 4]);
        assert_eq!(reusable, next.pixels.as_ptr());
        assert_eq!(next.pixels[0], Color32::from_rgb(9, 8, 7));
    }

    fn hover_frame(
        ctx: &egui::Context,
        toolbar: &mut FullscreenToolbar,
        events: Vec<egui::Event>,
    ) -> (Option<Rect>, bool) {
        let mut exit = None;
        let mut clicked = false;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                if toolbar.visible(ctx, false) {
                    toolbar.bounds = Some(
                        toolbar_panel(ctx)
                            .show(ctx, |ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let button = fullscreen_exit(ui, false);
                                        exit = Some(button.rect);
                                        clicked |= button.clicked();
                                    },
                                );
                            })
                            .response
                            .rect,
                    );
                }
                egui::CentralPanel::default().show(ctx, |_| {});
            },
        );
        (exit, clicked)
    }

    fn pointer_button(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn first_picture_keeps_cancel_local_without_swallowing_other_clicks() {
        let button = Rect::from_center_size(pos2(300., 222.), vec2(142., 34.));
        let at = button.center();
        assert!(wait_action(
            &[pointer_button(at, true), pointer_button(at, false)],
            button
        ));
        assert!(!wait_action(
            &[pointer_button(pos2(20., 80.), true)],
            button
        ));
        assert!(wait_action(
            &[egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            button
        ));
    }

    #[test]
    fn top_edge_reveals_the_fullscreen_exit_and_keeps_it_clickable() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut toolbar = FullscreenToolbar::default();
        let center = pos2(400.0, 250.0);
        let edge = pos2(400.0, 2.0);
        assert_eq!(
            hover_frame(&ctx, &mut toolbar, vec![egui::Event::PointerMoved(center)]),
            (None, false)
        );
        let (button, _) = hover_frame(&ctx, &mut toolbar, vec![egui::Event::PointerMoved(edge)]);
        let exit = button.unwrap().center();
        assert!(exit.y > 4.0);
        assert!(
            hover_frame(&ctx, &mut toolbar, vec![egui::Event::PointerMoved(exit)])
                .0
                .is_some()
        );
        // Win32 can supply the position for this wheel batch only.
        let stationary = vec![
            egui::Event::PointerMoved(exit),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0., 1.),
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerGone,
        ];
        assert!(hover_frame(&ctx, &mut toolbar, stationary).0.is_some());
        hover_frame(&ctx, &mut toolbar, vec![egui::Event::PointerMoved(exit)]);
        assert!(!hover_frame(&ctx, &mut toolbar, vec![pointer_button(exit, true)]).1);
        assert!(hover_frame(&ctx, &mut toolbar, vec![pointer_button(exit, false)]).1);
        assert_eq!(
            hover_frame(&ctx, &mut toolbar, vec![egui::Event::PointerMoved(center)]),
            (None, false)
        );

        toolbar.pinned = true;
        assert!(hover_frame(&ctx, &mut toolbar, vec![]).0.is_some());
        toolbar.pinned = false;
        assert!(hover_frame(&ctx, &mut toolbar, vec![]).0.is_none());
    }

    #[test]
    fn fullscreen_bar_keeps_a_batched_press_but_leaves_the_mac_menu_accessible() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut toolbar = FullscreenToolbar::default();
        let menu = pos2(400., 18.);
        let edge = pos2(400., 1.);
        let outside = pos2(400., 120.);
        let moved = egui::Event::PointerMoved;
        assert!(
            hover_frame(&ctx, &mut toolbar, vec![moved(menu)])
                .0
                .is_none()
        );
        assert!(
            hover_frame(
                &ctx,
                &mut toolbar,
                vec![moved(edge), pointer_button(edge, true)]
            )
            .0
            .is_some()
        );
        assert!(
            hover_frame(&ctx, &mut toolbar, vec![moved(outside)])
                .0
                .is_some()
        );
        hover_frame(&ctx, &mut toolbar, vec![pointer_button(outside, false)]);
        assert!(
            hover_frame(&ctx, &mut toolbar, vec![moved(menu)])
                .0
                .is_none()
        );
    }

    #[test]
    fn dragging_remote_content_to_the_top_edge_does_not_reveal_the_toolbar() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut toolbar = FullscreenToolbar::default();
        let center = pos2(400.0, 250.0);
        let edge = pos2(400.0, 2.0);
        hover_frame(
            &ctx,
            &mut toolbar,
            vec![
                egui::Event::PointerMoved(center),
                pointer_button(center, true),
            ],
        );
        assert!(
            hover_frame(&ctx, &mut toolbar, vec![egui::Event::PointerMoved(edge)])
                .0
                .is_none()
        );
        assert!(
            hover_frame(&ctx, &mut toolbar, vec![pointer_button(edge, false)])
                .0
                .is_none()
        );
        assert!(
            hover_frame(
                &ctx,
                &mut toolbar,
                vec![egui::Event::PointerMoved(edge + vec2(1.0, 0.0))]
            )
            .0
            .is_some()
        );
    }

    #[test]
    fn toolbar_covers_pixels_without_shifting_visible_remote_targets() {
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let visible = Rect::from_min_max(pos2(0.0, 39.0), viewport.max);
        let dpi = 1.5;
        let covered = pos2(500.0, 15.0);
        let target = pos2(500.0, 210.0);
        for actual in [false, true] {
            let screen = || {
                let mut offset = Vec2::ZERO;
                Screen::place(viewport, [3840, 2160], dpi, actual, &mut offset).unwrap()
            };
            let before = screen();
            let shown = screen().clipped_to(visible).unwrap();
            assert!(before.contains(covered));
            assert!(!shown.contains(covered));
            assert_eq!(before.image, shown.image);
            assert_eq!(before.map(target), shown.map(target));
        }
    }

    fn run_pan(pan: &mut Pan, events: Vec<egui::Event>, dpi: f32) -> bool {
        run_pan_with(pan, events, dpi, &Profile::default())
    }

    fn run_pan_with(pan: &mut Pan, events: Vec<egui::Event>, dpi: f32, profile: &Profile) -> bool {
        let ctx = egui::Context::default();
        let bounds = Rect::from_min_size(pos2(0.0, 70.0), vec2(800.0, 500.0));
        let screen = Screen::place(bounds, [2560, 1440], dpi, true, &mut pan.offset_px).unwrap();
        let mut captured = false;
        let _ = ctx.run(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                captured =
                    ctx.input(|input| pan.update(input, &screen, dpi, Pan::shortcut(profile)));
            },
        );
        captured
    }

    fn primary(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::ALT,
        }
    }

    #[test]
    fn pinched_view_can_fit_or_show_physical_pixels_in_one_step() {
        for scale in [Scale::Zoom(0.75), Scale::Zoom(1.0), Scale::Zoom(1.25)] {
            let choices = scale.menu_actions();
            assert!(
                choices.len() == 2 && choices[0].0 == Scale::Fit && choices[1].0 == Scale::Actual
            );
        }
        assert!(matches!(Scale::Fit.menu_actions(), [(Scale::Actual, _)]));
        assert!(matches!(Scale::Actual.menu_actions(), [(Scale::Fit, _)]));
    }

    #[test]
    fn pan_reserves_alt_click_only_for_option_or_view_only() {
        use egui::Modifiers;
        for key_layout in crate::profiles::ModifierLayout::MAPPINGS {
            for read_only in [false, true] {
                let profile = Profile {
                    key_layout,
                    read_only,
                    ..Profile::default()
                };
                let alt_pans = read_only || matches!(key_layout.as_str(), "mco" | "cmo");
                for (modifiers, expected) in [
                    (Modifiers::ALT, alt_pans),
                    (Modifiers::CTRL | Modifiers::ALT, true),
                    (Modifiers::CTRL, false),
                ] {
                    let mut pan = Pan::default();
                    let button = |pressed, x| egui::Event::PointerButton {
                        pos: pos2(x, 300.0),
                        button: PointerButton::Primary,
                        pressed,
                        modifiers,
                    };
                    let events = vec![button(true, 400.0), button(false, 420.0)];
                    assert_eq!(run_pan_with(&mut pan, events, 1.0, &profile), expected);
                    assert_eq!(pan.offset_px.x, if expected { 20.0 } else { 0.0 });
                }
            }
        }
    }

    #[test]
    fn alt_drag_is_consumed_even_if_press_and_release_arrive_in_one_frame() {
        let mut pan = Pan::default();
        let outside = pos2(350.0, 60.0);
        let inside = pos2(400.0, 300.0);
        let end = pos2(420.0, 340.0);
        assert!(!run_pan(
            &mut pan,
            vec![
                primary(outside, true),
                egui::Event::PointerMoved(inside),
                primary(inside, false)
            ],
            1.5
        ));
        assert_eq!(pan.offset_px, Vec2::ZERO);
        assert!(run_pan(
            &mut pan,
            vec![
                primary(inside, true),
                egui::Event::PointerMoved(end),
                primary(end, false)
            ],
            1.5
        ));
        assert_eq!(pan.offset_px, vec2(30.0, 60.0));
        assert!(!pan.dragging);
        assert!(!run_pan(&mut pan, vec![], 1.5));
    }

    #[test]
    fn reconnect_keeps_the_crop_only_for_the_same_geometry_and_bounds_it_locally() {
        let position = ViewPosition {
            scale: Scale::Actual,
            dimensions: [1920, 1080],
            offset_px: vec2(300., -100.),
            pinned: true,
        };
        let mut pan = position.pan([1920, 1080]);
        assert_eq!(pan.offset_px, position.offset_px);
        assert!(!pan.dragging && pan.last_pos_px.is_none());
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(1600., 1080.));
        Screen::place(canvas, position.dimensions, 1., true, &mut pan.offset_px).unwrap();
        assert_eq!(pan.offset_px, vec2(160., 0.));
        assert_eq!(position.pan([1080, 1920]).offset_px, Vec2::ZERO);
    }

    #[test]
    fn dpi_change_reanchors_the_active_drag_without_moving_the_remote_crop() {
        let mut pan = Pan::default();
        assert!(run_pan(
            &mut pan,
            vec![primary(pos2(400.0, 300.0), true)],
            1.0
        ));
        assert!(run_pan(
            &mut pan,
            vec![egui::Event::PointerMoved(pos2(300.0, 200.0))],
            1.5
        ));
        assert_eq!(pan.offset_px, Vec2::ZERO);
        assert!(run_pan(
            &mut pan,
            vec![primary(pos2(310.0, 210.0), false)],
            1.5
        ));
        assert_eq!(pan.offset_px, vec2(15.0, 15.0));
    }

    #[test]
    fn framebuffer_filter_uses_exact_pixels_or_averages_distant_samples() {
        assert_eq!(desktop_filter(true, 1.0), TextureOptions::NEAREST);
        assert_eq!(desktop_filter(false, 0.75), TextureOptions::LINEAR);
        assert_eq!(
            desktop_filter(false, 0.25).mipmap_mode,
            Some(TextureFilter::Linear)
        );
    }
}
