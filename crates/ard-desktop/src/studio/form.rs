//! Native Studio launcher, credential entry and authenticated display choice.
//! Keep these stages distinct. Explicit autostart still bypasses the form.
use super::{
    Config, Login, Studio,
    codec::{Capabilities, Decision},
    config::Session,
    egui, licenses, profiles, t, theme, vec2,
};
use crate::{home::VIRTUAL_DISPLAY_OPTIONS, i18n::tf, profiles::VirtualResolution, theme::Glyph};
use egui::{Align, Color32, Context, Key, Layout, Response, Stroke, Ui, Vec2};

const SESSIONS: &[(Session, &str)] = &[
    (Session::Ask, "连接时选择"),
    (Session::Share, "共享 Mac 当前屏幕"),
    (Session::Virtual, "专用虚拟屏幕"),
    (Session::HighPerformance, "高性能虚拟屏幕与声音"),
];

#[derive(Default)]
pub(super) struct Form {
    credentials: bool,
    focus: bool,
    reveal: bool,
}

impl Form {
    pub(super) fn sign_in(&mut self) {
        *self = Self {
            credentials: true,
            focus: true,
            reveal: false,
        };
    }

    fn password_id() -> egui::Id {
        egui::Id::new("studio-account-password")
    }

    pub(super) fn hide(&mut self, ctx: &Context) {
        self.reveal = false;
        theme::forget_password_edit(ctx, Self::password_id());
    }

    fn back(&mut self, ctx: &Context, cfg: &mut Config) {
        if self.credentials {
            self.hide(ctx);
            zeroize::Zeroize::zeroize(&mut *cfg.password);
        }
        *self = Self::default();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Page {
    Settings,
    Account,
    Progress,
    Display,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Action {
    #[default]
    Idle,
    Licenses,
    Connect,
    Login,
    Back,
    Answer,
    RetryNow,
    Cancel,
}

fn paint_background(ui: &Ui) {
    // One ellipse with linearly interpolated vertex colors covers both
    // themes. The card and all controls retain native hit tests.
    let rect = ui.max_rect();
    let mut mesh = egui::Mesh::default();
    let center = rect.min + rect.size() * vec2(0.18, 0.1);
    let radius = (rect.max - center) * (0.54 * std::f32::consts::SQRT_2);
    let glow = if ui.visuals().dark_mode {
        Color32::from_rgb(37, 48, 59)
    } else {
        Color32::from_rgb(231, 239, 248)
    };
    mesh.colored_vertex(center, glow);
    for i in 0..64 {
        let angle = std::f32::consts::TAU * i as f32 / 64.;
        mesh.colored_vertex(
            center + radius * Vec2::angled(angle),
            theme::palette(ui).app,
        );
        mesh.add_triangle(0, i + 1, (i + 1) % 64 + 1);
    }
    ui.painter().add(mesh);
}

fn style(ui: &mut Ui) {
    let palette = theme::palette(ui);
    let style = ui.style_mut();
    style.spacing.item_spacing = vec2(8., 7.);
    style.spacing.interact_size.y = 33.;
    style.spacing.button_padding = vec2(10., 5.);
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(14.));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
    let fill = if style.visuals.dark_mode { 44 } else { 253 };
    style.visuals.extreme_bg_color = Color32::from_gray(fill);
    let w = &mut style.visuals.widgets;
    w.inactive.bg_fill = Color32::from_gray(fill);
    w.inactive.weak_bg_fill = Color32::from_gray(fill);
    w.inactive.bg_stroke = Stroke::new(1.0_f32, palette.line);
    w.inactive.fg_stroke.color = palette.text;
    w.inactive.corner_radius = 4.into();
    w.hovered.corner_radius = 4.into();
    w.active.corner_radius = 4.into();
}

fn field_line(ui: &Ui, response: &Response) {
    let palette = theme::palette(ui);
    let focused = response.has_focus();
    let thickness = if focused { 2. } else { 1. };
    let color = if focused {
        palette.accent
    } else if ui.visuals().dark_mode {
        Color32::from_gray(114)
    } else {
        Color32::from_gray(152)
    };
    let r = response.rect.shrink2(vec2(2., thickness / 2.));
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(thickness, color));
}

fn choices<T: Copy + PartialEq>(ui: &mut Ui, label: &str, value: &mut T, options: &[(T, &str)]) {
    let title = ui.label(t(label));
    let selected = options
        .iter()
        .find(|(v, _)| *v == *value)
        .map_or("", |(_, s)| t(s));
    let response = egui::ComboBox::from_id_salt(label)
        .selected_text(selected)
        .width(ui.available_width())
        .wrap_mode(egui::TextWrapMode::Truncate)
        .show_ui(ui, |ui| {
            for &(v, caption) in options {
                ui.selectable_value(value, v, t(caption));
            }
        })
        .response
        .labelled_by(title.id);
    field_line(ui, &response);
}

/// The same order, labels and descriptions as the per-Mac preferences.
/// Keep the selected value visible while hovering other choices.
pub(super) fn resolution(ui: &mut Ui, value: &mut VirtualResolution) {
    let title = ui.label(t("虚拟屏尺寸"));
    let (_, name, hint) = VIRTUAL_DISPLAY_OPTIONS
        .iter()
        .find(|(v, _, _)| v == value)
        .expect("virtual resolution");
    let r = egui::ComboBox::from_id_salt("studio-resolution")
        .width(ui.available_width())
        .wrap_mode(egui::TextWrapMode::Truncate)
        .selected_text(t(name))
        .show_ui(ui, |ui| {
            let mut description = *hint;
            let width = ui.available_width();
            for (v, name, tip) in VIRTUAL_DISPLAY_OPTIONS {
                let item = ui.selectable_value(value, v, t(name));
                if item.hovered() || item.has_focus() {
                    description = tip;
                }
            }
            ui.separator();
            ui.set_max_width(width);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t(description))
                        .size(13.)
                        .color(theme::palette(ui).muted),
                )
                .wrap(),
            );
        })
        .response
        .labelled_by(title.id)
        .on_hover_text(t(hint));
    field_line(ui, &r);
}

pub(super) fn size_entry(ui: &mut Ui, value: &mut String) -> Response {
    let label = ui.label(t("内容区宽 × 高"));
    let r = ui
        .add(
            egui::TextEdit::singleline(value)
                .char_limit(24)
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(10, 7)),
        )
        .labelled_by(label.id);
    field_line(ui, &r);
    r
}

fn dimensions(ui: &mut Ui, cfg: &mut Config, enabled: bool) {
    ui.add_enabled_ui(enabled, |ui| {
        resolution(ui, &mut cfg.profile.virtual_resolution)
    });
    if enabled && cfg.profile.virtual_resolution == VirtualResolution::FixedWindow {
        ui.add_space(2.);
        size_entry(ui, &mut cfg.fixed);
        let (_, _, help) = VIRTUAL_DISPLAY_OPTIONS
            .iter()
            .find(|(mode, _, _)| *mode == VirtualResolution::FixedWindow)
            .unwrap();
        ui.add(
            egui::Label::new(
                egui::RichText::new(t(help))
                    .size(12.)
                    .color(theme::palette(ui).muted),
            )
            .wrap(),
        );
    }
}

fn footer(ui: &mut Ui, left: (&str, Action), right: (&str, Action), ready: bool) -> Action {
    ui.add_space(10.);
    let mut action = Action::Idle;
    let stacked = ui.available_width() < 245.;
    let secondary = |ui: &mut Ui| theme::button(ui, t(left.0), false).clicked();
    if stacked && secondary(ui) {
        action = left.1;
    }
    // A left-to-right layout with no height constraint centers the buttons
    // in *all* remaining space, stretching even the short sign-in card.
    ui.horizontal(|ui| {
        if !stacked && secondary(ui) {
            action = left.1;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add_enabled_ui(ready, |ui| theme::button(ui, t(right.0), true))
                .inner
                .clicked()
            {
                action = right.1;
            }
        });
    });
    action
}

fn error(ui: &mut Ui, message: &str) {
    if !message.is_empty() {
        ui.add_space(4.);
        ui.colored_label(theme::palette(ui).danger, message);
    }
}

fn video_choice(
    ui: &mut Ui,
    cfg: &mut Config,
    codecs: &mut Capabilities,
    muted: &mut bool,
) -> bool {
    use profiles::VideoCodec::*;
    ui.add_space(2.);
    choices(
        ui,
        "视频编码",
        &mut cfg.profile.video_codec,
        &[(Auto, "自动选择"), (H264, "H.264"), (Hevc, "HEVC")],
    );
    let decision = codecs.decision(ui.ctx(), cfg);
    crate::home::standard_fallback(ui, &mut cfg.profile);
    ui.checkbox(muted, t("连接时静音"));
    match decision {
        Decision::Ready(plan) => {
            if cfg.profile.video_codec == Auto {
                theme::hint(
                    ui,
                    t(if plan.auto_fallback {
                        "本机支持 HEVC 4:4:4 硬件解码，将优先尝试 HEVC。"
                    } else {
                        "未确认本机支持 HEVC 4:4:4 硬件解码，将使用 H.264。"
                    }),
                );
            }
            if cfg.profile.video_codec == Hevc && !plan.nvdec {
                theme::hint(ui, t("将使用 HEVC 4:4:4 软件解码，CPU 占用可能较高。"));
            }
            true
        }
        Decision::Checking => {
            theme::hint(ui, decision.message());
            false
        }
        Decision::Unavailable | Decision::Inconclusive => {
            error(ui, decision.message());
            if theme::button(ui, t("重新检查"), false).clicked() {
                *codecs = Capabilities::default();
                ui.ctx().request_repaint();
            }
            false
        }
    }
}

fn settings(
    ui: &mut Ui,
    cfg: &mut Config,
    message: &str,
    codecs: &mut Capabilities,
    muted: &mut bool,
) -> Action {
    choices(
        ui,
        "登录方式",
        &mut cfg.login,
        &[
            (Login::Account, "Mac 账户"),
            (Login::Control, "请对方允许控制"),
            (Login::Observe, "请对方允许观看"),
        ],
    );
    let account = cfg.login == Login::Account;
    let mut submit = false;
    if !account {
        ui.add_space(2.);
        let label = ui.label(t("向对方显示的姓名"));
        let name = ui
            .add(
                egui::TextEdit::singleline(&mut cfg.requester)
                    .char_limit(63)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 7)),
            )
            .labelled_by(label.id);
        field_line(ui, &name);
        submit = theme::login_enter(ui, &name);
    }
    ui.add_space(2.);
    let mut session = cfg.effective_session();
    ui.add_enabled_ui(account, |ui| {
        let count = if cfg.profile.ssh { 3 } else { 4 };
        choices(ui, "会话", &mut session, &SESSIONS[..count]);
    });
    if account {
        cfg.session = session;
        ui.add_space(2.);
        dimensions(ui, cfg, session != Session::Share);
    } else if cfg.login == Login::Control && cfg.profile.read_only {
        theme::hint(
            ui,
            t("已启用仅查看。即使对方允许控制，本次连接也只能观看。"),
        );
    }
    let invalid_guest = !account && crate::connection::guest_name(&cfg.requester).is_err();
    if invalid_guest && !cfg.requester.is_empty() {
        error(
            ui,
            t("请填写请求者名称，最多 63 个 UTF-8 字节，不含控制字符。"),
        );
    }
    let ready = !invalid_guest && (!cfg.hp() || video_choice(ui, cfg, codecs, muted));
    // A failed autostart may have returned to this page. The inline status
    // follows the current selection, even after switching to another codec.
    if ![Decision::Unavailable, Decision::Inconclusive]
        .iter()
        .any(|d| d.message() == message)
    {
        error(ui, message);
    }
    if submit && ready {
        return Action::Connect;
    }
    footer(
        ui,
        ("开源许可", Action::Licenses),
        ("连接", Action::Connect),
        ready,
    )
}

fn credentials(ui: &mut Ui, cfg: &mut Config, form: &mut Form, message: &str) -> Action {
    if !ui.input(|i| i.focused) {
        form.hide(ui.ctx());
    }
    let label = ui.label(t("Mac 账户名称"));
    let name = ui
        .add(
            egui::TextEdit::singleline(&mut cfg.profile.username)
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(10, 7)),
        )
        .labelled_by(label.id);
    field_line(ui, &name);
    let new = std::mem::take(&mut form.focus);
    let ask_user = new && cfg.profile.username.is_empty();
    if ask_user {
        name.request_focus();
    }
    let to_password = (new && !ask_user) || theme::login_enter(ui, &name);
    ui.add_space(2.);
    let password_label = ui.label(t("密码"));
    let mut submit = false;
    ui.horizontal(|ui| {
        let response = ui
            .add(
                egui::TextEdit::singleline(&mut *cfg.password)
                    .id(Form::password_id())
                    .password(!form.reveal)
                    .desired_width((ui.available_width() - 61.).max(70.))
                    .margin(egui::Margin::symmetric(10, 7)),
            )
            .labelled_by(password_label.id);
        if to_password {
            response.request_focus();
        }
        field_line(ui, &response);
        submit = !to_password && theme::login_enter(ui, &response);
        if !response.has_focus() {
            theme::forget_password_edit(ui.ctx(), Form::password_id());
        }
        let (icon, label) = if form.reveal {
            (Glyph::EyeOff, "隐藏密码")
        } else {
            (Glyph::Eye, "显示密码")
        };
        if theme::command(ui, icon, "")
            .on_hover_text(t(label))
            .clicked()
        {
            form.reveal = !form.reveal;
        }
    });
    error(ui, message);
    if submit {
        return Action::Login;
    }
    footer(ui, ("返回", Action::Back), ("连接", Action::Login), true)
}

impl Studio {
    fn display_choice(&mut self, ui: &mut Ui) -> Action {
        let Some(question) = self.selection.question.as_mut() else {
            return Action::Idle;
        };
        let cfg = &mut self.config;
        theme::hint(ui, tf("已登录为 {}", &[&cfg.profile.username]));
        if !question.offer.console_user.is_empty() {
            ui.label(tf(
                "{} 正在使用这台 Mac 的显示器。",
                &[&question.offer.console_user],
            ));
        }
        for &(session, label) in &SESSIONS[1..] {
            ui.add_enabled_ui(question.allows(session, cfg.profile.ssh), |ui| {
                ui.radio_value(&mut question.session, session, t(label));
            });
        }
        if question.session != Session::Share {
            ui.add_space(4.);
            dimensions(ui, cfg, true);
        }
        let supported = question.session != Session::HighPerformance
            || video_choice(ui, cfg, &mut self.codecs, &mut self.muted);
        let invalid = question.session != Session::Share
            && cfg.profile.virtual_resolution == VirtualResolution::FixedWindow
            && profiles::FixedWindowSize::parse(&cfg.fixed).is_none();
        if invalid {
            error(
                ui,
                t("请输入 640 × 480 至 16384 × 16384 像素的内容区尺寸。"),
            );
        }
        let ready = !invalid && supported;
        footer(
            ui,
            ("取消", Action::Cancel),
            ("继续", Action::Answer),
            ready,
        )
    }

    fn pane(&mut self, ui: &mut Ui, page: Page) -> Action {
        style(ui);
        if page == Page::Progress {
            ui.horizontal(|ui| {
                ui.spinner();
                let label = if self.selection.awaiting_approval() {
                    #[cfg(feature = "qa")]
                    if let Some(qa) = &mut self.qa {
                        qa.approval_label = true;
                    }
                    t("等待 Mac 前的人点按允许…")
                } else if self.message.is_empty() {
                    t("正在连接 Mac…")
                } else {
                    &self.message
                };
                ui.label(egui::RichText::new(label).size(16.).strong());
            });
            if let Some(at) = self.retry_at {
                let remaining = at.saturating_duration_since(super::Instant::now());
                let seconds = remaining.as_secs_f64().ceil() as u64;
                theme::hint(
                    ui,
                    tf(
                        "{} 秒后重连（{}/{}）",
                        &[&seconds, &self.failures, &ard_core::reconnect::MAX_RETRIES],
                    ),
                );
                // Keep the original deadline even when a repaint was delayed.
                let next = super::Duration::from_secs(seconds.saturating_sub(1));
                ui.ctx()
                    .request_repaint_after(remaining.saturating_sub(next));
                if !self.config.is_virtual() {
                    return footer(
                        ui,
                        ("取消", Action::Cancel),
                        ("立即重连", Action::RetryNow),
                        true,
                    );
                }
                theme::hint(ui, t("为避免虚拟屏幕冲突，重连前会短暂等待。"));
            }
            ui.add_space(10.);
            return if theme::button(ui, t("取消"), false).clicked() {
                Action::Cancel
            } else {
                Action::Idle
            };
        }
        if page == Page::Settings {
            ui.horizontal(|ui| {
                ui.image((self.icon.id(), vec2(48., 48.)));
                ui.add_space(7.);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.;
                    theme::heading(ui, t("会话设置"), 23.);
                    theme::hint(ui, &self.config.profile.host);
                });
            });
        } else {
            let heading = if page == Page::Account {
                "Mac 账户"
            } else {
                "选择会话"
            };
            theme::heading(ui, t(heading), 20.);
            theme::hint(ui, &self.config.profile.host);
        }
        ui.add_space(7.);
        match page {
            Page::Settings => settings(
                ui,
                &mut self.config,
                &self.message,
                &mut self.codecs,
                &mut self.muted,
            ),
            Page::Account => credentials(ui, &mut self.config, &mut self.form, &self.message),
            Page::Display => self.display_choice(ui),
            Page::Progress => unreachable!(),
        }
    }

    fn show_card(&mut self, ui: &mut Ui, page: Page) -> Action {
        let settings = page == Page::Settings;
        if settings {
            paint_background(ui);
        }
        let width = (ui.available_width() * if settings { 0.92 } else { 0.9 }).min(match page {
            Page::Account => 360.,
            Page::Progress => 402.,
            _ => 486.,
        });
        let margin = if width < 350. {
            16
        } else if settings {
            30
        } else {
            24
        };
        let dark = ui.visuals().dark_mode;
        let frame = egui::Frame::new()
            .fill(Color32::from_gray(if dark { 44 } else { 253 }))
            .stroke(Stroke::new(
                1.0_f32,
                Color32::from_gray(if dark { 69 } else { 223 }),
            ))
            .corner_radius(10)
            .shadow(egui::epaint::Shadow {
                offset: [0, 2],
                blur: 7,
                spread: 0,
                color: Color32::from_black_alpha(13),
            })
            .inner_margin(egui::Margin {
                left: margin,
                right: margin,
                top: if settings { 26 } else { 24 },
                bottom: 24,
            });
        let id = ui.id().with(("launcher-card", page));
        let height = ui.available_height();
        let last = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(match page {
            Page::Settings => 390.,
            Page::Display => 420.,
            Page::Account => 300.,
            Page::Progress => 135.,
        });
        let mut action = Action::Idle;
        egui::ScrollArea::vertical()
            .id_salt(page)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let top = ((height - last) * 0.5).max(6.).round();
                ui.add_space(top);
                ui.vertical_centered(|ui| {
                    let width = width.min(ui.available_width() - 12.);
                    let content = (width - frame.total_margin().sum().x).max(120.);
                    let response = frame.show(ui, |ui| {
                        ui.set_width(content);
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            action = self.pane(ui, page);
                        });
                    });
                    let actual = response.response.rect.height();
                    if (actual - last).abs() > 0.5 {
                        ui.data_mut(|d| d.insert_temp(id, actual));
                        ui.ctx().request_repaint();
                    }
                });
                ui.add_space(6.);
                #[cfg(feature = "qa")]
                if self
                    .qa
                    .as_ref()
                    .is_some_and(super::qa::Probe::scroll_to_end)
                {
                    ui.scroll_to_cursor(Some(Align::BOTTOM));
                }
            });
        action
    }

    fn page(&self) -> Page {
        if self.selection.question.is_some() {
            Page::Display
        } else if self.task.is_some() || self.retry_at.is_some() || self.config.autostart {
            Page::Progress
        } else if self.form.credentials && self.config.login == Login::Account {
            Page::Account
        } else {
            Page::Settings
        }
    }

    pub(super) fn form(&mut self, ctx: &Context) {
        let page = self.page();
        let mut click = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(ctx.style().visuals.panel_fill))
            .show(ctx, |ui| self.show_card(ui, page))
            .inner;
        if !egui::Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(Key::Escape)) {
            click = match page {
                Page::Progress | Page::Display => Action::Cancel,
                Page::Account => Action::Back,
                Page::Settings => click,
            };
        }
        match click {
            Action::Idle => (),
            Action::RetryNow => {
                // Do not restart a login or clear the disconnect budget.
                self.retry_at = Some(super::Instant::now());
                ctx.request_repaint();
            }
            Action::Licenses => self.licenses = Some(licenses::Page::new(false)),
            Action::Back | Action::Cancel => {
                self.config.autostart = false;
                self.form.back(ctx, &mut self.config);
                self.detach();
                self.message.clear();
                self.failures = 0;
                self.config.signal("MANUAL");
                ctx.request_repaint();
            }
            Action::Connect if self.config.login == Login::Account => {
                if let Err(e) = self.config.validate_size() {
                    self.message = e;
                    return;
                }
                self.message.clear();
                self.form.sign_in();
                ctx.request_repaint();
            }
            Action::Connect | Action::Login => {
                self.failures = 0;
                self.pending_clock = super::SessionClock::begin();
                if let Err(e) = self.start(ctx) {
                    self.detach();
                    self.message = e;
                }
            }
            Action::Answer => {
                if let Err(error) = self.answer(ctx) {
                    self.end(ctx, error, None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, RawInput, Rect};

    fn config() -> Config {
        Config::parse(
            ["--host", "qa.invalid", "--session", "highperf"]
                .into_iter()
                .map(str::to_owned),
            &[][..],
        )
        .unwrap()
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn input(ctx: &Context, cfg: &mut Config, form: &mut Form, events: Vec<Event>) -> Action {
        let mut action = Action::Idle;
        let _ = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(320., 278.))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    style(ui);
                    action = credentials(ui, cfg, form, "");
                });
            },
        );
        action
    }

    #[test]
    fn footer_uses_one_or_two_button_rows_at_any_window_height() {
        let ctx = Context::default();
        theme::install(&ctx);
        let measure = |width, height| {
            let mut bounds = Rect::NOTHING;
            let info = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height))),
                ..Default::default()
            };
            let _ = ctx.run(info, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        let mut child = ui.new_child(egui::UiBuilder::new());
                        style(&mut child);
                        footer(
                            &mut child,
                            ("返回", Action::Back),
                            ("连接", Action::Login),
                            true,
                        );
                        bounds = child.min_rect();
                    });
            });
            assert!(bounds.width() <= width + 1.);
            bounds.height()
        };
        for (width, range) in [(220., 76.0..100.0), (312., 40.0..60.0)] {
            let compact = measure(width, 180.);
            assert!(range.contains(&compact), "{width}: {compact}");
            for height in [680., 1320.] {
                assert!((measure(width, height) - compact).abs() < 1.);
            }
        }
    }

    #[test]
    fn enter_in_username_moves_focus_and_only_password_submits() {
        let mut cfg = config();
        let mut form = Form::default();
        form.sign_in();
        let ctx = Context::default();
        theme::install(&ctx);
        input(&ctx, &mut cfg, &mut form, vec![]);
        input(
            &ctx,
            &mut cfg,
            &mut form,
            vec![Event::Text("account".into())],
        );
        assert_eq!(cfg.profile.username, "account");
        let action = input(
            &ctx,
            &mut cfg,
            &mut form,
            vec![key(Key::Enter, Modifiers::NONE)],
        );
        assert!(action == Action::Idle);
        assert!(ctx.memory(|m| m.has_focus(Form::password_id())));
        input(
            &ctx,
            &mut cfg,
            &mut form,
            vec![Event::Text("fixture".into())],
        );
        assert_eq!(&*cfg.password, "fixture");
        // A repeated keydown without a release is still the first Enter.
        let mut release = key(Key::Enter, Modifiers::NONE);
        let held = input(&ctx, &mut cfg, &mut form, vec![release.clone()]);
        assert!(held == Action::Idle && ctx.memory(|m| m.has_focus(Form::password_id())));
        if let Event::Key { pressed, .. } = &mut release {
            *pressed = false;
        }
        input(&ctx, &mut cfg, &mut form, vec![release]);
        let action = input(
            &ctx,
            &mut cfg,
            &mut form,
            vec![key(Key::Enter, Modifiers::NONE)],
        );
        assert!(action == Action::Login);
        form.hide(&ctx);
        assert!(egui::TextEdit::load_state(&ctx, Form::password_id()).is_none());
        assert_eq!(&*cfg.password, "fixture");
    }

    #[test]
    fn back_removes_the_password_and_cannot_restore_it_with_undo() {
        let mut cfg = config();
        cfg.profile.username = "account".into();
        let ctx = Context::default();
        theme::install(&ctx);
        let mut form = Form::default();
        form.sign_in();
        input(&ctx, &mut cfg, &mut form, vec![]);
        input(
            &ctx,
            &mut cfg,
            &mut form,
            vec![Event::Text("fixture".into())],
        );
        assert_eq!(&*cfg.password, "fixture");
        form.reveal = true;
        form.back(&ctx, &mut cfg);
        assert!(cfg.password.is_empty() && !form.reveal && !form.credentials);
        assert!(egui::TextEdit::load_state(&ctx, Form::password_id()).is_none());
        form.sign_in();
        input(&ctx, &mut cfg, &mut form, vec![]);
        input(
            &ctx,
            &mut cfg,
            &mut form,
            vec![key(Key::Z, Modifiers::COMMAND)],
        );
        assert!(cfg.password.is_empty());
    }
}
