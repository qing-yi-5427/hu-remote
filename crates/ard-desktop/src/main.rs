#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod connection;
mod home;
mod i18n;
mod input;
mod licenses;
mod native_audio;
mod profile_save;
mod profiles;
mod quality;
mod studio;
mod studio_launch;
use profile_save::PendingProfileSave;
#[cfg(test)]
use profile_save::{SavedProfile, store_profile, store_profile_using};
use studio_launch::{StudioLaunch, StudioProgress};
#[cfg(feature = "qa")]
mod qa;
mod settings;
mod theme;
mod update_install;
mod updates;
mod viewer;
mod window;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use ard_links::Discovered;
use ard_links::appearance::{self, Appearance};
use ard_links::window_size::MachineKey;
use connection::{Plan, Task, Update};
use eframe::egui::{self, Color32, Sense, Vec2, ViewportCommand, WindowLevel, vec2};
use i18n::{Language, t, tf};
use profiles::{Auth, FixedWindowSize, Profile, ScreenMode, VirtualResolution};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use theme::TitleIcon;
use viewer::{Action, Mode, Viewer};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use zeroize::{Zeroize, Zeroizing};

const HOME_MIN: Vec2 = Vec2::new(740.0, 530.0);
const MINI_MIN: Vec2 = Vec2::new(440.0, 270.0);
const MAX_RETRIES: u8 = 4;

fn retry_delay(enabled: bool, retryable: bool, established: bool, retries: u8) -> Option<Duration> {
    (enabled && retryable && (established || retries > 0) && retries < MAX_RETRIES)
        .then(|| Duration::from_secs(1 << retries))
}

#[derive(Default)]
struct Startup {
    profile: Option<String>,
    host: Option<String>,
    port: Option<String>,
    update_failed: bool,
    native_gpu: Option<bool>,
}

impl Startup {
    fn from_args() -> Self {
        let mut launch = Self::default();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--profile" => launch.profile = args.next(),
                "--host" => launch.host = args.next(),
                "--port" => launch.port = args.next(),
                "--update-failed" => launch.update_failed = true,
                "--native-gpu" => launch.native_gpu = Some(true),
                "--shared-gpu" => launch.native_gpu = Some(false),
                _ => {}
            }
        }
        launch
    }
}

#[derive(Clone)]
enum Verification {
    UnlockApp,
    EnableAppLock,
    DisableAppLock,
    TypePassword(ard_core::TypingPermit),
}

struct Notice {
    text: String,
    error: bool,
    invalid_field: Option<home::LoginField>,
}

struct App {
    brand_icon: egui::TextureHandle,
    licenses: Option<licenses::Page>,
    settings: settings::Settings,
    _appearance_watch: Option<appearance::Watch>,
    path: Option<PathBuf>,
    profiles: Vec<Profile>,
    discovered: Vec<Discovered>,
    scanning: Option<home::DiscoveryScan>,
    discovery_choice: Option<Discovered>,
    discovery_started: bool,
    discovery_message: String,
    profile: Profile,
    fixed_window_input: String,
    password: Zeroizing<String>,
    password_visible: bool,
    reset_password_editor: bool,
    credential_source: Option<Profile>,
    preference_base: Option<Profile>,
    advanced: bool,
    scroll_advanced: bool,
    filter: String,
    preference_error: Option<String>,
    confirm_rebind: bool,
    connection_guide: bool,
    form_focus: Option<home::LoginField>,
    pending_clock: viewer::SessionClock,
    studio_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    studio_login: Option<Receiver<bool>>,
    studio_phase: Option<Receiver<&'static str>>,
    studio_progress: String,
    remember_after_login: bool,
    resume_view: Option<viewer::ViewPosition>,
    delete_confirmation: bool,
    wake: Option<Receiver<Result<(), String>>>,
    profile_save: Option<PendingProfileSave>,
    close_after_save: bool,
    studio: Option<Receiver<Result<Option<String>, String>>>,
    native_gpu: Option<bool>,
    status: Option<Notice>,
    wake_status: Option<Notice>,
    launch: Option<Startup>,
    plan: Option<Plan>,
    task: Option<Task>,
    viewer: Option<Viewer>,
    label: String,
    retry_at: Option<Instant>,
    retries: u8,
    mode: Mode,
    placement: window::Placement,
    fullscreen_restore: Option<window::Snapshot>,
    mini_restore: Option<window::Snapshot>,
    launcher_restore: Option<(window::Snapshot, bool)>,
    hwnd: isize,
    lock_enabled: bool,
    locked: bool,
    verify: Option<(Verification, Receiver<Result<(), String>>)>,
    confirm_type: Option<ard_core::TypingPermit>,
    #[cfg(feature = "qa")]
    qa: Option<qa::Run>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, icon: &egui::IconData) -> Self {
        let mut app = Self::with_startup(cc, icon, profiles::path().ok(), Startup::from_args());
        if let Some(path) = app.appearance_path() {
            let ctx = cc.egui_ctx.clone();
            app._appearance_watch = appearance::watch(path, move |value| {
                if theme::appearance(&ctx) != value {
                    theme::set_appearance(&ctx, value);
                }
            })
            .ok();
        }
        app
    }

    fn with_startup(
        cc: &eframe::CreationContext<'_>,
        icon: &egui::IconData,
        path: Option<PathBuf>,
        startup: Startup,
    ) -> Self {
        i18n::load(path.as_deref());
        theme::install(&cc.egui_ctx);
        window::set_double_click_time(&cc.egui_ctx, unsafe { GetDoubleClickTime() });
        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|handle| match handle.as_raw() {
                RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
                _ => None,
            })
            .unwrap_or_default();
        if hwnd != 0 {
            window::guard_fullscreen(hwnd);
            theme::set_taskbar_icon(hwnd);
        }
        let locked = path
            .as_ref()
            .is_some_and(|path| path.with_file_name("hello.lock").is_file());
        let mut app = Self {
            brand_icon: cc.egui_ctx.load_texture(
                "PerchDesk",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            ),
            licenses: None,
            settings: settings::Settings::default(),
            _appearance_watch: None,
            path,
            profiles: Vec::new(),
            discovered: Vec::new(),
            scanning: None,
            discovery_choice: None,
            discovery_started: false,
            discovery_message: String::new(),
            profile: Profile::default(),
            fixed_window_input: FixedWindowSize::default().to_string(),
            password: Zeroizing::new(String::new()),
            password_visible: false,
            reset_password_editor: false,
            credential_source: None,
            preference_base: None,
            advanced: false,
            scroll_advanced: false,
            filter: String::new(),
            preference_error: None,
            confirm_rebind: false,
            connection_guide: false,
            form_focus: None,
            pending_clock: viewer::SessionClock::begin(),
            studio_cancel: None,
            studio_login: None,
            studio_phase: None,
            studio_progress: String::new(),
            remember_after_login: false,
            resume_view: None,
            delete_confirmation: false,
            wake: None,
            profile_save: None,
            close_after_save: false,
            studio: None,
            status: None,
            wake_status: None,
            native_gpu: startup.native_gpu,
            launch: Some(startup),
            plan: None,
            task: None,
            viewer: None,
            label: String::new(),
            retry_at: None,
            retries: 0,
            mode: Mode::default(),
            placement: window::Placement::default(),
            fullscreen_restore: None,
            mini_restore: None,
            launcher_restore: None,
            hwnd,
            lock_enabled: locked,
            locked,
            verify: None,
            confirm_type: None,
            #[cfg(feature = "qa")]
            qa: qa::Run::from_args(),
        };
        if let Some(path) = app.appearance_path()
            && let Ok(value) = appearance::load(&path)
        {
            theme::set_appearance(&cc.egui_ctx, value);
        }
        app.placement.windowed_fullscreen = window::windowed_fullscreen(app.path.as_deref());
        if !locked {
            app.load_profiles(&cc.egui_ctx);
        }
        app
    }

    fn choose_language(&mut self, ctx: &egui::Context, language: Language) {
        if language == i18n::current() {
            return;
        }
        let result = i18n::select(self.path.as_deref(), language);
        self.status = None;
        self.wake_status = None;
        self.discovery_message.clear();
        if let Err(error) = result {
            self.fail(tf("无法保存语言偏好。{}", &[&error]));
        }
        ctx.request_repaint();
    }

    fn appearance_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name(appearance::FILE))
    }

    fn choose_windowed_fullscreen(&mut self, enabled: bool) {
        let saved = self
            .path
            .as_ref()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
            .and_then(|path| {
                profiles::store(&path.with_file_name(window::FULLSCREEN_PREF), &enabled)
            });
        match saved {
            Ok(()) => self.placement.windowed_fullscreen = enabled,
            Err(error) => self.fail(tf("无法保存外观设置。{}", &[&error])),
        }
    }

    fn choose_appearance(&mut self, ctx: &egui::Context, value: Appearance) {
        let saved = self
            .appearance_path()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
            .and_then(|path| profiles::store(&path, &value));
        match saved {
            Ok(()) => theme::set_appearance(ctx, value),
            Err(error) => {
                let message = tf("无法保存外观设置。{}", &[&error]);
                if let Some(viewer) = &mut self.viewer {
                    viewer.show_notice(ctx, message);
                } else {
                    self.fail(message);
                }
            }
        }
    }

    fn load_profiles(&mut self, ctx: &egui::Context) {
        if let Some(path) = &self.path {
            match profiles::load(path) {
                Ok(profiles) => {
                    let preference = path.with_file_name(appearance::FILE);
                    match profiles::import_legacy_appearance(&preference, &profiles) {
                        Ok(Some(value)) => theme::set_appearance(ctx, value),
                        Ok(None) => {}
                        Err(error) => self.fail(tf("无法保存外观设置。{}", &[&error])),
                    }
                    self.profiles = profiles;
                    if self
                        .launch
                        .as_ref()
                        .is_some_and(|startup| startup.profile.is_none() && startup.host.is_none())
                        && let [profile] = self.profiles.as_slice()
                    {
                        self.select_profile(profile.clone());
                    }
                }
                Err(error) => self.fail(tf("无法读取已保存的连接。{}", &[&error])),
            }
        }
    }

    fn clear_login_password(&mut self) {
        self.password.zeroize();
        self.password_visible = false;
        self.credential_source = None;
        self.reset_password_editor = true;
    }

    fn select_profile(&mut self, profile: Profile) {
        self.form_focus = None;
        let refresh = self.preference_base.is_some() && profile.id == self.profile.id;
        let result = self.flush_preferences();
        if let Err(error) = &result
            && self.preference_base.is_some()
        {
            self.fail(error.clone());
            return;
        }
        self.preference_base = None;
        let profile = if refresh && result.is_ok() {
            self.profiles
                .iter()
                .find(|saved| !profile.id.is_empty() && saved.id == profile.id)
                .cloned()
                .unwrap_or(profile)
        } else {
            profile
        };
        self.fixed_window_input = profile.fixed_window.to_string();
        self.profile = profile;
        self.clear_login_password();
        self.preference_error = None;
        self.advanced = self.profile.advanced_open;
        self.scroll_advanced = false;
        self.status = None;
        self.wake_status = None;
        if let Err(error) = result {
            self.fail(error);
        }
        if self.profile.remember {
            let Some(path) = self.path.as_ref() else {
                return;
            };
            match profiles::read_bound_password(path, &self.profile, profiles::read_password) {
                Ok(Some(password)) => {
                    self.credential_source = Some(self.profile.clone());
                    self.password = password;
                }
                Ok(None) => {
                    if let Ok(latest) = profiles::load(path) {
                        self.profiles = latest;
                    }
                    self.select_profile(Profile::default());
                    self.fail(t("此连接配置已在其他窗口更改。请重新选择。"));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    self.inform(t("正在保存连接配置。请稍后重新选择。"));
                }
                Err(error) => self.fail(tf("无法加载保存的密码，请重新输入。{}", &[&error])),
            }
        }
    }

    fn apply_startup(&mut self, ctx: &egui::Context) {
        let Some(startup) = self.launch.take() else {
            return;
        };
        if startup.update_failed {
            self.settings.interrupted();
            return;
        }
        if let Some(key) = startup.profile {
            let by_id = self.profiles.iter().find(|p| p.id == key);
            let by_name = || self.profiles.iter().find(|p| p.title() == key);
            if let Some(profile) = by_id.or_else(by_name).cloned() {
                self.choose_profile(profile);
                if !self.password.is_empty() {
                    self.connect(ctx);
                }
            } else {
                self.fail(t("找不到快捷方式指定的连接配置。"));
            }
        } else if let Some(host) = startup.host {
            self.profile.host = host;
            if let Some(port) = startup.port {
                self.profile.port = port;
            }
            #[cfg(feature = "qa")]
            if let Some(qa) = &mut self.qa {
                self.profile.username = std::env::var("MACDESK_QA_USERNAME").unwrap_or_default();
                self.profile.auth = match std::env::var("MACDESK_QA_AUTH").as_deref() {
                    Ok("vnc") => Auth::Vnc,
                    _ => Auth::Mac,
                };
                self.profile.clipboard = false;
                self.profile.reconnect = std::env::var_os("MACDESK_QA_RECONNECT").is_some();
                let studio = std::env::var_os("MACDESK_QA_STUDIO").is_some();
                self.profile.screen = if studio {
                    ScreenMode::Dynamic
                } else {
                    ScreenMode::Original
                };
                self.profile.quality = std::env::var_os("MACDESK_QA_REDUCED_COLOR")
                    .map(|_| ard_core::FrameQuality::ReducedColor);
                self.password =
                    Zeroizing::new(std::env::var("MACDESK_QA_PASSWORD").unwrap_or_default());
                if !studio {
                    qa.wait_for_connection();
                }
                self.connect(ctx);
            }
        }
    }

    fn fail(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.status = Some(Notice {
            text: t(&text).to_owned(),
            error: true,
            invalid_field: None,
        });
    }

    fn inform(&mut self, text: impl Into<String>) {
        self.status = Some(Notice {
            text: text.into(),
            error: false,
            invalid_field: None,
        });
    }

    fn wake_mac(&mut self, ctx: &egui::Context) {
        if self.wake.is_some() || self.profile.wake_mac.trim().is_empty() {
            return;
        }
        let mac = self.profile.wake_mac.trim().to_owned();
        self.wake_status = None;
        self.wake = Some(background(ctx, move || {
            ard_links::wake(&mac).map_err(|error| error.to_string())
        }));
    }

    fn launch_studio(&mut self, ctx: &egui::Context, high_performance: bool) {
        if self.profile_save.is_some() {
            let message = t("正在保存连接配置…");
            if let Some(viewer) = &mut self.viewer {
                viewer.show_notice(ctx, message);
            } else {
                self.inform(message);
            }
            return;
        }
        if self.studio.is_some() {
            return;
        }
        let result = self.studio_command(high_performance);
        match result {
            Ok(launch) => {
                self.remember_after_login = self.viewer.is_none()
                    && self.profile.remember
                    && self.credential_source.is_none()
                    && launch.credentials.is_some();
                let (login, login_rx) = mpsc::channel();
                let (phases, phase_rx) = mpsc::channel();
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                self.studio_cancel = Some(cancel.clone());
                self.studio_login = Some(login_rx);
                self.studio_phase = Some(phase_rx);
                self.studio_progress = t("正在打开会话…").into();
                let progress = StudioProgress {
                    cancel,
                    login,
                    phases,
                    ctx: ctx.clone(),
                };
                let preference_warning = if high_performance {
                    self.remember_fixed_window()
                        .err()
                        .map(|error| tf("无法记住画面区尺寸。{}", &[&error]))
                } else {
                    None
                };
                self.status = None;
                self.password_visible = false;
                self.studio = Some(background(ctx, move || {
                    launch.monitor(Some(progress)).map(|()| preference_warning)
                }));
            }
            Err(error) => self.fail(error),
        }
    }

    fn studio_command(&self, high_performance: bool) -> Result<StudioLaunch, String> {
        let connection::Route {
            main: destination,
            fallback,
            ssh,
        } = connection::validate(&self.profile)?;
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let mut command = Command::new(program);
        command.arg("--studio");
        command.env("PERCHDESK_LANGUAGE", i18n::current().tag());
        let direct = ssh.is_none();
        if let Some(backup) = fallback {
            command
                .arg("--fallback-host")
                .arg(backup.host)
                .arg("--fallback-port")
                .arg(backup.port.to_string());
        }
        if !self.profile.wake_mac.trim().is_empty() {
            command.arg("--wake-mac").arg(self.profile.wake_mac.trim());
        }
        if high_performance && direct {
            let mode = match self.native_gpu {
                Some(true) => "1",
                Some(false) => "0",
                None => "auto",
            };
            command.args(["--native-gpu", mode]);
        }
        if direct && let Some(hint) = connection::discovery_hint(&self.discovered, &destination) {
            command.arg("--discovery-ip").arg(hint.to_string());
        }
        command
            .arg("--port")
            .arg(destination.port.to_string())
            .arg("--session")
            .arg(if high_performance {
                "highperf"
            } else {
                "share"
            })
            .arg("--density")
            .arg(if high_performance {
                self.profile.virtual_resolution.studio_argument()
            } else {
                "physical"
            })
            .arg("--autostart")
            .arg("1");
        if high_performance && self.profile.virtual_resolution == VirtualResolution::FixedWindow {
            let size = self.fixed_window_size()?;
            command
                .arg("--content-width")
                .arg(size.width.to_string())
                .arg("--content-height")
                .arg(size.height.to_string());
        }
        if high_performance
            && direct
            && let Some(codec) = self.profile.video_codec.studio_argument()
        {
            command.arg("--codec").arg(codec);
        }
        if !cfg!(feature = "legacy") && high_performance && direct {
            if !self.profile.allow_standard_fallback {
                command.args(["--standard-fallback", "0"]);
            }
            if self.profile.mute_on_connect {
                command.args(["--mute-on-connect", "1"]);
            }
        }
        if high_performance && direct && self.profile.keep_awake {
            let username = self.profile.username.trim();
            if username.is_empty() {
                return Err(t("请填写用于保持 Mac 唤醒的 Mac 账户。").into());
            }
            command.args(["--keep-awake", "1", "--awake-user", username]);
        }
        if self.profile.read_only {
            command.arg("--view-only").arg("1");
        }
        if !self
            .viewer
            .as_ref()
            .map_or(self.profile.clipboard, Viewer::clipboard_enabled)
            || self.profile.read_only
        {
            command.arg("--clipboard").arg("0");
        }
        if !self.profile.clipboard_to_mac {
            command.args(["--clipboard-to-mac", "0"]);
        }
        if !self.profile.clipboard_to_windows {
            command.args(["--clipboard-to-windows", "0"]);
        }
        command.args(["--modifier-layout", self.profile.modifier_layout().as_str()]);
        if self.profile.reverse_scroll {
            command.args(["--reverse-scroll", "1"]);
        }
        if self.profile.windows_ime && !cfg!(feature = "legacy") {
            command.args(["--windows-ime", "1"]);
        }
        if !self.profile.reconnect {
            command.arg("--reconnect").arg("0");
        }
        if let Some(choice) = self.profile.quality {
            if choice == ard_core::FrameQuality::ReducedColor {
                command.arg("--reduced-color").arg("1");
            } else if !cfg!(feature = "legacy") {
                command.args(["--standard-quality", choice.code()]);
            }
        }
        if let Some(ssh) = ssh {
            command
                .arg("--ssh-host")
                .arg(ssh.host)
                .arg("--ssh-port")
                .arg(ssh.port.to_string())
                .arg("--ssh-user")
                .arg(ssh.user);
            if let Some(identity) = ssh.identity {
                command.arg("--ssh-key").arg(identity);
            }
        }
        let auth = self.profile.auth == Auth::Mac
            && !self.profile.username.trim().is_empty()
            && !self.password.is_empty();
        let credentials = if auth {
            #[derive(serde::Serialize)]
            struct Credentials<'a> {
                username: &'a str,
                password: &'a str,
            }
            let contents = Zeroizing::new(
                serde_json::to_vec(&Credentials {
                    username: self.profile.username.trim(),
                    password: &self.password,
                })
                .map_err(|error| error.to_string())?,
            );
            if contents.len() >= 16 * 1024 {
                return Err(t("登录资料长度超过限制。").into());
            }
            command
                .arg("--credentials-stdin")
                .arg("1")
                .stdin(Stdio::piped());
            Some(contents)
        } else {
            command.stdin(Stdio::null());
            None
        };
        Ok(StudioLaunch {
            command,
            host: destination.host,
            credentials,
            local_video: high_performance
                && direct
                && (cfg!(feature = "legacy")
                    || (self.native_gpu != Some(false)
                        && std::env::var_os("HU_REMOTE_DISABLE_NVDEC").is_none())),
        })
    }

    fn connect(&mut self, ctx: &egui::Context) {
        if self.profile.screen == ScreenMode::Dynamic {
            if self.profile.auth == Auth::Vnc {
                self.fail(t("高性能虚拟屏需要 Mac 账户。"));
            } else {
                self.launch_studio(ctx, true);
            }
            return;
        }
        self.connect_native(ctx, false);
    }

    fn connect_native(&mut self, ctx: &egui::Context, compatibility: bool) {
        if self.profile_save.is_some() {
            self.inform(t("正在保存连接配置…"));
            return;
        }
        self.status = None;
        match Plan::new(&self.profile, &self.password) {
            Ok(mut plan) => {
                if !compatibility {
                    plan.profile.virtual_display = false;
                    if !cfg!(feature = "legacy") && self.profile.auth == Auth::Mac {
                        // Keep the original viewer's combined desktop, full
                        // color and window controls on the existing socket.
                        plan.advanced = Some(ard_core::AdvancedOptions {
                            view_only: plan.profile.read_only,
                            ..Default::default()
                        });
                    }
                }
                plan.discovery_hint = connection::discovery_hint(&self.discovered, &plan.main);
                self.plan = Some(plan);
                self.resume_view = None;
                self.retries = 0;
                self.pending_clock = viewer::SessionClock::begin();
                self.start_task(ctx);
            }
            Err(error) => self.fail(error),
        }
    }

    fn original_ended(&mut self, ctx: &egui::Context, reason: String, end: connection::End) {
        self.task = None;
        if let (Some(mut viewer), Some(plan)) = (self.viewer.take(), &mut self.plan) {
            let now = Instant::now();
            if viewer
                .clock
                .ready_since
                .is_some_and(|at| now.duration_since(at) >= Duration::from_secs(10))
            {
                self.retries = 0;
            }
            self.pending_clock = viewer.clock.interrupted(now);
            self.resume_view = Some(viewer.view_position());
            plan.profile.clipboard = viewer.clipboard_enabled();
            plan.profile.quality = viewer.profile.quality;
            if let Some(ext) = &mut plan.advanced {
                ext.resume_monitor = viewer.control.monitor_choice();
                // Keep the login grant immutable. A temporary pause must
                // already be effective when the next socket requests control.
                ext.resume_as_viewer = !ext.view_only && viewer.profile.read_only;
            }
            let _ = viewer.stop();
        }
        self.confirm_type = None;
        if matches!(&self.verify, Some((Verification::TypePassword(_), _))) {
            self.verify = None;
        }
        let reconnect = self
            .plan
            .as_ref()
            .is_some_and(|plan| plan.profile.reconnect);
        if let Some(wait) = retry_delay(
            reconnect,
            end.retryable(self.retries.into()),
            end.established(),
            self.retries,
        ) {
            self.retries += 1;
            self.retry_at = Some(Instant::now() + wait);
            self.inform(tf(
                "重连尝试 {}/{} · {}",
                &[&self.retries, &MAX_RETRIES, &reason],
            ));
            ctx.request_repaint_after(wait);
        } else {
            self.stop(ctx);
            self.fail(reason);
        }
    }

    /// Keep the original viewport throughout an automatic retry. The old
    /// viewer, its inputs and the remote pixels are already gone.
    fn reconnecting(&mut self, ctx: &egui::Context) {
        let title = if let Some(at) = self.retry_at {
            let remaining = at.saturating_duration_since(Instant::now());
            let seconds = remaining.as_secs_f32().ceil() as u64;
            ctx.request_repaint_after(
                remaining.saturating_sub(Duration::from_secs(seconds.saturating_sub(1))),
            );
            tf("{} 秒后重新连接", &[&seconds])
        } else {
            t("正在重新连接…").to_owned()
        };
        let retry_now = self.retry_at.is_some()
            && self.task.is_none()
            && self
                .plan
                .as_ref()
                .is_some_and(|p| !p.profile.virtual_display);
        let mut cancel = ctx.input(|i| i.focused && i.key_pressed(egui::Key::Escape));
        let mut resume = false;
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space((ui.available_height() - 126.).max(0.) / 2.);
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new(&self.brand_icon).fit_to_exact_size(vec2(30., 30.)));
                theme::heading(ui, &title, 18.);
                if let Some(reason) = &self.status {
                    let message = egui::RichText::new(&reason.text).color(theme::palette(ui).muted);
                    ui.add(egui::Label::new(message).truncate())
                        .on_hover_text(&reason.text);
                }
                ui.add_space(10.);
                if retry_now {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - ui.spacing().item_spacing.x) * 0.5;
                        ui.allocate_ui_with_layout(
                            vec2(width, 34.),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| cancel |= theme::button(ui, t("取消重连"), false).clicked(),
                        );
                        resume = theme::button(ui, t("立即重连"), true).clicked();
                    });
                } else {
                    cancel |= theme::button(ui, t("取消重连"), false).clicked();
                }
            });
        });
        if cancel {
            self.stop(ctx);
            self.inform(t("连接已取消。"));
            ctx.request_repaint();
        } else if resume {
            // Expedite the existing attempt. Keep the retry count, session choices
            // and the usual single dial path in poll().
            self.retry_at = Some(Instant::now());
            ctx.request_repaint();
        }
    }

    fn start_task(&mut self, ctx: &egui::Context) {
        let Some(plan) = &self.plan else { return };
        self.label = plan.main.label();
        self.retry_at = None;
        match connection::start(plan, ctx) {
            Ok(task) => self.task = Some(task),
            Err(error) => {
                self.stop(ctx);
                self.fail(tf("无法启动连接。{}", &[&error]));
            }
        }
    }

    fn stop(&mut self, ctx: &egui::Context) {
        if let Some(mut viewer) = self.viewer.take() {
            let _ = viewer.stop();
        }
        self.task = None;
        self.plan = None;
        self.retry_at = None;
        self.resume_view = None;
        self.confirm_type = None;
        if matches!(&self.verify, Some((Verification::TypePassword(_), _))) {
            self.verify = None;
        }
        self.reset_mode(ctx);
    }

    fn reset_mode(&mut self, ctx: &egui::Context) {
        let Some((launcher, fullscreen)) = self.launcher_restore.take() else {
            return;
        };
        window::set_resize_border(self.hwnd, false);
        self.placement
            .leave_original(self.hwnd, self.mode.mini || self.mode.fullscreen);
        let leaving_fullscreen = self.mode.fullscreen;
        if leaving_fullscreen && fullscreen {
            self.placement.leave_fullscreen(ctx, self.hwnd);
        }
        if self.mini_restore.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(HOME_MIN));
        }
        if self.mode.mini || self.mode.pin {
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
        }
        self.mode = Mode {
            fullscreen,
            ..Mode::default()
        };
        self.mini_restore = None;
        if leaving_fullscreen && !fullscreen {
            self.fullscreen_restore = None;
            self.placement
                .exit_fullscreen(ctx, self.hwnd, launcher, HOME_MIN);
            return;
        }
        self.placement.restore(ctx, self.hwnd, &launcher, HOME_MIN);
        if fullscreen {
            self.placement.enter_fullscreen(ctx, self.hwnd, &launcher);
        }
        self.fullscreen_restore = fullscreen.then_some(launcher);
    }

    fn mark_original_window(&mut self, ctx: &egui::Context) {
        if self.launcher_restore.is_some() {
            if self.status.as_ref().is_some_and(|n| !n.error) {
                self.status = None;
            }
            return;
        }
        let normal = self
            .fullscreen_restore
            .clone()
            .unwrap_or_else(|| self.placement.snapshot(ctx, self.hwnd, false));
        self.launcher_restore = Some((normal, self.mode.fullscreen));
        let machine = if self.hwnd == 0 || self.qa_window_override() {
            None
        } else {
            self.plan
                .as_ref()
                .and_then(|plan| MachineKey::new(&plan.main.host, plan.main.port))
        };
        self.placement.enter_original(machine, self.hwnd, HOME_MIN);
        window::set_resize_border(self.hwnd, !self.mode.fullscreen);
        ctx.request_repaint();
    }

    fn qa_window_override(&self) -> bool {
        #[cfg(feature = "qa")]
        if self.qa.is_some() {
            return true;
        }
        false
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, enable: bool) {
        if self.mode.fullscreen == enable {
            return;
        }
        self.mode.fullscreen = enable;
        if enable {
            // Suspend the mini toolbar, not its normal-window snapshot. F11
            // must return to the actual mini window on its own monitor.
            let restore = self.placement.snapshot(ctx, self.hwnd, self.mode.mini);
            if self.mode.mini {
                self.mode.mini = false;
                if !self.mode.pin {
                    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
                }
            }
            self.placement.enter_fullscreen(ctx, self.hwnd, &restore);
            self.fullscreen_restore = Some(restore);
            self.placement.changed(ctx);
        } else {
            if self.mini_restore.is_some() {
                self.mode.mini = true;
            }
            if let Some(restore) = self.fullscreen_restore.take() {
                let min = if self.mode.mini { MINI_MIN } else { HOME_MIN };
                self.placement.exit_fullscreen(ctx, self.hwnd, restore, min);
            } else {
                self.placement.leave_fullscreen(ctx, self.hwnd);
            }
            if self.mini_restore.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
            }
        }
        if self.launcher_restore.is_some() {
            window::set_resize_border(self.hwnd, !enable);
        }
        if let Some(viewer) = &mut self.viewer {
            viewer.fullscreen_changed(ctx, enable);
        }
    }

    fn set_mini(&mut self, ctx: &egui::Context, enable: bool) {
        if self.mode.mini == enable {
            return;
        }
        if enable && self.mode.fullscreen && self.mini_restore.is_some() {
            self.set_fullscreen(ctx, false);
            return;
        }
        self.mode.mini = enable;
        if enable {
            let from_fullscreen = self.mode.fullscreen;
            let restore = self
                .fullscreen_restore
                .take()
                .unwrap_or_else(|| self.placement.snapshot(ctx, self.hwnd, false));
            if from_fullscreen {
                // Do not move a live borderless HWND. Let winit restore its
                // entry monitor before the rest of the mini commands run.
                self.set_fullscreen(ctx, false);
                ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
            } else {
                restore.unmaximize(ctx, self.hwnd);
            }
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(MINI_MIN));
            restore.place_mini(ctx, self.hwnd, vec2(550.0, 367.0), from_fullscreen);
            self.mini_restore = Some(restore);
        } else {
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(HOME_MIN));
            if let Some(restore) = self.mini_restore.take() {
                self.placement.restore(ctx, self.hwnd, &restore, HOME_MIN);
            }
        }
        self.placement.changed(ctx);
        let level = if self.mode.pin || enable {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        };
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
    }

    fn viewer_action(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Return => self.stop(ctx),
            Action::Fullscreen => self.set_fullscreen(ctx, !self.mode.fullscreen),
            Action::Mini => self.set_mini(ctx, !self.mode.mini),
            Action::Pin => {
                self.mode.pin = !self.mode.pin;
                let level = if self.mode.mini || self.mode.pin {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                };
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
            }
            Action::Unlock => {
                if self
                    .plan
                    .as_ref()
                    .is_some_and(|plan| plan.profile.auth == Auth::Mac)
                    && let Some(viewer) = self.viewer.as_ref().filter(|v| v.can_type())
                {
                    self.confirm_type = viewer.control.typing_permit();
                }
            }
            Action::Studio => self.launch_studio(ctx, false),
            Action::Appearance(value) => self.choose_appearance(ctx, value),
            Action::InputPreferences {
                reverse_scroll,
                windows_ime,
            } => {
                if let Some(plan) = &mut self.plan {
                    plan.profile.reverse_scroll = reverse_scroll;
                    plan.profile.windows_ime = windows_ime;
                    self.save_input_preferences(ctx);
                }
            }
        }
    }

    fn verify(&mut self, ctx: &egui::Context, action: Verification) {
        if self.verify.is_some() {
            return;
        }
        let message = match action {
            Verification::TypePassword(_) => t("验证身份以在 Mac 中输入密码"),
            Verification::UnlockApp => t("验证身份以解锁互"),
            _ => t("验证身份以更改互的启动保护"),
        };
        let hwnd = self.hwnd;
        self.verify = Some((
            action,
            background(ctx, move || ard_links::verify_user(hwnd, message)),
        ));
    }

    fn set_lock(&mut self, enable: bool) -> Result<(), String> {
        let path = self
            .path
            .as_ref()
            .ok_or(t("找不到 Windows 本地数据目录。"))?
            .with_file_name("hello.lock");
        if enable {
            fs::create_dir_all(path.parent().expect("profile directory"))
                .and_then(|()| fs::write(path, b"1"))
                .map_err(|error| tf("无法启用启动保护。{}", &[&error]))?;
        } else {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(tf("无法关闭启动保护。{}", &[&error])),
            }
        }
        self.lock_enabled = enable;
        Ok(())
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(phase) = self
            .studio_phase
            .as_ref()
            .and_then(|rx| rx.try_iter().last())
        {
            self.studio_progress = t(phase).into();
        }
        let finished = self.studio.as_ref().and_then(poll_background);
        if self
            .studio_login
            .as_ref()
            .is_some_and(|rx| rx.try_recv() == Ok(true))
        {
            self.studio_cancel = None;
            if self.remember_after_login {
                if let Err(err) = self.start_profile_save(ctx) {
                    self.fail(err)
                }
            } else {
                self.note_recent();
            }
            self.remember_after_login = false;
        }
        if let Some(result) = finished {
            self.studio_cancel = None;
            self.studio_login = None;
            self.studio_phase = None;
            self.remember_after_login = false;
            self.studio = None;
            if let Some(viewer) = &mut self.viewer {
                if let Err(error) = result {
                    viewer.show_notice(ctx, tf("无法打开文件工具。{}", &[&error]));
                }
            } else {
                match result {
                    Ok(Some(warning)) => self.inform(warning),
                    Ok(None) => {}
                    Err(error) => self.fail(tf("无法打开屏幕共享窗口。{}", &[&error])),
                }
            }
        }
        self.poll_discovery();
        if let Some(result) = self.wake.as_ref().and_then(poll_background) {
            self.wake = None;
            self.wake_status = Some(match result {
                Ok(()) => Notice {
                    text: t("唤醒请求已发送，可稍后尝试连接。").into(),
                    error: false,
                    invalid_field: None,
                },
                Err(error) => Notice {
                    text: tf("无法发送唤醒请求。{}", &[&error]),
                    error: true,
                    invalid_field: None,
                },
            });
        }
        if let Some((action, result)) = self.verify.as_ref().and_then(|(action, receiver)| {
            poll_background(receiver).map(|result| (action.clone(), result))
        }) {
            self.verify = None;
            match (action, result) {
                (Verification::UnlockApp, Ok(())) => {
                    self.locked = false;
                    self.status = None;
                    self.load_profiles(ctx);
                }
                (Verification::EnableAppLock, Ok(())) => match self.set_lock(true) {
                    Ok(()) => self.inform(t("下次打开互时将要求 Windows Hello 验证。")),
                    Err(error) => self.fail(error),
                },
                (Verification::DisableAppLock, Ok(())) => match self.set_lock(false) {
                    Ok(()) => self.inform(t("已关闭启动保护。")),
                    Err(error) => self.fail(error),
                },
                (Verification::TypePassword(permit), Ok(())) => {
                    if let (Some(viewer), Some(plan)) = (&mut self.viewer, &self.plan)
                        && (!viewer.can_type()
                            || plan.profile.auth != Auth::Mac
                            || !viewer.type_verified_password(&plan.password, &permit))
                    {
                        viewer.show_notice(ctx, t("会话已改变，未输入密码。"));
                    }
                }
                (_, Err(error)) => {
                    if let Some(viewer) = &mut self.viewer {
                        viewer.show_notice(ctx, error);
                    } else {
                        self.fail(error);
                    }
                }
            }
        }
        for handled in 1..=connection::UPDATE_CAPACITY {
            let Some(update) = self.task.as_ref().and_then(connection::Task::next_update) else {
                break;
            };
            if handled == connection::UPDATE_CAPACITY {
                ctx.request_repaint();
            }
            match update {
                Update::Attempting(label) => self.label = label,
                Update::Connected(info, control) => {
                    self.mark_original_window(ctx);
                    #[cfg(feature = "qa")]
                    if let Some(qa) = &mut self.qa {
                        qa.session_connected();
                    }
                    #[cfg(feature = "qa")]
                    if self.qa.is_some() && std::env::var_os("MACDESK_QA_MINI").is_some() {
                        self.set_mini(ctx, true);
                    }
                    let save_error = if self.profile.remember && self.credential_source.is_none() {
                        self.start_profile_save(ctx).err()
                    } else {
                        None
                    };
                    if let Some(plan) = &self.plan {
                        let mut viewer =
                            Viewer::new(info, control, plan.profile.clone(), self.hwnd);
                        #[cfg(feature = "qa")]
                        if self.qa.is_some()
                            && std::env::var_os("MACDESK_QA_NATIVE_ACTUAL").is_some()
                        {
                            viewer.toggle_actual();
                        }
                        if let Some(error) = save_error {
                            viewer.show_notice(ctx, error);
                        }
                        if self.mode.fullscreen {
                            viewer.fullscreen_changed(ctx, true);
                        }
                        if let Some(ext) = &plan.advanced {
                            viewer.enable_exchange(self.hwnd);
                            viewer.profile.read_only |= ext.resume_as_viewer;
                        }
                        if let Some(view) = self.resume_view.take() {
                            viewer.restore_view(view);
                        }
                        viewer.clock = self.pending_clock;
                        self.viewer = Some(viewer);
                        self.note_recent();
                    }
                    self.password_visible = false;
                }
                Update::Event(event) => {
                    if let Some(viewer) = &mut self.viewer {
                        viewer.event(ctx, event);
                    }
                }
                Update::Clipboard(reply) => {
                    if let Some(viewer) = &mut self.viewer {
                        viewer.receive_clipboard(ctx, reply);
                    }
                }
                Update::Ended { reason, end } => self.original_ended(ctx, reason, end),
            }
        }
        if let Some(when) = self.retry_at {
            let now = Instant::now();
            if now >= when {
                self.start_task(ctx);
            } else {
                ctx.request_repaint_after(when - now);
            }
        }
    }

    fn chrome(&mut self, ctx: &egui::Context) {
        let maximized = self.mode.mini
            || self.mode.fullscreen
            || ctx.input(|input| input.viewport().maximized == Some(true));
        egui::TopBottomPanel::top("window-title")
            .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill))
            .exact_height(38.0)
            .show_separator_line(false)
            .show(ctx, |ui| {
                let height = 38.0;
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 184.0).max(100.0);
                    let (drag, response) =
                        ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
                    let badge = egui::Rect::from_center_size(
                        drag.left_center() + vec2(23.0, 0.0),
                        vec2(23.0, 23.0),
                    );
                    ui.painter().image(
                        self.brand_icon.id(),
                        badge,
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    ui.painter().text(
                        drag.left_center() + vec2(43.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        "互",
                        egui::FontId::proportional(13.0),
                        ui.visuals().text_color(),
                    );
                    if response.double_clicked() {
                        self.toggle_maximize(ctx, maximized);
                    } else if response.drag_started_by(egui::PointerButton::Primary)
                        && !self.mode.fullscreen
                    {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    let icon = TitleIcon::Fullscreen(self.mode.fullscreen);
                    let label = if self.mode.fullscreen {
                        t("退出全屏")
                    } else {
                        t("全屏")
                    };
                    if theme::chromebutton(ui, icon, label, vec2(46.0, height)).clicked() {
                        self.set_fullscreen(ctx, !self.mode.fullscreen);
                    }
                    for (icon, label, command) in [
                        (
                            TitleIcon::Min,
                            t("最小化"),
                            ViewportCommand::Minimized(true),
                        ),
                        (
                            if maximized {
                                TitleIcon::Restore
                            } else {
                                TitleIcon::Max
                            },
                            if maximized {
                                t("还原窗口")
                            } else {
                                t("最大化")
                            },
                            ViewportCommand::Maximized(!maximized),
                        ),
                        (TitleIcon::Close, t("关闭"), ViewportCommand::Close),
                    ] {
                        if theme::chromebutton(ui, icon, label, vec2(46.0, height)).clicked() {
                            match command {
                                ViewportCommand::Maximized(_) => {
                                    self.toggle_maximize(ctx, maximized)
                                }
                                ViewportCommand::Close if self.settings.defer_close() => {
                                    ctx.request_repaint()
                                }
                                ViewportCommand::Close => {
                                    if let Err(error) = self.flush_preferences() {
                                        self.fail(error);
                                    } else {
                                        ctx.send_viewport_cmd(command);
                                    }
                                }
                                command => ctx.send_viewport_cmd(command),
                            }
                        }
                    }
                });
            });
    }

    fn toggle_maximize(&mut self, ctx: &egui::Context, maximized: bool) {
        if self.mode.fullscreen {
            self.set_fullscreen(ctx, false);
        } else if self.mode.mini {
            self.set_mini(ctx, false);
        } else {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            self.placement.changed(ctx);
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        if let Some(viewer) = &mut self.viewer {
            viewer.input.reconcile_buttons(ctx, input);
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(feature = "qa")]
        if let Some(qa) = &mut self.qa {
            qa::apply_scale(ctx);
            if let Some(language) = qa.language_to_select() {
                self.choose_language(ctx, language);
            }
        }
        self.placement.observe(
            ctx,
            self.hwnd,
            self.mode.fullscreen || self.mode.mini,
            if self.mode.mini { MINI_MIN } else { HOME_MIN },
        );
        if ctx.input(|input| input.viewport().close_requested()) {
            self.close_after_save |= self.profile_save.is_some();
            let result = self.flush_preferences();
            let failed = result.is_err();
            if let Err(error) = result {
                self.fail(error);
            }
            if self.settings.defer_close() || self.close_after_save || failed {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
        }
        self.close_after_save |= self.settings.poll(ctx);
        #[cfg(feature = "qa")]
        if let Some(qa) = &mut self.qa {
            qa.update_phase(self.settings.phase());
        }
        self.poll_profile_save(ctx);
        if self.close_after_save && self.profile_save.is_none() && !self.settings.defer_close() {
            self.close_after_save = false;
            match self.flush_preferences() {
                Ok(()) => {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
                Err(error) => self.fail(error),
            }
        }
        self.poll(ctx);
        if !self.locked {
            self.apply_startup(ctx);
        }
        // Ctrl +/- and Ctrl+0 in the viewer belong to Mac, not egui's local UI zoom.
        ctx.options_mut(|options| options.zoom_with_keyboard = self.launcher_restore.is_none());
        if self.viewer.is_none() && window::fullscreen_pressed(ctx) {
            self.set_fullscreen(ctx, !self.mode.fullscreen);
        }
        if !self.mode.fullscreen || self.viewer.is_none() {
            self.chrome(ctx);
        }
        if self.locked {
            self.locked_ui(ctx);
        } else if let Some(viewer) = &mut self.viewer {
            let modal = self.confirm_type.is_some() || self.verify.is_some();
            viewer.tick_exchange(ctx, modal);
            if let Some(action) = viewer.ui(ctx, self.mode, modal || viewer.exchanging()) {
                self.viewer_action(ctx, action);
            }
            self.unlock_dialog(ctx);
        } else if self.launcher_restore.is_some() {
            self.reconnecting(ctx);
        } else if let Some(licenses) = &mut self.licenses {
            let state = licenses.show(ctx);
            if state.back_clicked {
                self.licenses = None;
                ctx.request_repaint();
            }
            #[cfg(feature = "qa")]
            if let Some(qa) = &mut self.qa {
                qa.licenses_view(&state);
            }
        } else {
            self.home(ctx);
        }
        #[cfg(feature = "qa")]
        if let Some(qa) = &mut self.qa {
            qa.update(ctx, self.viewer.as_ref());
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.placement
            .leave_original(self.hwnd, self.mode.mini || self.mode.fullscreen);
        if let Some(viewer) = &mut self.viewer {
            let _ = viewer.stop();
        }
        if let Some(save) = self.profile_save.take() {
            // Also keep the credential and configuration writes together if the windowing host exits early.
            let _ = save.result.recv();
        }
        if self.preference_error.is_none() {
            let _ = self.flush_preferences();
        }
    }
}

fn background<T: Send + 'static>(
    ctx: &egui::Context,
    run: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Receiver<Result<T, String>> {
    let (sender, receiver) = mpsc::channel();
    let worker_sender = sender.clone();
    let ctx = ctx.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("perchdesk-operation".into())
        .spawn(move || {
            let _ = worker_sender.send(run());
            ctx.request_repaint();
        })
    {
        let _ = sender.send(Err(error.to_string()));
    }
    receiver
}

fn poll_background<T>(receiver: &Receiver<Result<T, String>>) -> Option<Result<T, String>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Disconnected) => Some(Err(t("后台操作已中止。").into())),
        Err(mpsc::TryRecvError::Empty) => None,
    }
}

fn main() -> eframe::Result {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if first.as_deref() == Some("--hu-probe-hevc") {
        studio::probe_hevc(args.next().as_deref() == Some("--software"));
    }
    if first.as_deref() == Some("--native-studio") {
        return studio::run(args);
    }
    if first.as_deref() == Some("--studio") {
        #[cfg(feature = "legacy")]
        macdesk_studio::run_cli(args);
        #[cfg(not(feature = "legacy"))]
        return studio::run(args);
        #[cfg(feature = "legacy")]
        return Ok(());
    }
    let initial_size = vec2(1000.0, 650.0);
    let min_size = HOME_MIN;
    #[cfg(feature = "qa")]
    let (initial_size, min_size) =
        qa::window_size().map_or((initial_size, min_size), |size| (size, min_size.min(size)));
    let icon = std::sync::Arc::new(theme::icon());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("PerchDesk")
            .with_inner_size(initial_size)
            .with_min_inner_size(min_size)
            .with_decorations(false)
            .with_drag_and_drop(!cfg!(feature = "legacy"))
            .with_icon(icon.clone()),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "互",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, &icon)))),
    )
}

#[cfg(test)]
mod launcher_tests {
    #[test]
    fn original_screen_redials_only_for_recoverable_outages() {
        for (outage, expected) in [(1, 1), (3, 3), (10, 15)] {
            let mut now = 0;
            for retry in 0..super::MAX_RETRIES {
                now += super::retry_delay(true, true, retry == 0, retry)
                    .unwrap()
                    .as_secs();
                if now >= outage {
                    break;
                }
            }
            assert_eq!(now, expected);
        }
        assert!(super::retry_delay(true, true, false, 0).is_none());
        assert!(super::retry_delay(true, true, true, super::MAX_RETRIES).is_none());
        for n in 0..super::MAX_RETRIES {
            assert!(super::retry_delay(true, false, true, n).is_none());
            assert!(super::retry_delay(false, true, true, n).is_none());
        }
    }

    use super::{
        App, Discovered, FixedWindowSize, Profile, ScreenMode, Startup, VirtualResolution, egui,
        fs, profiles,
    };
    use eframe::App as _;
    use eframe::egui::{ViewportCommand, vec2};
    use egui::accesskit::{Role, Toggled, TreeUpdate};

    fn profile(id: &str, name: &str, host: &str) -> Profile {
        Profile {
            id: id.into(),
            name: name.into(),
            host: host.into(),
            username: "fixture-user".into(),
            ..Profile::default()
        }
    }

    fn launcher(profiles: &[Profile], startup: Startup, locked: bool) -> (App, egui::Context) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        profiles::store(&path, profiles).unwrap();
        if locked {
            fs::write(directory.path().join("hello.lock"), []).unwrap();
        }
        launcher_at(path, startup)
    }

    pub(super) fn launcher_at(path: std::path::PathBuf, startup: Startup) -> (App, egui::Context) {
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let icon = egui::IconData {
            rgba: vec![0, 0, 0, 255],
            width: 1,
            height: 1,
        };
        (App::with_startup(&cc, &icon, Some(path), startup), ctx)
    }

    fn first_screen(app: &mut App, ctx: &egui::Context) -> TreeUpdate {
        ctx.enable_accesskit();
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, super::HOME_MIN)),
                ..Default::default()
            },
            |ctx| app.update(ctx, &mut eframe::Frame::_new_kittest()),
        )
        .platform_output
        .accesskit_update
        .unwrap()
    }

    fn command_setting(launch: &super::StudioLaunch, setting: &str) -> Option<String> {
        let mut args = launch.command.get_args();
        args.find(|arg| *arg == setting)?;
        args.next().map(|arg| arg.to_string_lossy().into_owned())
    }

    fn login_frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, super::HOME_MIN)),
                events,
                ..Default::default()
            },
            |ctx| app.home(ctx),
        );
    }

    #[test]
    fn explicit_selection_focuses_the_missing_login_without_connecting() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let mut choose = |p: Profile, user: &str, password: &str| {
            app.choose_profile(p);
            login_frame(&mut app, &ctx, vec![]);
            login_frame(&mut app, &ctx, vec![egui::Event::Text("typed".into())]);
            assert!(app.task.is_none() && app.studio.is_none());
            assert!(!app.password_visible);
            assert_eq!(app.profile.username, user);
            assert_eq!(app.password.as_str(), password);
        };
        let mut p = profile("test", "Desk", "desk.local");
        choose(p.clone(), "fixture-user", "typed");
        p.username.clear();
        choose(p.clone(), "typed", "");
        p.auth = super::Auth::Vnc;
        p.screen = ScreenMode::Original;
        choose(p, "", "typed");
    }

    #[test]
    fn address_edits_keep_the_port_visible_and_clear_a_previous_login() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        app.choose_profile(Profile::default());
        app.profile.port = "5902".into();
        login_frame(&mut app, &ctx, vec![]);
        let link = "vnc://Mini.local:5905/";
        login_frame(&mut app, &ctx, vec![egui::Event::Paste(link.into())]);
        assert_eq!(
            (&*app.profile.host, &*app.profile.port),
            ("Mini.local", "5905")
        );
        assert!(app.task.is_none() && app.studio.is_none());
        app.password.push_str("synthetic");
        app.credential_source = Some(app.profile.clone());
        login_frame(&mut app, &ctx, vec![egui::Event::Text(":5".into())]);
        assert_eq!(
            (&*app.profile.host, &*app.profile.port),
            ("Mini.local:5", "5905")
        );
        assert!(app.password.is_empty() && app.credential_source.is_none());
        login_frame(&mut app, &ctx, vec![egui::Event::Text("909".into())]);
        login_frame(
            &mut app,
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        login_frame(&mut app, &ctx, vec![]);
        assert_eq!(
            (&*app.profile.host, &*app.profile.port),
            ("Mini.local", "5909")
        );
    }

    #[test]
    fn keyboard_login_repairs_the_port_then_visits_account_and_password() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        app.choose_profile(Profile::default());
        app.profile.port.clear();
        login_frame(&mut app, &ctx, vec![]);
        let enter = |app: &mut App, text: &str| {
            login_frame(app, &ctx, vec![egui::Event::Text(text.into())]);
            let key = |pressed, repeat| egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed,
                repeat,
                modifiers: egui::Modifiers::NONE,
            };
            login_frame(app, &ctx, vec![key(true, false)]);
            login_frame(app, &ctx, vec![]);
            // Holding Enter must not step through the next input.
            login_frame(app, &ctx, vec![key(true, true)]);
            login_frame(app, &ctx, vec![key(false, false)]);
            login_frame(
                app,
                &ctx,
                vec![egui::Event::Ime(egui::ImeEvent::Disabled), key(true, false)],
            );
            login_frame(app, &ctx, vec![key(false, false)]);
            assert!(app.task.is_none() && app.studio.is_none());
        };
        enter(&mut app, "example.invalid");
        assert!(app.status.as_ref().is_some_and(|n| n.error));
        enter(&mut app, "5902");
        assert_eq!(app.profile.port, "5902");
        assert!(app.status.is_none());
        enter(&mut app, "fixture");
        assert_eq!(app.profile.username, "fixture");
        login_frame(&mut app, &ctx, vec![egui::Event::Text("private".into())]);
        assert_eq!(app.password.as_str(), "private");
        assert!(!app.password_visible && app.studio.is_none() && app.task.is_none());

        app.credential_source = Some(app.profile.clone());
        app.form_focus = Some(super::home::LoginField::Account);
        login_frame(&mut app, &ctx, vec![]);
        enter(&mut app, "-new");
        assert!(app.password.is_empty() && app.credential_source.is_none());
        assert!(ctx.memory(|m| m.has_focus(super::home::password_id())));
    }

    #[test]
    fn password_editor_is_private_to_the_current_focused_login() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        first_screen(&mut app, &ctx);
        let id = super::home::password_id();
        let edit = |app: &mut App| {
            ctx.memory_mut(|m| m.request_focus(id));
            app.password_visible = true;
            app.password.push_str("fixture");
            first_screen(app, &ctx);
            assert!(egui::TextEdit::load_state(&ctx, id).is_some());
        };
        edit(&mut app);
        app.select_profile(Profile::default());
        first_screen(&mut app, &ctx);
        assert!(app.password.is_empty() && !app.password_visible);
        assert!(egui::TextEdit::load_state(&ctx, id).is_none());
        edit(&mut app);
        let _ = ctx.run(
            egui::RawInput {
                focused: false,
                ..Default::default()
            },
            |ctx| app.home(ctx),
        );
        assert_eq!(&*app.password, "fixture");
        assert!(!app.password_visible);
        assert!(egui::TextEdit::load_state(&ctx, id).is_none());
    }

    fn click_launcher(app: &mut App, ctx: &egui::Context, button: egui::accesskit::Rect) {
        let pos = egui::pos2(
            ((button.x0 + button.x1) / 2.0) as f32,
            ((button.y0 + button.y1) / 2.0) as f32,
        );
        for pressed in [true, false] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, super::HOME_MIN)),
                    events: click_at(pos, pressed),
                    ..Default::default()
                },
                |ctx| app.update(ctx, &mut eframe::Frame::_new_kittest()),
            );
        }
    }

    fn click_label(app: &mut App, ctx: &egui::Context, label: &str) {
        first_screen(app, ctx);
        let screen = first_screen(app, ctx);
        let rect = screen
            .nodes
            .iter()
            .find(|(_, n)| {
                n.role() == Role::Button && n.label().is_some_and(|s| s.starts_with(label))
            })
            .and_then(|(_, n)| n.bounds())
            .unwrap_or_else(|| panic!("missing action {label}"));
        click_launcher(app, ctx, rect);
    }

    #[test]
    fn reselecting_the_current_manual_or_lan_draft_keeps_the_login() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        app.profile.host = "Mini.local".into();
        app.profile.username = "typed".into();
        app.password.push_str("fixture");
        app.password_visible = true;
        click_label(&mut app, &ctx, super::t("手动连接"));
        assert_eq!(app.profile.host, "Mini.local");
        assert!(!app.password_visible);
        assert_eq!(app.profile.username, "typed");
        assert!(!app.password.is_empty());

        app.discovered.push(Discovered {
            name: "Nearby Mac".into(),
            hostname: "Mini.local.".into(),
            host: "192.0.2.14".into(),
            port: 5900,
        });
        click_label(&mut app, &ctx, "Nearby Mac");
        assert_eq!(app.profile.username, "typed");
        assert!(!app.password.is_empty());
        assert!(app.studio.is_none() && app.task.is_none());
        app.discovered[0].port = 5901;
        click_label(&mut app, &ctx, "Nearby Mac");
        assert_eq!(app.profile.port, "5901");
        assert!(app.profile.username.is_empty() && app.password.is_empty());
        app.password.push_str("fixture");
        click_label(&mut app, &ctx, super::t("新建"));
        assert!(app.profile.host.is_empty() && app.password.is_empty());
    }

    #[test]
    fn manual_entry_after_an_empty_scan_separates_the_saved_mac_from_a_draft() {
        let saved = profile("home", "Home", "old.local");
        let (mut app, ctx) = launcher(std::slice::from_ref(&saved), Startup::default(), false);
        assert_eq!(app.profile.id, saved.id);
        app.discovery_started = true;
        app.password.push_str("fixture");
        app.credential_source = Some(app.profile.clone());
        click_label(&mut app, &ctx, super::t("手动添加"));
        assert!(app.profile.id.is_empty() && app.profile.username.is_empty());
        assert!(app.password.is_empty() && app.credential_source.is_none());
        login_frame(&mut app, &ctx, vec![egui::Event::Text("new.local".into())]);
        assert_eq!(app.profile.host, "new.local");
        app.profile.port = "5903".into();
        app.discovery_started = false;
        app.connection_guide = true;
        click_label(&mut app, &ctx, super::t("手动输入"));
        assert!(!app.connection_guide && app.task.is_none() && app.studio.is_none());
        assert_eq!(
            (&*app.profile.host, &*app.profile.port),
            ("new.local", "5903")
        );
        assert_eq!(app.profiles[0].host, "old.local");
    }

    #[test]
    fn a_lan_service_with_two_logins_waits_for_an_explicit_choice() {
        let one = profile("first", "Home", "mini.local");
        let mut two = profile("second", "Office", "192.0.2.14");
        two.username = "work".into();
        let (mut app, ctx) = launcher(&[one, two], Startup::default(), false);
        app.discovered.push(Discovered {
            name: "Nearby Mac".into(),
            hostname: "Mini.local.".into(),
            host: "192.0.2.14".into(),
            port: 5900,
        });
        click_label(&mut app, &ctx, "Nearby Mac");
        assert!(app.discovery_choice.is_some() && app.profile.id.is_empty());
        app.discovered.clear();
        click_label(&mut app, &ctx, "Office\nwork");
        assert!(app.discovery_choice.is_none());
        assert_eq!(
            (&*app.profile.id, &*app.profile.username),
            ("second", "work")
        );
        assert!(app.studio.is_none() && app.task.is_none());
    }

    #[test]
    fn minimum_launcher_keeps_both_routes_and_cancel_inside_the_window() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let message = "Primary address: Connection refused. Check the port and Screen Sharing on your Mac. (10061)\nFallback address: Mac not found. Check the hostname or use the IP address. (11001)";
        app.fail(message);
        let (sender, receiver) = std::sync::mpsc::channel();
        app.studio = Some(receiver);
        app.studio_progress = "long-host.".repeat(24);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        app.studio_cancel = Some(cancel.clone());
        first_screen(&mut app, &ctx);
        let tree = first_screen(&mut app, &ctx);
        let bounds = |label: &str| {
            let rect = tree
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.value() == Some(label) || node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("missing {label}"));
            assert!(
                rect.x1 <= f64::from(super::HOME_MIN.x) && rect.y1 <= f64::from(super::HOME_MIN.y),
                "{rect:?}"
            );
            rect
        };
        let note = bounds(message);
        let button = bounds(super::t("取消"));
        assert!(note.y1 <= button.y0 && button.x0 > note.x0);
        click_launcher(&mut app, &ctx, button);
        assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
        drop(sender);
    }

    #[test]
    fn home_appearance_works_without_profiles_and_survives_restart() {
        use ard_links::appearance::{self, Appearance};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let (mut app, ctx) = launcher_at(path.clone(), Startup::default());
        assert_eq!(super::theme::appearance(&ctx), Appearance::System);
        assert!(
            first_screen(&mut app, &ctx)
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Button
                    && node.label() == Some("外观")
                    && !node.is_disabled())
        );
        for value in [Appearance::Dark, Appearance::Light, Appearance::System] {
            app.choose_appearance(&ctx, value);
            assert_eq!(super::theme::appearance(&ctx), value);
            let (_, reopened) = launcher_at(path.clone(), Startup::default());
            assert_eq!(super::theme::appearance(&reopened), value);
            assert_eq!(
                appearance::load(&path.with_file_name(appearance::FILE)).unwrap(),
                value
            );
            assert!(!path.exists());
        }
        app.path = None;
        app.choose_appearance(&ctx, Appearance::Dark);
        assert!(app.status.is_some());
        assert_eq!(super::theme::appearance(&ctx), Appearance::System);
    }

    #[test]
    fn migration_respects_unlock_explicit_choices_and_conflicting_profiles() {
        use ard_links::appearance::{self, Appearance};
        for (other, expected) in [
            ("system", Appearance::Dark),
            ("dark", Appearance::Dark),
            ("light", Appearance::System),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("profiles.json");
            let preference = directory.path().join(appearance::FILE);
            let lock = directory.path().join("hello.lock");
            let old = format!(
                r#"[{{"id":"a","viewer_theme":"dark"}},{{"id":"b","viewer_theme":"{other}"}}]"#
            );
            fs::write(&path, &old).unwrap();
            fs::write(&lock, []).unwrap();
            let (mut app, ctx) = launcher_at(path.clone(), Startup::default());
            assert!(app.locked && !preference.exists());
            fs::remove_file(lock).unwrap();
            app.locked = false;
            app.load_profiles(&ctx);
            assert_eq!(super::theme::appearance(&ctx), expected);
            assert_eq!(appearance::load(&preference).unwrap(), expected);
            app.choose_appearance(&ctx, Appearance::Light);
            app.select_profile(app.profiles[0].clone());
            app.select_profile(app.profiles[1].clone());
            assert_eq!(super::theme::appearance(&ctx), Appearance::Light);
            let (_, reopened) = launcher_at(path.clone(), Startup::default());
            assert_eq!(super::theme::appearance(&reopened), Appearance::Light);
            app.choose_appearance(&ctx, Appearance::System);
            let (_, reopened) = launcher_at(path.clone(), Startup::default());
            assert_eq!(super::theme::appearance(&reopened), Appearance::System);
            assert_eq!(fs::read_to_string(path).unwrap(), old);
        }
    }

    #[test]
    fn original_viewer_preferences_survive_reconnect_and_a_pending_login_save() {
        use ard_links::appearance::{self, Appearance};

        let a = Profile {
            screen: ScreenMode::Original,
            ..profile("a", "First", "a.example")
        };
        let b = profile("b", "Second", "b.example");
        let rows = vec![a.clone(), b.clone()];
        let (mut app, ctx) = launcher(&rows, Startup::default(), false);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        profiles::store(&path, &rows).unwrap();
        app.path = Some(path.clone());
        app.select_profile(a.clone());
        app.plan = Some(super::Plan::new(&a, "fixture").unwrap());
        let (tx, result) = super::mpsc::channel();
        app.profile_save = Some(super::PendingProfileSave {
            draft: a.clone(),
            fixed_window_input: app.fixed_window_input.clone(),
            password: app.password.clone(),
            result,
        });
        app.viewer_action(&ctx, super::Action::Appearance(Appearance::Dark));
        app.viewer_action(
            &ctx,
            super::Action::InputPreferences {
                reverse_scroll: true,
                windows_ime: true,
            },
        );
        let reconnect = &app.plan.as_ref().unwrap().profile;
        assert_eq!(super::theme::appearance(&ctx), Appearance::Dark);
        assert!(reconnect.reverse_scroll && reconnect.windows_ime);
        assert!(app.profile == a);
        tx.send(Ok(super::SavedProfile {
            profile: a.clone(),
            profiles: rows,
            warning: None,
        }))
        .ok()
        .unwrap();
        app.poll_profile_save(&ctx);
        let saved = profiles::load(&path).unwrap();
        assert_eq!(saved[0].legacy_theme, None);
        let preference = path.with_file_name(appearance::FILE);
        assert_eq!(appearance::load(&preference).unwrap(), Appearance::Dark);
        assert!(saved[0].reverse_scroll && saved[0].windows_ime);
        assert!(saved[0].matches_credential(&a) && saved[1] == b);
        app.viewer_action(&ctx, super::Action::Appearance(Appearance::Light));
        app.viewer_action(
            &ctx,
            super::Action::InputPreferences {
                reverse_scroll: false,
                windows_ime: false,
            },
        );
        let saved = profiles::load(&path).unwrap();
        assert_eq!(saved[0].legacy_theme, None);
        assert_eq!(appearance::load(&preference).unwrap(), Appearance::Light);
        assert!(!saved[0].reverse_scroll && !saved[0].windows_ime);
    }

    #[test]
    fn advanced_preferences_follow_the_device_when_switching_or_closing() {
        let a = profile("a", "First", "a.example");
        let b = profile("b", "Second", "b.example");
        let (mut app, ctx) = launcher(&[a.clone(), b.clone()], Startup::default(), false);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        profiles::store(&path, &[a.clone(), b.clone()]).unwrap();
        app.path = Some(path.clone());
        app.select_profile(a.clone());
        app.profile.advanced_open = true;
        app.profile.name = "First renamed".into();
        app.profile.keep_awake = true;
        app.profile.fallback = "fallback.example:5901".into();
        app.record_preferences(a.clone());
        app.select_profile(b.clone());
        assert!(app.profile == b);
        assert!(profiles::load(&path).unwrap()[1] == b);

        app.profile.clipboard = false;
        app.profile.wake_mac = "00:11:22:33:44:55".into();
        app.record_preferences(b);
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        let output = ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
        assert!(
            !output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
        drop(app);
        let rows = profiles::load(&path).unwrap();
        assert_eq!(rows[0].name, "First renamed");
        assert_eq!(rows[0].fallback, "fallback.example:5901");
        assert!(rows[0].keep_awake && rows[0].clipboard && rows[0].wake_mac.is_empty());
        assert!(!rows[1].keep_awake && !rows[1].clipboard);
        assert_eq!(rows[1].wake_mac, "00:11:22:33:44:55");
        let (mut reopened, _) = launcher(&rows, Startup::default(), false);
        reopened.select_profile(rows[0].clone());
        assert!(reopened.profile.keep_awake && reopened.advanced);
        reopened.select_profile(rows[1].clone());
        assert!(!reopened.profile.clipboard);
    }

    #[test]
    fn invalid_port_and_read_failures_keep_the_previous_profile_and_retryable_draft() {
        let saved = profile("a", "First", "a.invalid");
        let (mut app, _) = launcher(std::slice::from_ref(&saved), Startup::default(), false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        app.path = Some(path.clone());
        profiles::store(&path, std::slice::from_ref(&saved)).unwrap();
        app.profile.port.clear();
        app.record_preferences(saved.clone());
        assert!(app.flush_preferences().is_err());
        assert!(profiles::load(&path).unwrap()[0] == saved);
        app.profile.port = saved.port.clone();
        app.profile.keep_awake = true;
        fs::write(&path, "{").unwrap();
        assert!(app.flush_preferences().is_err() && app.preference_base.is_some());
        profiles::store(&path, std::slice::from_ref(&saved)).unwrap();
        app.flush_preferences().unwrap();
        assert!(profiles::load(&path).unwrap()[0].keep_awake);
        assert!(app.preference_base.is_none() && app.preference_error.is_none());
    }

    #[test]
    fn studio_and_native_share_direct_backup_but_never_bypass_an_ssh_tunnel() {
        let saved = profile("a", "First", "a.invalid");
        let (mut app, _) = launcher(&[saved], Startup::default(), false);
        app.profile.fallback = "backup.invalid:5912".into();
        let launch = app.studio_command(true).unwrap();
        assert_eq!(
            command_setting(&launch, "--fallback-host").as_deref(),
            Some("backup.invalid")
        );
        assert_eq!(
            command_setting(&launch, "--fallback-port").as_deref(),
            Some("5912")
        );
        app.profile.ssh = true;
        app.profile.ssh_user = "test".into();
        assert!(command_setting(&app.studio_command(true).unwrap(), "--fallback-host").is_none());
        assert!(
            super::connection::validate(&app.profile)
                .unwrap()
                .fallback
                .is_none()
        );
    }

    #[test]
    fn delete_modal_blocks_enter_login() {
        let saved = profile("a", "First", "a.invalid");
        let (mut app, ctx) = launcher(&[saved], Startup::default(), false);
        app.launch = None;
        app.profile.screen = ScreenMode::Original;
        app.profile.username.clear();
        app.password.push_str("synthetic");
        app.delete_confirmation = true;
        first_screen(&mut app, &ctx);
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
        assert!(app.status.is_none() && app.task.is_none() && app.studio.is_none());
    }

    #[test]
    fn preference_merge_preserves_disjoint_edits_and_reports_conflicts() {
        let before = profile("a", "First", "a.example");
        let mut latest = before.clone();
        latest.reconnect = false;
        latest.name = "External name".into();
        let mut rows = vec![latest];
        let mut draft = before.clone();
        draft.keep_awake = true;
        let (merged, retired) =
            profiles::apply_preferences(&mut rows, Some(&before), &before, &draft).unwrap();
        assert!(merged.keep_awake && !merged.reconnect && !retired);
        assert_eq!(merged.name, "External name");

        draft.name = "Local name".into();
        assert!(profiles::apply_preferences(&mut rows, Some(&before), &before, &draft).is_none());
        assert!(rows[0] == merged);
    }

    #[test]
    fn preference_route_changes_retire_credentials_but_toggles_preserve_them() {
        let before = Profile {
            remember: true,
            credential_revision: 3,
            ..profile("a", "First", "a.example")
        };
        let mut draft = before.clone();
        draft.ssh_host = "unused.example".into();
        draft.keep_awake = true;
        let mut rows = vec![before.clone()];
        let (saved, retired) =
            profiles::apply_preferences(&mut rows, Some(&before), &before, &draft).unwrap();
        assert!(saved.remember && !retired);
        draft.ssh = true;
        let (saved, retired) =
            profiles::apply_preferences(&mut rows, Some(&before), &before, &draft).unwrap();
        assert!(retired && !saved.remember && saved.ssh);
        assert_eq!(saved.credential_revision, before.credential_revision);
        assert!(profiles::apply_preferences(&mut rows, Some(&before), &before, &draft).is_none());
    }

    #[test]
    fn manual_preferences_wait_for_an_address_and_do_not_change_the_previous_mac() {
        let known = profile("a", "First", "a.example");
        let (mut app, _) = launcher(std::slice::from_ref(&known), Startup::default(), false);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        profiles::store(&path, std::slice::from_ref(&known)).unwrap();
        app.path = Some(path.clone());
        app.select_profile(Profile::default());
        app.profile.keep_awake = true;
        app.record_preferences(Profile::default());
        app.flush_preferences().unwrap();
        assert_eq!(profiles::load(&path).unwrap().len(), 1);

        app.profile.host = "manual.example".into();
        app.profile.remember = true;
        app.select_profile(known.clone());
        assert!(app.profile == known);
        let rows = profiles::load(&path).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0] == known);
        assert_eq!(rows[1].host, "manual.example");
        assert!(rows[1].keep_awake && !rows[1].remember);

        app.profile.host = "other.example".into();
        let before = app.profile.clone();
        app.profile.clipboard = false;
        app.record_preferences(before);
        app.flush_preferences().unwrap();
        let rows = profiles::load(&path).unwrap();
        assert!(rows[0] == known && !rows[2].clipboard);
        assert_eq!(rows[2].title(), "other.example");
    }

    #[test]
    fn delayed_auto_save_preserves_selection_and_password_of_the_new_draft() {
        let a = Profile {
            remember: true,
            ..profile("a", "First fixture", "a.example")
        };
        let b = profile("b", "Second fixture", "b.example");
        let (mut app, ctx) = launcher(&[a.clone(), b.clone()], Startup::default(), false);
        app.profile = a.clone();
        app.password = super::Zeroizing::new("fixture-a-secret".into());
        let (finish_save, result) = super::mpsc::channel();
        app.profile_save = Some(super::PendingProfileSave {
            draft: a.clone(),
            fixed_window_input: app.fixed_window_input.clone(),
            password: app.password.clone(),
            result,
        });
        app.stop(&ctx);

        let sidebar = first_screen(&mut app, &ctx);
        let b_button = sidebar
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some("Second fixture"))
            .expect("saved fixture B is selectable while A saves")
            .0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, super::HOME_MIN)),
            events: vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target: b_button,
                    data: None,
                },
            )],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
        assert!(app.profile == b);
        app.password = super::Zeroizing::new("fixture-b-secret".into());

        let saved = Profile {
            name: "Saved A".into(),
            ..a
        };
        finish_save
            .send(Ok(super::SavedProfile {
                profiles: vec![saved.clone(), b.clone()],
                profile: saved.clone(),
                warning: None,
            }))
            .unwrap();
        first_screen(&mut app, &ctx);
        assert!(app.profiles[0] == saved);
        assert!(app.profile == b);
        assert!(app.credential_source.is_none());
        assert!(&*app.password == "fixture-b-secret");
    }

    #[test]
    fn normal_close_waits_for_the_profile_transaction() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let (finish_save, result) = super::mpsc::channel();
        app.profile_save = Some(super::PendingProfileSave {
            draft: app.profile.clone(),
            fixed_window_input: app.fixed_window_input.clone(),
            password: app.password.clone(),
            result,
        });
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        let paused = ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
        let before = &paused.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(before.contains(&ViewportCommand::CancelClose));
        assert!(!before.contains(&ViewportCommand::Close));

        finish_save.send(Err("fixture error".into())).unwrap();
        let failed = ctx.run(egui::RawInput::default(), |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
        assert!(
            !failed.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::Close)
        );
        assert!(app.profile_save.is_none() && app.status.is_some());
    }

    #[test]
    fn save_rejects_a_concurrently_changed_or_deleted_profile() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let original = Profile {
            remember: true,
            ..profile("a", "First fixture", "a.example")
        };
        let draft = Profile {
            name: "Old draft".into(),
            ..original.clone()
        };
        let newer = Profile {
            host: "changed.example".into(),
            ..original.clone()
        };
        let password = super::Zeroizing::new("fixture-secret".into());
        for existing in [vec![newer], Vec::new()] {
            profiles::store(&path, &existing).unwrap();
            let error =
                super::store_profile(&path, draft.clone(), Some(&original), &password, false).err();
            assert_eq!(
                error.as_deref(),
                Some(super::t("此连接配置已在其他窗口更改。请重新打开互后重试。"))
            );
            assert!(profiles::load(&path).unwrap() == existing);
        }
    }

    #[test]
    fn password_only_write_changes_revision_and_rejects_another_windows_stale_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let old = Profile {
            remember: true,
            ..profile("shared", "Fixture", "same.example")
        };
        profiles::store(&path, std::slice::from_ref(&old)).unwrap();
        let old = profiles::load(&path).unwrap().remove(0);
        let new_password = super::Zeroizing::new("new fixture secret".into());
        let saved = {
            let _lock = profiles::lock_store(&path).unwrap();
            super::store_profile_using(
                &path,
                old.clone(),
                Some(&old),
                &new_password,
                |_| Ok(super::Zeroizing::new("old fixture secret".into())),
                |_, password| {
                    let during = profiles::load(&path).unwrap().remove(0);
                    assert!(!during.remember && during.matches_credential(&old));
                    assert!(password == &**new_password);
                    Ok(())
                },
                |_| panic!("success must not clear credentials"),
            )
            .expect("credential-only write must succeed")
        };
        assert!(saved.profile.credential_revision > old.credential_revision);
        assert!(saved.profile.matches_credential(&old) && saved.profile.remember);

        let old_password = super::Zeroizing::new("old fixture secret".into());
        let stale_draft = Profile {
            clipboard: false,
            ..old.clone()
        };
        let error =
            super::store_profile(&path, stale_draft, Some(&old), &old_password, false).err();
        assert_eq!(
            error.as_deref(),
            Some(super::t("此连接配置已在其他窗口更改。请重新打开互后重试。"))
        );
        assert!(profiles::load(&path).unwrap() == saved.profiles);
    }

    #[test]
    fn rebinding_retires_the_old_route_before_write_and_only_restores_a_matching_secret() {
        use std::cell::{Cell, RefCell};
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let old = Profile {
            remember: true,
            credential_revision: 1,
            ..profile("shared", "Fixture", "old.example")
        };
        let new = Profile {
            host: "new.example".into(),
            ..old.clone()
        };
        let new_password = super::Zeroizing::new("new fixture secret".into());
        for restore_old_secret in [true, false] {
            profiles::store(&path, std::slice::from_ref(&old)).unwrap();
            let _lock = profiles::lock_store(&path).unwrap();
            let json_open = RefCell::new(None);
            let deleted = Cell::new(false);
            let error = super::store_profile_using(
                &path,
                new.clone(),
                Some(&old),
                &new_password,
                |_| Ok(super::Zeroizing::new("old fixture secret".into())),
                |_, password| {
                    let during = profiles::load(&path).unwrap().remove(0);
                    assert!(!during.remember && during.matches_credential(&old));
                    if password == &**new_password {
                        // The credential write succeeds but final atomic JSON replacement fails.
                        *json_open.borrow_mut() = Some(
                            fs::OpenOptions::new()
                                .read(true)
                                .share_mode(FILE_SHARE_READ)
                                .open(&path)
                                .unwrap(),
                        );
                        return Ok(());
                    }
                    json_open.borrow_mut().take();
                    assert!(password == "old fixture secret");
                    if restore_old_secret {
                        Ok(())
                    } else {
                        Err(std::io::ErrorKind::PermissionDenied.into())
                    }
                },
                |_| {
                    deleted.set(true);
                    Ok(())
                },
            )
            .err();
            assert!(error.is_some());
            let durable = profiles::load(&path).unwrap().remove(0);
            assert!(durable.matches_credential(&old));
            assert_eq!(durable.credential_revision, old.credential_revision);
            assert_eq!(durable.remember, restore_old_secret);
            assert_eq!(deleted.get(), !restore_old_secret);
        }
    }

    #[test]
    fn manual_save_reports_a_busy_store_without_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let _other_window = profiles::lock_store(&path).unwrap();
        let password = super::Zeroizing::new("fixture secret".into());
        let result = super::store_profile(&path, Profile::default(), None, &password, false);
        assert_eq!(
            result.err().as_deref(),
            Some(super::t("正在保存连接配置。请稍后再试。"))
        );
    }

    #[test]
    fn selecting_an_outdated_password_binding_clears_the_form_and_refreshes_the_list() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let old = Profile {
            remember: true,
            ..profile("shared", "Old fixture", "old.example")
        };
        let current = Profile {
            host: "new.example".into(),
            ..old.clone()
        };
        let second = profile("other", "Other fixture", "other.example");
        let (mut app, ctx) = launcher(&[old.clone(), second.clone()], Startup::default(), false);
        first_screen(&mut app, &ctx);
        profiles::store(&path, &[current.clone(), second]).unwrap();
        app.path = Some(path);
        app.select_profile(old);
        assert!(app.profile.id.is_empty());
        assert!(app.password.is_empty() && app.credential_source.is_none());
        assert!(app.profiles[0] == current);
        assert!(app.status.as_ref().is_some_and(|status| status.error));
    }

    #[test]
    fn old_shortcut_settings_show_unique_keys_and_round_trip_for_each_mac() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let rows = [true, false].map(|ctrl| {
            let id = if ctrl { "first" } else { "second" };
            let mut row = serde_json::to_value(profile(id, id, &format!("{id}.example"))).unwrap();
            row.as_object_mut().unwrap().remove("modifier_layout");
            row["mac_shortcuts"] = ctrl.into();
            row
        });
        profiles::store(&path, &rows).unwrap();
        let (mut app, ctx) = launcher_at(path.clone(), Startup::default());
        let loaded = profiles::load(&path).unwrap();
        let check = |app: &mut App, ctx: &egui::Context, caption: &str| {
            app.advanced = true;
            let tree = first_screen(app, ctx);
            assert!(
                tree.nodes.iter().any(|(_, node)| {
                    node.role() == Role::ComboBox
                        && node.label() == Some("修饰键映射")
                        && node.value() == Some(caption)
                }),
                "missing mapping {caption}"
            );
        };
        app.select_profile(loaded[0].clone());
        check(&mut app, &ctx, "Ctrl → ⌘     Win → ⌃     Alt → ⌥");
        let before = app.profile.clone();
        app.profile.key_layout = profiles::ModifierLayout::from_code("com").unwrap();
        app.record_preferences(before);
        app.select_profile(loaded[1].clone());
        check(&mut app, &ctx, "Ctrl → ⌃     Win → ⌘     Alt → ⌥");
        drop(app);

        let (mut app, ctx) = launcher_at(path.clone(), Startup::default());
        let reopened = profiles::load(&path).unwrap();
        assert_eq!(reopened[1].modifier_layout().as_str(), "cmo");
        app.select_profile(reopened[0].clone());
        check(&mut app, &ctx, "Ctrl → ⌃     Win → ⌥     Alt → ⌘");
        assert!(!fs::read_to_string(path).unwrap().contains("mac_shortcuts"));
    }

    #[test]
    fn modifier_layout_reaches_studio_for_both_screen_modes() {
        let host = profile("keys", "Keyboard fixture", "keys.example");
        let (mut app, _ctx) = launcher(&[host], Startup::default(), false);
        for layout in profiles::ModifierLayout::MAPPINGS {
            app.profile.key_layout = layout;
            for screen in [ScreenMode::Dynamic, ScreenMode::Original] {
                app.profile.screen = screen;
                let launch = app.studio_command(true).unwrap();
                assert_eq!(
                    command_setting(&launch, "--modifier-layout").as_deref(),
                    Some(layout.as_str())
                );
                assert!(command_setting(&launch, "--ctrl-command").is_none());
            }
        }
    }

    #[test]
    fn clipboard_options_keep_their_state_and_do_not_overlap_when_read_only() {
        let saved = profile("check", "Checkbox fixture", "check.example");
        let (mut app, ctx) = launcher(&[saved], Startup::default(), false);
        app.advanced = true;
        app.profile.clipboard_to_mac = true;
        app.profile.clipboard_to_windows = false;
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for locked in [false, true] {
                app.profile.read_only = locked;
                ctx.enable_accesskit();
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, super::HOME_MIN)),
                    ..Default::default()
                };
                input
                    .viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .native_pixels_per_point = Some(scale);
                let tree = ctx
                    .run(input, |ctx| {
                        app.update(ctx, &mut eframe::Frame::_new_kittest())
                    })
                    .platform_output
                    .accesskit_update
                    .unwrap();
                let picker = tree
                    .nodes
                    .iter()
                    .map(|(_, n)| n)
                    .find(|node| {
                        node.label() == Some("修饰键映射") && node.role() == Role::ComboBox
                    })
                    .expect("missing modifier layout selector");
                assert_eq!(picker.is_disabled(), locked);
                let mut bounds = vec![picker.bounds().unwrap()];
                for label in ["仅查看", "同步剪贴板", "Windows → Mac", "Mac → Windows"]
                {
                    let node = tree
                        .nodes
                        .iter()
                        .map(|(_, n)| n)
                        .find(|n| n.role() == Role::CheckBox && n.label() == Some(label))
                        .unwrap_or_else(|| panic!("missing {label}"));
                    assert_eq!(node.is_disabled(), locked && label != "仅查看", "{label}");
                    if label.contains('→') {
                        assert_eq!(
                            node.toggled(),
                            Some(if label.starts_with("Mac") {
                                Toggled::False
                            } else {
                                Toggled::True
                            })
                        );
                    }
                    let rect = node.bounds().unwrap();
                    for prev in &bounds {
                        assert!(
                            rect.intersect(*prev).area() <= 0.0,
                            "{label} overlaps at {scale}"
                        );
                    }
                    bounds.push(rect);
                }
            }
        }
    }

    #[test]
    fn keep_awake_is_an_opt_in_for_direct_virtual_sessions() {
        let mut saved = profile("awake", "Awake fixture", "awake.example");
        saved.username = "  mac-user  ".into();
        let (mut app, ctx) = launcher(&[saved], Startup::default(), false);
        let has_option = |tree: TreeUpdate| {
            tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::CheckBox && node.label() == Some("会话期间保持 Mac 唤醒")
            })
        };
        assert!(!has_option(first_screen(&mut app, &ctx)));
        app.advanced = true;
        assert!(has_option(first_screen(&mut app, &ctx)));
        let default = app.studio_command(true).unwrap();
        assert!(command_setting(&default, "--keep-awake").is_none());
        assert!(command_setting(&default, "--awake-user").is_none());

        app.profile.keep_awake = true;
        let launch = app.studio_command(true).unwrap();
        assert_eq!(
            command_setting(&launch, "--keep-awake").as_deref(),
            Some("1")
        );
        assert_eq!(
            command_setting(&launch, "--awake-user").as_deref(),
            Some("mac-user")
        );
        assert!(launch.credentials.is_none());

        app.password.push_str("test-only-secret");
        let launch = app.studio_command(true).unwrap();
        assert!(launch.credentials.is_some());
        assert!(
            !launch
                .command
                .get_args()
                .any(|arg| arg == "test-only-secret")
        );

        let shared = app.studio_command(false).unwrap();
        assert!(command_setting(&shared, "--keep-awake").is_none());
        assert!(command_setting(&shared, "--awake-user").is_none());
        app.profile.screen = ScreenMode::Original;
        assert!(!has_option(first_screen(&mut app, &ctx)));

        app.profile.screen = ScreenMode::Dynamic;
        app.profile.ssh = true;
        app.profile.ssh_user = "tunnel-user".into();
        assert!(!has_option(first_screen(&mut app, &ctx)));
        let tunneled = app.studio_command(true).unwrap();
        assert!(command_setting(&tunneled, "--keep-awake").is_none());
        assert!(command_setting(&tunneled, "--awake-user").is_none());
    }

    #[test]
    fn fixed_window_input_is_visible_and_uses_exact_physical_values() {
        let saved = profile("fixed", "Fixed fixture", "fixed.example");
        let (mut app, ctx) = launcher(&[saved], Startup::default(), false);
        let first = first_screen(&mut app, &ctx);
        assert_eq!(app.profile.virtual_resolution, VirtualResolution::Auto);
        assert!(
            !first
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::TextInput
                    && node.value() == Some("2560 × 1440"))
        );

        app.profile.virtual_resolution = VirtualResolution::FixedWindow;
        let fixed = first_screen(&mut app, &ctx);
        assert!(
            fixed
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::TextInput
                    && node.value() == Some("2560 × 1440"))
        );
        app.fixed_window_input = " 3441*1441 ".into();
        for zoom in [1.0, 1.5, 2.0] {
            ctx.set_zoom_factor(zoom);
            let launch = app.studio_command(true).unwrap();
            assert_eq!(
                command_setting(&launch, "--density").as_deref(),
                Some("fixed-window")
            );
            assert_eq!(
                command_setting(&launch, "--content-width").as_deref(),
                Some("3441")
            );
            assert_eq!(
                command_setting(&launch, "--content-height").as_deref(),
                Some("1441")
            );
        }

        app.fixed_window_input = "639 * 480".into();
        ctx.set_zoom_factor(1.0);
        let invalid = first_screen(&mut app, &ctx);
        assert!(
            invalid
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some("连接") && node.is_disabled())
        );
        assert!(app.studio_command(true).is_err());
        let original = app.studio_command(false).unwrap();
        assert_eq!(
            command_setting(&original, "--density").as_deref(),
            Some("physical")
        );
        assert!(command_setting(&original, "--content-width").is_none());
    }

    #[test]
    fn fixed_window_profiles_restore_dimensions_and_only_write_the_selected_connection() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let mut first = profile("fixed-first", "First fixture", "fixture-one.example");
        first.screen = ScreenMode::Original;
        let second = profile("fixed-second", "Second fixture", "fixture-two.example");
        profiles::store(&path, &[first.clone(), second.clone()]).unwrap();
        let launch = Startup {
            profile: Some(first.id.clone()),
            ..Default::default()
        };
        let (mut app, ctx) = launcher(&[first.clone(), second.clone()], launch, false);
        app.path = Some(path.clone());
        first_screen(&mut app, &ctx);
        assert_eq!(app.profile.id, first.id);
        app.profile.screen = ScreenMode::Dynamic;
        app.profile.virtual_resolution = VirtualResolution::FixedWindow;
        app.fixed_window_input = "3441 x 1441".into();
        app.profile.name = "Unsaved launcher edit".into();
        first.name = "Renamed in another launcher".into();
        first.read_only = true;
        profiles::store(&path, &[first.clone(), second.clone()]).unwrap();

        app.remember_fixed_window().unwrap();
        let saved = profiles::load(&path).unwrap();
        let expected = FixedWindowSize {
            width: 3441,
            height: 1441,
        };
        assert_eq!(saved[0].fixed_window, expected);
        assert_eq!(saved[0].virtual_resolution, VirtualResolution::FixedWindow);
        assert!(saved[0].screen == ScreenMode::Dynamic);
        assert_eq!(saved[0].name, first.name);
        assert!(saved[0].read_only);
        assert_eq!(
            serde_json::to_value(&saved[1]).unwrap(),
            serde_json::to_value(&second).unwrap()
        );

        let shortcut = Startup {
            profile: Some(first.id.clone()),
            ..Default::default()
        };
        let (mut reopened, ctx) = launcher(&saved, shortcut, false);
        first_screen(&mut reopened, &ctx);
        assert_eq!(reopened.profile.id, first.id);
        assert_eq!(reopened.fixed_window_input, expected.to_string());
        let launch = reopened.studio_command(true).unwrap();
        assert_eq!(
            command_setting(&launch, "--content-width").as_deref(),
            Some("3441")
        );
        reopened.path = Some(path.clone());
        reopened.profile.virtual_resolution = VirtualResolution::Auto;
        reopened.remember_fixed_window().unwrap();
        let after = profiles::load(&path).unwrap();
        assert_eq!(after[0].virtual_resolution, VirtualResolution::Auto);
        assert_eq!(after[0].fixed_window, expected);

        reopened.select_profile(Profile {
            host: "temporary.example".into(),
            virtual_resolution: VirtualResolution::FixedWindow,
            ..Default::default()
        });
        reopened.remember_fixed_window().unwrap();
        assert_eq!(profiles::load(&path).unwrap().len(), 2);
    }

    fn render_window(
        app: &mut App,
        ctx: &egui::Context,
        time: f64,
        maximized: bool,
        events: Vec<egui::Event>,
    ) -> Vec<ViewportCommand> {
        let size = if maximized {
            vec2(1280.0, 680.0)
        } else {
            vec2(940.0, 620.0)
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            events,
            ..Default::default()
        };
        input.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(1.5),
                monitor_size: Some(vec2(1300.0, 730.0)),
                inner_rect: Some(screen),
                outer_rect: Some(screen.translate(vec2(80.0, 60.0))),
                fullscreen: Some(app.mode.fullscreen),
                maximized: Some(maximized),
                minimized: Some(false),
                ..Default::default()
            },
        );
        let mut output = ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
        std::mem::take(
            &mut output
                .viewport_output
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .commands,
        )
    }

    fn click_at(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn titlebar_double_click_toggles_maximized_without_dragging_or_using_a_button() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        assert_eq!(
            ctx.options(|options| options.input_options.max_double_click_delay),
            f64::from(unsafe { super::GetDoubleClickTime() }) / 1000.0,
        );
        super::window::set_double_click_time(&ctx, 500);
        let title = egui::pos2(300.0, 19.0);
        let minimize = egui::pos2(825.0, 19.0);
        render_window(
            &mut app,
            &ctx,
            0.0,
            false,
            vec![egui::Event::PointerMoved(title)],
        );
        let mut commands = Vec::new();
        for (time, pressed) in [(0.1, true), (0.15, false), (0.50, true), (0.55, false)] {
            commands.extend(render_window(
                &mut app,
                &ctx,
                time,
                false,
                click_at(title, pressed),
            ));
        }
        assert_eq!(commands, [ViewportCommand::Maximized(true)]);
        commands.clear();
        for (time, pressed) in [(1.1, true), (1.15, false), (1.50, true), (1.55, false)] {
            commands.extend(render_window(
                &mut app,
                &ctx,
                time,
                true,
                click_at(title, pressed),
            ));
        }
        assert_eq!(commands, [ViewportCommand::Maximized(false)]);
        render_window(
            &mut app,
            &ctx,
            2.0,
            false,
            vec![egui::Event::PointerMoved(minimize)],
        );
        commands.clear();
        for (time, pressed) in [(2.1, true), (2.15, false), (2.50, true), (2.55, false)] {
            commands.extend(render_window(
                &mut app,
                &ctx,
                time,
                false,
                click_at(minimize, pressed),
            ));
        }
        assert!(!commands.is_empty());
        assert!(
            commands
                .iter()
                .all(|cmd| matches!(cmd, ViewportCommand::Minimized(true)))
        );
    }

    #[test]
    fn automatic_retry_keeps_the_viewer_window_and_hides_the_connection_form() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let mut host = profile("id", "Private device", "private.local");
        host.reconnect = true;
        app.launch = None;
        app.plan = Some(super::Plan::new(&host, "fixture").unwrap());
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.mark_original_window(ctx);
            app.set_mini(ctx, true);
            app.mode.pin = true;
            app.set_fullscreen(ctx, true);
            app.original_ended(ctx, "offline".into(), super::connection::End::Interrupted);
        });
        assert!(app.retry_at.is_some() && app.mode.fullscreen && app.mode.pin);
        assert!(app.mini_restore.is_some() && app.launcher_restore.is_some());
        app.retry_at = Some(super::Instant::now() + super::Duration::from_secs(5));
        let screen = first_screen(&mut app, &ctx);
        assert!(
            screen
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some(super::t("取消重连")))
        );
        assert!(
            !screen
                .nodes
                .iter()
                .any(|(_, n)| matches!(n.role(), Role::TextInput | Role::PasswordInput))
        );
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.retry_at = None;
            app.mark_original_window(ctx);
            assert!(app.status.is_none());
            app.original_ended(ctx, "bye".into(), super::connection::End::RemoteEnded);
        });
        assert!(!app.mode.fullscreen && !app.mode.mini && !app.mode.pin);
        assert!(app.launcher_restore.is_none() && app.plan.is_none() && app.retry_at.is_none());
    }

    #[test]
    fn early_retry_spends_the_pending_attempt_and_escape_cancels_it() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let mut source = profile("id", "Private device", "fixture.invalid");
        source.read_only = true;
        app.plan = Some(super::Plan::new(&source, "fixture").unwrap());
        app.retries = 3;
        app.retry_at = Some(super::Instant::now() + super::Duration::from_secs(8));
        ctx.enable_accesskit();
        // Exercise the real compact layout without polling a live connection.
        let render = |app: &mut App, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, super::MINI_MIN)),
                    events,
                    ..Default::default()
                },
                |ctx| app.reconnecting(ctx),
            )
            .platform_output
            .accesskit_update
            .unwrap()
        };
        let tree = render(&mut app, vec![]);
        let rect = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(super::t("立即重连")))
            .and_then(|(_, n)| n.bounds())
            .unwrap();
        assert!(rect.x1 <= f64::from(super::MINI_MIN.x) && rect.y1 <= f64::from(super::MINI_MIN.y));
        let pos = egui::pos2(
            ((rect.x0 + rect.x1) / 2.) as f32,
            ((rect.y0 + rect.y1) / 2.) as f32,
        );
        for press in [true, false] {
            render(&mut app, click_at(pos, press));
        }
        assert!(app.retry_at.unwrap() <= super::Instant::now());
        assert!(app.plan.as_ref().unwrap().profile.read_only && app.retries == 3);
        assert!(app.task.is_none());
        app.plan.as_mut().unwrap().profile.virtual_display = true;
        let tree = render(&mut app, vec![]);
        assert!(
            !tree
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some(super::t("立即重连")))
        );
        render(
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(app.plan.is_none() && app.retry_at.is_none());
    }

    #[test]
    fn windowed_fullscreen_is_opt_in_and_changes_only_on_the_next_entry() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let (mut app, ctx) = launcher_at(path.clone(), Startup::default());
        assert!(!app.placement.windowed_fullscreen);
        let commands = |app: &mut App, enabled| {
            let out = ctx.run(egui::RawInput::default(), |ctx| {
                app.set_fullscreen(ctx, enabled)
            });
            out.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .clone()
        };
        assert!(commands(&mut app, true).contains(&ViewportCommand::Fullscreen(true)));
        app.choose_windowed_fullscreen(true);
        assert!(commands(&mut app, false).contains(&ViewportCommand::Fullscreen(false)));
        let (mut app, _) = launcher_at(path.clone(), Startup::default());
        assert!(app.placement.windowed_fullscreen);
        // No HWND in a headless test. Fall back to ordinary maximization.
        assert_eq!(commands(&mut app, true), [ViewportCommand::Maximized(true)]);
        app.choose_windowed_fullscreen(false);
        assert_eq!(
            commands(&mut app, false),
            [ViewportCommand::Maximized(false)]
        );
        assert!(
            !launcher_at(path, Startup::default())
                .0
                .placement
                .windowed_fullscreen
        );
    }

    #[test]
    fn fullscreen_exit_precedes_all_direct_mini_window_commands() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.set_fullscreen(ctx, true)
        });
        let output = ctx.run(egui::RawInput::default(), |ctx| app.set_mini(ctx, true));
        assert_eq!(
            output.viewport_output[&egui::ViewportId::ROOT].commands,
            [
                ViewportCommand::Fullscreen(false),
                ViewportCommand::Maximized(false),
                ViewportCommand::MinInnerSize(super::MINI_MIN),
                ViewportCommand::InnerSize(vec2(550.0, 367.0)),
                ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop),
            ]
        );
        assert!(app.mode.mini && !app.mode.fullscreen);
    }

    #[test]
    fn fullscreen_from_mini_returns_to_mini_then_restores_the_original_window() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        render_window(&mut app, &ctx, 0.0, false, vec![]);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.set_mini(ctx, true);
            assert!(app.mode.mini && app.mini_restore.is_some());
            for use_mini_button in [false, true] {
                app.set_fullscreen(ctx, true);
                assert!(app.mode.fullscreen && !app.mode.mini);
                assert!(app.fullscreen_restore.is_some() && app.mini_restore.is_some());
                if use_mini_button {
                    app.set_mini(ctx, true);
                } else {
                    app.set_fullscreen(ctx, false);
                }
                assert!(app.mode.mini && !app.mode.fullscreen);
                assert!(app.mini_restore.is_some() && app.fullscreen_restore.is_none());
            }
            app.set_mini(ctx, false);
            assert!(!app.mode.mini && app.mini_restore.is_none());
            // Entering mini directly from a normal fullscreen must retain
            // the original window, without a pending fullscreen correction.
            app.set_fullscreen(ctx, true);
            app.set_mini(ctx, true);
            assert!(app.mode.mini && !app.mode.fullscreen);
            assert!(app.mini_restore.is_some() && app.fullscreen_restore.is_none());
            app.set_mini(ctx, false);
            assert!(!app.mode.mini && app.mini_restore.is_none());
        });
    }

    #[test]
    fn fullscreen_launcher_button_and_f11_restore_normal_geometry_at_150_percent() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let fullscreen = egui::pos2(779.0, 19.0);
        render_window(
            &mut app,
            &ctx,
            0.0,
            false,
            vec![egui::Event::PointerMoved(fullscreen)],
        );
        render_window(&mut app, &ctx, 0.1, false, click_at(fullscreen, true));
        assert_eq!(
            render_window(&mut app, &ctx, 0.2, false, click_at(fullscreen, false)),
            [ViewportCommand::Fullscreen(true)]
        );
        let f11 = |repeat| egui::Event::Key {
            key: egui::Key::F11,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        // Repeated input from holding the key must not repeatedly flip window state.
        assert!(
            render_window(&mut app, &ctx, 0.3, false, vec![f11(false), f11(true)])
                .contains(&ViewportCommand::Fullscreen(false))
        );
        assert!(!app.mode.fullscreen);
        // The actual normal size and position are issued explicitly when leaving fullscreen.
        render_window(
            &mut app,
            &ctx,
            1.0,
            false,
            vec![egui::Event::Key {
                key: egui::Key::F11,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(
            render_window(&mut app, &ctx, 1.1, true, vec![f11(false)]),
            [
                ViewportCommand::Maximized(false),
                ViewportCommand::Fullscreen(true)
            ]
        );
        let commands = render_window(&mut app, &ctx, 1.2, true, {
            let mut release = f11(false);
            if let egui::Event::Key { pressed, .. } = &mut release {
                *pressed = false;
            }
            vec![release, f11(false)]
        });
        assert_eq!(
            commands,
            [
                ViewportCommand::Fullscreen(false),
                ViewportCommand::Maximized(false),
                ViewportCommand::InnerSize(vec2(940.0, 620.0)),
                ViewportCommand::OuterPosition(egui::pos2(80.0, 60.0)),
                ViewportCommand::Maximized(true)
            ]
        );
    }

    #[test]
    fn home_shows_version_and_update_action_without_a_settings_page() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let screen = first_screen(&mut app, &ctx);
        let labels: Vec<_> = screen
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label().or_else(|| node.value()))
            .collect();
        let (version, action) = if !crate::settings::PREVIEW {
            ("当前版本", "检查更新")
        } else {
            ("原生预览", "检查正式版")
        };
        assert_eq!(labels.iter().filter(|label| **label == action).count(), 1);
        let mut expected = format!("{version} {}", crate::settings::VERSION);
        if let Some(n) = crate::settings::preview_number() {
            expected.push_str(&format!("  #{n}"));
        }
        assert!(labels.contains(&expected.as_str()));
        assert!(labels.iter().any(|label| label.contains("开源许可")));
        assert!(!labels.contains(&"设置"));

        let (mut app, ctx) = launcher(
            &[],
            Startup {
                update_failed: true,
                ..Default::default()
            },
            false,
        );
        let screen = first_screen(&mut app, &ctx);
        assert!(
            screen
                .nodes
                .iter()
                .any(|(_, node)| node.value() == Some("更新未完成，当前版本可以继续使用。"))
        );
        assert!(
            screen
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some(action))
        );
    }

    #[test]
    fn compatibility_button_is_only_in_advanced_virtual_display_options() {
        for (mode, advanced, expected) in [
            (ScreenMode::Dynamic, false, false),
            (ScreenMode::Dynamic, true, true),
            (ScreenMode::Original, true, false),
        ] {
            let (mut app, ctx) = launcher(&[], Startup::default(), false);
            app.profile.screen = mode;
            app.advanced = advanced;
            let screen = first_screen(&mut app, &ctx);
            assert_eq!(
                screen.nodes.iter().any(|(_, node)| {
                    node.role() == Role::Button && node.label() == Some("兼容连接")
                }),
                expected
            );
        }
    }

    #[test]
    fn successful_studio_launch_leaves_no_persistent_open_notice() {
        let (mut app, ctx) = launcher(&[], Startup::default(), false);
        let (finished, result) = super::mpsc::channel();
        app.studio = Some(result);
        finished.send(Ok(None)).unwrap();
        first_screen(&mut app, &ctx);
        assert!(app.studio.is_none());
        assert!(app.status.is_none());
    }

    #[test]
    fn sole_saved_connection_appears_selected_without_scanning_or_connecting() {
        let saved = profile("home", "Saved fixture", "fixture.example");
        let (mut app, ctx) = launcher(&[saved], Startup::default(), false);
        let screen = first_screen(&mut app, &ctx);
        assert!(screen.nodes.iter().any(|(_, node)| {
            node.role() == Role::Button
                && node.label() == Some("Saved fixture")
                && node.toggled() == Some(Toggled::True)
        }));
        assert!(screen.nodes.iter().any(|(_, node)| {
            node.role() == Role::TextInput && node.value() == Some("fixture.example")
        }));
        assert!(!app.discovery_started && app.scanning.is_none());
        assert!(app.studio.is_none() && app.task.is_none());

        app.discovered.push(Discovered {
            name: "LAN fixture".into(),
            hostname: "fixture.example.".into(),
            host: "192.0.2.14".into(),
            port: 5900,
        });
        let screen = first_screen(&mut app, &ctx);
        assert_eq!(app.profile.id, "home");
        assert!(screen.nodes.iter().any(|(_, node)| {
            node.role() == Role::Button
                && node.label() == Some("LAN fixture")
                && node.toggled() == Some(Toggled::False)
        }));
    }

    #[test]
    fn multiple_accounts_explicit_routes_and_startup_lock_keep_their_existing_precedence() {
        let one = profile("first", "First fixture", "fixture.example");
        let two = profile("second", "Second fixture", "fixture.example");
        let saved = [one.clone(), two];
        let (mut app, ctx) = launcher(&saved, Startup::default(), false);
        first_screen(&mut app, &ctx);
        assert!(app.profile.id.is_empty() && app.profile.host.is_empty());

        let shortcut = Startup {
            profile: Some("second".into()),
            ..Startup::default()
        };
        let (mut app, ctx) = launcher(&saved, shortcut, false);
        first_screen(&mut app, &ctx);
        assert_eq!(app.profile.id, "second");
        assert!(app.task.is_none() && app.studio.is_none());

        let direct = Startup {
            host: Some("other.example".into()),
            port: Some("5905".into()),
            ..Startup::default()
        };
        let (mut app, ctx) = launcher(std::slice::from_ref(&one), direct, false);
        first_screen(&mut app, &ctx);
        assert!(app.profile.id.is_empty());
        assert_eq!(app.profile.host, "other.example");
        assert_eq!(app.profile.port, "5905");

        let shortcut = Startup {
            profile: Some("missing".into()),
            ..Startup::default()
        };
        let (mut app, ctx) = launcher(std::slice::from_ref(&one), shortcut, false);
        first_screen(&mut app, &ctx);
        assert!(app.profile.id.is_empty());
        assert!(app.status.as_ref().is_some_and(|status| status.error));

        let (mut app, ctx) = launcher(&[one], Startup::default(), true);
        first_screen(&mut app, &ctx);
        assert!(app.locked && app.profiles.is_empty() && app.profile.id.is_empty());
    }
}

#[cfg(all(test, windows))]
mod studio_launch_tests {
    use super::{Command, Stdio, StudioLaunch, Zeroizing};
    use std::env;
    use std::fs::{self, OpenOptions};
    use std::io::{Read, Write};
    use std::path::Path;

    const FAKE_CREDENTIALS: &[u8] =
        br#"{"username":"test-only-user","password":"synthetic-only-secret"}"#;
    const LAUNCH_ARGS: &[&str] = &[
        "--studio",
        "--port",
        "5988",
        "--session",
        "highperf",
        "--density",
        "auto",
        "--autostart",
        "1",
        "--codec",
        "hevc",
        "--native-gpu",
        "auto",
        "--view-only",
        "1",
        "--clipboard",
        "0",
        "--credentials-stdin",
        "1",
    ];
    const CHILD: &str = "studio_launch_tests::studio_child";

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Attempt {
        pid: u32,
        args: Vec<String>,
        credentials_received: bool,
        nvdec_disabled: bool,
    }

    fn attempts(path: &Path) -> Vec<Attempt> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    #[ignore = "spawned explicitly by the launcher regression"]
    fn studio_child() {
        let path = env::var_os("HU_QA_STUDIO_ATTEMPTS").expect("an isolated launcher fixture");
        let path = Path::new(&path);
        let index = if path.exists() {
            attempts(path).len()
        } else {
            0
        };
        let args = env::args().skip_while(|arg| arg != "--").skip(1).collect();
        let mut credentials = Vec::new();
        std::io::stdin()
            .take(16 * 1024)
            .read_to_end(&mut credentials)
            .unwrap();
        let attempt = Attempt {
            pid: std::process::id(),
            args,
            credentials_received: credentials == FAKE_CREDENTIALS,
            nvdec_disabled: env::var("HU_REMOTE_DISABLE_NVDEC").as_deref() == Ok("1"),
        };
        let mut report = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(report, "{}", serde_json::to_string(&attempt).unwrap()).unwrap();
        if let Ok(signal) = env::var("HU_QA_STUDIO_SIGNAL") {
            let mut out = std::io::stdout().lock();
            writeln!(out, "\nHU:WINDOW\nHU:LOGIN\nHU:{signal}").unwrap();
            out.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(220));
        }
        let status: u32 = match (env::var("HU_QA_STUDIO_EXIT").unwrap().as_str(), index) {
            ("recover" | "second-failure", 0) | ("second-failure", 1) => 0xc000_0005,
            ("other-error", 0) => 17,
            _ => 0,
        };
        // This test harness exits with the Windows status without causing
        // an exception or opening a screen-sharing client.
        std::process::exit(status as i32);
    }

    fn exercise(mode: &str, count: usize, success: bool) {
        let directory = tempfile::tempdir().unwrap();
        let records = directory.path().join("attempts.jsonl");
        let mut command = Command::new(env::current_exe().unwrap());
        // Leave the Studio arguments after the harness's option separator.
        // The only selected test is the fixture above.
        command
            .args([CHILD, "--exact", "--ignored", "--"])
            .args(LAUNCH_ARGS)
            .env("HU_QA_STUDIO_ATTEMPTS", &records)
            .env("HU_QA_STUDIO_EXIT", mode)
            .env_remove("HU_REMOTE_DISABLE_NVDEC")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let result = StudioLaunch {
            command,
            host: "fixture.local".into(),
            credentials: Some(Zeroizing::new(FAKE_CREDENTIALS.to_vec())),
            local_video: true,
        }
        .open();
        assert_eq!(result.is_ok(), success, "{result:?}");
        let runs = attempts(&records);
        assert_eq!(runs.len(), count);

        let mut args = LAUNCH_ARGS.to_vec();
        args.extend(["--host", "fixture.local"]);
        assert_eq!(runs[0].args, args);
        assert!(!runs[0].nvdec_disabled);
        if count == 2 {
            #[cfg(feature = "legacy")]
            args.extend(["--codec", "h264"]);
            args.extend(["--native-gpu", "0"]);
            assert_eq!(runs[1].args, args);
            assert_ne!(runs[0].pid, runs[1].pid);
            assert!(runs[1].nvdec_disabled);
        }
        assert!(runs.iter().all(|run| run.credentials_received));
    }

    #[test]
    fn credentials_require_a_positive_child_acknowledgement() {
        for (signal, expected) in [
            ("MANUAL", false),
            ("FAILED", false),
            ("AUTHENTICATED", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args([CHILD, "--exact", "--ignored", "--"])
                .args(LAUNCH_ARGS)
                .env("HU_QA_STUDIO_ATTEMPTS", dir.path().join("attempts.jsonl"))
                .env("HU_QA_STUDIO_EXIT", "normal")
                .env("HU_QA_STUDIO_SIGNAL", signal)
                .stdin(Stdio::piped())
                .stderr(Stdio::null());
            let (login, rx) = super::mpsc::channel();
            let (phases, _) = super::mpsc::channel();
            let launch = StudioLaunch {
                command,
                host: "fixture.invalid".into(),
                credentials: Some(Zeroizing::new(FAKE_CREDENTIALS.to_vec())),
                local_video: false,
            };
            launch
                .monitor(Some(super::StudioProgress {
                    cancel: Default::default(),
                    login,
                    phases,
                    ctx: Default::default(),
                }))
                .unwrap();
            assert_eq!(rx.try_recv() == Ok(true), expected);
        }
    }

    #[test]
    fn restarts_one_early_av_without_nvdec_and_with_the_same_credentials() {
        exercise("recover", 2, true);
    }

    #[test]
    fn returns_the_second_failure_without_restarting_again() {
        exercise("second-failure", 2, false);
    }

    #[test]
    fn a_normal_exit_or_unrelated_error_does_not_restart() {
        exercise("normal", 1, true);
        exercise("other-error", 1, false);
    }
}
