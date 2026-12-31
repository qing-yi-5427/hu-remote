//! Session-specific input preferences, verification and background timeout.
use super::{Login, Studio, Viewer, theme};
use crate::{i18n::t, input::StudioControls};
use ard_core::{SessionControl, TypingPermit};
use eframe::egui::{self, Context, Ui};
use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Controls {
    draft: Option<Draft>,
    confirm: Option<TypingPermit>,
    verify: Option<Verification>,
    lock_requested: bool,
    can_type_password: bool,
}

struct Verification {
    target: TypingPermit,
    result: Receiver<Result<(), String>>,
}

impl Verification {
    fn poll(&self, c: &SessionControl) -> Option<Result<TypingPermit, String>> {
        Some(match self.result.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(t("验证已取消。").into()),
            Ok(Err(message)) => Err(message),
            Ok(Ok(())) if self.target.valid_for(c) => Ok(self.target.clone()),
            Ok(Ok(())) => Err(t("会话已改变，未输入密码。").into()),
        })
    }
}

struct Draft {
    preferences: StudioControls,
    shortcuts: String,
    status: &'static str,
    scroll_to_error: bool,
}

impl From<StudioControls> for Draft {
    fn from(preferences: StudioControls) -> Self {
        let shortcuts = preferences.shortcuts.join("\n");
        Self {
            preferences,
            shortcuts,
            status: "",
            scroll_to_error: false,
        }
    }
}

/// Owned by the window for the entire reconnect chain. Replacing a viewer
/// discards its dialogs and input grants, but must not extend this limit.
#[derive(Default)]
pub(super) struct BackgroundLimit {
    minutes: u8,
    hidden: Option<Instant>,
}

impl BackgroundLimit {
    pub(super) fn running(&self) -> bool {
        self.hidden.is_some()
    }

    fn remaining(
        &mut self,
        now: Instant,
        minimized: bool,
        minutes: Option<u8>,
    ) -> Option<Duration> {
        // No viewer during a redial. Keep the last active setting.
        if let Some(minutes) = minutes {
            self.minutes = minutes;
        }
        if self.minutes == 0 {
            self.hidden = None;
            return None;
        }
        let limit = Duration::from_secs(u64::from(self.minutes) * 60);
        let elapsed = self
            .hidden
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        // A restore can be the first UI tick after the deadline.
        if elapsed >= limit {
            return Some(Duration::ZERO);
        }
        if !minimized {
            self.hidden = None;
            return None;
        }
        self.hidden.get_or_insert(now);
        Some(limit - elapsed)
    }

    pub(super) fn expired(
        &mut self,
        ctx: &Context,
        minimized: bool,
        viewer: Option<&Viewer>,
    ) -> bool {
        let minutes = viewer
            .and_then(|v| v.input.studio())
            .map(|s| s.idle_minutes);
        match self.remaining(Instant::now(), minimized, minutes) {
            None => false,
            Some(Duration::ZERO) => true,
            Some(wait) => {
                ctx.request_repaint_after(wait);
                false
            }
        }
    }
}

impl Controls {
    pub fn start(&mut self, login: Login, read_only: bool, has_password: bool) {
        *self = Self {
            can_type_password: login == Login::Account && has_password && !read_only,
            ..Self::default()
        };
    }

    #[cfg(feature = "qa")]
    pub(super) fn editing(&self) -> bool {
        self.draft.is_some()
    }

    pub fn blocking(&self) -> bool {
        self.draft.is_some() || self.confirm.is_some() || self.verify.is_some()
    }

    fn can_confirm(&self) -> bool {
        self.can_type_password && !self.blocking()
    }

    pub fn password(&mut self, c: &SessionControl) {
        if self.can_confirm() {
            self.confirm = c.typing_permit();
        }
    }

    pub fn menu(&mut self, ui: &mut Ui, viewer: &mut Viewer) -> egui::Response {
        viewer.view_only_option(ui);
        if !viewer.profile.read_only {
            if ui
                .add_enabled(
                    viewer.can_type() && viewer.control.accepts_input(),
                    egui::Button::new(t("锁定鼠标")),
                )
                .on_hover_text(t("按 Esc 解除锁定"))
                .clicked()
            {
                self.lock_requested = true;
                ui.close();
            }
            if crate::viewer::input_preferences(ui, &mut viewer.profile) {
                viewer.show_notice(ui.ctx(), t("只影响本次连接，自动重连时保留。"));
            }
        }
        let input = ui.button(t("输入与后台"));
        if input.clicked() {
            if let Some(saved) = viewer.input.studio() {
                self.draft = Some(saved.clone().into());
            }
            ui.close();
        }
        input
    }
}

impl Draft {
    fn validated(&self) -> Option<StudioControls> {
        let mut prefs = self.preferences.clone();
        prefs.shortcuts = self
            .shortcuts
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        for label in &mut prefs.bindings {
            *label = label.trim().into();
        }
        (prefs.validate() && !prefs.shortcuts.iter().any(|s| s == "Keyboard")).then_some(prefs)
    }

    fn editor(&mut self, ctx: &Context) -> egui::ModalResponse<(egui::Response, egui::Response)> {
        egui::Modal::new("studio-input".into()).show(ctx, |ui| {
            let compact = ctx.content_rect().width() < 380.;
            theme::modal_body(ui, 430., t("输入与后台"), |ui| {
                if !self.status.is_empty() {
                    let error = ui.colored_label(ui.visuals().error_fg_color, t(self.status));
                    if std::mem::take(&mut self.scroll_to_error) {
                        error.scroll_to_me(Some(egui::Align::TOP));
                    }
                }
                let cfg = &mut self.preferences;
                ui.checkbox(&mut cfg.trackpad, t("触控板模式（关闭即直接触控）"));
                ui.checkbox(
                    &mut cfg.keyboard_pointer,
                    t("遥控器方向键移动指针，长按确认键右击"),
                );
                ui.checkbox(
                    &mut cfg.caps_lock_passthrough,
                    t("将 Caps Lock 直接发送到 Mac"),
                );
                ui.add_space(4.);
                let mut idle = |ui: &mut Ui| {
                    ui.add(egui::Label::new(t("后台自动断开")).wrap());
                    let minutes = |v: u8| {
                        if v == 0 {
                            t("从不").to_string()
                        } else {
                            format!("{} {}", v, t("分钟"))
                        }
                    };
                    egui::ComboBox::from_id_salt("idle")
                        .width(ui.available_width().clamp(80., 104.))
                        .wrap_mode(egui::TextWrapMode::Truncate)
                        .selected_text(minutes(cfg.idle_minutes))
                        .show_ui(ui, |ui| {
                            for n in [0, 5, 15, 30, 60] {
                                ui.selectable_value(&mut cfg.idle_minutes, n, minutes(n));
                            }
                        });
                };
                if ui.available_width() >= 400. {
                    ui.horizontal(idle);
                } else {
                    idle(ui);
                }
                ui.separator();
                ui.label(t("快捷菜单 · 每行一个，按显示顺序"));
                ui.add(
                    egui::TextEdit::multiline(&mut self.shortcuts)
                        .desired_width(f32::INFINITY)
                        .desired_rows(4)
                        .char_limit(2048),
                );
                ui.separator();
                let inline = ui.available_width() >= 370.;
                let mut fields = |ui: &mut Ui| {
                    for (binding, label) in cfg.bindings.iter_mut().zip([
                        "三指上滑",
                        "三指下滑",
                        "三指左滑",
                        "三指右滑",
                        "三指轻点",
                    ]) {
                        let label = ui.label(t(label));
                        ui.add(
                            egui::TextEdit::singleline(binding)
                                .desired_width(if inline { 170. } else { f32::INFINITY })
                                .char_limit(48),
                        )
                        .labelled_by(label.id);
                        if inline {
                            ui.end_row();
                        }
                    }
                };
                if inline {
                    egui::Grid::new("studio-gestures")
                        .spacing([18., 5.])
                        .show(ui, fields);
                } else {
                    fields(ui);
                }
                if compact && ui.button(t("恢复默认")).clicked() {
                    *self = StudioControls::default().into();
                }
            });
            theme::modal_actions(ui, |ui| {
                let save = theme::button(ui, t("保存"), true);
                let cancel = theme::button(ui, t("取消"), false);
                if !compact && ui.button(t("恢复默认")).clicked() {
                    *self = StudioControls::default().into();
                }
                (save, cancel)
            })
        })
    }

    fn dialog(&mut self, ctx: &Context, viewer: &mut Viewer) -> bool {
        let outcome = self.editor(ctx);
        if outcome.inner.0.clicked() {
            if let Some(prefs) = self.validated() {
                if prefs.save().is_ok() {
                    viewer.input.set_studio(prefs);
                    return true;
                }
                self.status = "无法保存输入设置。";
            } else {
                self.status = "请输入有效的组合键，例如 Cmd+Shift+4。三指动作也可使用 Keyboard。";
            }
            self.scroll_to_error = true;
            ctx.request_repaint();
        }
        outcome.inner.1.clicked() || outcome.should_close()
    }
}

impl Studio {
    pub(super) fn input_dialogs(&mut self, ctx: &Context) {
        let Some(v) = &mut self.viewer else { return };
        let tools = &mut self.controls;
        if tools.lock_requested && !egui::Popup::is_any_open(ctx) {
            tools.lock_requested = false;
            if !v.can_type()
                || !v.control.accepts_input()
                || !v.input.set_pointer_lock(ctx, &v.control, true)
            {
                v.show_notice(ctx, t("当前窗口无法锁定鼠标。"));
            }
        }
        if v.input.take_keyboard_request() && v.can_type() && ctx.input(|i| i.focused) {
            let opened = std::env::var_os("SystemRoot").and_then(|root| {
                std::process::Command::new(PathBuf::from(root).join("System32").join("osk.exe"))
                    .spawn()
                    .ok()
            });
            if opened.is_none() {
                v.show_notice(ctx, t("无法打开屏幕键盘。"));
            }
        }
        if let Some(draft) = &mut tools.draft
            && draft.dialog(ctx, v)
        {
            tools.draft = None;
        }
        if let Some(target) = tools.confirm.take() {
            let (send, close) = crate::viewer::confirm_password(ctx);
            if !target.valid_for(&v.control) || !v.can_type() || !tools.can_type_password {
                v.show_notice(ctx, t("会话已改变，未输入密码。"));
            } else if send {
                let hwnd = self.hwnd;
                tools.verify = Some(Verification {
                    target,
                    result: crate::background(ctx, move || {
                        ard_links::verify_user(hwnd, t("验证身份以在 Mac 中输入密码"))
                    }),
                });
            } else if !close {
                tools.confirm = Some(target);
            }
        }
        if let Some(result) = tools.verify.as_ref().and_then(|vfy| vfy.poll(&v.control)) {
            tools.verify = None;
            match result {
                Ok(permit) => {
                    if !tools.can_type_password
                        || self.config.login != Login::Account
                        || !v.can_type()
                        || !v.control.accepts_input()
                        || self.resizing
                        || self.minimized
                        || !v.type_verified_password(&self.config.password, &permit)
                    {
                        v.show_notice(ctx, t("会话已改变，未输入密码。"));
                    }
                }
                Err(message) => v.show_notice(ctx, message),
            }
        }
    }
}

#[cfg(test)]
pub(super) fn delayed_verification_fixture(
    c: &SessionControl,
) -> impl FnOnce(&SessionControl) + use<> {
    let mut controls = Controls::default();
    for login in [Login::Control, Login::Observe] {
        controls.start(login, false, true);
        controls.password(c);
        assert!(controls.confirm.is_none());
    }
    controls.start(Login::Account, false, true);
    controls.password(c);
    let target = controls.confirm.take().unwrap();
    assert!(target.valid_for(c));
    let (tx, result) = std::sync::mpsc::channel();
    let verification = Verification { target, result };
    assert!(verification.poll(c).is_none());
    move |c| {
        assert!(c.accepts_input() && c.typing_permit().is_some());
        tx.send(Ok(())).unwrap();
        assert!(matches!(verification.poll(c), Some(Err(_))));
        assert!(verification.poll(c).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modal_resizes_with_and_without_validation_feedback() {
        for status in [
            "",
            "请输入有效的组合键，例如 Cmd+Shift+4。三指动作也可使用 Keyboard。",
        ] {
            let mut draft = Draft::from(StudioControls::default());
            draft.status = status;
            draft.scroll_to_error = !status.is_empty();
            theme::modal_tests::check([true, true], |ctx| {
                let panel = draft.editor(ctx);
                (panel.response.rect, [panel.inner.0, panel.inner.1])
            });
        }
    }

    #[test]
    fn background_limit_survives_loss_and_checks_the_deadline_before_restore() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut timer = BackgroundLimit::default();
        assert_eq!(timer.remaining(start, false, Some(5)), None);
        assert_eq!(
            timer.remaining(at(10), true, Some(5)),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            timer.remaining(at(300), true, None),
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            timer.remaining(at(309), true, Some(5)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(timer.remaining(at(310), false, None), Some(Duration::ZERO));

        let mut timer = BackgroundLimit::default();
        assert_eq!(timer.remaining(start, true, Some(0)), None);
        assert_eq!(
            timer.remaining(at(5), true, Some(5)),
            Some(Duration::from_secs(300))
        );
        assert_eq!(timer.remaining(at(304), false, None), None);
        assert_eq!(
            timer.remaining(at(310), true, None),
            Some(Duration::from_secs(300))
        );
        assert_eq!(timer.remaining(at(400), true, Some(0)), None);
        assert_eq!(timer.remaining(at(800), true, None), None);
    }

    #[test]
    fn invalid_presets_do_not_replace_saved_bindings() {
        let mut draft = Draft::from(StudioControls::default());
        assert_eq!(draft.validated(), Some(StudioControls::default()));
        draft.shortcuts = "  Cmd+Z \n \n Cmd+Tab ".into();
        assert_eq!(draft.validated().unwrap().shortcuts, ["Cmd+Z", "Cmd+Tab"]);
        draft.shortcuts = "Keyboard".into();
        assert!(draft.validated().is_none());
        draft.shortcuts = "Cmd+Q\n".repeat(33);
        assert!(draft.validated().is_none());
    }

    #[test]
    fn read_only_or_guest_session_never_confirms_a_password() {
        let mut controls = Controls::default();
        for login in [Login::Account, Login::Control, Login::Observe] {
            for view in [true, false] {
                controls.start(login, view, true);
                assert_eq!(controls.can_confirm(), login == Login::Account && !view);
            }
        }
    }
}
