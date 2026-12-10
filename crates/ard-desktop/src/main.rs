#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod connection;
mod home;
mod i18n;
mod input;
mod licenses;
mod profiles;
#[cfg(feature = "qa")]
mod qa;
mod settings;
mod theme;
mod update_install;
mod updates;
mod viewer;
mod window;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use ard_links::Discovered;
use ard_links::window_size::MachineKey;
use connection::{Plan, Task, Update};
use eframe::egui::{self, Color32, Sense, Vec2, ViewportCommand, WindowLevel, vec2};
use i18n::{Language, t, tf};
use profiles::{Auth, FixedWindowSize, Profile, ScreenMode, VirtualResolution};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use theme::{APP, LINE, TitleIcon};
use viewer::{Action, Mode, Viewer};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use zeroize::{Zeroize, Zeroizing};

const HOME_MIN: Vec2 = Vec2::new(740.0, 530.0);
const MINI_MIN: Vec2 = Vec2::new(440.0, 270.0);
const MAX_RETRIES: u8 = 4;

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

#[derive(Clone, Copy)]
enum Verification {
    UnlockApp,
    EnableAppLock,
    DisableAppLock,
    TypePassword,
}

struct Notice {
    text: String,
    error: bool,
}

struct StudioLaunch {
    command: Command,
    host: String,
    credentials: Option<Zeroizing<Vec<u8>>>,
    local_video: bool,
}

impl StudioLaunch {
    fn spawn(&mut self) -> Result<std::process::Child, String> {
        let mut child = self.command.spawn().map_err(|error| error.to_string())?;
        if let Some(credentials) = &self.credentials {
            let mut stdin = child.stdin.take().ok_or(t("无法打开专用登录通道。"))?;
            stdin
                .write_all(credentials)
                .map_err(|error| error.to_string())?;
        }
        Ok(child)
    }

    fn open(mut self) -> Result<(), String> {
        self.command.arg("--host").arg(&self.host);
        let mut child = self.spawn()?;
        // A driver may pass the isolated probe and fault on the first real
        // decode surface. Retry a startup access violation once in H.264.
        // A normal close (including a cancelled login) must never reconnect.
        let window = if self.local_video {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(220)
        };
        let started = std::time::Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(110));
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                if status.success() {
                    return Ok(());
                }
                if self.local_video && status.code().map(|n| n as u32) == Some(0xc0000005) {
                    self.local_video = false;
                    self.command.env("HU_REMOTE_DISABLE_NVDEC", "1").args([
                        "--codec",
                        "h264",
                        "--native-gpu",
                        "0",
                    ]);
                    child = self.spawn()?;
                    continue;
                }
                return Err(tf("屏幕共享进程已退出（{}）。", &[&status]));
            }
            if started.elapsed() >= window {
                break;
            }
        }
        Ok(())
    }
}

struct App {
    brand_icon: egui::TextureHandle,
    licenses: Option<licenses::Page>,
    settings: settings::Settings,
    path: Option<PathBuf>,
    profiles: Vec<Profile>,
    discovered: Vec<Discovered>,
    scanning: Option<Receiver<Result<Vec<Discovered>, String>>>,
    discovery_started: bool,
    discovery_message: String,
    profile: Profile,
    fixed_window_input: String,
    password: Zeroizing<String>,
    password_visible: bool,
    credential_source: Option<Profile>,
    preference_base: Option<Profile>,
    advanced: bool,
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
    confirm_type: bool,
    #[cfg(feature = "qa")]
    qa: Option<qa::Run>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, icon: &egui::IconData) -> Self {
        Self::with_startup(cc, icon, profiles::path().ok(), Startup::from_args())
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
            path,
            profiles: Vec::new(),
            discovered: Vec::new(),
            scanning: None,
            discovery_started: false,
            discovery_message: String::new(),
            profile: Profile::default(),
            fixed_window_input: FixedWindowSize::default().to_string(),
            password: Zeroizing::new(String::new()),
            password_visible: false,
            credential_source: None,
            preference_base: None,
            advanced: false,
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
            confirm_type: false,
            #[cfg(feature = "qa")]
            qa: qa::Run::from_args(),
        };
        if !locked {
            app.load_profiles();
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

    fn load_profiles(&mut self) {
        if let Some(path) = &self.path {
            match profiles::load(path) {
                Ok(profiles) => {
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

    fn select_profile(&mut self, profile: Profile) {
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
        self.password.zeroize();
        self.password_visible = false;
        self.credential_source = None;
        self.advanced = self.profile.ssh
            || self.profile.virtual_display
            || self.profile.reduced_color
            || !self.profile.fallback.is_empty()
            || !self.profile.wake_mac.is_empty();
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

    fn select_discovered(&mut self, index: usize) {
        let found = &self.discovered[index];
        let hostname = found.hostname.trim_end_matches('.');
        let preferred_host = if hostname.is_empty() {
            &found.host
        } else {
            hostname
        };
        let existing = self.profiles.iter().find(|profile| {
            (profile.host.eq_ignore_ascii_case(&found.host)
                || profile.host.eq_ignore_ascii_case(preferred_host))
                && profile.port == found.port.to_string()
        });
        let profile = existing.cloned().unwrap_or_else(|| Profile {
            name: found.name.clone(),
            host: preferred_host.to_owned(),
            port: found.port.to_string(),
            ..Profile::default()
        });
        self.select_profile(profile);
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
                self.select_profile(profile);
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
                self.profile.reconnect = false;
                let studio = std::env::var_os("MACDESK_QA_STUDIO").is_some();
                self.profile.screen = if studio {
                    ScreenMode::Dynamic
                } else {
                    ScreenMode::Original
                };
                self.profile.reduced_color = std::env::var_os("MACDESK_QA_REDUCED_COLOR").is_some();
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
        });
    }

    fn inform(&mut self, text: impl Into<String>) {
        self.status = Some(Notice {
            text: text.into(),
            error: false,
        });
    }

    fn save_profile(&mut self) {
        if let Err(error) = self.save_profile_inner() {
            self.fail(error);
        } else {
            self.inform(t("连接配置已保存。"));
        }
    }

    fn record_preferences(&mut self, before: Profile) {
        if self.preference_base.is_none() && profiles::preferences_changed(&before, &self.profile) {
            self.preference_base = Some(before);
        }
    }

    fn preferences_have_saved_host(&self) -> bool {
        self.profiles.iter().any(|saved| {
            saved.id == self.profile.id
                && saved
                    .host
                    .trim()
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(self.profile.host.trim().trim_end_matches('.'))
        })
    }

    fn flush_preferences(&mut self) -> Result<(), String> {
        let Some(before) = self.preference_base.take() else {
            return Ok(());
        };
        if !profiles::preferences_changed(&before, &self.profile) {
            return Ok(());
        }
        let Some(path) = self.path.as_ref() else {
            return Err(t("找不到 Windows 本地数据目录。").into());
        };
        let mut draft = self.profile.clone();
        if !self.preferences_have_saved_host() {
            if connection::endpoint(&draft).is_err() {
                self.preference_base = Some(before);
                return Ok(());
            }
            if !draft.id.is_empty() && draft.name == before.name {
                draft.name.clear();
            }
            draft.id.clear();
            draft.remember = false;
        }
        let _lock = match profiles::try_lock_store(path) {
            Ok(lock) => lock,
            Err(error) => {
                self.preference_base = Some(before);
                return Err(profile_lock_error(error));
            }
        };
        let mut rows =
            profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
        let expected = self.profiles.iter().find(|saved| saved.id == draft.id);
        let (profile, retired) = profiles::apply_preferences(&mut rows, expected, &before, &draft)
            .ok_or(t("此连接配置已在其他窗口更改。请重新选择。"))?;
        profiles::store(path, &rows).map_err(|error| tf("无法保存连接配置。{}", &[&error]))?;
        if retired {
            if self.credential_source.take().is_some() {
                self.password.zeroize();
                self.password_visible = false;
            }
            self.profile.remember &= !self.password.is_empty() && self.credential_source.is_none();
        }
        if self.profile.fixed_window != profile.fixed_window {
            self.fixed_window_input = profile.fixed_window.to_string();
        }
        profiles::refresh_preferences(&mut self.profile, &profile);
        self.profile.id.clone_from(&profile.id);
        self.profile.credential_revision = profile.credential_revision;
        self.profiles = rows;
        if retired && let Err(error) = profiles::delete_password(&profile.id) {
            return Err(tf("配置已保存，但无法删除旧密码。{}", &[&error]));
        }
        Ok(())
    }

    fn save_profile_inner(&mut self) -> Result<(), String> {
        if self.profile_save.is_some() {
            return Err(t("正在保存连接配置…").into());
        }
        let (path, profile, previous) = self.prepare_profile_save()?;
        let saved = store_profile(&path, profile, previous.as_ref(), &self.password, false)?;
        self.apply_profile_save(saved, true).map_or(Ok(()), Err)
    }

    fn prepare_profile_save(&self) -> Result<(PathBuf, Profile, Option<Profile>), String> {
        connection::endpoint(&self.profile)?;
        let mut profile = self.profile.clone();
        if profile.screen == ScreenMode::Dynamic
            && profile.virtual_resolution == VirtualResolution::FixedWindow
        {
            profile.fixed_window = self.fixed_window_size()?;
        }
        if profile.remember && self.password.is_empty() {
            return Err(t("请输入要保存的密码，或取消选中「记住密码」。").into());
        }
        let path = self
            .path
            .clone()
            .ok_or(t("找不到 Windows 本地数据目录。"))?;
        let previous = self
            .profiles
            .iter()
            .find(|saved| saved.id == profile.id)
            .cloned();
        Ok((path, profile, previous))
    }

    fn start_profile_save(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if self.profile_save.is_some() {
            // An automatic reconnect may finish before the same form's save.
            return Ok(());
        }
        let (path, profile, previous) = self.prepare_profile_save()?;
        let password = self.password.clone();
        let result = background(ctx, move || {
            store_profile(&path, profile, previous.as_ref(), &password, true)
        });
        self.profile_save = Some(PendingProfileSave {
            draft: self.profile.clone(),
            fixed_window_input: self.fixed_window_input.clone(),
            password: self.password.clone(),
            result,
        });
        Ok(())
    }

    fn apply_profile_save(&mut self, saved: SavedProfile, current: bool) -> Option<String> {
        self.profiles = saved.profiles;
        if current {
            self.profile = saved.profile;
            self.preference_base = None;
            self.credential_source = self.profile.remember.then(|| self.profile.clone());
        }
        saved.warning
    }

    fn poll_profile_save(&mut self, ctx: &egui::Context) {
        let Some(result) = self
            .profile_save
            .as_ref()
            .and_then(|save| poll_background(&save.result))
        else {
            return;
        };
        let save = self.profile_save.take().expect("polled a pending save");
        let current = save.draft == self.profile
            && save.fixed_window_input == self.fixed_window_input
            && save.password == self.password;
        let warning = match result {
            Ok(saved) => self.apply_profile_save(saved, current),
            Err(error) => Some(error),
        };
        if let Some(message) = warning {
            if let Some(viewer) = &mut self.viewer {
                viewer.show_notice(ctx, message);
            } else {
                self.fail(message);
            }
        }
    }

    fn fixed_window_size(&self) -> Result<FixedWindowSize, String> {
        FixedWindowSize::parse(&self.fixed_window_input).ok_or_else(|| {
            t("请输入宽 × 高，例如 2560 × 1440。宽度 640–16384，高度 480–16384 像素。").to_owned()
        })
    }

    fn remember_fixed_window(&mut self) -> Result<(), String> {
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        let Some(saved) = self
            .profiles
            .iter()
            .find(|profile| profile.id == self.profile.id && !profile.id.is_empty())
        else {
            return Ok(());
        };
        let mode = self.profile.virtual_resolution;
        let fixed = if mode == VirtualResolution::FixedWindow {
            Some(self.fixed_window_size()?)
        } else if saved.virtual_resolution == VirtualResolution::FixedWindow {
            None
        } else {
            return Ok(());
        };
        let destination = connection::endpoint(&self.profile)?;
        let same_mac = |profile: &Profile| {
            connection::endpoint(profile).is_ok_and(|endpoint| {
                endpoint.port == destination.port
                    && endpoint
                        .host
                        .trim_end_matches('.')
                        .eq_ignore_ascii_case(destination.host.trim_end_matches('.'))
            })
        };
        if !same_mac(saved)
            || (saved.virtual_resolution == mode
                && fixed.is_none_or(|size| {
                    saved.fixed_window == size && saved.screen == ScreenMode::Dynamic
                }))
        {
            return Ok(());
        }
        let _lock = profiles::try_lock_store(path).map_err(profile_lock_error)?;
        let mut latest =
            profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
        if let Some(stored) = latest
            .iter_mut()
            .find(|profile| profile.id == self.profile.id && same_mac(profile))
        {
            stored.virtual_resolution = mode;
            if let Some(size) = fixed {
                stored.screen = ScreenMode::Dynamic;
                stored.fixed_window = size;
            }
            profiles::store(path, &latest).map_err(|error| error.to_string())?;
            if let Some(size) = fixed {
                self.profile.fixed_window = size;
            }
            self.profiles = latest;
        }
        Ok(())
    }

    fn delete_profile(&mut self) {
        if self.profile_save.is_some() {
            self.inform(t("正在保存连接配置…"));
            return;
        }
        let Some(path) = &self.path else { return };
        let id = self.profile.id.clone();
        let result = (|| -> Result<_, String> {
            let _lock = profiles::try_lock_store(path).map_err(profile_lock_error)?;
            let mut rows =
                profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
            let expected = self.profiles.iter().find(|row| row.id == id);
            if expected.is_none() || rows.iter().find(|row| row.id == id) != expected {
                return Err(t("此连接配置已在其他窗口更改。请重新打开互后重试。").into());
            }
            rows.retain(|profile| profile.id != id);
            profiles::store(path, &rows).map_err(|error| tf("无法删除连接配置。{}", &[&error]))?;
            Ok((rows, profiles::delete_password(&id)))
        })();
        match result {
            Ok((rows, password)) => {
                self.profiles = rows;
                self.preference_base = None;
                self.select_profile(Profile::default());
                match password {
                    Ok(()) => self.inform(t("连接配置已删除。")),
                    Err(error) => self.fail(tf(
                        "配置已删除，但无法删除 Windows 中保存的密码。{}",
                        &[&error],
                    )),
                }
            }
            Err(error) => self.fail(error),
        }
    }

    fn scan(&mut self, ctx: &egui::Context) {
        if self.scanning.is_some() {
            return;
        }
        self.discovery_message.clear();
        self.discovery_started = true;
        self.scanning = Some(background(ctx, || {
            ard_links::discover(Duration::from_secs(3)).map_err(|error| error.to_string())
        }));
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
                if self.profile.remember
                    && self.credential_source.is_none()
                    && launch.credentials.is_some()
                    && let Err(error) = self.save_profile_inner()
                {
                    self.fail(error);
                    return;
                }
                let preference_warning = if high_performance {
                    self.remember_fixed_window()
                        .err()
                        .map(|error| tf("无法记住画面区尺寸。{}", &[&error]))
                } else {
                    None
                };
                let wake = self.profile.wake_mac.trim().to_owned();
                self.status = None;
                self.password_visible = false;
                self.studio = Some(background(ctx, move || {
                    if !wake.is_empty() && ard_links::wake(&wake).is_ok() {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                    launch.open().map(|()| preference_warning)
                }));
            }
            Err(error) => self.fail(error),
        }
    }

    fn studio_command(&self, high_performance: bool) -> Result<StudioLaunch, String> {
        let destination = connection::endpoint(&self.profile)?;
        let ssh = connection::ssh_config(&self.profile, &destination)?;
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let mut command = Command::new(program);
        command.arg("--studio");
        command.env("PERCHDESK_LANGUAGE", i18n::current().tag());
        let direct = ssh.is_none();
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
        if !self.profile.clipboard || self.profile.read_only {
            command.arg("--clipboard").arg("0");
        }
        if !self.profile.mac_shortcuts {
            command.arg("--ctrl-command").arg("0");
        }
        if !self.profile.reconnect {
            command.arg("--reconnect").arg("0");
        }
        if self.profile.reduced_color {
            command.arg("--reduced-color").arg("1");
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
            local_video: high_performance && direct,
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
                }
                plan.discovery_hint = connection::discovery_hint(&self.discovered, &plan.main);
                self.plan = Some(plan);
                self.retries = 0;
                self.start_task(ctx);
            }
            Err(error) => self.fail(error),
        }
    }

    fn start_task(&mut self, ctx: &egui::Context) {
        let Some(plan) = &self.plan else { return };
        self.label = plan.main.label();
        self.retry_at = None;
        match connection::start(plan, ctx) {
            Ok(task) => self.task = Some(task),
            Err(error) => {
                self.fail(tf("无法启动连接。{}", &[&error]));
                self.plan = None;
            }
        }
    }

    fn stop(&mut self, ctx: &egui::Context) {
        if let Some(mut viewer) = self.viewer.take() {
            viewer.stop();
        }
        self.task = None;
        self.plan = None;
        self.retry_at = None;
        self.confirm_type = false;
        if matches!(&self.verify, Some((Verification::TypePassword, _))) {
            self.verify = None;
        }
        self.reset_mode(ctx);
    }

    fn reset_mode(&mut self, ctx: &egui::Context) {
        let Some((launcher, fullscreen)) = self.launcher_restore.take() else {
            return;
        };
        self.placement.leave_original();
        if self.mode.fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        if self.mode.mini {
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
        self.fullscreen_restore = fullscreen.then_some(launcher);
        self.placement.restore(ctx, self.hwnd, launcher, HOME_MIN);
        if fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
        }
    }

    fn mark_original_window(&mut self, ctx: &egui::Context) {
        let normal = self
            .fullscreen_restore
            .unwrap_or_else(|| self.placement.snapshot(ctx));
        self.launcher_restore = Some((normal, self.mode.fullscreen));
        let machine = if self.hwnd == 0 || self.qa_window_override() {
            None
        } else {
            self.plan
                .as_ref()
                .and_then(|plan| MachineKey::new(&plan.main.host, plan.main.port))
        };
        self.placement.enter_original(machine);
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
            let restore = self
                .mini_restore
                .unwrap_or_else(|| self.placement.snapshot(ctx));
            if self.mode.mini {
                self.set_mini(ctx, false);
            }
            self.fullscreen_restore = Some(restore);
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            self.placement.changed(ctx);
        } else {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            if let Some(restore) = self.fullscreen_restore.take() {
                self.placement.restore(ctx, self.hwnd, restore, HOME_MIN);
            }
        }
        if let Some(viewer) = &mut self.viewer {
            viewer.fullscreen_changed(ctx, enable);
        }
    }

    fn set_mini(&mut self, ctx: &egui::Context, enable: bool) {
        if self.mode.mini == enable {
            return;
        }
        self.mode.mini = enable;
        if enable {
            let restore = self
                .fullscreen_restore
                .unwrap_or_else(|| self.placement.snapshot(ctx));
            self.set_fullscreen(ctx, false);
            self.mini_restore = Some(restore);
            ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(MINI_MIN));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(550.0, 367.0)));
        } else {
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(HOME_MIN));
            if let Some(restore) = self.mini_restore.take() {
                self.placement.restore(ctx, self.hwnd, restore, HOME_MIN);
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
                    && self.viewer.as_ref().is_some_and(Viewer::can_type)
                {
                    self.confirm_type = true;
                }
            }
            Action::Studio => self.launch_studio(ctx, false),
        }
    }

    fn verify(&mut self, ctx: &egui::Context, action: Verification) {
        if self.verify.is_some() {
            return;
        }
        let message = match action {
            Verification::TypePassword => t("验证身份以在 Mac 中输入密码"),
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
        if let Some(result) = self.studio.as_ref().and_then(poll_background) {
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
        if let Some(result) = self.scanning.as_ref().and_then(poll_background) {
            self.scanning = None;
            match result {
                Ok(devices) => self.discovered = devices,
                Err(error) => self.discovery_message = tf("局域网查找失败。{}", &[&error]),
            }
        }
        if let Some(result) = self.wake.as_ref().and_then(poll_background) {
            self.wake = None;
            self.wake_status = Some(match result {
                Ok(()) => Notice {
                    text: t("唤醒请求已发送，可稍后尝试连接。").into(),
                    error: false,
                },
                Err(error) => Notice {
                    text: tf("无法发送唤醒请求。{}", &[&error]),
                    error: true,
                },
            });
        }
        if let Some((action, result)) = self.verify.as_ref().and_then(|(action, receiver)| {
            poll_background(receiver).map(|result| (*action, result))
        }) {
            self.verify = None;
            match (action, result) {
                (Verification::UnlockApp, Ok(())) => {
                    self.locked = false;
                    self.status = None;
                    self.load_profiles();
                }
                (Verification::EnableAppLock, Ok(())) => match self.set_lock(true) {
                    Ok(()) => self.inform(t("下次打开互时将要求 Windows Hello 验证。")),
                    Err(error) => self.fail(error),
                },
                (Verification::DisableAppLock, Ok(())) => match self.set_lock(false) {
                    Ok(()) => self.inform(t("已关闭启动保护。")),
                    Err(error) => self.fail(error),
                },
                (Verification::TypePassword, Ok(())) => {
                    if let (Some(viewer), Some(plan)) = (&mut self.viewer, &self.plan)
                        && viewer.can_type()
                        && plan.profile.auth == Auth::Mac
                    {
                        viewer.type_verified_password(&plan.password);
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
            let Some(update) = self
                .task
                .as_ref()
                .and_then(|task| task.updates.try_recv().ok())
            else {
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
                        self.viewer = Some(viewer);
                        self.retries = 0;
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
                Update::Ended {
                    reason,
                    established,
                    retryable,
                } => {
                    self.task = None;
                    self.viewer = None;
                    self.confirm_type = false;
                    if matches!(&self.verify, Some((Verification::TypePassword, _))) {
                        self.verify = None;
                    }
                    self.reset_mode(ctx);
                    let reconnect = self
                        .plan
                        .as_ref()
                        .is_some_and(|plan| plan.profile.reconnect);
                    if reconnect
                        && retryable
                        && (established || self.retries > 0)
                        && self.retries < MAX_RETRIES
                    {
                        let wait = Duration::from_secs(1 << self.retries);
                        self.retries += 1;
                        self.retry_at = Some(Instant::now() + wait);
                        self.inform(tf(
                            "连接中断，正在准备重新连接（{}/{}）。",
                            &[&self.retries, &MAX_RETRIES],
                        ));
                        ctx.request_repaint_after(wait);
                    } else {
                        self.plan = None;
                        self.fail(reason);
                    }
                }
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
            .frame(egui::Frame::new().fill(APP))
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
                        theme::TEXT,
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

struct PendingProfileSave {
    draft: Profile,
    fixed_window_input: String,
    password: Zeroizing<String>,
    result: Receiver<Result<SavedProfile, String>>,
}

struct SavedProfile {
    profile: Profile,
    profiles: Vec<Profile>,
    warning: Option<String>,
}

fn store_profile(
    path: &Path,
    profile: Profile,
    previous: Option<&Profile>,
    password: &Zeroizing<String>,
    background: bool,
) -> Result<SavedProfile, String> {
    let _lock = if background {
        profiles::lock_store(path)
    } else {
        profiles::try_lock_store(path)
    }
    .map_err(profile_lock_error)?;
    store_profile_using(
        path,
        profile,
        previous,
        password,
        profiles::read_password,
        profiles::save_password,
        profiles::delete_password,
    )
}

fn profile_lock_error(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return t("正在保存连接配置。请稍后再试。").into();
    }
    tf("无法锁定配置文件。{}", &[&error])
}

// The caller holds the profile-store lock across each credential and JSON phase.
fn store_profile_using(
    path: &Path,
    mut profile: Profile,
    previous: Option<&Profile>,
    password: &Zeroizing<String>,
    read_password: impl FnOnce(&str) -> std::io::Result<Zeroizing<String>>,
    write_password: impl Fn(&str, &str) -> std::io::Result<()>,
    delete_password: impl Fn(&str) -> std::io::Result<()>,
) -> Result<SavedProfile, String> {
    let mut latest =
        profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
    let existing = if profile.id.is_empty() {
        None
    } else {
        latest.iter().position(|saved| saved.id == profile.id)
    };
    if !profile.id.is_empty() && (existing.is_none() || existing.map(|i| &latest[i]) != previous) {
        return Err(t("此连接配置已在其他窗口更改。请重新打开互后重试。").into());
    }
    if profile.id.is_empty() {
        profile.id = profiles::new_id();
    }
    profile.name = profile.title().to_owned();
    profile.username = profile.username.trim().to_owned();
    let previous_password = if profile.remember {
        match read_password(&profile.id) {
            Ok(password) => Some(password),
            Err(error)
                if error.raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_NOT_FOUND as i32) =>
            {
                None
            }
            Err(error) => return Err(tf("无法加载保存的密码，请重新输入。{}", &[&error])),
        }
    } else {
        None
    };

    let writes_password = profile.remember
        && (previous_password.as_ref() != Some(password)
            || previous.is_none_or(|old| !old.remember || !profile.matches_credential(old)));
    profile.credential_revision = previous.map_or(0, |old| old.credential_revision);
    if writes_password {
        profile.credential_revision = profile
            .credential_revision
            .checked_add(1)
            .ok_or_else(|| t("无法更新已保存的密码，请新建连接配置。").to_owned())?;
    }
    let staged = existing.filter(|&index| writes_password && latest[index].remember);
    let store = |rows: &[Profile]| {
        profiles::store(path, rows).map_err(|error| tf("无法保存连接配置。{}", &[&error]))
    };
    if let Some(index) = staged {
        // Retire the old binding before overwriting its credential. An interrupted
        // update then requires re-entry instead of loading a newly written password.
        latest[index].remember = false;
        store(&latest)?;
    }

    let result = (|| {
        if writes_password {
            write_password(&profile.id, password)
                .map_err(|error| tf("无法将密码保存到 Windows 凭据管理器。{}", &[&error]))?;
        }
        if let Some(index) = existing {
            latest[index] = profile.clone();
        } else {
            latest.push(profile.clone());
        }
        store(&latest)
    })();
    if let Err(error) = result {
        if writes_password {
            let restored = previous_password
                .as_deref()
                .is_some_and(|old| write_password(&profile.id, old).is_ok());
            if !restored {
                let _ = delete_password(&profile.id);
            }
            if let Some(index) = staged {
                if restored {
                    latest[index] = previous.expect("staged an existing record").clone();
                    if store(&latest).is_ok() {
                        return Err(error);
                    }
                }
                return Err(tf("{} 已停用旧密码，请重新打开互并重新输入。", &[&error]));
            }
        }
        return Err(error);
    }
    let warning = if profile.remember {
        None
    } else {
        delete_password(&profile.id)
            .err()
            .map(|error| tf("配置已保存，但无法删除旧密码。{}", &[&error]))
    };
    Ok(SavedProfile {
        profile,
        profiles: latest,
        warning,
    })
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        LINE.to_normalized_gamma_f32()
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
            HOME_MIN,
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
        ctx.options_mut(|options| options.zoom_with_keyboard = self.viewer.is_none());
        if self.viewer.is_none() && window::fullscreen_pressed(ctx) {
            self.set_fullscreen(ctx, !self.mode.fullscreen);
        }
        if !self.mode.fullscreen || self.viewer.is_none() {
            self.chrome(ctx);
        }
        if self.locked {
            self.locked_ui(ctx);
        } else if let Some(viewer) = &mut self.viewer {
            let modal = self.confirm_type || self.verify.is_some();
            if let Some(action) = viewer.ui(ctx, self.mode, modal) {
                self.viewer_action(ctx, action);
            }
            self.unlock_dialog(ctx);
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
        self.placement.leave_original();
        if let Some(viewer) = &mut self.viewer {
            viewer.stop();
        }
        if let Some(save) = self.profile_save.take() {
            // Also keep the credential and configuration writes together if the windowing host exits early.
            let _ = save.result.recv();
        }
        let _ = self.flush_preferences();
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
    if args.next().as_deref() == Some("--studio") {
        macdesk_studio::run_cli(args);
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
            .with_drag_and_drop(false)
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
        assert!(reopened.profile.keep_awake);
        reopened.select_profile(rows[1].clone());
        assert!(!reopened.profile.clipboard);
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
        let closed = ctx.run(egui::RawInput::default(), |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
        assert!(
            closed.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::Close)
        );
        assert!(app.profile_save.is_none());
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
            [ViewportCommand::Fullscreen(true)]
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
        assert_eq!(
            labels.iter().filter(|label| **label == "检查更新").count(),
            1
        );
        assert!(labels.contains(&format!("当前版本 {}", crate::settings::VERSION).as_str()));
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
                .any(|(_, node)| node.label() == Some("检查更新"))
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
            args.extend(["--codec", "h264", "--native-gpu", "0"]);
            assert_eq!(runs[1].args, args);
            assert_ne!(runs[0].pid, runs[1].pid);
            assert!(runs[1].nvdec_disabled);
        }
        assert!(runs.iter().all(|run| run.credentials_received));
    }

    #[test]
    fn restarts_one_early_av_with_h264_and_the_same_credentials() {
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
