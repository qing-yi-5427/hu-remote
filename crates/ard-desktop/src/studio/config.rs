//! Native Studio inherits the launcher's command-line contract. The secret
//! travels only over its dedicated pipe. No profile is saved by this child.
use crate::{
    connection::{Plan, validate},
    i18n::t,
    profiles::{
        Auth, FixedWindowSize, ModifierLayout, Profile, ScreenMode, VideoCodec, VirtualResolution,
    },
};
use ard_core::hp_control::{DisplayRequest, Viewport, fixed_window_display, parse_display_request};
use eframe::egui::{self, Vec2};
use serde::Deserialize;
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::IpAddr,
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    Account,
    Control,
    Observe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    Ask,
    Share,
    Virtual,
    HighPerformance,
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

pub struct Config {
    pub profile: Profile,
    pub password: Zeroizing<String>,
    pub login: Login,
    pub session: Session,
    pub requester: String,
    pub fixed: String,
    pub direct_gpu: bool,
    pub autostart: bool,
    pub awake_user: Option<String>,
    pub discovery: Option<IpAddr>,
    pub report: bool,
    pub language: Option<String>,
}

pub(super) fn signal(report: bool, value: &str) {
    if report {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "HU:{value}");
        let _ = stdout.flush();
    }
}

impl Config {
    pub fn parse(args: impl Iterator<Item = String>, stdin: impl Read) -> Result<Self, String> {
        let mut args = args;
        let mut options = HashMap::new();
        while let Some(key) = args.next() {
            if !key.starts_with("--") || key == "--password" {
                return Err(t("参数无效").into());
            }
            options.insert(key, args.next().ok_or(t("参数缺少值"))?);
        }
        let get = |key: &str| options.get(key).map(String::as_str);
        let on = |key: &str| get(key) == Some("1");
        let host = get("--host")
            .ok_or(t("请从互的连接页面打开高级共享。"))?
            .trim_matches(['[', ']']);
        let backup = get("--fallback-host").map_or_else(String::new, |s| {
            let Some(port) = get("--fallback-port") else {
                return s.to_owned();
            };
            if s.contains(':') && !s.starts_with('[') {
                format!("[{s}]:{port}")
            } else {
                format!("{s}:{port}")
            }
        });
        let login = match get("--consent") {
            Some("observe") => Login::Observe,
            Some("control") => Login::Control,
            _ => Login::Account,
        };
        let ssh = get("--ssh-host").is_some();
        let session = match get("--session") {
            Some("highperf") if !ssh => Session::HighPerformance,
            Some("virtual" | "highperf") => Session::Virtual,
            Some("share") => Session::Share,
            _ => Session::Ask,
        };
        let resolution = match get("--density") {
            Some("physical") => VirtualResolution::Physical,
            Some("logical") => VirtualResolution::Logical,
            Some("retina") => VirtualResolution::Retina,
            Some("4k") => VirtualResolution::Fixed4k,
            Some("fixed-window") => VirtualResolution::FixedWindow,
            _ => VirtualResolution::Auto,
        };
        let defaults = FixedWindowSize::default();
        let fixed = FixedWindowSize::from_dimensions(
            get("--content-width").unwrap_or(&defaults.width.to_string()),
            get("--content-height").unwrap_or(&defaults.height.to_string()),
        )
        .ok_or(t("请输入 640 × 480 至 16384 × 16384 像素的内容区尺寸。"))?;
        let mut profile = Profile {
            host: host.to_owned(),
            port: get("--port").unwrap_or("5900").into(),
            auth: Auth::Mac,
            remember: false,
            fallback: backup,
            ssh,
            ssh_host: get("--ssh-host").unwrap_or_default().into(),
            ssh_port: get("--ssh-port").unwrap_or("22").into(),
            ssh_user: get("--ssh-user").unwrap_or_default().into(),
            ssh_identity: get("--ssh-key").unwrap_or_default().into(),
            wake_mac: get("--wake-mac").unwrap_or_default().into(),
            clipboard: get("--clipboard") != Some("0"),
            clipboard_to_mac: get("--clipboard-to-mac") != Some("0"),
            clipboard_to_windows: get("--clipboard-to-windows") != Some("0"),
            reconnect: get("--reconnect") != Some("0"),
            allow_standard_fallback: get("--standard-fallback") != Some("0"),
            mute_on_connect: on("--mute-on-connect"),
            reverse_scroll: on("--reverse-scroll"),
            windows_ime: on("--windows-ime"),
            read_only: on("--view-only"),
            quality: crate::quality::parse(on("--reduced-color"), get("--standard-quality")),
            keep_awake: on("--keep-awake") && !ssh,
            key_layout: get("--modifier-layout")
                .and_then(ModifierLayout::from_code)
                .unwrap_or_else(|| {
                    if get("--ctrl-command") == Some("0") {
                        ModifierLayout::from_code("cmo").unwrap()
                    } else {
                        ModifierLayout::WINDOWS
                    }
                }),
            virtual_resolution: resolution,
            video_codec: match get("--codec") {
                Some("hevc") => VideoCodec::Hevc,
                Some("h264") => VideoCodec::H264,
                _ => VideoCodec::Auto,
            },
            fixed_window: fixed,
            ..Profile::default()
        };
        validate(&profile)?;
        let mut password = Zeroizing::new(String::new());
        if on("--credentials-stdin") {
            let mut bytes = Zeroizing::new(Vec::new());
            stdin
                .take(16385)
                .read_to_end(&mut bytes)
                .map_err(|_| t("无法读取账户信息"))?;
            if bytes.len() > 16384 {
                return Err(t("账户信息过长").into());
            }
            let credentials: Credentials =
                serde_json::from_slice(&bytes).map_err(|_| t("无法读取账户信息"))?;
            profile.username = credentials.username;
            *password = credentials.password;
        }
        let requester = get("--requester").unwrap_or_default().to_string();
        let mut config = Self {
            autostart: on("--autostart")
                && if login == Login::Account {
                    !password.is_empty() && !profile.username.is_empty()
                } else {
                    !requester.is_empty()
                },
            report: on("--login-report"),
            fixed: fixed.to_string(),
            profile,
            password,
            login,
            requester,
            session,
            discovery: get("--discovery-ip").and_then(|s| s.parse().ok()),
            awake_user: get("--awake-user").map(str::to_string),
            direct_gpu: get("--native-gpu") != Some("0")
                && std::env::var_os("HU_REMOTE_DISABLE_NVDEC").is_none(),
            language: std::env::var("PERCHDESK_LANGUAGE").ok(),
        };
        config.resolve_fixed_session();
        Ok(config)
    }

    pub fn signal(&self, value: &str) {
        signal(self.report, value);
    }

    // A guest always shares the current screen. Keep the account choice
    // intact so switching back does not discard a custom virtual setup.
    pub(super) fn effective_session(&self) -> Session {
        match self.login {
            Login::Account => self.session,
            Login::Observe | Login::Control => Session::Share,
        }
    }

    pub fn is_virtual(&self) -> bool {
        matches!(
            self.effective_session(),
            Session::Virtual | Session::HighPerformance
        )
    }

    pub fn hp(&self) -> bool {
        self.effective_session() == Session::HighPerformance && !self.profile.ssh
    }

    // Resolve this before creating the viewport as well as after any
    // manual size edits. A fixed content window starts on a virtual route.
    fn resolve_fixed_session(&mut self) {
        if self.login == Login::Account
            && self.session == Session::Ask
            && self.profile.virtual_resolution == VirtualResolution::FixedWindow
        {
            self.session = if self.profile.ssh {
                Session::Virtual
            } else {
                Session::HighPerformance
            };
        }
    }

    pub fn validate_size(&mut self) -> Result<(), String> {
        if self.effective_session() != Session::Share
            && self.profile.virtual_resolution == VirtualResolution::FixedWindow
        {
            self.profile.fixed_window = FixedWindowSize::parse(&self.fixed)
                .ok_or(t("请输入 640 × 480 至 16384 × 16384 像素的内容区尺寸。"))?;
        }
        Ok(())
    }

    pub fn plan(&mut self) -> Result<Plan, String> {
        self.validate_size()?;
        self.resolve_fixed_session();
        let mut profile = self.profile.clone();
        profile.virtual_display = self.is_virtual();
        profile.screen = if profile.virtual_display {
            ScreenMode::Dynamic
        } else {
            ScreenMode::Original
        };
        profile.read_only |= self.login == Login::Observe;
        if profile.read_only {
            profile.clipboard = false;
        }
        let mut plan = match self.login {
            Login::Account => Plan::new(&profile, &self.password)?,
            Login::Control | Login::Observe => {
                Plan::ask(&profile, &self.requester, self.login == Login::Observe)?
            }
        };
        plan.discovery_hint = self.discovery;
        Ok(plan)
    }

    pub fn request(&self, ctx: &egui::Context, size: Vec2) -> Option<DisplayRequest> {
        if !self.is_virtual() {
            return None;
        }
        Self::display_request(
            ctx,
            size,
            self.profile.virtual_resolution,
            self.profile.fixed_window,
        )
    }

    pub(super) fn display_request(
        ctx: &egui::Context,
        size: Vec2,
        resolution: VirtualResolution,
        fixed: FixedWindowSize,
    ) -> Option<DisplayRequest> {
        let monitor = ctx.input(|i| i.viewport().monitor_size).unwrap_or(size);
        let dpr = f64::from(ctx.pixels_per_point());
        let screen = (f64::from(monitor.x), f64::from(monitor.y));
        let view = Viewport {
            width: size.x.into(),
            height: size.y.into(),
            dpr,
            screen_width: screen.0,
            screen_height: screen.1,
            physical: resolution == VirtualResolution::Physical,
        };
        let spec = match resolution {
            VirtualResolution::Auto => "window@auto",
            VirtualResolution::Logical => "window@logical",
            VirtualResolution::Physical => "window",
            VirtualResolution::Retina => "window@2",
            VirtualResolution::Fixed4k => "3840x2160@1",
            VirtualResolution::FixedWindow => {
                return fixed_window_display((fixed.width, fixed.height), dpr, screen);
            }
        };
        parse_display_request(spec, Some(view))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn load(args: &str, bytes: &[u8]) -> Result<Config, String> {
        Config::parse(
            format!("--host demo.local {args}")
                .split_whitespace()
                .map(str::to_owned),
            bytes,
        )
    }
    #[test]
    fn child_credentials_stay_off_the_command_line() {
        let args = "--session highperf --autostart 1 --credentials-stdin 1 --density 4k";
        let mut config = load(args, br#"{"username":"a","password":"p"}"#).unwrap();
        assert!(config.autostart && config.hp());
        assert!(config.plan().unwrap().profile.virtual_display);
        let size = config
            .request(&egui::Context::default(), egui::vec2(900., 600.))
            .unwrap();
        assert_eq!((size.width, size.height, size.scale), (3840, 2160, 1));
        assert!(load(args, &[b'x'; 16385]).is_err());
        assert!(load("--password forbidden", &[]).is_err());
        assert!(load("--host", &[]).is_err());
    }
    #[test]
    fn fixed_content_is_resolved_before_initial_window_placement() {
        let args = "--density fixed-window --content-width 1280 --content-height 720";
        let direct = load(args, &[]).unwrap();
        assert_eq!(direct.session, Session::HighPerformance);
        let size = direct.fixed_size().unwrap();
        assert_eq!((size.width, size.height), (1280, 720));
        let ssh = load(&format!("{args} --ssh-host relay --ssh-user test"), &[]).unwrap();
        assert_eq!(ssh.session, Session::Virtual);
        assert_eq!(ssh.fixed_size(), Some(size));
        let explicit = load(&format!("{args} --session share"), &[]).unwrap();
        assert!(explicit.fixed_size().is_none());
        assert_eq!(load("--density 4k", &[]).unwrap().session, Session::Ask);
    }

    #[test]
    fn guest_form_displays_the_route_it_will_use_and_preserves_the_account_choice() {
        let mut cfg = load(
            "--session highperf --density fixed-window --requester Guest",
            &[],
        )
        .unwrap();
        cfg.fixed = String::from("incomplete");
        for guest in [Login::Control, Login::Observe] {
            cfg.login = guest;
            assert_eq!(cfg.effective_session(), Session::Share);
            assert_eq!(cfg.session, Session::HighPerformance);
            assert!(!cfg.hp() && !cfg.is_virtual());
            let plan = cfg.plan().unwrap();
            assert!(!plan.profile.virtual_display && plan.password.is_empty());
            assert_eq!(plan.profile.read_only, guest == Login::Observe);
        }
        cfg.login = Login::Account;
        assert!(cfg.hp() && cfg.validate_size().is_err());
        assert_eq!(cfg.fixed, "incomplete");
    }

    #[test]
    fn ssh_and_requested_observe_are_distinct_routes() {
        let config = load("--session highperf --ssh-host relay --ssh-user test", &[]).unwrap();
        assert!(config.is_virtual() && !config.hp());
        let mut config = load(
            "--session highperf --consent observe --requester Alice",
            &[],
        )
        .unwrap();
        let plan = config.plan().unwrap();
        assert!(!plan.profile.virtual_display && plan.profile.read_only && !plan.profile.clipboard);
    }
}
