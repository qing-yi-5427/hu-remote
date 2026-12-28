//! Startup, cancellation and authentication acknowledgements for a Studio child.
use crate::i18n::{t, tf};
use eframe::egui;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub(super) struct StudioLaunch {
    pub(super) command: Command,
    pub(super) host: String,
    pub(super) credentials: Option<Zeroizing<Vec<u8>>>,
    pub(super) local_video: bool,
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

    #[cfg(test)]
    pub(super) fn open(self) -> Result<(), String> {
        self.monitor(None)
    }

    pub(super) fn monitor(mut self, progress: Option<StudioProgress>) -> Result<(), String> {
        if progress.is_some() {
            self.command
                .args(["--login-report", "1"])
                .stdout(Stdio::piped());
        }
        self.command.arg("--host").arg(&self.host);
        let mut child = self.spawn()?;
        let mut signals = studio_signals(&mut child);
        let mut authenticated = false;
        let mut handle = None;
        let mut closing = None;
        // A driver may pass the isolated probe and fault on the first real
        // decode surface. Retry a startup access violation once without NVDEC.
        // A normal close (including a cancelled login) must never reconnect.
        let window = if self.local_video {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(220)
        };
        let mut started = std::time::Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(110));
            if let Some(progress) = &progress {
                let cancelled =
                    !authenticated && progress.cancel.load(std::sync::atomic::Ordering::Acquire);
                for signal in signals.try_iter() {
                    match signal.as_str() {
                        signal if signal.starts_with("HU:WINDOW:") => {
                            handle = signal[10..].parse::<isize>().ok();
                            progress.phase("正在连接 Mac…");
                        }
                        "HU:LOGIN" => progress.phase("正在验证账户…"),
                        "HU:DISPLAY" if !authenticated => progress.phase("Mac 正在准备虚拟屏…"),
                        "HU:AUTHENTICATED" if !authenticated && !cancelled => {
                            authenticated = true;
                            let _ = progress.login.send(true);
                            progress.phase("已验证，正在打开画面…");
                        }
                        "HU:MANUAL" if !cancelled => return Ok(()),
                        _ => {}
                    }
                }
                if cancelled {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
                    };
                    if child.try_wait().is_ok_and(|s| s.is_some()) {
                        return Ok(());
                    }
                    let since = closing.get_or_insert_with(Instant::now);
                    if let Some(handle) = handle.take() {
                        let mut pid = 0;
                        // The child owns this top-level window. Let it drop its SSH tunnel.
                        unsafe {
                            GetWindowThreadProcessId(handle as _, &mut pid);
                            if pid == child.id() {
                                PostMessageW(handle as _, WM_CLOSE, 0, 0);
                            }
                        }
                    }
                    if since.elapsed() >= Duration::from_secs(8) {
                        child.kill().map_err(|e| e.to_string())?;
                        let _ = child.wait();
                        return Ok(());
                    }
                    continue;
                }
            }
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                if status.success() {
                    return Ok(());
                }
                if self.local_video && status.code().map(|n| n as u32) == Some(0xc0000005) {
                    self.local_video = false;
                    // Preserve v0.3.5's fallback in the comparison build. Native
                    // Auto chooses AVC without NVDEC. Explicit HEVC must use
                    // software 4:4:4 or ask the user before changing codec.
                    #[cfg(feature = "legacy")]
                    self.command.args(["--codec", "h264"]);
                    self.command
                        .env("HU_REMOTE_DISABLE_NVDEC", "1")
                        .args(["--native-gpu", "0"]);
                    child = self.spawn()?;
                    handle = None;
                    signals = studio_signals(&mut child);
                    started = Instant::now();
                    continue;
                }
                return Err(tf("屏幕共享进程已退出（{}）。", &[&status]));
            }
            let observing = progress.is_some() && !authenticated && self.credentials.is_some();
            if started.elapsed() >= Duration::from_secs(55) && observing {
                return Err(t("未收到登录确认，未自动保存密码。请查看会话窗口。").into());
            }
            if started.elapsed() >= window && !observing {
                break;
            }
        }
        Ok(())
    }
}

pub(super) struct StudioProgress {
    pub(super) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) login: mpsc::Sender<bool>,
    pub(super) phases: mpsc::Sender<&'static str>,
    pub(super) ctx: egui::Context,
}
impl StudioProgress {
    fn phase(&self, text: &'static str) {
        let _ = self.phases.send(text);
        self.ctx.request_repaint();
    }
}

// A fresh anonymous pipe binds each acknowledgement to its child process.
fn studio_signals(child: &mut std::process::Child) -> Receiver<String> {
    use std::io::{BufRead, BufReader};
    let (tx, rx) = mpsc::channel();
    if let Some(output) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let done = matches!(line.as_str(), "HU:AUTHENTICATED" | "HU:MANUAL");
                if tx.send(line).is_err() || done {
                    break;
                }
            }
        });
    }
    rx
}
