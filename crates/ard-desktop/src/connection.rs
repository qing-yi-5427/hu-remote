use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use crate::clipboard::ClipboardReply;
use crate::i18n::{connection_error, t, tf};
use ard_core::{
    Authentication, ConnectCancellation, ConnectionOptions, DesktopInfo, DisplayMode, Event,
    FrameQuality, RecvError, Session, SessionControl,
};
use ard_links::{Discovered, SshConfig, Tunnel};
use eframe::egui;
use zeroize::Zeroizing;

use crate::profiles::{Auth, Profile};

#[derive(Clone)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    pub fn label(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

pub(super) fn host(value: &str) -> Result<String, String> {
    let value = value.trim();
    let address = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(value);
    if address.is_empty()
        || address.len() > 255
        || address.starts_with('-')
        || address
            .contains(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '\\' | '@' | '[' | ']'))
        || (address.contains(':') && !valid_ipv6(address))
    {
        Err(t("请输入有效的主机名或 IP 地址。").to_owned())
    } else {
        Ok(address.to_owned())
    }
}

fn valid_ipv6(address: &str) -> bool {
    match address.rsplit_once('%') {
        Some((ip, scope)) => {
            ip.parse::<Ipv6Addr>().is_ok() && scope.parse::<u32>().is_ok_and(|scope| scope != 0)
        }
        None => address.parse::<Ipv6Addr>().is_ok(),
    }
}

pub(super) fn port(value: &str) -> Result<u16, String> {
    value
        .trim()
        .parse()
        .ok()
        .filter(|&port| port != 0)
        .ok_or_else(|| t("端口应在 1–65535 之间。").to_owned())
}

pub fn endpoint(profile: &Profile) -> Result<Endpoint, String> {
    Ok(Endpoint {
        host: host(&profile.host)?,
        port: port(&profile.port)?,
    })
}

pub fn discovery_hint(known: &[Discovered], endpoint: &Endpoint) -> Option<IpAddr> {
    let host = endpoint.host.trim_end_matches('.');
    known
        .iter()
        .filter(|device| {
            device.port == endpoint.port
                && device
                    .hostname
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(host)
        })
        .find_map(|device| device.host.parse().ok())
}

fn with_port(address: &str) -> Option<(&str, &str)> {
    if address.starts_with('[') {
        address
            .split_once("]:")
            .map(|(host, port)| (&host[1..], port))
    } else if address.bytes().filter(|&byte| byte == b':').count() == 1 {
        address.split_once(':')
    } else {
        None
    }
}

/// Import only a complete screen-sharing address from the editor. A bare
/// IPv6 address is never split, even if its final segment looks like a port.
/// A link without an explicit port preserves the editor's current setting.
pub(crate) fn entered_address(value: &str) -> Option<(String, Option<u16>)> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let value = value.trim();
    let link = value
        .get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case("vnc://"));
    let address = if link {
        let rest = &value[6..];
        rest.strip_suffix('/').unwrap_or(rest)
    } else {
        value
    };
    if address.contains(char::is_whitespace) || address.contains(['@', '/', '\\', '?', '#']) {
        return None;
    }
    let (name, number) = match with_port(address) {
        Some((name, digits))
            if (1..=5).contains(&digits.len()) && digits.bytes().all(|d| d.is_ascii_digit()) =>
        {
            (name, Some(port(digits).ok()?))
        }
        None if link => (address, None),
        _ => return None,
    };
    let name = host(name).ok()?;
    if address.starts_with('[') {
        if !valid_ipv6(&name) {
            return None;
        }
    } else if name.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        name.parse::<std::net::Ipv4Addr>().ok()?;
    } else if !name
        .strip_suffix('.')
        .unwrap_or(&name)
        .split('.')
        .all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        })
    {
        return None;
    }
    Some((name, number))
}

fn parse_fallback(address: &str, default_port: u16) -> Result<Endpoint, String> {
    let address = address.trim();
    match with_port(address) {
        Some((address, number)) => Ok(Endpoint {
            host: host(address)?,
            port: port(number)?,
        }),
        None => Ok(Endpoint {
            host: host(address)?,
            port: default_port,
        }),
    }
}

pub fn ssh_config(profile: &Profile, endpoint: &Endpoint) -> Result<Option<SshConfig>, String> {
    if !profile.ssh {
        return Ok(None);
    }
    let user = profile.ssh_user.trim();
    if user.is_empty() || user.contains(char::is_whitespace) {
        return Err(t("请输入 SSH 登录用户名。").to_owned());
    }
    let host = if profile.ssh_host.trim().is_empty() {
        endpoint.host.clone()
    } else {
        host(&profile.ssh_host)?
    };
    let identity = profile.ssh_identity.trim();
    Ok(Some(SshConfig {
        host,
        port: port(&profile.ssh_port)?,
        user: user.to_owned(),
        identity: (!identity.is_empty()).then(|| PathBuf::from(identity)),
        rfb_port: endpoint.port,
    }))
}

pub fn fallback(profile: &Profile, main: &Endpoint) -> Result<Option<Endpoint>, String> {
    if profile.fallback.trim().is_empty() {
        Ok(None)
    } else {
        parse_fallback(&profile.fallback, main.port).map(Some)
    }
}

pub struct Route {
    pub main: Endpoint,
    pub fallback: Option<Endpoint>,
    pub ssh: Option<SshConfig>,
}

// Both clients use the same validated destination. An SSH tunnel must
// never downgrade to a direct connection if the tunnel fails.
pub fn validate(profile: &Profile) -> Result<Route, String> {
    let main = endpoint(profile)?;
    let ssh = ssh_config(profile, &main)?;
    let fallback = if ssh.is_some() {
        None
    } else {
        fallback(profile, &main)?
    };
    if !profile.wake_mac.trim().is_empty() && !ard_links::valid_wake_address(&profile.wake_mac) {
        return Err(t("请输入有效的网卡 MAC 地址。").into());
    }
    Ok(Route {
        main,
        ssh,
        fallback,
    })
}

pub struct Plan {
    pub profile: Profile,
    pub main: Endpoint,
    fallback: Option<Endpoint>,
    pub password: Zeroizing<String>,
    pub discovery_hint: Option<IpAddr>,
    pub advanced: Option<ard_core::AdvancedOptions>,
    // Selecting display tools must not implicitly change color fidelity.
    pub color: FrameQuality,
    consent: Option<(String, bool)>,
}

pub(crate) fn guest_name(name: &str) -> Result<&str, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 63 || name.chars().any(|c| c.is_ascii_control()) {
        return Err(t("请填写请求者名称，最多 63 个 UTF-8 字节，不含控制字符。"));
    }
    Ok(trimmed)
}

impl Plan {
    pub fn new(profile: &Profile, password: &str) -> Result<Self, String> {
        Self::prepare(profile, password, None)
    }

    pub fn ask(profile: &Profile, name: &str, observe: bool) -> Result<Self, String> {
        let name = guest_name(name)?;
        if profile.virtual_display {
            return Err(t("共享请求需要原屏和有效的请求者名称。").to_owned());
        }
        Self::prepare(profile, "", Some((name.to_owned(), observe)))
    }

    fn prepare(
        profile: &Profile,
        password: &str,
        consent: Option<(String, bool)>,
    ) -> Result<Self, String> {
        let Route { main, fallback, .. } = validate(profile)?;
        if consent.is_none() && profile.auth == Auth::Mac && profile.username.trim().is_empty() {
            return Err(t("请输入 Mac 账户名称。").into());
        }
        if consent.is_none() && password.is_empty() {
            return Err(t("请输入连接密码。").into());
        }
        Ok(Self {
            profile: profile.clone(),
            main,
            fallback,
            password: Zeroizing::new(password.to_owned()),
            discovery_hint: None,
            advanced: None,
            color: FrameQuality::FullColor,
            consent,
        })
    }

    fn authentication(&self) -> Authentication {
        if let Some((name, observe)) = &self.consent {
            return Authentication::Consent {
                name: name.clone(),
                observe: *observe,
            };
        }
        match self.profile.auth {
            Auth::Mac => Authentication::MacAccount {
                username: self.profile.username.trim().to_owned(),
                password: self.password.to_string(),
            },
            Auth::Vnc => Authentication::VncPassword(self.password.to_string()),
        }
    }
}

/// A failed dial can spend an existing retry budget. Only a lost open
/// connection may start a new one. Remote termination is always final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    BeforeLogin { retryable: bool },
    Interrupted,
    FirstPictureTimeout,
    RemoteEnded,
    VirtualEnded,
}

impl End {
    pub fn established(self) -> bool {
        !matches!(self, Self::BeforeLogin { .. })
    }

    pub fn retryable(self, attempts: usize) -> bool {
        if self == Self::FirstPictureTimeout {
            return attempts == 0;
        }
        matches!(
            self,
            Self::Interrupted | Self::BeforeLogin { retryable: true }
        )
    }
}

pub enum Update {
    Attempting(String),
    Connected(DesktopInfo, SessionControl),
    Event(Event),
    Clipboard(ClipboardReply),
    Ended { reason: String, end: End },
}

pub const UPDATE_CAPACITY: usize = 16;

pub struct Task {
    cancel: ConnectCancellation,
    updates: Receiver<Update>,
}

impl Task {
    pub fn next_update(&self) -> Option<Update> {
        match self.updates.try_recv() {
            Ok(update) => Some(update),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Update::Ended {
                reason: t("连接进程意外结束。").into(),
                end: End::BeforeLogin { retryable: false },
            }),
        }
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Debug)]
struct ConnectError {
    message: String,
    fallback: bool,
}

pub fn start(plan: &Plan, ctx: &egui::Context) -> std::io::Result<Task> {
    // Leave the larger coalescing event mailbox in the session instead of draining it into the UI.
    let (sender, updates) = mpsc::sync_channel(UPDATE_CAPACITY);
    let cancel = ConnectCancellation::default();
    let worker_cancel = cancel.clone();
    let worker_plan = Plan {
        profile: plan.profile.clone(),
        main: plan.main.clone(),
        fallback: plan.fallback.clone(),
        password: plan.password.clone(),
        discovery_hint: plan.discovery_hint,
        advanced: plan.advanced.clone(),
        color: plan.color,
        consent: plan.consent.clone(),
    };
    let context = ctx.clone();
    std::thread::Builder::new()
        .name("perchdesk-session".into())
        .spawn(move || {
            run(worker_plan, worker_cancel, sender, context);
        })?;
    Ok(Task { cancel, updates })
}

fn run(plan: Plan, cancel: ConnectCancellation, tx: SyncSender<Update>, ctx: egui::Context) {
    let publish = |mut update| {
        while !cancel.is_cancelled() {
            match tx.try_send(update) {
                Ok(()) => {
                    ctx.request_repaint();
                    return true;
                }
                Err(mpsc::TrySendError::Full(pending)) => {
                    update = pending;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => break,
            }
        }
        false
    };
    let try_endpoint = |endpoint: &Endpoint| {
        publish(Update::Attempting(endpoint.label()));
        open(&plan, endpoint, &cancel)
    };
    if plan.profile.ssh && !plan.profile.wake_mac.trim().is_empty() {
        if let Err(error) = ard_links::wake(plan.profile.wake_mac.trim()) {
            publish(Update::Attempting(tf("无法发送唤醒请求。{}", &[&error])));
        } else {
            for _ in 0..8 {
                if cancel.is_cancelled() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let primary = try_endpoint(&plan.main);
    let primary = if primary.as_ref().is_err_and(|err| err.fallback)
        && !plan.profile.ssh
        && !plan.profile.wake_mac.trim().is_empty()
        && !cancel.is_cancelled()
    {
        publish(Update::Attempting(tf(
            "{}（唤醒 Mac）",
            &[&plan.main.label()],
        )));
        match ard_links::wake(plan.profile.wake_mac.trim()) {
            Ok(()) => {
                for _ in 0..8 {
                    if cancel.is_cancelled() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                try_endpoint(&plan.main)
            }
            Err(e) => Err(ConnectError {
                message: tf("无法发送唤醒请求。{}", &[&e]),
                fallback: true,
            }),
        }
    } else {
        primary
    };
    let result = match primary {
        Err(error) if error.fallback && !plan.profile.ssh => match &plan.fallback {
            Some(fallback) => try_endpoint(fallback).map_err(|fallback_error| ConnectError {
                message: format!(
                    "{}\n{}",
                    tf("主要地址：{}", &[&error.message]),
                    tf("备用地址：{}", &[&fallback_error.message]),
                ),
                fallback: fallback_error.fallback,
            }),
            None => Err(error),
        },
        result => result,
    };
    let (session, _tunnel) = match result {
        Ok(connection) => connection,
        Err(error) => {
            publish(Update::Ended {
                reason: error.message,
                end: End::BeforeLogin {
                    retryable: error.fallback,
                },
            });
            return;
        }
    };
    drop(plan);
    if !publish(Update::Connected(
        session.info.clone(),
        session.control.clone(),
    )) {
        session.control.disconnect();
        return;
    }
    loop {
        match session.recv_event(Duration::from_millis(250)) {
            Ok(Event::FirstPictureTimeout) => {
                publish(Update::Ended {
                    reason: t("已连接到 Mac，但没收到完整画面。请检查网络和屏幕共享设置后重试。")
                        .into(),
                    end: End::FirstPictureTimeout,
                });
                return;
            }
            Ok(Event::RemoteEnded) => {
                publish(Update::Ended {
                    reason: connection_error(&ard_core::Error::RemoteEnded),
                    end: if session.control.had_virtual_display() {
                        End::VirtualEnded
                    } else {
                        End::RemoteEnded
                    },
                });
                return;
            }
            Ok(Event::Disconnected(reason)) => {
                publish(Update::Ended {
                    reason: t(&reason).to_owned(),
                    end: End::Interrupted,
                });
                return;
            }
            Ok(event) => {
                // Core permits larger clipboard replies than the desktop can use.
                let update = match event {
                    Event::Clipboard(text) => Update::Clipboard(ClipboardReply::from_text(text)),
                    Event::ClipboardUnavailable => Update::Clipboard(ClipboardReply::Missing),
                    Event::ClipboardTooLarge => Update::Clipboard(ClipboardReply::TooLarge),
                    event => Update::Event(event),
                };
                if !publish(update) {
                    session.control.disconnect();
                    return;
                }
            }
            Err(RecvError::Timeout) => {
                if cancel.is_cancelled() {
                    session.control.disconnect();
                    return;
                }
            }
            Err(RecvError::Closed) => {
                publish(Update::Ended {
                    reason: t("连接已关闭。").into(),
                    end: End::Interrupted,
                });
                return;
            }
        }
    }
}

fn open(
    plan: &Plan,
    endpoint: &Endpoint,
    cancel: &ConnectCancellation,
) -> Result<(Session, Option<Tunnel>), ConnectError> {
    let ssh = ssh_config(&plan.profile, endpoint).map_err(|message| ConnectError {
        message,
        fallback: false,
    })?;
    if cancel.is_cancelled() {
        return Err(ConnectError {
            message: t("连接已取消。").into(),
            fallback: false,
        });
    }
    let tunnel = match ssh {
        Some(ref config) => Some(Tunnel::open(config).map_err(|error| ConnectError {
            message: tf("SSH 隧道无法打开。{}", &[&error]),
            fallback: false,
        })?),
        None => None,
    };
    let (host, port) = match &tunnel {
        Some(tunnel) => ("127.0.0.1".to_owned(), tunnel.port()),
        None => (endpoint.host.clone(), endpoint.port),
    };
    let local_name = tunnel.is_none() && ard_links::is_local_name(&host);
    let discovered = (port == plan.main.port && host.eq_ignore_ascii_case(&plan.main.host))
        .then_some(plan.discovery_hint)
        .flatten();
    let options = ConnectionOptions {
        host,
        port,
        auth: plan.authentication(),
        identity: if tunnel.is_none() && plan.profile.auth == Auth::Mac {
            Some(
                ard_core::identity::HostIdentity::for_endpoint(&plan.main.host, plan.main.port)
                    .map_err(|err| ConnectError {
                        message: t(&err.to_string()).into(),
                        fallback: false,
                    })?,
            )
        } else {
            None
        },
    };
    let apple_mode = plan.profile.auth == Auth::Mac;
    let display = if apple_mode && plan.profile.virtual_display {
        DisplayMode::Virtual
    } else {
        DisplayMode::Shared
    };
    // Keep the underlying network recommendation available when a user
    // clears an override in an advanced session. Basic sessions have no menu.
    let mut advanced = plan.advanced.clone();
    let mut setting = plan.profile.quality;
    if let Some(ext) = &mut advanced {
        ext.standard_quality = setting.take();
    }
    let quality = |peer| {
        if apple_mode {
            crate::quality::resolve(setting, peer, tunnel.is_some(), plan.color)
        } else {
            plan.color
        }
    };
    let local = |host: &str, port, end, cancel: &ConnectCancellation| {
        ard_links::connect_local(host, port, discovered, end, || cancel.is_cancelled())
            .map_err(ard_core::Error::Address)
    };
    // Use the same endpoint policy, SSH ownership, cancellation and saved
    // host pin for the main viewer and the independent Studio process.
    let session = match (local_name, advanced) {
        (true, Some(ext)) => {
            ard_core::connect_advanced(options, cancel, display, quality, local, ext)
        }
        (false, Some(ext)) => {
            ard_core::connect_advanced_direct(options, cancel, display, quality, ext)
        }
        (true, None) => {
            ard_core::connect_with_dialer_by_peer(options, cancel, display, quality, local)
        }
        (false, None) => ard_core::connect_with_quality_by_peer(options, cancel, display, quality),
    };
    #[cfg(feature = "qa")]
    if let Err(error) = &session
        && std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some()
    {
        // Log only fixed protocol strings or the I/O category. Addresses,
        // accounts, remote text and platform error details stay out of QA logs.
        use ard_core::Error::*;
        match error {
            Protocol(text) | Input(text) | Authentication(text) => eprintln!("HU:CONNECT:{text}"),
            Address(io) | Io(io) => eprintln!("HU:CONNECT:{:?}", io.kind()),
            _ => eprintln!("HU:CONNECT:terminated"),
        }
    }
    session
        .map(|session| (session, tunnel))
        .map_err(|error| ConnectError {
            message: connection_error(&error),
            fallback: error.allows_address_fallback(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_screen_sharing_links_without_guessing_an_address_or_extracting_an_account() {
        for (input, name, port) in [
            ("VNC://Mini.local/", "Mini.local", None),
            ("vnc://192.0.2.6:05901", "192.0.2.6", Some(5901)),
            ("vnc://[2001:db8::1]", "2001:db8::1", None),
            ("[fe80::1%3]:5900", "fe80::1%3", Some(5900)),
            ("mini.local:65535", "mini.local", Some(65535)),
        ] {
            assert_eq!(entered_address(input), Some((name.into(), port)));
        }
        for input in [
            "2001:db8::1:5900",
            "vnc://::1",
            "vnc://127.1",
            "vnc://[mini]",
            "https://mini",
            "vnc://account@mini",
            "mini:0",
            "mini:65536",
            "mini:+5",
            "vnc://mini/path",
            "vnc://mini?x",
            "vnc://mini#x",
            "vnc://mini\n",
            "vnc://mini:",
        ] {
            assert_eq!(entered_address(input), None, "{input}");
        }
    }

    #[test]
    fn guest_label_checks_the_original_input_before_trimming() {
        let profile = Profile {
            host: "127.0.0.1".into(),
            ..Default::default()
        };
        for bad in ["", " ", "\rGuest", "Guest\n", "名\t字", "Guest\0", "\u{7f}"] {
            assert!(Plan::ask(&profile, bad, true).is_err());
        }
        assert!(Plan::ask(&profile, &"界".repeat(22), false).is_err());
        let good = Plan::ask(&profile, &format!("  {} ", "界".repeat(21)), true).unwrap();
        assert_eq!(good.consent, Some(("界".repeat(21), true)));
        assert!(good.password.is_empty());
    }

    #[test]
    fn older_saved_profile_keeps_its_dns_name_and_requires_exact_discovery_endpoint() {
        let profile: Profile = serde_json::from_str(
            r#"{"host":"Fixture-Mini.LOCAL.","port":"5905","username":"test","remember":true}"#,
        )
        .unwrap();
        let endpoint = endpoint(&profile).unwrap();
        assert_eq!(
            (&*endpoint.host, endpoint.port),
            ("Fixture-Mini.LOCAL.", 5905)
        );
        assert!(profile.remember);
        assert!(profile.fallback.is_empty());
        let record = Discovered {
            name: "Visible service title".into(),
            hostname: "fixture-mini.local".into(),
            host: "192.0.2.8".into(),
            port: 5900,
        };
        let mut scan = vec![record];
        assert_eq!(discovery_hint(&scan, &endpoint), None);
        scan[0].port = 5905;
        scan[0].hostname = "other-mini.local".into();
        assert_eq!(discovery_hint(&scan, &endpoint), None);
        scan[0].hostname = "fixture-mini.local".into();
        assert_eq!(
            discovery_hint(&scan, &endpoint),
            Some("192.0.2.8".parse().unwrap())
        );
    }

    #[test]
    fn ssh_identity_and_ports_keep_configured_endpoints() {
        let profile = Profile {
            host: "fixture-mini.local".into(),
            port: "5905".into(),
            ssh: true,
            ssh_host: "ssh-example.local".into(),
            ssh_user: "test".into(),
            ssh_port: "2223".into(),
            ssh_identity: "fixture-key".into(),
            ..Profile::default()
        };
        let config = ssh_config(&profile, &endpoint(&profile).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            (&*config.host, config.port, config.rfb_port),
            ("ssh-example.local", 2223, 5905)
        );
        assert_eq!(config.identity, Some(PathBuf::from("fixture-key")));
    }
}
