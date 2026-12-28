mod avc;
mod bridge;
mod clipboard;
mod hevc;
mod hevc_shared;
mod image_clipboard;
mod keep_awake;
mod locale;
mod picture_buffer;
mod settings;
mod srtp;
mod window_size;
use ard_links::appearance::{self, Appearance};
use ard_links::window_size::{FixedWindowSize, MachineKey};
use std::io::Read;
use std::{collections::HashMap, error::Error, net::SocketAddr, path::PathBuf, rc::Rc};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::{WindowBuilderExtWindows, WindowExtWindows},
    window::{Icon, WindowBuilder},
};
use window_size::{FixedDpi, FixedWindow};
use wry::{WebViewBuilder, WebViewBuilderExtWindows};
use zeroize::{ZeroizeOnDrop, Zeroizing};

// WebView2's InPrivate profile can ignore a preferred browser theme.
// Use the document's color-scheme for both light-dark() and form controls.
// Removing the override restores the live Windows preference from studio.css.
fn color_scheme(value: Appearance) -> &'static str {
    match value {
        Appearance::System => "",
        Appearance::Light => "light",
        Appearance::Dark => "dark",
    }
}

fn update_appearance(view: &wry::WebView, value: Appearance) {
    let scheme = color_scheme(value);
    let _ = view.evaluate_script(&format!(
        "document.documentElement.style.colorScheme = '{scheme}';"
    ));
}

pub(crate) enum StudioEvent {
    Appearance(Appearance),
    Action(String),
    DownloadResult(String, &'static str),
    HevcShared(hevc_shared::Request),
    KeepAwakeStatus(u64, keep_awake::Status),
}

#[derive(serde::Deserialize, serde::Serialize, ZeroizeOnDrop)]
struct SignIn {
    username: String,
    password: String,
}

fn show_awake_failure(view: &wry::WebView, reason: keep_awake::Failure) {
    let code = match reason {
        keep_awake::Failure::Connection => "connection",
        keep_awake::Failure::HostKey => "host-key",
        keep_awake::Failure::Authentication => "authentication",
        keep_awake::Failure::Assertion => "assertion",
    };
    let _ = view.evaluate_script(&format!("window.huKeepAwakeFailed?.('{code}')"));
}

fn focus_on_launch() -> bool {
    use windows_sys::Win32::{
        System::Threading::{GetStartupInfoW, STARTF_USESHOWWINDOW, STARTUPINFOW},
        UI::WindowsAndMessaging::{SW_SHOWNA, SW_SHOWNOACTIVATE},
    };

    let mut startup = STARTUPINFOW::default();
    // SAFETY: the buffer receives this process's Windows startup settings.
    unsafe { GetStartupInfoW(&mut startup) };
    startup.dwFlags & STARTF_USESHOWWINDOW == 0
        || !matches!(
            i32::from(startup.wShowWindow),
            SW_SHOWNOACTIVATE | SW_SHOWNA
        )
}

/// Run the Studio window on its process's main thread.
///
/// The caller has already removed the executable name and the mode switch.
pub fn run_cli(args: impl IntoIterator<Item = String>) {
    let mut args = args.into_iter().peekable();
    if let Some(kind) = args
        .peek()
        .and_then(|arg| hevc::NativeFormat::for_probe(arg))
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetErrorMode, SEM_NOGPFAULTERRORBOX, SetErrorMode,
        };
        // SAFETY: Only the disposable driver probe's own error-reporting mode changes.
        unsafe { SetErrorMode(GetErrorMode() | SEM_NOGPFAULTERRORBOX) };
        let ready = std::thread::spawn(move || hevc::probe_available(kind))
            .join()
            .unwrap_or(false);
        std::process::exit(i32::from(!ready));
    }
    let locale = locale::StudioLocale::selected();
    if let Err(e) = run(args, &locale) {
        rfd::MessageDialog::new()
            .set_title(locale.text("互 · 高级共享"))
            .set_description(e.to_string())
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
}
fn run(
    mut args: impl Iterator<Item = String>,
    locale: &locale::StudioLocale,
) -> Result<(), Box<dyn Error>> {
    let mut options = HashMap::new();
    while let Some(key) = args.next() {
        options.insert(key, args.next().ok_or(locale.text("参数缺少值"))?);
    }
    let fixed_defaults = if options
        .get("--density")
        .is_some_and(|v| v == "fixed-window")
    {
        let defaults = FixedWindowSize::default();
        Some(
            FixedWindowSize::from_dimensions(
                options
                    .get("--content-width")
                    .map_or(&defaults.width.to_string(), String::as_str),
                options
                    .get("--content-height")
                    .map_or(&defaults.height.to_string(), String::as_str),
            )
            .ok_or(locale.text("请输入 640 × 480 至 16384 × 16384 像素的内容区尺寸。"))?,
        )
    } else {
        None
    };
    let report = options.get("--login-report").is_some_and(|v| v == "1");
    let signal = move |msg: &str| {
        if report {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "HU:{msg}");
            let _ = out.flush();
        }
    };
    let mut signin: Option<SignIn> = None;
    if options.get("--credentials-stdin").is_some_and(|s| s == "1") {
        let mut input = Zeroizing::new(Vec::new());
        std::io::stdin()
            .lock()
            .take(16385)
            .read_to_end(&mut input)
            .map_err(|_| locale.text("无法读取账户信息"))?;
        if input.len() > 16384 {
            return Err(locale.text("账户信息过长").into());
        }
        signin = Some(serde_json::from_slice(&input).map_err(|_| locale.text("无法读取账户信息"))?);
    }
    let host = options
        .get("--host")
        .ok_or(locale.text("请从互的连接页面打开高级共享。"))?
        .trim_matches(['[', ']']);
    let port: u16 = options
        .get("--port")
        .map(String::as_str)
        .unwrap_or("5900")
        .parse()
        .map_err(|_| locale.text("请输入有效的 Mac 端口。"))?;
    let tunnel = if let Some(ssh) = options.get("--ssh-host") {
        if let Some(mac) = options.get("--wake-mac")
            && ard_links::wake(mac).is_ok()
        {
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
        let config = ard_links::SshConfig {
            host: ssh.clone(),
            port: options
                .get("--ssh-port")
                .map(String::as_str)
                .unwrap_or("22")
                .parse()
                .map_err(|_| locale.text("请输入有效的 SSH 端口。"))?,
            user: options
                .get("--ssh-user")
                .ok_or(locale.text("请输入 SSH 用户名"))?
                .clone(),
            identity: options
                .get("--ssh-key")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            rfb_port: port,
        };
        Some(
            ard_links::Tunnel::open(&config)
                .map_err(|error| locale.error("无法打开 SSH 隧道：{error}", error))?,
        )
    } else {
        None
    };
    let fallback = options
        .get("--fallback-host")
        .zip(options.get("--fallback-port"))
        .map(|(h, p)| p.parse::<u16>().map(|port| (h.clone(), port)))
        .transpose()?;
    let wake = options.get("--wake-mac").cloned();
    let mac = match &tunnel {
        Some(t) => bridge::Target::Fixed(SocketAddr::from(([127, 0, 0, 1], t.port()))),
        None if fallback.is_none()
            && wake.is_none()
            && host.parse::<std::net::IpAddr>().is_ok() =>
        {
            bridge::Target::Fixed(SocketAddr::new(host.parse()?, port))
        }
        None => bridge::Target::Direct {
            host: host.to_owned(),
            port,
            discovered: options.get("--discovery-ip").and_then(|ip| ip.parse().ok()),
            fallback,
            wake,
        },
    };
    let reduced_color = tunnel.is_some()
        || host.parse().is_ok_and(ard_links::prefers_reduced_color)
        || options
            .get("--reduced-color")
            .is_some_and(|value| value == "1");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let read_only = options.get("--view-only").is_some_and(|value| value == "1")
        || options
            .get("--consent")
            .is_some_and(|value| value == "observe");
    let events = EventLoopBuilder::<StudioEvent>::with_user_event().build();
    let proxy = events.create_proxy();
    let awake_events = proxy.clone();
    let awake_config = (tunnel.is_none()
        && options.get("--session").is_some_and(|v| v == "highperf")
        && options.get("--keep-awake").is_some_and(|v| v == "1"))
    .then(|| {
        let username = options.get("--awake-user").cloned().unwrap_or_default();
        let password = signin
            .as_ref()
            .filter(|s| s.username == username)
            .map(|s| Zeroizing::new(s.password.clone()));
        (host.to_owned(), username, password)
    });
    let shared = hevc_shared::Broker::new(proxy.clone());
    let image = image::load_from_memory_with_format(
        include_bytes!("../../../vendor/viewer/perchdesk.png"),
        image::ImageFormat::Png,
    )?
    .into_rgba8();
    let (width, height) = image.dimensions();
    let icon = Icon::from_rgba(image.into_raw(), width, height)?;
    let machine = MachineKey::new(host, port);
    let mut windows = window_size::ViewerWindows::new(machine);
    let mut fixed_window = fixed_defaults
        .filter(|_| {
            options.get("--autostart").is_some_and(|v| v == "1")
                && !options.get("--session").is_some_and(|v| v == "share")
                && !options
                    .get("--consent")
                    .is_some_and(|v| v == "control" || v == "observe")
        })
        .map(FixedWindow::before_page_load);
    let focus_on_launch = focus_on_launch();
    let builder = WindowBuilder::new()
        .with_focused(focus_on_launch)
        .with_title(locale.text("互 · 高级共享"))
        .with_window_icon(Some(icon.clone()))
        .with_taskbar_icon(Some(icon))
        // Tao performs all eight border hit tests for a frameless window
        // without the system's invisible shadow insets.
        .with_undecorated_shadow(false)
        .with_decorations(false);
    let geometry = windows.geometry(fixed_window, 0);
    let mut builder = builder.with_inner_size(PhysicalSize::<u32>::from(geometry.client));
    if let Some(position) = geometry.position {
        builder = builder.with_position(PhysicalPosition::<i32>::from(position));
    }
    if fixed_window.is_none() {
        builder = builder.with_min_inner_size(window_size::MINIMUM);
    }
    // Tao uses the system default if the upper left corner falls in a gap
    // between monitors. Correct that before showing a restored window. Let
    // Tao handle the first show itself for explicit no-activation launches.
    let defer_show = focus_on_launch && geometry.position.is_some();
    let window = Rc::new(builder.with_visible(!defer_show).build(&events)?);
    if geometry.position.is_some() {
        window_size::apply_bounds(&window, geometry);
    }
    if defer_show {
        window.set_visible(true);
    }
    // Maximizing a hidden window makes Windows restore its creation position
    // instead of the corrected bounds above.
    if geometry.maximized {
        window.set_maximized(true);
    }
    windows
        .active(fixed_window.is_some())
        .restored(window.hwnd());
    let clipboard_owner = window.hwnd();
    let gpu_mode = options.get("--native-gpu").map(String::as_str);
    let auto_gpu = gpu_mode == Some("auto")
        && tunnel.is_none()
        && options.get("--session").is_some_and(|v| v == "highperf");
    let native_gpu = gpu_mode == Some("1") || auto_gpu;
    let presentation = native_gpu.then(|| hevc::gpu::WindowSurface::new(clipboard_owner));
    let media_mode = if tunnel.is_some() {
        bridge::MediaMode::Disabled
    } else if signin.is_some()
        && options.get("--autostart").is_some_and(|v| v == "1")
        && options.get("--session").is_some_and(|v| v == "highperf")
        && !options.contains_key("--consent")
    {
        bridge::MediaMode::AutoStart {
            probe_hevc: !options
                .get("--codec")
                .is_some_and(|v| v.eq_ignore_ascii_case("h264")),
        }
    } else {
        bridge::MediaMode::Available
    };
    let prefix = runtime
        .block_on(bridge::start(
            mac,
            if tunnel.is_none() {
                Some(ard_core::identity::HostIdentity::for_endpoint(host, port)?)
            } else {
                None
            },
            media_mode,
            !read_only,
            clipboard_owner,
            shared.clone(),
            presentation.clone(),
        ))
        .map_err(|error| locale.error("无法打开高级共享：{error}", error))?;
    let mut url = url::Url::parse(&format!("{prefix}start.html"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("mac", host);
        if awake_config.is_some() {
            q.append_pair("keepAwake", "1");
        }
        if tunnel.is_some() {
            q.append_pair("ssh", "1");
        }
        if reduced_color {
            q.append_pair("reducedColor", "1");
        }
        if let Some(size) = fixed_defaults {
            q.append_pair("contentWidth", &size.width.to_string());
            q.append_pair("contentHeight", &size.height.to_string());
        }
        for (cli, param) in [
            ("--consent", "consent"),
            ("--requester", "requester"),
            ("--session", "session"),
            ("--density", "density"),
            ("--codec", "codec"),
            ("--autostart", "start"),
            ("--view-only", "readOnly"),
            ("--clipboard", "clipboard"),
            ("--clipboard-to-mac", "clipboardToMac"),
            ("--clipboard-to-windows", "clipboardToWindows"),
            ("--ctrl-command", "ctrlCommand"),
            ("--modifier-layout", "modifierLayout"),
            ("--reconnect", "reconnect"),
        ] {
            if let Some(v) = options.get(cli) {
                q.append_pair(param, v);
            }
        }
    }
    let blob_origin = format!("blob:{}/", url.origin().ascii_serialization());
    let profile = PathBuf::from(
        std::env::var_os("LOCALAPPDATA").ok_or(locale.text("无法定位 Windows 用户目录"))?,
    )
    .join("PerchDesk")
    .join("WebView");
    let preferences = profile.with_file_name("studio-controls.json");
    let appearance_path = profile.with_file_name(appearance::FILE);
    let appearance_proxy = proxy.clone();
    let appearance_watch = appearance::watch(appearance_path.clone(), move |value| {
        let _ = appearance_proxy.send_event(StudioEvent::Appearance(value));
    })
    .ok();
    let mut appearance = appearance::load(&appearance_path).unwrap_or_default();
    let scheme = color_scheme(appearance);
    let initial = settings::load(&preferences);
    let session_page = format!("{prefix}ard.html?");
    let settings_page = format!("{prefix}start.html");
    let mut clipboard = clipboard::Clipboard::new(clipboard_owner);
    #[cfg(feature = "qa")]
    let observe_clipboard = options
        .get("--qa-clipboard-observer")
        .is_some_and(|value| value == "1");
    let js_locale = serde_json::to_string(locale)?;
    let initial_script = format!(
        "window.macdeskSettings = {initial}; window.perchDeskLocale = {js_locale}; window.perchDeskColorScheme = '{scheme}'; window.perchDeskNativePresentation = {native_gpu}; window.perchDeskNativeWideOnly = {auto_gpu};"
    );
    let save_title = locale.text("另存到 Windows").to_owned();
    let settings_error = locale.text("无法保存输入设置：{error}").to_owned();
    #[cfg(feature = "qa")]
    let initial_script = {
        let trace = options.get("--qa-stripe-trace").is_some_and(|v| v == "1");
        format!(
            "{initial_script} window.perchDeskQaObserveClipboard = {observe_clipboard}; window.huStripeTrace = {trace};"
        )
    };
    let mut context = wry::WebContext::new(Some(profile));
    let navigation_prefix = prefix.clone();
    let navigation_presentation = presentation.clone();
    let navigation_events = proxy.clone();
    let cancelled = proxy.clone();
    let completed = proxy.clone();
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_focused(focus_on_launch)
        .with_url(url.as_str())
        .with_initialization_script(initial_script)
        .with_devtools(false)
        .with_incognito(true)
        .with_general_autofill_enabled(false)
        .with_browser_accelerator_keys(false)
        .with_clipboard(true)
        .with_navigation_handler(move |u| {
            if !u.starts_with(&navigation_prefix) {
                return false;
            }
            shared.navigating();
            let _ = navigation_events.send_event(StudioEvent::Action("virtual-awake-off".into()));
            if let Some(presentation) = &navigation_presentation {
                presentation.navigating();
            }
            true
        })
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_download_started_handler(move |u, path| {
            if !u.starts_with(&blob_origin) {
                return false;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Mac-file");
            if let Some(chosen) = rfd::FileDialog::new()
                .set_title(&save_title)
                .set_file_name(name)
                .save_file()
            {
                *path = chosen;
                true
            } else {
                let _ = cancelled.send_event(StudioEvent::DownloadResult(u, "cancelled"));
                false
            }
        })
        .with_download_completed_handler(move |url, _path, success| {
            let status = if success { "saved" } else { "failed" };
            let _ = completed.send_event(StudioEvent::DownloadResult(url, status));
        })
        .with_ipc_handler(move |msg| {
            if msg.body().starts_with("fixed-window:")
                && !msg
                    .uri()
                    .to_string()
                    .strip_prefix(&settings_page)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('?'))
            {
                return;
            }
            if msg.body().starts_with("text-clipboard:")
                && (read_only || !msg.uri().to_string().starts_with(&session_page))
            {
                return;
            }
            if matches!(
                msg.body().as_str(),
                "virtual-display-ended"
                    | "virtual-awake-on"
                    | "virtual-awake-off"
                    | "signin"
                    | "virtual-display-requested"
                    | "login-confirmed"
                    | "login-manual"
            ) && !msg.uri().to_string().starts_with(&session_page)
            {
                return;
            }
            let _ = proxy.send_event(StudioEvent::Action(msg.into_body()));
        })
        .build(&*window)?;
    signal(&format!("WINDOW:{clipboard_owner}"));
    let mut submitted = false;
    let mut mini: Option<MiniRestore> = None;
    let mut awake_lease = None;
    let mut awake_generation = 0u64;
    let mut dpi = FixedDpi::new(window.scale_factor());
    let mut maximized = window.is_maximized();
    events.run(move |event, _, flow| {
        let _keep = (&view, &runtime, &tunnel, &appearance_watch);
        *flow = ControlFlow::Wait;
        let normal_fixed = || fixed_window.filter(|_| {
            mini.is_none() && window.fullscreen().is_none()
                && !window.is_minimized() && !window.is_maximized()
        });
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                drop(awake_lease.take());
                windows.save(&window, fixed_window, mini.is_some());
                if let Some(presentation) = &presentation {
                    presentation.navigating();
                }
                *flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_) | WindowEvent::Moved(_),
                ..
            } => {
                windows.observe(&window, fixed_window, mini.is_some());
                // Also cover native maximize/restore (Win+Up, Snap, double click).
                let current = window.is_maximized();
                if maximized != current {
                    maximized = current;
                    let _ = view.evaluate_script(&format!(
                        "document.documentElement.classList.toggle('deskMaximized', {maximized});"
                    ));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::ScaleFactorChanged { scale_factor, new_inner_size },
                ..
            } => {
                if let Some(size) = dpi.changed(
                    scale_factor, window.scale_factor(), normal_fixed(), window.inner_size(),
                ) {
                    *new_inner_size = size;
                }
            }
            Event::UserEvent(StudioEvent::Appearance(value)) => {
                if appearance != value {
                    appearance = value;
                    update_appearance(&view, appearance);
                }
            }
            Event::UserEvent(StudioEvent::DownloadResult(url, status)) => {
                // Return only the originating blob identifier and outcome, never the local path.
                if let Ok(url) = serde_json::to_string(&url) {
                    let _ = view.evaluate_script(&format!("window.huDownloadResult?.({url},'{status}')"));
                }
            }
            Event::UserEvent(StudioEvent::HevcShared(request)) => request.complete(&view, &prefix),
            Event::UserEvent(StudioEvent::KeepAwakeStatus(id, status)) => {
                if awake_lease.is_some() && id == awake_generation {
                    match status {
                        keep_awake::Status::Active => { let _ = view.evaluate_script("window.huKeepAwakeReady?.()"); }
                        keep_awake::Status::Failed(reason) => show_awake_failure(&view, reason),
                    }
                }
            }
            Event::UserEvent(StudioEvent::Action(action)) => match action.as_str() {
                "virtual-awake-on" => {
                    if awake_lease.is_none() && let Some((host, user, password)) = &awake_config {
                        awake_generation += 1;
                        let id = awake_generation;
                        let events = awake_events.clone();
                        match keep_awake::KeepAwake::start(host, 22, user,
                            password.as_ref().map(|s| s.as_str()), move |status| {
                                let _ = events.send_event(StudioEvent::KeepAwakeStatus(id, status));
                            }) {
                            Ok(lease) => awake_lease = Some(lease),
                            Err(_) => show_awake_failure(&view, keep_awake::Failure::Connection),
                        }
                    }
                }
                "virtual-awake-off" => drop(awake_lease.take()),
                "close" | "virtual-display-ended" => {
                    drop(awake_lease.take());
                    windows.save(&window, fixed_window, mini.is_some());
                    if let Some(presentation) = &presentation {
                        presentation.navigating();
                    }
                    *flow = ControlFlow::Exit;
                }
                "virtual-display-requested" if submitted=>signal("DISPLAY"),
                "login-confirmed" if submitted=>{submitted=false;signal("AUTHENTICATED");}
                "login-manual"=>{submitted=false;signal("MANUAL");}
                "signin" => {
                    if let Some(value)=signin.take()
                        && let Ok(data)=serde_json::to_string(&value) {
                            let data=Zeroizing::new(data);
                            let script=Zeroizing::new(format!("(()=>{{if(!document.querySelector('#noVNC_credentials_dlg.noVNC_open'))return;const v={};document.querySelector('#noVNC_username_input').value=v.username;document.querySelector('#noVNC_password_input').value=v.password;window.huSubmitting=true;try{{document.querySelector('#noVNC_credentials_button').click();}}finally{{window.huSubmitting=false;}}}})()",data.as_str()));
                            submitted=view.evaluate_script(&script).is_ok();
                            signal("LOGIN");
                    }
                }
                "keyboard" => {
                    if let Some(root) = std::env::var_os("SystemRoot") {
                        let _ = std::process::Command::new(
                            PathBuf::from(root).join("System32").join("osk.exe"),
                        )
                        .spawn();
                    }
                }
                value if value.starts_with("text-clipboard:") => {
                    #[cfg(feature = "qa")]
                    if observe_clipboard {
                        clipboard::observe(&view, &value[15..]);
                        return;
                    }
                    clipboard.handle(&view, &value[15..]);
                }
                value if value.starts_with("prefs:") => {
                    if let Err(err) = settings::save(&preferences, &value[6..]) {
                        rfd::MessageDialog::new()
                            .set_title("互")
                            .set_description(settings_error.replace("{error}", &err.to_string()))
                            .show();
                    }
                }
                "drag" => {
                    let _ = window.drag_window();
                }
                request if request.starts_with("resize:") => {
                    if window.fullscreen().is_none() && !window.is_maximized()
                        && let Some(direction) = window_size::resize_direction(&request[7..])
                    {
                        let _ = window.drag_resize_window(direction);
                    }
                }
                "fixed-window:reset" => {
                    if fixed_window.is_some() {
                        windows.save(&window, fixed_window, mini.is_some());
                        fixed_window = None;
                        window.set_min_inner_size(Some(window_size::MINIMUM));
                        if window.fullscreen().is_none() {
                            windows.restore(&window, None);
                        }
                        dpi = FixedDpi::new(window.scale_factor());
                    }
                }
                request if request.starts_with("fixed-window:") => {
                    let requested = FixedWindow::parse(&request[13..]);
                    let applied = requested.is_some_and(|target| {
                        windows.save(&window, fixed_window, mini.is_some());
                        window.set_fullscreen(None);
                        window.set_maximized(false);
                        if fixed_window.is_none() {
                            windows.restore(&window, Some(target));
                        }
                        if target.apply(&window) {
                            fixed_window = Some(target);
                            windows.active(true).restored(window.hwnd());
                            return true;
                        }
                        fixed_window = None;
                        window.set_min_inner_size(Some(window_size::MINIMUM));
                        windows.restore(&window, None);
                        false
                    });
                    let scale = window.scale_factor();
                    dpi = FixedDpi::new(scale);
                    let _ = view.evaluate_script(&format!(
                        "window.dispatchEvent(new CustomEvent('deskfixedready', {{detail:{{applied:{applied},scale:{scale}}}}}));"
                    ));
                }
                "minimize" => window.set_minimized(true),
                "maximize" if window.fullscreen().is_none() => {
                    window.set_maximized(!window.is_maximized());
                }
                "fullscreen" | "window-state" => {
                    if action == "fullscreen" {
                        windows.toggle_fullscreen(&window, fixed_window, mini.is_some());
                        dpi = FixedDpi::new(window.scale_factor());
                    }
                    let fullscreen = window.fullscreen().is_some();
                    maximized = window.is_maximized();
                    let _ = view.evaluate_script(&format!(
                        "document.documentElement.classList.toggle('deskMaximized', {maximized});\
                        document.documentElement.classList.toggle('deskFullscreen', {fullscreen});\
                        document.getElementById('deskFullscreenButton')?.setAttribute('aria-pressed', '{fullscreen}');"
                    ));
                    if action == "window-state" {
                        // Both the setup and session pages request state on load.
                        update_appearance(&view, appearance);
                        if let Some(saved) = &mini {
                            notify_mini_state(&view, true, saved.size.to_logical(window.scale_factor()));
                        }
                    }
                }
                "mini" if window.fullscreen().is_some() => {
                    // F11 can reach Tao before the WebView sees deskFullscreen.
                    // Acknowledge the actual state so its optimistic mini request
                    // cannot leave remote resizing suspended after fullscreen.
                    let size = mini.as_ref().map_or_else(|| window.inner_size(), |saved| saved.size);
                    notify_mini_state(&view, mini.is_some(), size.to_logical(window.scale_factor()));
                }
                "mini" => {
                    if mini.take().is_some() {
                        window.set_always_on_top(false);
                        windows.restore_from_mini(&window, fixed_window);
                        notify_mini_state(&view, false, window.inner_size().to_logical(window.scale_factor()));
                    } else {
                        windows.save(&window, fixed_window, false);
                        let size = window.inner_size();
                        mini = Some(MiniRestore { size });
                        notify_mini_state(&view, true, size.to_logical(window.scale_factor()));
                        windows.enter_mini(&window, fixed_window);
                    }
                    dpi = FixedDpi::new(window.scale_factor());
                }
                _ => {}
            },
            Event::RedrawEventsCleared => {
                if let Some(size) = dpi.correction() && normal_fixed().is_some() {
                    FixedWindow::correct_normal_size(&window, size);
                }
                if let Some(deadline) = windows.active(fixed_window.is_some()).settle() {
                    *flow = ControlFlow::WaitUntil(deadline);
                }
            }
            _ => {}
        }
    })
}

struct MiniRestore {
    size: PhysicalSize<u32>,
}

fn notify_mini_state(view: &wry::WebView, active: bool, normal: LogicalSize<f64>) {
    let _ = view.evaluate_script(&format!(
        "window.dispatchEvent(new CustomEvent('deskministate', {{detail:{{active:{active},normalWidth:{},normalHeight:{}}}}}));",
        normal.width, normal.height,
    ));
}
