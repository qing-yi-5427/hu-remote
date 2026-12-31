use std::sync::{Arc, mpsc::Receiver};

use eframe::egui::{self, Ui};
use tempfile::TempPath;

use crate::i18n::{t, tf};
use crate::theme;
use crate::updates::{self, DownloadCancellation, Release};
use crate::{background, poll_background, update_install};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
// Only the public single-executable channel has an update feed.
pub(crate) const PREVIEW: bool =
    !cfg!(feature = "legacy") && !macdesk_studio::codec_library::BUNDLED;

// This identifies a development package. Updates compare the base version only.
pub fn preview_number() -> Option<u32> {
    if !PREVIEW {
        return None;
    }
    option_env!("HU_NATIVE_PREVIEW_NUMBER")?
        .parse()
        .ok()
        .filter(|n| (1..=999_999).contains(n))
}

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
    ConfirmStable(Release),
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
        if PREVIEW {
            self.update = Update::ConfirmStable(release);
        } else {
            self.download(ctx, release);
        }
    }

    pub fn confirm_update(&mut self, ctx: &egui::Context) {
        let Update::ConfirmStable(release) = &self.update else {
            return;
        };
        let dialog = stable_dialog(ctx, &release.version);
        if dialog.should_close() || dialog.inner[0].clicked() {
            self.update = Update::Available(release.clone());
        } else if dialog.inner[1].clicked() {
            self.download(ctx, release.clone());
        }
    }

    fn download(&mut self, ctx: &egui::Context, release: Release) {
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

    pub fn can_leave(&self) -> bool {
        !matches!(
            self.update,
            Update::ConfirmStable(_)
                | Update::Downloading { .. }
                | Update::HandingOff { .. }
                | Update::Restarting
                | Update::Closing
        )
    }

    pub fn show(&self, ui: &mut Ui, can_start: bool) -> View {
        let (version, check, current, available, install) = if PREVIEW {
            (
                "原生预览 {}",
                "检查正式版",
                "暂无更新的正式版。",
                "正式版 {} 可用",
                "切换到正式版…",
            )
        } else {
            (
                "当前版本 {}",
                "检查更新",
                "已是最新版本。",
                "发现新版本 {}",
                "立即更新",
            )
        };
        let mut label = tf(version, &[&VERSION]);
        if let Some(n) = preview_number() {
            label.push_str(&format!("  #{n}"));
        }
        theme::hint(ui, label);
        let check = t(check);
        let (description, caption, action, busy) = match &self.update {
            Update::Idle => (String::new(), check, Action::Check, false),
            Update::Checking(_) => (t("正在检查更新…").into(), check, Action::Check, true),
            Update::Current => (t(current).into(), check, Action::Check, false),
            Update::Available(release) | Update::ConfirmStable(release) => (
                tf(available, &[&release.version]),
                t(install),
                Action::Install,
                false,
            ),
            Update::CheckFailed(_) => (t("检查更新失败。").into(), t("重试"), Action::Check, false),
            Update::Interrupted => (
                t("更新未完成，当前版本可以继续使用。").into(),
                check,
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
        if let Update::CheckFailed(error) | Update::InstallFailed(_, error) = &self.update
            && let Some(message) = update_detail(error)
        {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t(message))
                        .size(13.0)
                        .color(theme::palette(ui).danger),
                )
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
            Update::ConfirmStable(release) => ("confirm_stable", Some(&release.version)),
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

fn stable_dialog(ctx: &egui::Context, version: &str) -> egui::ModalResponse<[egui::Response; 2]> {
    egui::Modal::new(egui::Id::new("switch-to-stable")).show(ctx, |ui| {
        let title = tf("切换到正式版 {}？", &[&version]);
        theme::modal_body(ui, 420., &title, |ui| {
            ui.label(t(
                "正式版会替换此文件夹中的预览程序并重新启动。已保存的连接会保留。",
            ));
            ui.add_space(6.);
            ui.label(t("如需保留两个版本，请取消并将正式版下载到其他文件夹。"));
        });
        theme::modal_actions(ui, |ui| {
            [
                theme::button(ui, t("取消"), false),
                theme::button(ui, t("切换版本"), false),
            ]
        })
    })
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
    #[cfg(not(feature = "legacy"))]
    fn preview_switch_requires_confirmation_and_escape_keeps_the_preview() {
        if !PREVIEW {
            return;
        }
        let ctx = egui::Context::default();
        let release = updates::parse_manifest(
            include_bytes!("../../../update.json"),
            &semver::Version::new(0, 0, 0),
        )
        .unwrap()
        .unwrap();
        let mut settings = Settings {
            update: Update::Available(release),
            ..Default::default()
        };
        settings.install(&ctx);
        assert!(matches!(settings.update, Update::ConfirmStable(_)));
        assert!(!settings.can_leave());
        for pressed in [false, true] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = ctx.run(input, |ctx| settings.confirm_update(ctx));
        }
        assert!(matches!(settings.update, Update::Available(_)));
        assert!(settings.can_leave());
        theme::modal_tests::check([true, true], |ctx| {
            let dialog = stable_dialog(ctx, "1.2.3");
            (dialog.response.rect, dialog.inner)
        });
    }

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
