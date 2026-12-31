//! Native implementation of the independent Studio process. The parent keeps
//! owning saved credentials and cancel/ack handling, exactly as in the launcher.
mod codec;
mod config;
pub use codec::probe_hevc;
mod controls;
mod diagnostics;
mod display;
pub(crate) mod exchange;
mod follow;
mod form;
#[cfg(test)]
mod launch_tests;
mod layout;
pub(crate) mod media;
#[cfg(feature = "qa")]
mod qa;
mod recovery;
mod selection;
mod ui;

use crate::{
    connection::{self, Task, Update},
    i18n::{self, t},
    licenses,
    profiles::{self, Profile, VirtualResolution},
    theme,
    viewer::{Action, Mode, SessionClock, Viewer},
    window,
};
use ard_core::{
    AdvancedOptions, Event, MonitorChoice, StudioEvent,
    hp_control::{DisplayRequest, State},
    reconnect,
};
use ard_links::appearance;
use config::{Config, Login};
use eframe::egui::{self, Vec2, ViewportCommand, vec2};
use macdesk_studio::{
    keep_awake::{KeepAwake, Status as AwakeStatus},
    native_video::VideoSurface,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    io,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

const BAR: f32 = 38.;
const MIN: Vec2 = vec2(440., 320.);

struct Studio {
    #[cfg(feature = "qa")]
    qa: Option<qa::Probe>,
    config: Config,
    controls: controls::Controls,
    background: controls::BackgroundLimit,
    selection: selection::Selection,
    hwnd: isize,
    icon: egui::TextureHandle,
    task: Option<Task>,
    pending: Option<media::Pending>,
    retiring: Option<media::Retiring>,
    session_profile: Option<Profile>,
    viewer: Option<Viewer>,
    surface: Option<VideoSurface>,
    message: String,
    pending_clock: SessionClock,
    standard_retry: bool,
    retry_at: Option<Instant>,
    failures: usize,
    last_disconnect: Option<Instant>,
    mode: Mode,
    placement: window::Placement,
    layout: layout::Layout,
    mini: Option<window::Snapshot>,
    full: Option<window::Snapshot>,
    follow: follow::Follow,
    resizing: bool,
    minimized: bool,
    state: State,
    resume_monitor: Option<MonitorChoice>,
    session_quality: Option<ard_core::FrameQuality>,
    resume_view: Option<crate::viewer::ViewPosition>,
    awake: Option<KeepAwake>,
    awake_status: Option<Receiver<AwakeStatus>>,
    keep_status: Option<AwakeStatus>,
    diagnostics: Option<diagnostics::Panel>,
    display: Option<display::Dialog>,
    muted: bool,
    volume: f32,
    local_cursor: bool,
    paused_control: bool,
    licenses: Option<licenses::Page>,
    form: form::Form,
    codecs: codec::Capabilities,
    first_update: bool,
    last_ui_pass: Instant,
    local_scroll_speed: Option<f32>,
    bar_pinned: bool,
    _appearance: Option<appearance::Watch>,
}

pub fn run(args: impl Iterator<Item = String>) -> eframe::Result {
    let config = Config::parse(args, io::stdin().lock()).map_err(|message| {
        eframe::Error::AppCreation(Box::new(io::Error::new(
            io::ErrorKind::InvalidInput,
            message,
        )))
    })?;
    let codecs = codec::Capabilities::for_launch(&config);
    let path = profiles::path().ok();
    i18n::load(path.as_deref());
    if let Some(language) = config
        .language
        .as_deref()
        .and_then(i18n::Language::from_tag)
    {
        i18n::apply(language);
    }
    let icon = std::sync::Arc::new(theme::icon());
    let (initial, minimum) = config.window_sizes();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("PerchDesk")
            .with_decorations(false)
            .with_inner_size(initial)
            .with_min_inner_size(minimum)
            .with_drag_and_drop(true)
            .with_icon(icon.clone()),
        centered: true,
        // A blocking GL swap queues mouse events behind the monitor refresh.
        // Remote video uses its own DirectComposition swap chain.
        vsync: false,
        ..Default::default()
    };
    eframe::run_native(
        t("互 · 高级共享"),
        options,
        Box::new(move |cc| Ok(Box::new(Studio::new(cc, config, &icon, codecs)))),
    )
}

impl Studio {
    fn new(
        cc: &eframe::CreationContext<'_>,
        config: Config,
        icon: &egui::IconData,
        codecs: codec::Capabilities,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        theme::install(ctx);
        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|h| match h.as_raw() {
                RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
                _ => None,
            })
            .unwrap_or_default();
        let appearance = profiles::path().ok().and_then(|p| {
            let path = p.with_file_name(appearance::FILE);
            if let Ok(pref) = appearance::load(&path) {
                theme::set_appearance(ctx, pref);
            }
            let ctx = ctx.clone();
            appearance::watch(path, move |a| theme::set_appearance(&ctx, a)).ok()
        });
        window::guard_fullscreen(hwnd);
        theme::set_taskbar_icon(hwnd);
        window::set_resize_border(hwnd, true);
        let mut placement = window::Placement::default();
        let layout = layout::Layout::enter(&config, &mut placement, hwnd);
        config.signal(&format!("WINDOW:{hwnd}"));
        #[cfg(feature = "qa")]
        let qa = qa::Probe::new(&config);
        // Seed only once. Redials and codec changes use the live toolbar choice.
        let muted = config.profile.mute_on_connect;
        Self {
            #[cfg(feature = "qa")]
            qa,
            config,
            controls: controls::Controls::default(),
            background: controls::BackgroundLimit::default(),
            selection: selection::Selection::default(),
            hwnd,
            icon: ctx.load_texture(
                "Hu Studio",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            ),
            task: None,
            pending: None,
            retiring: None,
            session_profile: None,
            viewer: None,
            surface: None,
            message: String::new(),
            pending_clock: SessionClock::begin(),
            standard_retry: false,
            retry_at: None,
            failures: 0,
            last_disconnect: None,
            mode: Mode::default(),
            placement,
            layout,
            mini: None,
            full: None,
            follow: follow::Follow::default(),
            resizing: false,
            minimized: false,
            state: State::Idle,
            resume_monitor: None,
            session_quality: None,
            resume_view: None,
            awake: None,
            awake_status: None,
            keep_status: None,
            diagnostics: None,
            display: None,
            muted,
            volume: 1.,
            local_cursor: true,
            paused_control: false,
            licenses: None,
            form: form::Form::default(),
            codecs,
            first_update: true,
            last_ui_pass: Instant::now(),
            local_scroll_speed: None,
            bar_pinned: false,
            _appearance: appearance,
        }
    }

    fn content(&self, ctx: &egui::Context) -> Vec2 {
        let size = ctx.content_rect().size();
        vec2(
            size.x,
            (size.y - if self.mode.fullscreen { 0. } else { BAR }).max(1.),
        )
    }

    fn prepare_video(
        &mut self,
        ctx: &egui::Context,
        req: Option<DisplayRequest>,
        read_only: bool,
    ) -> Result<Option<ard_core::VideoOptions>, String> {
        let video = if self.using_hp() {
            let decision = self.codecs.decision(ctx, &self.config);
            #[cfg(feature = "qa")]
            self.config.signal(&format!("DECODER:{decision:?}"));
            let plan = decision.plan()?;
            if self.surface.is_none() {
                self.surface = Some(VideoSurface::new(self.hwnd)?);
            }
            let (pending, mut video) = media::Pending::prepare(
                plan,
                read_only,
                self.local_cursor,
                self.muted,
                self.volume,
                media::Output {
                    surface: self.surface.clone().unwrap(),
                    // Follow the window's active display, including SDR
                    // fallback when output capabilities cannot be established.
                    #[cfg(not(feature = "qa"))]
                    wide: true,
                    #[cfg(feature = "qa")]
                    wide: std::env::var("HU_QA_FORCE_SDR").as_deref() != Ok("1"),
                    request: req.ok_or(t("虚拟屏幕尺寸无效。"))?,
                },
            )?;
            video.allow_standard_fallback = self.config.profile.allow_standard_fallback;
            self.pending = Some(pending);
            Some(video)
        } else {
            None
        };
        Ok(video)
    }

    fn start(&mut self, ctx: &egui::Context) -> Result<(), String> {
        self.retry_at = None;
        if self.failures == 0 {
            self.standard_retry = false;
            self.resume_monitor = None;
            self.session_quality = self.config.profile.quality;
            self.resume_view = None;
        }
        self.reap(ctx);
        if let Some(worker) = &self.retiring {
            if worker.expired() {
                return Err(t("上次会话的视频设备仍在关闭，请稍后重试。").into());
            }
            self.config.autostart = true;
            return Ok(());
        }
        self.form.hide(ctx);
        if self.using_hp() && self.codecs.decision(ctx, &self.config) == codec::Decision::Checking {
            self.config.autostart = true;
            self.message = codec::Decision::Checking.message().into();
            return Ok(());
        }
        let mut plan = self.config.plan()?;
        let held = self
            .follow
            .fixed_request()
            .filter(|_| self.failures > 0 && self.config.is_virtual());
        let req = held.or_else(|| self.config.request(ctx, self.content(ctx)));
        if self.config.is_virtual() && req.is_none() {
            return Err(t("虚拟屏幕尺寸无效。").into());
        }
        let video = self.prepare_video(ctx, req, plan.profile.read_only)?;
        plan.color = ard_core::FrameQuality::Adaptive;
        plan.profile.quality = self.session_quality;
        plan.advanced = Some(AdvancedOptions {
            view_only: plan.profile.read_only,
            resume_as_viewer: self.paused_control,
            prefer_main: true,
            resume_monitor: self.resume_monitor,
            standard_quality: None,
            virtual_size: req.map(|r| (r.width, r.height, r.scale)),
            video,
            choose_display: self.selection.handler(&self.config, ctx),
            on_login_submitted: self.selection.submitted(&self.config, ctx),
        });
        self.state = State::Idle;
        self.session_profile = Some(plan.profile.clone());
        if let Some(request) = held {
            self.follow.accepted(request);
        } else {
            self.follow
                .start(req, self.config.profile.virtual_resolution);
        }
        self.task = Some(connection::start(&plan, ctx).map_err(|e| e.to_string())?);
        self.message = t("正在连接 Mac…").into();
        Ok(())
    }

    fn reap(&mut self, ctx: &egui::Context) {
        if self.retiring.as_ref().is_some_and(media::Retiring::done)
            && let Some(worker) = self.retiring.take()
        {
            if !worker.finish() {
                self.config.signal("WORKER_FAILED");
            } else {
                #[cfg(feature = "qa")]
                self.config.signal("WORKER_RETIRED");
            }
        } else if self.retiring.as_ref().is_some_and(|w| !w.expired()) {
            // A manual recovery form or a static RFB frame may have no other
            // invalidations after disconnect. Drain even then, without a wait.
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn detach(&mut self) {
        self.background = controls::BackgroundLimit::default();
        self.controls = controls::Controls::default();
        self.selection = selection::Selection::default();
        self.minimized = false;
        self.awake.take();
        self.awake_status = None;
        self.keep_status = None;
        self.diagnostics = None;
        if let Some(draft) = self.display.take() {
            draft.interrupted(&mut self.muted, &mut self.volume);
        }
        if let Some(surface) = self.surface.take() {
            surface.revoke();
        }
        debug_assert!(self.viewer.is_none() || self.pending.is_none());
        if let Some(mut viewer) = self.viewer.take() {
            self.pending_clock = viewer.clock.interrupted(Instant::now());
            self.resume_monitor = viewer.control.monitor_choice();
            self.session_quality = viewer.profile.quality;
            self.resume_view = Some(viewer.view_position());
            // The immutable permission came from login. Keep a controller's
            // local choice distinct across loss and reconnect.
            if self.session_profile.as_ref().is_some_and(|p| !p.read_only) {
                self.paused_control = viewer.profile.read_only;
                self.config.profile.reverse_scroll = viewer.profile.reverse_scroll;
                self.config.profile.windows_ime = viewer.profile.windows_ime;
                self.config.profile.clipboard = viewer.profile.clipboard;
            }
            if let Some(retiring) = viewer.stop() {
                debug_assert!(self.retiring.is_none());
                self.retiring = Some(retiring);
            }
        } else if let Some(pending) = self.pending.take() {
            self.retiring = Some(pending.retire());
        }
        self.session_profile = None;
        self.task = None;
        self.resizing = false;
        self.retry_at = None;
    }

    fn end(&mut self, ctx: &egui::Context, message: String, reason: Option<reconnect::Reason>) {
        let now = Instant::now();
        let displayed_for = self
            .viewer
            .as_ref()
            .and_then(|v| v.clock.ready_since)
            .map(|start| now.saturating_duration_since(start));
        let decision = match reason {
            Some(reason)
                if self.config.profile.reconnect && self.config.login == Login::Account =>
            {
                reconnect::schedule(
                    reason,
                    self.config.is_virtual(),
                    self.failures,
                    self.last_disconnect
                        .map(|at| now.saturating_duration_since(at)),
                    displayed_for,
                )
            }
            _ => reconnect::Decision::Manual,
        };
        let background = std::mem::take(&mut self.background);
        self.detach();
        self.message = message;
        if let reconnect::Decision::Retry { attempt, delay } = decision {
            self.background = background;
            self.failures = attempt;
            self.last_disconnect = Some(now);
            self.retry_at = Some(Instant::now() + delay);
            ctx.request_repaint_after(delay);
        } else {
            if decision == reconnect::Decision::Exhausted {
                self.message = t("未能恢复与 Mac 的连接。请点“连接”重试。").into();
            }
            self.config.signal("MANUAL");
        }
        ctx.request_repaint();
    }

    fn session_event(&mut self, ctx: &egui::Context, event: Event) {
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        match event {
            Event::Studio(StudioEvent::VideoState(state)) => {
                if state == State::Streaming {
                    viewer.clock.presented(Instant::now());
                }
                self.state = state;
            }
            Event::Studio(StudioEvent::Resizing(active)) => {
                self.resizing = active;
                self.follow.suspend();
                if !active && let Some(request) = viewer.control.hp_requested_display() {
                    // VirtualGate restores the previous request on an unchanged
                    // first answer. Re-evaluate the *current* window against it.
                    self.follow.accepted(request);
                }
            }
            Event::Studio(
                StudioEvent::VideoHeld | StudioEvent::VideoReady(_) | StudioEvent::Video(_),
            ) => {
                if let Some(player) = &viewer.player {
                    player.playback.refresh();
                }
            }
            event => viewer.event(ctx, event),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        self.reap(ctx);
        // Expiration wins over a retry, pending login and queued input on resume.
        let minimized = ctx
            .input(|i| i.viewport().minimized)
            .unwrap_or(self.minimized || self.background.running());
        if self
            .background
            .expired(ctx, minimized, self.viewer.as_ref())
        {
            self.config.autostart = false;
            self.detach();
            self.failures = 0;
            self.message = t("会话已在后台自动断开。").into();
            self.config.signal("MANUAL");
            ctx.request_repaint();
            return;
        }
        self.selection.poll();
        if self.config.autostart || self.retry_at.is_some_and(|at| Instant::now() >= at) {
            self.config.autostart = false;
            if let Err(error) = self.start(ctx) {
                self.end(ctx, error, None);
            }
        }
        for count in 1..=connection::UPDATE_CAPACITY {
            let Some(update) = self.task.as_ref().and_then(connection::Task::next_update) else {
                break;
            };
            if count == connection::UPDATE_CAPACITY {
                ctx.request_repaint();
            }
            match update {
                Update::Attempting(label) => {
                    self.message = format!("{} {label}", t("正在连接 Mac…"))
                }
                Update::Connected(info, control) => {
                    self.form = form::Form::default();
                    if self.config.login == Login::Account {
                        self.config.signal("AUTHENTICATED");
                    } else {
                        // Guest approval says nothing about account credentials.
                        self.config.signal("APPROVED");
                    }
                    self.message.clear();
                    let mut viewer = Viewer::new(
                        info,
                        control,
                        self.session_profile.clone().unwrap(),
                        self.hwnd,
                    );
                    viewer.clock = self.pending_clock;
                    viewer.studio = true;
                    if let Some(view) = self.resume_view.take() {
                        viewer.restore_view(view);
                    }
                    if self.standard_retry {
                        viewer.notice_for(
                            ctx,
                            t("已切换到标准虚拟屏幕。该模式没有远程声音。"),
                            Duration::from_secs(8),
                        );
                    }
                    viewer.enable_exchange(self.hwnd);
                    self.controls.start(
                        self.config.login,
                        viewer.profile.read_only,
                        !self.config.password.is_empty(),
                    );
                    viewer.profile.read_only |= self.paused_control;
                    viewer.password_enabled =
                        self.config.login == Login::Account && !self.config.password.is_empty();
                    viewer
                        .input
                        .set_studio(crate::input::StudioControls::load());
                    if let Some(pending) = self.pending.take() {
                        match pending.start(ctx, viewer.control.clone()) {
                            Ok(player) => viewer.player = Some(player),
                            Err(error) => {
                                let _ = viewer.stop();
                                self.end(ctx, error, None);
                                return;
                            }
                        }
                    }
                    self.viewer = Some(viewer);
                    if minimized {
                        // Start the background timer even on an idle first frame.
                        ctx.request_repaint();
                    }
                }
                Update::Event(event) => self.session_event(ctx, event),
                Update::Clipboard(reply) => {
                    if let Some(v) = &mut self.viewer {
                        v.receive_clipboard(ctx, reply)
                    }
                }
                Update::Ended { reason, end } => {
                    #[cfg(feature = "qa")]
                    if let Some(qa) = &mut self.qa {
                        qa.ended(end);
                    }
                    if end == connection::End::VirtualEnded {
                        self.detach();
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                        return;
                    }
                    if end == connection::End::Interrupted {
                        self.interrupted(ctx, reason);
                    } else {
                        let retry = match end {
                            connection::End::BeforeLogin { retryable: true } => {
                                Some(reconnect::Reason::DialFailed)
                            }
                            connection::End::FirstPictureTimeout => {
                                Some(reconnect::Reason::FirstPicture)
                            }
                            _ => None,
                        };
                        self.end(ctx, reason, retry);
                    }
                    return;
                }
            }
        }
        self.standard_handoff(ctx);
        self.maintain(ctx, minimized);
    }

    fn maintain(&mut self, ctx: &egui::Context, minimized: bool) {
        let Some(viewer) = &self.viewer else { return };
        let c = &viewer.control;
        if minimized != self.minimized {
            self.minimized = minimized;
            let _ = c.video_visible(!minimized);
            if minimized && let Some(p) = &viewer.player {
                p.audio.reset();
            }
        }
        let allowed =
            self.config.profile.keep_awake && !self.config.profile.ssh && c.can_keep_awake();
        if !allowed {
            self.awake.take();
            self.awake_status = None;
            self.keep_status = None;
        } else if self.awake.is_none() {
            let (send, rx) = mpsc::channel();
            let repaint = ctx.clone();
            let profile = &self.config.profile;
            let username = self
                .config
                .awake_user
                .as_deref()
                .unwrap_or(&profile.username);
            let password = (username == profile.username).then_some(self.config.password.as_str());
            // Use the address that just passed desktop authentication. A
            // second DNS query might pick a different machine on a later
            // interface or ignore the fallback. SSH still verifies its own
            // host key under the saved Mac name before any login.
            let lease = c.peer_addr().and_then(|mut peer| {
                peer.set_port(22);
                KeepAwake::start_for_peer(&profile.host, peer, username, password, move |status| {
                    let _ = send.send(status);
                    repaint.request_repaint();
                })
            });
            match lease {
                Ok(lease) => {
                    self.awake = Some(lease);
                    self.awake_status = Some(rx);
                }
                Err(_) => {
                    self.config.profile.keep_awake = false;
                    if let Some(viewer) = &mut self.viewer {
                        display::report_awake(
                            ctx,
                            viewer,
                            AwakeStatus::Failed(macdesk_studio::keep_awake::Failure::Connection),
                        );
                    }
                }
            }
        }
        if let Some(rx) = &self.awake_status
            && let Ok(status) = rx.try_recv()
        {
            self.keep_status = Some(status);
            if let Some(viewer) = &mut self.viewer {
                display::report_awake(ctx, viewer, status);
            }
        }
    }

    fn resize(&mut self, ctx: &egui::Context) {
        let Some(viewer) = &self.viewer else { return };
        let hp = viewer.player.is_some();
        if !self.config.is_virtual()
            || self.mode.mini
            // F11 over a mini preview is temporary and returns to mini.
            || self.mini.is_some()
            || self.minimized
            || self.resizing
            || hp && self.state != State::Streaming
            || !viewer.has_frame()
            || ctx.input(|i| i.pointer.any_down())
        {
            self.follow.suspend();
            return;
        }
        let size = self.content(ctx);
        let view = follow::Window {
            client: ctx.content_rect().size().into(),
            fullscreen: self.mode.fullscreen,
            hp,
        };
        match self
            .follow
            .poll(Instant::now(), view, || self.config.request(ctx, size))
        {
            follow::Step::Idle => (),
            follow::Step::Wait(delay) => ctx.request_repaint_after(delay),
            follow::Step::Send(_) if window::in_size_move(self.hwnd) => {
                // A pause on the native border is not a final size. Follow
                // retains the pending target. Recheck even on a still screen.
                ctx.request_repaint_after(follow::DEBOUNCE);
            }
            follow::Step::Send(request) => {
                if viewer.control.resize_display(request).is_ok() {
                    if hp {
                        // The writer may still be busy or see a held button.
                        // Only its route events acknowledge the HP request.
                        ctx.request_repaint_after(follow::DEBOUNCE);
                    } else {
                        self.follow.accepted(request);
                    }
                }
            }
        }
    }
}

impl eframe::App for Studio {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        #[cfg(feature = "qa")]
        if let Some(qa) = self.qa.as_mut() {
            qa.input(input);
        }
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.input.reconcile_buttons(ctx, input);
            viewer.input.mask_locked_pointer(input);
            // The remote desktop consumes the original wheel event. Don't
            // also animate egui's local scroll inertia over a 4K surface.
            if input.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        ..
                    }
                )
            }) && !viewer.exchanging()
                && self.licenses.is_none()
                && self.display.is_none()
                && self.diagnostics.is_none()
                && !self.controls.blocking()
                && !egui::Popup::is_any_open(ctx)
            {
                self.local_scroll_speed = Some(
                    ctx.options_mut(|o| std::mem::take(&mut o.input_options.line_scroll_speed)),
                );
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(speed) = self.local_scroll_speed.take() {
            ctx.options_mut(|o| o.input_options.line_scroll_speed = speed);
        }
        if self.first_update {
            self.first_update = false;
            if !self.config.autostart {
                self.config.signal("MANUAL");
            }
        }
        self.layout_window(ctx);
        self.poll(ctx);
        self.resize(ctx);
        self.ui(ctx);
        // Forward input first. Bound redundant chrome redraws from high-rate
        // mice without scheduling new frames or pacing the video worker.
        const UI_INTERVAL: Duration = Duration::from_micros(1_000_000 / 240);
        if let Some(remaining) = UI_INTERVAL.checked_sub(self.last_ui_pass.elapsed()) {
            if ctx.input(|i| i.raw.events.is_empty()) {
                // egui often runs a settling pass immediately after input.
                // Let the next mouse packet interrupt this second wait.
                window::wait_for_input(remaining);
            } else {
                std::thread::sleep(remaining);
            }
        }
        self.last_ui_pass = Instant::now();
        #[cfg(feature = "qa")]
        if let Some(mut qa) = self.qa.take() {
            qa.tick(self, ctx);
            self.qa = Some(qa);
        }
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        self.detach();
        if let Some(worker) = self.retiring.take()
            && !worker.finish()
        {
            self.config.signal("WORKER_FAILED");
        }
        self.placement
            .leave_original(self.hwnd, self.mode.mini || self.mode.fullscreen);
    }
}
