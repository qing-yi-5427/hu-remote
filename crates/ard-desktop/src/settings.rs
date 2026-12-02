use std::sync::{Arc, mpsc::Receiver};

use eframe::egui::{self, Ui};
use tempfile::TempPath;

use crate::i18n::{t, tf};
use crate::theme::{self, DANGER};
use crate::updates::{self, DownloadCancellation, Release, UpdateError};
use crate::{background, poll_background, update_install};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
pub struct Settings {
    update: Update,
    close_pending: bool,
}

type CheckResult = Result<Option<Release>, UpdateError>;

enum DownloadOutcome {
    Ready(Release, TempPath),
    Failed(Release, UpdateError),
}

enum InstallOutcome {
    Restart,
    /// 安装助手仍以字符串报告失败原因（见 `update_install`）。
    Failed(Release, String),
}

#[derive(Default)]
enum Update {
    #[default]
    Idle,
    Checking(Receiver<CheckResult>),
    Current,
    Available(Release),
    CheckFailed(UpdateError),
    Interrupted,
    Downloading {
        version: String,
        cancellation: Arc<DownloadCancellation>,
        result: Receiver<Result<DownloadOutcome, UpdateError>>,
    },
    HandingOff {
        version: String,
        result: Receiver<Result<InstallOutcome, String>>,
    },
    InstallFailed(Release, String),
    Restarting,
    Closing,
}

#[derive(Clone, Copy, Default)]
pub enum Action {
    #[default]
    None,
    Check,
    Install,
}

#[derive(Default)]
pub struct View {
    pub action: Action,
    #[cfg(feature = "qa")]
    pub entry_visible: bool,
    #[cfg(feature = "qa")]
    pub check_visible: bool,
    #[cfg(feature = "qa")]
    pub install_visible: bool,
}

impl Settings {
    pub fn interrupted(&mut self) {
        self.update = Update::Interrupted;
    }

    pub fn defer_close(&mut self) -> bool {
        let pending = matches!(
            self.update,
            Update::Downloading { .. } | Update::HandingOff { .. }
        );
        if !self.close_pending
            && let Update::Downloading { cancellation, .. } = &self.update
        {
            cancellation.cancel();
        }
        self.close_pending |= pending;
        pending
    }

    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let next = match &self.update {
            Update::Checking(result) => match poll_background(result) {
                Some(Ok(Some(release))) => Update::Available(release),
                Some(Ok(None)) => Update::Current,
                Some(Err(error)) => Update::CheckFailed(error),
                None => return false,
            },
            Update::Downloading { result, .. } => match poll_background(result) {
                // Drop the download and its temporary file when the user has asked to close.
                Some(_) if self.close_pending => Update::Closing,
                Some(Ok(DownloadOutcome::Ready(release, candidate))) => {
                    let version = release.version.clone();
                    let result = background(ctx, move || {
                        Ok(
                            match update_install::install(candidate, &release.checksum()) {
                                Ok(()) => InstallOutcome::Restart,
                                Err(error) => InstallOutcome::Failed(release, error),
                            },
                        )
                    });
                    Update::HandingOff { version, result }
                }
                Some(Ok(DownloadOutcome::Failed(release, error))) => {
                    Update::InstallFailed(release, error.to_string())
                }
                Some(Err(error)) => Update::CheckFailed(error),
                None => return false,
            },
            Update::HandingOff { result, .. } => match poll_background(result) {
                Some(Ok(InstallOutcome::Restart)) => Update::Restarting,
                Some(_) if self.close_pending => Update::Closing,
                Some(Ok(InstallOutcome::Failed(release, error))) => {
                    Update::InstallFailed(release, error)
                }
                Some(Err(error)) => Update::CheckFailed(UpdateError::Background(error)),
                None => return false,
            },
            _ => return false,
        };
        let close = matches!(next, Update::Restarting | Update::Closing);
        self.update = next;
        close
    }

    pub fn check(&mut self, ctx: &egui::Context) {
        if matches!(
            self.update,
            Update::Idle
                | Update::Current
                | Update::Available(_)
                | Update::CheckFailed(_)
                | Update::Interrupted
                | Update::InstallFailed(_, _)
        ) {
            self.update = Update::Checking(background(ctx, updates::check));
        }
    }

    pub fn install(&mut self, ctx: &egui::Context) {
        if !matches!(
            self.update,
            Update::Available(_) | Update::InstallFailed(_, _)
        ) {
            return;
        }
        let release = match std::mem::take(&mut self.update) {
            Update::Available(release) | Update::InstallFailed(release, _) => release,
            _ => unreachable!(),
        };
        let version = release.version.clone();
        let cancellation = Arc::new(DownloadCancellation::default());
        let worker_cancellation = cancellation.clone();
        let result = background(ctx, move || {
            Ok::<_, UpdateError>(match updates::download(&release, &worker_cancellation) {
                Ok(candidate) => DownloadOutcome::Ready(release, candidate),
                Err(error) => DownloadOutcome::Failed(release, error),
            })
        });
        self.update = Update::Downloading {
            version,
            cancellation,
            result,
        };
    }

    pub fn can_leave(&self) -> bool {
        !matches!(
            self.update,
            Update::Downloading { .. }
                | Update::HandingOff { .. }
                | Update::Restarting
                | Update::Closing
        )
    }

    pub fn show(&self, ui: &mut Ui, can_start: bool) -> View {
        theme::hint(ui, tf("当前版本 {}", &[&VERSION]));
        let (description, caption, action, busy) = match &self.update {
            Update::Idle => (String::new(), t("检查更新"), Action::Check, false),
            Update::Checking(_) => (
                t("正在检查更新…").into(),
                t("检查更新"),
                Action::Check,
                true,
            ),
            Update::Current => (
                t("已是最新版本。").into(),
                t("检查更新"),
                Action::Check,
                false,
            ),
            Update::Available(release) => (
                tf("发现新版本 {}", &[&release.version]),
                t("立即更新"),
                Action::Install,
                false,
            ),
            Update::CheckFailed(_) => (t("检查更新失败。").into(), t("重试"), Action::Check, false),
            Update::Interrupted => (
                t("更新未完成，当前版本可以继续使用。").into(),
                t("检查更新"),
                Action::Check,
                false,
            ),
            Update::Downloading { version, .. } => (
                if self.close_pending {
                    t("正在取消下载…").into()
                } else {
                    tf("正在下载更新 {}…", &[version])
                },
                t("立即更新"),
                Action::Install,
                true,
            ),
            Update::HandingOff { version, .. } => (
                tf("正在准备安装 {}…", &[version]),
                t("立即更新"),
                Action::Install,
                true,
            ),
            Update::InstallFailed(release, _) => (
                tf("无法更新至版本 {}。", &[&release.version]),
                t("重试"),
                Action::Install,
                false,
            ),
            Update::Restarting | Update::Closing => (
                t("正在关闭并重新启动…").into(),
                t("立即更新"),
                Action::Install,
                true,
            ),
        };
        if !description.is_empty() {
            ui.horizontal(|ui| {
                if busy {
                    ui.spinner();
                }
                ui.add(egui::Label::new(egui::RichText::new(description).size(13.0)).wrap());
            });
        }
        if let Update::CheckFailed(error) = &self.update
            && let Some(message) = check_detail(error)
        {
            ui.add(
                egui::Label::new(egui::RichText::new(t(message)).size(13.0).color(DANGER))
                    .wrap()
                    .selectable(true),
            );
        }
        if let Update::InstallFailed(_, error) = &self.update
            && let Some(message) = install_detail(error)
        {
            ui.add(
                egui::Label::new(egui::RichText::new(t(message)).size(13.0).color(DANGER))
                    .wrap()
                    .selectable(true),
            );
        }
        let button = ui
            .add_enabled_ui(can_start && !busy, |ui| theme::button(ui, caption, false))
            .inner;
        #[cfg(feature = "qa")]
        let entry_visible = ui.clip_rect().contains_rect(button.rect);
        View {
            action: if button.clicked() {
                action
            } else {
                Action::None
            },
            #[cfg(feature = "qa")]
            entry_visible,
            #[cfg(feature = "qa")]
            check_visible: entry_visible && button.enabled() && matches!(action, Action::Check),
            #[cfg(feature = "qa")]
            install_visible: entry_visible && button.enabled() && matches!(action, Action::Install),
        }
    }

    #[cfg(feature = "qa")]
    pub fn phase(&self) -> (&'static str, Option<&str>) {
        match &self.update {
            Update::Idle => ("idle", None),
            Update::Checking(_) => ("checking", None),
            Update::Current => ("current", None),
            Update::Available(release) => ("available", Some(&release.version)),
            Update::Downloading { version, .. } => ("downloading", Some(version)),
            Update::HandingOff { version, .. } => ("installing", Some(version)),
            Update::CheckFailed(_) => ("check_failed", None),
            Update::Interrupted => ("interrupted", None),
            Update::InstallFailed(release, _) => ("update_failed", Some(&release.version)),
            Update::Restarting => ("restarting", None),
            Update::Closing => ("closing", None),
        }
    }
}

/// 检查/下载失败的本地化说明，按错误变体匹配，不再比对英文原文。
fn check_detail(error: &UpdateError) -> Option<&'static str> {
    match error {
        UpdateError::CurlConnect => Some("无法连接官方更新服务。"),
        UpdateError::CurlTimeout => Some("连接更新服务超时，请重试。"),
        UpdateError::CurlRefused => Some("暂时无法从 GitHub 获取更新。"),
        UpdateError::CurlTls => Some("无法验证与更新服务的安全连接。"),
        UpdateError::DownloadChecksum | UpdateError::DownloadSize | UpdateError::DownloadTooLarge => {
            Some("更新文件校验失败。")
        }
        // 后台通道转述的字符串来自安装助手，沿用它的本地化规则。
        UpdateError::Background(message) => install_detail(message),
        _ => None,
    }
}

/// 安装助手的失败说明：它仍以字符串报告原因，暂无枚举可用。
fn install_detail(error: &str) -> Option<&'static str> {
    match error {
        "更新文件的 SHA-256 无效。" => Some("更新文件校验失败。"),
        "请关闭其他互窗口和高级会话后再次更新。" => {
            Some("请关闭其他互窗口和高级会话后再次更新。")
        }
        "更新助手未能准备就绪。" => Some("更新助手未能准备就绪。"),
        _ if error.starts_with("Could not create an update file in the application folder:") => {
            Some("程序所在文件夹必须可写。")
        }
        _ if error.starts_with("无法启动更新助手。") => Some("无法启动更新助手。"),
        _ if error.starts_with("无法移交更新文件。") => Some("无法移交更新文件。"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn an_in_flight_check_cannot_start_again() {
        let (sender, result) = mpsc::channel();
        let ctx = egui::Context::default();
        let mut settings = Settings {
            update: Update::Checking(result),
            ..Settings::default()
        };
        assert!(!settings.defer_close());
        settings.check(&ctx);
        assert!(!settings.poll(&ctx));
        sender.send(Ok(None)).unwrap();
        assert!(!settings.poll(&ctx));
        assert!(matches!(settings.update, Update::Current));
    }

    #[test]
    fn successful_helper_requests_shutdown_once() {
        let (sender, result) = mpsc::channel();
        let ctx = egui::Context::default();
        let mut settings = Settings {
            update: Update::HandingOff {
                version: "1.0.0".into(),
                result,
            },
            ..Settings::default()
        };
        assert!(!settings.poll(&ctx));
        assert!(!settings.can_leave());
        assert!(sender.send(Ok(InstallOutcome::Restart)).is_ok());
        assert!(settings.poll(&ctx));
        assert!(!settings.poll(&ctx));
    }

    #[test]
    fn closing_waits_for_the_download_to_clean_up() {
        let (sender, result) = mpsc::channel();
        let ctx = egui::Context::default();
        let mut settings = Settings {
            update: Update::Downloading {
                version: "1.0.0".into(),
                cancellation: Arc::new(DownloadCancellation::default()),
                result,
            },
            ..Settings::default()
        };
        assert!(settings.defer_close());
        assert!(!settings.poll(&ctx));
        assert!(sender.send(Err(String::from("An interrupted download").into())).is_ok());
        assert!(settings.poll(&ctx));
        assert!(matches!(settings.update, Update::Closing));
        assert!(!settings.defer_close());
    }
}
