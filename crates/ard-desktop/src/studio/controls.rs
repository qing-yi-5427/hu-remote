//! Session-specific input preferences, verification and background timeout.
use super::{Login, Studio, Viewer, theme};
use crate::{i18n::t, input::StudioControls};
use eframe::egui::{self, Align, Context, Layout, Ui};
use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Controls {
    draft: Option<Draft>,
    confirm: bool,
    verify: Option<Receiver<Result<(), String>>>,
    hidden: Option<Instant>,
    lock_requested: bool,
    can_type_password: bool,
    may_control: bool,
}

struct Draft {
    preferences: StudioControls,
    shortcuts: String,
    status: &'static str,
}

impl From<StudioControls> for Draft {
    fn from(preferences: StudioControls) -> Self {
        let shortcuts = preferences.shortcuts.join("\n");
        Self {
            preferences,
            shortcuts,
            status: "",
        }
    }
}

fn timeout(hidden: Option<Instant>, minutes: u8) -> Option<Instant> {
    hidden
        .filter(|_| minutes != 0)
        .map(|t| t + Duration::from_secs(u64::from(minutes) * 60))
}

impl Controls {
    pub fn start(&mut self, login: Login, read_only: bool, has_password: bool) {
        *self = Self {
            can_type_password: login == Login::Account && has_password && !read_only,
            may_control: login != Login::Observe && !read_only,
            ..Self::default()
        };
    }

    pub fn blocking(&self) -> bool {
        self.draft.is_some() || self.confirm || self.verify.is_some()
    }

    pub fn expired(&mut self, ctx: &Context, minimized: bool, viewer: &Viewer) -> bool {
        if minimized {
            self.hidden.get_or_insert_with(Instant::now);
        } else {
            self.hidden = None;
        }
        let minutes = viewer.input.studio().map_or(0, |s| s.idle_minutes);
        let Some(deadline) = timeout(self.hidden, minutes) else {
            return false;
        };
        let now = Instant::now();
        ctx.request_repaint_after(deadline.saturating_duration_since(now));
        now >= deadline
    }

    pub fn password(&mut self) {
        if self.can_type_password && !self.blocking() {
            self.confirm = true;
        }
    }

    pub fn menu(&mut self, ui: &mut Ui, viewer: &mut Viewer) {
        if self.may_control {
            let mut view = viewer.profile.read_only;
            if theme::menu_check(ui, &mut view, t("仅查看")).changed() {
                viewer.prepare_dialog();
                match viewer.control.set_view_only(view) {
                    Ok(()) => viewer.profile.read_only = view,
                    Err(e) => viewer.show_notice(ui.ctx(), e.to_string()),
                }
                ui.close();
            }
        }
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
            theme::menu_check(ui, &mut viewer.profile.reverse_scroll, t("反向滚动"));
        }
        if ui.button(t("输入与后台")).clicked() {
            if let Some(saved) = viewer.input.studio() {
                self.draft = Some(saved.clone().into());
            }
            ui.close();
        }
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

    fn dialog(&mut self, ctx: &Context, viewer: &mut Viewer) -> bool {
        let outcome = egui::Modal::new("studio-input".into()).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 50.).clamp(300., 430.));
            theme::heading(ui, t("输入与后台"), 20.);
            ui.add_space(6.);
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 168.).max(96.))
                .show(ui, |ui| {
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
                    ui.horizontal(|ui| {
                        ui.label(t("后台自动断开"));
                        let minutes = |v: u8| {
                            if v == 0 {
                                t("从不").to_string()
                            } else {
                                format!("{} {}", v, t("分钟"))
                            }
                        };
                        egui::ComboBox::from_id_salt("idle")
                            .selected_text(minutes(cfg.idle_minutes))
                            .show_ui(ui, |ui| {
                                for n in [0, 5, 15, 30, 60] {
                                    ui.selectable_value(&mut cfg.idle_minutes, n, minutes(n));
                                }
                            });
                    });
                    ui.separator();
                    ui.label(t("快捷菜单 · 每行一个，按显示顺序"));
                    ui.add(
                        egui::TextEdit::multiline(&mut self.shortcuts)
                            .desired_width(f32::INFINITY)
                            .desired_rows(4)
                            .char_limit(2048),
                    );
                    ui.separator();
                    egui::Grid::new("studio-gestures")
                        .spacing([18., 5.])
                        .show(ui, |ui| {
                            for (binding, label) in cfg.bindings.iter_mut().zip([
                                "三指上滑",
                                "三指下滑",
                                "三指左滑",
                                "三指右滑",
                                "三指轻点",
                            ]) {
                                ui.label(t(label));
                                ui.add(
                                    egui::TextEdit::singleline(binding)
                                        .desired_width(170.)
                                        .char_limit(48),
                                );
                                ui.end_row();
                            }
                        });
                });
            if !self.status.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, t(self.status));
            }
            ui.add_space(8.);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, t("保存"), true).clicked() {
                    if let Some(prefs) = self.validated() {
                        if prefs.save().is_ok() {
                            viewer.input.set_studio(prefs);
                            return true;
                        }
                        self.status = "无法保存输入设置。";
                    } else {
                        self.status =
                            "请输入有效的组合键，例如 Cmd+Shift+4。三指动作也可使用 Keyboard。";
                    }
                }
                if theme::button(ui, t("取消"), false).clicked() {
                    return true;
                }
                if ui.button(t("恢复默认")).clicked() {
                    *self = StudioControls::default().into();
                }
                false
            })
            .inner
        });
        outcome.inner || outcome.should_close()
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
        if tools.confirm {
            let (send, close) = crate::viewer::confirm_password(ctx);
            if send && v.can_type() && v.control.accepts_input() && tools.can_type_password {
                let hwnd = self.hwnd;
                tools.verify = Some(crate::background(ctx, move || {
                    ard_links::verify_user(hwnd, t("验证身份以在 Mac 中输入密码"))
                }));
            }
            tools.confirm &= !close && !send;
        }
        if let Some(verification) = tools.verify.as_ref() {
            let result = match verification.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(t("验证已取消。").into()),
            };
            tools.verify = None;
            match result {
                Ok(())
                    if tools.can_type_password
                        && self.config.login == Login::Account
                        && v.can_type()
                        && v.control.accepts_input()
                        && !self.resizing
                        && !self.minimized =>
                {
                    v.type_verified_password(&self.config.password)
                }
                Err(message) => v.show_notice(ctx, message),
                Ok(()) => v.show_notice(ctx, t("会话已改变，未输入密码。")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_timer_uses_hidden_time_and_can_be_disabled() {
        let now = Instant::now();
        assert_eq!(timeout(None, 5), None);
        assert_eq!(timeout(Some(now), 0), None);
        assert_eq!(timeout(Some(now), 5), Some(now + Duration::from_secs(300)));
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
                controls.password();
                assert_eq!(controls.confirm, login == Login::Account && !view);
            }
        }
    }
}
