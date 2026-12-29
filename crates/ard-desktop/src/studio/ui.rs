use super::*;
use crate::theme::{Glyph, TitleIcon};
use eframe::egui::{Align, Layout, Sense, Ui, WindowLevel};

fn hold_item(ui: &mut Ui, follow: &mut follow::Follow, v: &mut Viewer, resizing: bool) {
    let mut hold = follow.fixed_request().is_some();
    let response = ui.add_enabled_ui(!resizing && v.has_frame(), |ui| {
        theme::menu_check(ui, &mut hold, t("保持当前分辨率")).on_hover_text(t(
            "本次连接只缩放本地画面，避免 Mac 窗口重新排列和声音短暂中断。",
        ))
    });
    if response.inner.changed() {
        follow.hold_current(hold);
        let message = if hold {
            t("已保持 Mac 分辨率，调整窗口只缩放画面。")
        } else {
            t("Mac 分辨率将继续跟随窗口。")
        };
        v.show_notice(ui.ctx(), message);
        ui.close();
    }
}

impl Studio {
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
        self.follow
            .mini(self.mode.mini, ctx.content_rect().size().into());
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
        let width = ctx.content_rect().width();
        let quick = width > 720.;
        let mini_button = width >= 320. && !self.mode.fullscreen;
        if mini_button {
            let mini = theme::command(ui, Glyph::Window, "").on_hover_text(t("置顶小窗"));
            #[cfg(feature = "qa")]
            qa::chrome::target(&mut self.qa, "mini", &mini);
            if mini.clicked() {
                *action = Some(Action::Mini);
            }
        }
        let show_audio = width >= 420.;
        let was_muted = self.muted;
        if show_audio && v.player.is_some() {
            let (icon, hint) = if self.muted {
                (Glyph::Muted, t("恢复声音"))
            } else {
                (Glyph::Sound, t("静音"))
            };
            if theme::command(ui, icon, "").on_hover_text(hint).clicked() {
                self.muted = !self.muted;
            }
        }
        if quick && !v.profile.read_only {
            if let Some(exchange) = &mut v.exchange {
                exchange.send_button(ui, &v.control, &v.profile);
            }
            v.keys_menu(ui, action, t("按键"));
            v.clipboard_menu(ui, &ctx, t("剪贴板"));
        } else if quick {
            v.view_only_status(ui);
        }
        let title = if width >= 395. { t("工具") } else { "" };
        let can_hold =
            self.config.is_virtual() && self.config.profile.virtual_resolution.follows_window();
        let tools = theme::command_menu(ui, Glyph::More, title, |ui| {
            ui.set_width((width - 24.).clamp(134., 232.));
            theme::menu_scroll(ui);
            egui::ScrollArea::vertical()
                .id_salt("studio-menu")
                .max_height((ctx.content_rect().height() - BAR - 31.).max(60.))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if !mini_button && !self.mode.fullscreen && ui.button(t("置顶小窗")).clicked()
                    {
                        *action = Some(Action::Mini);
                        ui.close();
                    }
                    if !show_audio && v.player.is_some() {
                        theme::menu_check(ui, &mut self.muted, t("静音"));
                    }
                    if !quick && !v.profile.read_only {
                        v.keys_menu(ui, action, t("按键"));
                        v.clipboard_menu(ui, &ctx, t("剪贴板"));
                        ui.separator();
                    }
                    if !v.profile.read_only
                        && let Some(exchange) = &mut v.exchange
                    {
                        let _rows = exchange.menu(ui, &v.control, &v.profile);
                        #[cfg(feature = "qa")]
                        for (name, row) in
                            ["upload", "download", "clipboard"].into_iter().zip(&_rows)
                        {
                            qa::chrome::target(&mut self.qa, name, row);
                        }
                        ui.separator();
                    }
                    let _input = self.controls.menu(ui, v);
                    #[cfg(feature = "qa")]
                    qa::chrome::target(&mut self.qa, "input", &_input);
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
                    v.quality_menu(ui);
                    if !self.config.is_virtual() {
                        v.monitor_menu(ui, false, |_name, _row| {
                            #[cfg(feature = "qa")]
                            qa::chrome::target(&mut self.qa, _name, _row);
                        });
                    }
                    if can_hold {
                        hold_item(ui, &mut self.follow, v, self.resizing);
                    }
                    if self.config.is_virtual() && {
                        let display = ui.button(t("显示与音频设置"));
                        #[cfg(feature = "qa")]
                        qa::chrome::target(&mut self.qa, "display", &display);
                        display.clicked()
                    } {
                        v.prepare_dialog();
                        self.display = Some(display::Dialog::new(
                            &self.config,
                            self.local_cursor,
                            self.muted,
                            self.volume,
                        ));
                        ui.close();
                    }
                    let diagnostics = ui.button(t("会话诊断"));
                    #[cfg(feature = "qa")]
                    qa::chrome::target(&mut self.qa, "diagnostics", &diagnostics);
                    if diagnostics.clicked() {
                        v.prepare_dialog();
                        self.diagnostics = Some(diagnostics::Panel::default());
                        ui.close();
                    }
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
        });
        #[cfg(feature = "qa")]
        qa::chrome::target(&mut self.qa, "tools", &tools.response);
        tools.response.on_hover_text(t("工具"));
        if self.muted != was_muted
            && let Some(p) = &v.player
        {
            p.audio.set_muted(self.muted);
            if !self.muted && self.volume == 0. {
                v.show_notice(&ctx, t("音量为 0。可在“显示与音频设置”中调整。"));
            }
        }
    }

    fn bar(&mut self, ui: &mut Ui, action: &mut Option<Action>) {
        let ctx = ui.ctx().clone();
        ui.spacing_mut().item_spacing.x = 3.;
        ui.horizontal_centered(|ui| {
            let width = ctx.content_rect().width();
            let caption = if width > 565. {
                43.
            } else {
                ((width - 78.) / 4. - 3.).clamp(21., 34.)
            };
            ui.add_space(9.);
            if width >= 272. {
                ui.image((self.icon.id(), vec2(23., 23.)));
            }
            if width >= 350. {
                ui.add_space(4.);
                ui.strong(t("互"));
            }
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
                    if theme::chromebutton(ui, icon, t(label), vec2(caption, BAR)).clicked() {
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
                #[cfg(feature = "qa")]
                qa::chrome::drag(&mut self.qa, r.width());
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
        let menu_was_open = egui::Popup::is_any_open(ctx);
        if self.viewer.is_none() && window::fullscreen_pressed(ctx) {
            action = Some(Action::Fullscreen);
        }
        if self.mode.fullscreen
            && self.display.is_none()
            && self.diagnostics.is_none()
            && self.licenses.is_none()
            && !self.controls.blocking()
            && !self.viewer.as_ref().is_some_and(Viewer::exchanging)
            && !menu_was_open
            && !self
                .viewer
                .as_ref()
                .is_some_and(|v| v.editing_text() || v.input.win_held())
            && ctx.input(|i| i.key_pressed(egui::Key::F10) && i.modifiers.is_none())
        {
            self.bar_pinned = !self.bar_pinned;
        }
        if !self.mode.fullscreen || self.viewer.is_none() {
            egui::TopBottomPanel::top("studio-title")
                .exact_height(BAR)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill))
                .show(ctx, |ui| self.bar(ui, &mut action));
        } else if self.bar_pinned
            || menu_was_open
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

        if let Some(v) = &mut self.viewer {
            let blocked = self.licenses.is_some()
                || self.display.is_some()
                || self.diagnostics.is_some()
                || self.controls.blocking();
            v.tick_exchange(ctx, blocked);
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
            let blocked = menu_was_open
                || viewer.exchanging()
                || self.display.is_some()
                || self.diagnostics.is_some()
                || self.controls.blocking()
                || overlays
                    .iter()
                    .any(|r| ctx.input(|i| i.pointer.hover_pos().is_some_and(|p| r.contains(p))));
            let pressed = viewer.ui(ctx, self.mode, blocked);
            self.input_dialogs(ctx);
            if let Some(mut panel) = self.diagnostics.take()
                && !panel.show(ctx, self)
            {
                self.diagnostics = Some(panel);
            }
            if let Some(mut dialog) = self.display.take()
                && !dialog.show(ctx, self)
            {
                self.display = Some(dialog);
            }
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
            Some(Action::Unlock) => {
                if let Some(viewer) = self.viewer.as_ref().filter(|v| v.can_type()) {
                    self.controls.password(&viewer.control);
                }
            }
            _ => (),
        }
    }
}
