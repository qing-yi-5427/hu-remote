use std::sync::{Arc, mpsc::Receiver};

use eframe::egui::{self, Align, Layout, TextureHandle, vec2};
use tempfile::TempPath;

use crate::i18n::{t, tf};
use crate::theme::{self, APP, DANGER, Glyph};
use crate::updates::{self, DownloadCancellation, Release};
use crate::{background, poll_background, update_install};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
pub struct Settings {
    update: Update,
    close_pending: bool,
}

type CheckResult = Result<Option<Release>, String>;

enum DownloadOutcome {
    Ready(Release, TempPath),
    Failed(Release, String),
}

enum InstallOutcome {
    Restart,
    Failed(Release, String),
}

#[derive(Default)]
enum Update {
    #[default]
    Idle,
    Checking(Receiver<CheckResult>),
    Current,
    Available(Release),
    CheckFailed(String),
    Interrupted,
    Downloading {
        version: String,
        cancellation: Arc<DownloadCancellation>,
        result: Receiver<Result<DownloadOutcome, String>>,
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
    Back,
    Licenses,
    Check,
    Install,
}

#[derive(Default)]
pub struct View {
    pub action: Action,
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
                    Update::InstallFailed(release, error)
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
                Some(Err(error)) => Update::CheckFailed(error),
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
            Ok(match updates::download(&release, &worker_cancellation) {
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

    fn can_leave(&self) -> bool {
        !matches!(
            self.update,
            Update::Downloading { .. }
                | Update::HandingOff { .. }
                | Update::Restarting
                | Update::Closing
        )
    }

    pub fn show(&self, ctx: &egui::Context, icon: &TextureHandle) -> View {
        let mut view = View::default();
        egui::TopBottomPanel::top("settings-commands")
            .frame(
                egui::Frame::new()
                    .fill(APP)
                    .inner_margin(egui::Margin::symmetric(13, 4)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled_ui(self.can_leave(), |ui| {
                            theme::command(ui, Glyph::Back, t("返回主页"))
                        })
                        .inner
                        .clicked()
                    {
                        view.action = Action::Back;
                    }
                    ui.separator();
                    theme::heading(ui, t("设置"), 23.0);
                });
            });
        if self.can_leave()
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            view.action = Action::Back;
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(APP)
                    .inner_margin(egui::Margin::symmetric(24, 16)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.set_max_width(ui.available_width().min(665.0));
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.image((icon.id(), vec2(44.0, 44.0)));
                            ui.vertical(|ui| {
                                theme::heading(ui, "互", 25.0);
                                theme::hint(ui, tf("当前版本 {}", &[&VERSION]));
                            });
                        });
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(4.0);
                        theme::heading(ui, t("更新"), 17.0);
                        self.update_controls(ui, &mut view);
                    });
                    ui.add_space(12.0);
                    if ui
                        .add_enabled_ui(self.can_leave(), |ui| {
                            theme::command(ui, Glyph::Info, t("开源许可"))
                        })
                        .inner
                        .clicked()
                    {
                        view.action = Action::Licenses;
                    }
                });
            });
        view
    }

    fn update_controls(&self, ui: &mut egui::Ui, view: &mut View) {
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
        ui.horizontal(|ui| {
            if busy {
                ui.spinner();
            }
            if !description.is_empty() {
                theme::hint(ui, description);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button = ui
                    .add_enabled_ui(!busy, |ui| theme::button(ui, caption, true))
                    .inner;
                if button.clicked() {
                    view.action = action;
                }
                #[cfg(feature = "qa")]
                if button.enabled() && ui.clip_rect().contains_rect(button.rect) {
                    view.check_visible = matches!(action, Action::Check);
                    view.install_visible = matches!(action, Action::Install);
                }
                if !busy && matches!(action, Action::Install) {
                    let check = theme::button(ui, t("检查更新"), false);
                    if check.clicked() {
                        view.action = Action::Check;
                    }
                    #[cfg(feature = "qa")]
                    if check.enabled() && ui.clip_rect().contains_rect(check.rect) {
                        view.check_visible = true;
                    }
                }
            });
        });
        if let Update::CheckFailed(error) | Update::InstallFailed(_, error) = &self.update
            && let Some(message) = update_detail(error)
        {
            ui.add(
                egui::Label::new(egui::RichText::new(t(message)).size(13.0).color(DANGER))
                    .wrap()
                    .selectable(true),
            );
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

fn update_detail(error: &str) -> Option<&'static str> {
    match error {
        "Could not connect to the official GitHub update service." => {
            Some("无法连接官方更新服务。")
        }
        "The update request timed out." => Some("连接更新服务超时，请重试。"),
        "GitHub refused the update request or the update file is unavailable." => {
            Some("暂时无法从 GitHub 获取更新。")
        }
        "Could not verify the HTTPS connection to the update service." => {
            Some("无法验证与更新服务的安全连接。")
        }
        "The update file failed SHA-256 verification."
        | "The update download does not match the official file size."
        | "The update download is larger than the official file size."
        | "更新文件的 SHA-256 无效。" => Some("更新文件校验失败。"),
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
        assert!(sender.send(Err("An interrupted download".into())).is_ok());
        assert!(settings.poll(&ctx));
        assert!(matches!(settings.update, Update::Closing));
        assert!(!settings.defer_close());
    }
}
