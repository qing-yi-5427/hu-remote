use super::config::Session;
use super::*;
use crate::theme::{Glyph, TitleIcon};
use eframe::egui::{Align, Layout, Sense, Ui, WindowLevel};

const RESOLUTIONS: &[(VirtualResolution, &str)] = &[
    (VirtualResolution::Auto, "清晰优先（自动）"),
    (VirtualResolution::Logical, "桌面空间优先"),
    (VirtualResolution::Physical, "逐像素显示（1×）"),
    (VirtualResolution::Retina, "始终使用 Retina（2×）"),
    (VirtualResolution::Fixed4k, "固定 4K 桌面"),
    (VirtualResolution::FixedWindow, "固定窗口尺寸"),
];

fn choices<T: Copy + PartialEq>(ui: &mut Ui, label: &str, value: &mut T, choices: &[(T, &str)]) {
    ui.label(t(label));
    let selected = choices
        .iter()
        .find(|(v, _)| *v == *value)
        .map_or("", |(_, s)| t(s));
    egui::ComboBox::from_id_salt(label)
        .selected_text(selected)
        .width(ui.available_width())
        .show_ui(ui, |ui| {
            for &(v, caption) in choices {
                ui.selectable_value(value, v, t(caption));
            }
        });
}

impl Studio {
    fn form(&mut self, ctx: &egui::Context) {
        let mut start = false;
        let mut answer = false;
        let busy = self.task.is_some() || self.retry_at.is_some() || self.config.autostart;
        egui::CentralPanel::default().show(ctx, |ui| {
            let width = ui.available_width().min(486.);
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(
                        ((ui.available_height() - if busy { 190. } else { 530. }) * 0.5).max(12.),
                    );
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(width);
                        theme::card(ui).inner_margin(24).show(ui, |ui| {
                            ui.set_width((width - 50.).max(240.));
                            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                ui.horizontal(|ui| {
                                    ui.image((self.icon.id(), vec2(48., 48.)));
                                    ui.vertical(|ui| {
                                        theme::heading(ui, t("会话设置"), 21.);
                                        theme::hint(ui, self.config.profile.host.as_str());
                                    });
                                });
                                ui.add_space(16.);
                                if let Some(question) = &mut self.selection.question {
                                    let cfg = &mut self.config;
                                    let profile = &mut cfg.profile;
                                    theme::hint(
                                        ui,
                                        crate::i18n::tf("已登录为 {}", &[&profile.username]),
                                    );
                                    if !question.offer.console_user.is_empty() {
                                        ui.label(crate::i18n::tf(
                                            "{} 正在使用这台 Mac 的显示器。",
                                            &[&question.offer.console_user],
                                        ));
                                    }
                                    ui.add_space(10.);
                                    for (mode, label) in [
                                        (Session::Share, "共享 Mac 当前屏幕"),
                                        (Session::Virtual, "专用虚拟屏幕"),
                                        (Session::HighPerformance, "高性能虚拟屏幕与声音"),
                                    ] {
                                        ui.add_enabled_ui(
                                            question.allows(mode, profile.ssh),
                                            |ui| {
                                                ui.radio_value(
                                                    &mut question.session,
                                                    mode,
                                                    t(label),
                                                );
                                            },
                                        );
                                    }
                                    if question.session != Session::Share {
                                        choices(
                                            ui,
                                            "虚拟屏尺寸",
                                            &mut profile.virtual_resolution,
                                            RESOLUTIONS,
                                        );
                                        if profile.virtual_resolution
                                            == VirtualResolution::FixedWindow
                                        {
                                            ui.add(
                                                egui::TextEdit::singleline(&mut cfg.fixed)
                                                    .char_limit(24)
                                                    .desired_width(f32::INFINITY),
                                            );
                                        }
                                    }
                                    if question.session == Session::HighPerformance {
                                        use profiles::VideoCodec::*;
                                        choices(
                                            ui,
                                            "视频编码",
                                            &mut profile.video_codec,
                                            &[(Auto, "自动选择"), (H264, "H.264"), (Hevc, "HEVC")],
                                        );
                                    }
                                    ui.add_space(12.);
                                    let ready = question.session != Session::HighPerformance
                                        || self.probe.is_none();
                                    ui.horizontal(|ui| {
                                        if theme::button(ui, t("取消"), false).clicked() {
                                            self.detach();
                                            self.message.clear();
                                            self.failures = 0;
                                            self.config.signal("MANUAL");
                                        } else {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    answer = ui
                                                        .add_enabled_ui(ready, |ui| {
                                                            theme::button(ui, t("继续"), true)
                                                                .clicked()
                                                        })
                                                        .inner;
                                                },
                                            );
                                        }
                                    });
                                    return;
                                }
                                if busy {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(&self.message);
                                    });
                                    if self.retry_at.is_some() {
                                        theme::hint(ui, t("正在重新连接…"));
                                    }
                                    ui.add_space(12.);
                                    if theme::button(ui, t("取消"), false).clicked() {
                                        self.config.autostart = false;
                                        self.detach();
                                        self.failures = 0;
                                        self.message.clear();
                                        self.config.signal("MANUAL");
                                    }
                                    return;
                                }
                                let cfg = &mut self.config;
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
                                ui.add_space(6.);
                                let mut submit = false;
                                if cfg.login == Login::Account {
                                    ui.label(t("Mac 账户"));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut cfg.profile.username)
                                            .desired_width(f32::INFINITY),
                                    );
                                    ui.label(t("密码"));
                                    ui.horizontal(|ui| {
                                        let password = ui.add(
                                            egui::TextEdit::singleline(&mut *cfg.password)
                                                .password(!self.show_password)
                                                .desired_width(
                                                    (ui.available_width() - 55.).max(100.),
                                                ),
                                        );
                                        submit = password.lost_focus()
                                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                        if theme::command(
                                            ui,
                                            if self.show_password {
                                                Glyph::EyeOff
                                            } else {
                                                Glyph::Eye
                                            },
                                            "",
                                        )
                                        .clicked()
                                        {
                                            self.show_password = !self.show_password;
                                        }
                                    });
                                } else {
                                    ui.label(t("向对方显示的姓名"));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut cfg.requester)
                                            .char_limit(63)
                                            .desired_width(f32::INFINITY),
                                    );
                                }
                                ui.add_space(6.);
                                let modes = [
                                    (Session::Ask, "连接时选择"),
                                    (Session::Share, "共享 Mac 当前屏幕"),
                                    (Session::Virtual, "专用虚拟屏幕"),
                                    (Session::HighPerformance, "高性能虚拟屏幕与声音"),
                                ];
                                if cfg.login == Login::Account {
                                    choices(
                                        ui,
                                        "会话",
                                        &mut cfg.session,
                                        &modes[..if cfg.profile.ssh { 3 } else { 4 }],
                                    );
                                    if cfg.session != Session::Share {
                                        ui.add_space(6.);
                                        choices(
                                            ui,
                                            "虚拟屏尺寸",
                                            &mut cfg.profile.virtual_resolution,
                                            RESOLUTIONS,
                                        );
                                        if cfg.profile.virtual_resolution
                                            == VirtualResolution::FixedWindow
                                        {
                                            ui.add(
                                                egui::TextEdit::singleline(&mut cfg.fixed)
                                                    .desired_width(f32::INFINITY),
                                            );
                                        }
                                    }
                                }
                                if !self.message.is_empty() {
                                    ui.add_space(8.);
                                    ui.colored_label(theme::palette(ui).danger, &self.message);
                                }
                                ui.add_space(15.);
                                ui.horizontal(|ui| {
                                    if ui.link(t("开源许可")).clicked() {
                                        self.licenses = Some(licenses::Page::new(false));
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if theme::button(ui, t("连接"), true).clicked() || submit
                                        {
                                            start = true;
                                        }
                                    });
                                });
                            });
                        });
                    });
                    ui.add_space(16.);
                });
        });
        if answer && let Err(error) = self.answer(ctx) {
            self.end(ctx, error, false, false);
        }
        if start {
            self.failures = 0;
            if let Err(e) = self.start(ctx) {
                self.detach();
                self.message = e;
            }
        }
    }

    fn fullscreen(&mut self, ctx: &egui::Context) {
        let enable = !self.mode.fullscreen;
        self.mode.fullscreen = enable;
        if enable {
            let saved = self.placement.snapshot(ctx, self.hwnd, self.mode.mini);
            if self.mode.mini {
                self.mode.mini = false;
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
            }
            self.placement.enter_fullscreen(ctx, self.hwnd, &saved);
            self.full = Some(saved);
        } else {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            if self.mini.is_some() {
                self.mode.mini = true;
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
            }
            if let Some(saved) = self.full.take() {
                self.placement
                    .exit_fullscreen(ctx, self.hwnd, saved, self.minimum(ctx));
            }
        }
        self.placement.changed(ctx);
        window::set_resize_border(self.hwnd, !enable);
        if let Some(viewer) = &mut self.viewer {
            viewer.fullscreen_changed(ctx, enable);
        }
    }

    fn mini(&mut self, ctx: &egui::Context) {
        if self.mode.fullscreen {
            return;
        }
        self.mode.mini = !self.mode.mini;
        if self.mode.mini {
            let restore = self.placement.snapshot(ctx, self.hwnd, false);
            restore.unmaximize(ctx, self.hwnd);
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(crate::MINI_MIN));
            restore.place_mini(ctx, self.hwnd, vec2(550., 367.), false);
            self.mini = Some(restore);
        } else if let Some(restore) = self.mini.take() {
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(self.minimum(ctx)));
            self.placement
                .restore(ctx, self.hwnd, &restore, self.minimum(ctx));
        }
        self.placement.changed(ctx);
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if self.mode.mini {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        }));
    }

    fn maximize(&mut self, ctx: &egui::Context) {
        if self.mode.fullscreen {
            self.fullscreen(ctx);
        } else if self.mode.mini {
            self.mini(ctx);
        } else {
            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!max));
            self.placement.changed(ctx);
        }
    }

    fn tools(&mut self, ui: &mut Ui, action: &mut Option<Action>) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        let ctx = ui.ctx().clone();
        let wide = ui.available_width() > 570.;
        if theme::command(ui, Glyph::Window, "")
            .on_hover_text(t("置顶小窗"))
            .clicked()
        {
            *action = Some(Action::Mini);
        }
        if !v.profile.read_only {
            if let Some(exchange) = &mut self.exchange {
                exchange.send_button(ui, &v.control, &v.profile);
            }
            v.keys_menu(ui, action, if wide { t("按键") } else { "" });
            v.clipboard_menu(ui, &ctx, if wide { t("剪贴板") } else { "" });
        }
        theme::command_menu(ui, Glyph::More, t("工具"), |ui| {
            ui.set_min_width(232.);
            if !v.profile.read_only
                && let Some(exchange) = &mut self.exchange
            {
                exchange.menu(ui, &v.control, &v.profile);
                ui.separator();
            }
            self.controls.menu(ui, v);
            ui.separator();
            if ui.button(t("适应窗口 / 原始像素")).clicked() {
                v.toggle_actual();
                ui.close();
            }
            if ui.button(t("刷新画面")).clicked() {
                let _ = if v.player.is_some() {
                    v.control.request_intra()
                } else {
                    v.control.refresh()
                };
                ui.close();
            }
            if !self.config.is_virtual() && !self.monitors.is_empty() {
                ui.menu_button(t("显示器"), |ui| {
                    if ui
                        .selectable_label(self.selected.is_none(), t("所有显示器"))
                        .clicked()
                    {
                        let _ = v.control.select_display(None);
                        ui.close();
                    }
                    for (i, monitor) in self.monitors.iter().enumerate() {
                        let name = format!(
                            "{} {} · {} × {} {}",
                            t("显示器"),
                            i + 1,
                            monitor.width,
                            monitor.height,
                            if monitor.main { t("主显示器") } else { "" }
                        );
                        if ui
                            .selectable_label(self.selected == Some(monitor.id), name)
                            .clicked()
                        {
                            let _ = v.control.select_display(Some(monitor.id));
                            ui.close();
                        }
                    }
                });
            }
            if let Some(player) = &v.player {
                ui.menu_button(t("显示与音频设置"), |ui| {
                    ui.set_min_width(210.);
                    if ui.checkbox(&mut self.muted, t("静音")).changed() {
                        player.audio.set_muted(self.muted);
                    }
                    if ui
                        .add(egui::Slider::new(&mut self.volume, 0.0..=1.0).text(t("音量")))
                        .changed()
                    {
                        player.audio.set_volume(self.volume);
                    }
                    if ui.checkbox(&mut self.local_cursor, t("本地光标")).changed() {
                        let _ = v.control.set_local_cursor(self.local_cursor);
                    }
                    ui.checkbox(&mut self.config.profile.keep_awake, t("保持 Mac 唤醒"));
                    if self.keep_active {
                        theme::hint(ui, t("已启用"));
                    }
                    ui.separator();
                    choices(
                        ui,
                        "虚拟屏尺寸",
                        &mut self.config.profile.virtual_resolution,
                        RESOLUTIONS,
                    );
                });
            }
            ui.menu_button(t("会话诊断"), |ui| {
                ui.set_min_width(230.);
                ui.ctx().request_repaint_after(Duration::from_millis(500));
                if let Some(player) = &v.player {
                    let status = player.status.lock().unwrap();
                    ui.label(format!("{:?}", self.state));
                    if let Some(p) = status.last {
                        let cfg = p.stream;
                        let video = cfg.answer.video;
                        ui.label(format!(
                            "{:?} · {} · {} × {} · {} {}",
                            cfg.codec,
                            p.backend,
                            video.width,
                            video.height,
                            video.stripes,
                            t("分区")
                        ));
                        ui.label(format!(
                            "{} {} · {} {}",
                            p.queue.decoded,
                            t("解码"),
                            p.queue.commits,
                            t("提交")
                        ));
                    }
                    if let Some([a, b, c]) = status.quantiles() {
                        ui.label(format!("P50/95/99  {a:.1}/{b:.1}/{c:.1} ms"));
                    }
                    if let Some(net) = &status.network {
                        ui.label(format!(
                            "UDP {} · {} {}",
                            net.packets.iter().sum::<u64>(),
                            net.assembly.skipped,
                            t("跳过")
                        ));
                    }
                    if let Some(error) = status.failed {
                        ui.label(error);
                    }
                    let audio = player.audio.stats();
                    ui.label(format!(
                        "AAC-ELD {} · {} {}",
                        audio.decoded,
                        audio.underflows,
                        t("欠载")
                    ));
                    ui.label(format!(
                        "{} {} · {} {} · {} {}",
                        t("接收"),
                        audio.received,
                        t("拒绝"),
                        audio.rejected,
                        t("丢弃"),
                        audio.queue_drops
                    ));
                    ui.label(format!(
                        "{} {} · {} {:.0}%",
                        t("音频流"),
                        audio.generation.unwrap_or(0),
                        if audio.muted {
                            t("静音")
                        } else {
                            t("音量")
                        },
                        audio.volume * 100.
                    ));
                    if let Some(us) = audio.av_skew_us {
                        ui.label(format!("A/V {:.1} ms", us as f64 / 1000.));
                    }
                } else {
                    v.diagnostics(ui);
                }
                if let Some(info) = v.control.remote_info() {
                    if let Some(keyboard) = info.input {
                        ui.label(keyboard.name);
                    }
                    if !info.username.is_empty() {
                        ui.label(info.username);
                    }
                }
            });
            ui.separator();
            if ui.button(t("开源许可")).clicked() {
                self.licenses = Some(licenses::Page::new(false));
                ui.close();
            }
            if ui.button(t("断开连接")).clicked() {
                *action = Some(Action::Return);
                ui.close();
            }
        });
    }

    fn bar(&mut self, ui: &mut Ui, action: &mut Option<Action>) {
        let ctx = ui.ctx().clone();
        ui.spacing_mut().item_spacing.x = 3.;
        ui.horizontal_centered(|ui| {
            ui.add_space(9.);
            ui.image((self.icon.id(), vec2(23., 23.)));
            ui.add_space(4.);
            ui.strong(t("互"));
            let drag = ui.available_rect_before_wrap();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                for (icon, label) in [
                    (TitleIcon::Close, "关闭窗口"),
                    (
                        if max {
                            TitleIcon::Restore
                        } else {
                            TitleIcon::Max
                        },
                        "最大化或还原",
                    ),
                    (TitleIcon::Min, "最小化"),
                    (
                        TitleIcon::Fullscreen(self.mode.fullscreen),
                        "切换全屏 (F11)",
                    ),
                ] {
                    if theme::chromebutton(ui, icon, t(label), vec2(40., BAR)).clicked() {
                        match icon {
                            TitleIcon::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
                            TitleIcon::Min => {
                                ctx.send_viewport_cmd(ViewportCommand::Minimized(true))
                            }
                            TitleIcon::Fullscreen(_) => *action = Some(Action::Fullscreen),
                            _ => self.maximize(&ctx),
                        }
                    }
                }
                if self.licenses.is_none() {
                    self.tools(ui, action);
                }
                let mut r = drag;
                r.max.x = ui.available_rect_before_wrap().max.x;
                if r.width() > 0. {
                    let resp = ui.interact(r, ui.id().with("title"), Sense::click_and_drag());
                    if resp.double_clicked() {
                        self.maximize(&ctx);
                    } else if resp.drag_started() && !self.mode.fullscreen {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                }
            });
        });
    }

    pub(super) fn ui(&mut self, ctx: &egui::Context) {
        let mut action = None;
        let mut overlays = Vec::new();
        if self.viewer.is_none() && window::fullscreen_pressed(ctx) {
            action = Some(Action::Fullscreen);
        }
        if self.mode.fullscreen && ctx.input(|i| i.key_pressed(egui::Key::F10)) {
            self.bar_pinned = !self.bar_pinned;
        }
        if !self.mode.fullscreen || self.viewer.is_none() {
            egui::TopBottomPanel::top("studio-title")
                .exact_height(BAR)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill))
                .show(ctx, |ui| self.bar(ui, &mut action));
        } else if self.bar_pinned
            || egui::Popup::is_any_open(ctx)
            || ctx.input(|i| {
                !i.pointer.any_down() && i.pointer.hover_pos().is_some_and(|pos| pos.y <= BAR)
            })
        {
            let r = egui::Area::new("studio-full-bar".into())
                .fixed_pos(egui::pos2(0., 0.))
                .order(egui::Order::Foreground)
                .movable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(ui.visuals().panel_fill)
                        .show(ui, |ui| {
                            ui.set_width(ctx.content_rect().width());
                            ui.set_height(BAR);
                            self.bar(ui, &mut action);
                        });
                })
                .response
                .rect;
            overlays.push(r);
        }

        let mut exchanging = false;
        if let (Some(exchange), Some(v)) = (&mut self.exchange, &self.viewer) {
            let blocked = self.licenses.is_some()
                || self.controls.blocking()
                || v.editing_text()
                || egui::Popup::is_any_open(ctx);
            exchange.tick(ctx, &v.control, &v.profile, blocked);
            exchanging = exchange.blocking();
        }
        if let Some(page) = &mut self.licenses {
            if let Some(v) = &mut self.viewer {
                v.prepare_dialog();
                if let Some(player) = &v.player {
                    player.playback.position(None);
                }
            }
            if page.show(ctx).back_clicked {
                self.licenses = None;
            }
        } else if let Some(viewer) = &mut self.viewer {
            let blocked = exchanging
                || self.controls.blocking()
                || overlays
                    .iter()
                    .any(|r| ctx.input(|i| i.pointer.hover_pos().is_some_and(|p| r.contains(p))));
            let pressed = viewer.ui(ctx, self.mode, blocked);
            if let Some(exchange) = &mut self.exchange {
                exchange.panel(ctx, &viewer.control);
            }
            self.input_dialogs(ctx);
            let viewer = self.viewer.as_mut().unwrap();
            if let Some(p) = &viewer.player {
                media::composite(ctx, p, viewer.video_position.take(), &overlays);
            }
            action = action.or(pressed);
        } else {
            self.form(ctx);
        }
        match action {
            Some(Action::Return) => {
                self.detach();
                self.message.clear();
                self.failures = 0;
            }
            Some(Action::Fullscreen) => self.fullscreen(ctx),
            Some(Action::Mini) => self.mini(ctx),
            Some(Action::Unlock) => self.controls.password(),
            _ => (),
        }
    }
}
