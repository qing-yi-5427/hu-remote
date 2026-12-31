use eframe::egui::{self, Align, Layout, Sense, Stroke, Ui, Vec2, vec2};

use crate::i18n::{self, Language, t, tf};
use crate::profiles::{Auth, ModifierLayout, Profile, ScreenMode, VideoCodec, VirtualResolution};
use crate::theme::{self, Glyph, palette};
use crate::{App, Notice, Verification};

mod discovery;
mod guide;
pub(crate) use discovery::DiscoveryScan;

pub(super) fn password_id() -> egui::Id {
    egui::Id::new("launcher-password")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LoginField {
    Address,
    Port,
    Account,
    Password,
}

#[derive(Default)]
enum FormAction {
    #[default]
    None,
    Connect,
    Compatibility,
    Cancel,
    Wake,
    Studio,
}

pub(crate) const VIRTUAL_DISPLAY_OPTIONS: [(VirtualResolution, &str, &str); 6] = [
    (
        VirtualResolution::Auto,
        "清晰优先（自动）",
        "按窗口大小和屏幕缩放自动调整，在高 DPI 下优先保持文字清晰。",
    ),
    (
        VirtualResolution::Logical,
        "桌面空间优先",
        "保留与 Windows 窗口相近的工作区，大窗口下文字可能略显模糊。",
    ),
    (
        VirtualResolution::Physical,
        "逐像素显示（1×）",
        "按 Windows 窗口的实际像素数创建 1× 桌面，界面元素可能更小。",
    ),
    (
        VirtualResolution::Retina,
        "始终使用 Retina（2×）",
        "始终请求 2× Retina，达到分辨率上限时工作区可能缩小。",
    ),
    (
        VirtualResolution::FixedWindow,
        "自定义画面尺寸",
        "按指定的物理像素大小打开画面，不含标题栏。拖动窗口边缘只缩放画面，Mac 分辨率保持不变。",
    ),
    (
        VirtualResolution::Fixed4k,
        "固定 4K 桌面",
        "请求固定 3840 × 2160 桌面，改变窗口大小时只缩放画面。",
    ),
];

const DISPLAY_CHOICE_WIDTH: f32 = 185.0;

fn modifier_caption(layout: ModifierLayout) -> String {
    let [ctrl, win, alt] = layout.as_str().as_bytes() else {
        unreachable!("exactly three physical modifiers")
    };
    let symbol = |key: &u8| match key {
        b'c' => "⌃",
        b'm' => "⌘",
        b'o' => "⌥",
        _ => unreachable!("validated modifier layout"),
    };
    format!(
        "Ctrl → {}     Win → {}     Alt → {}",
        symbol(ctrl),
        symbol(win),
        symbol(alt)
    )
}

fn modifier_choice(ui: &mut Ui, selected: &mut ModifierLayout) {
    let label = t("修饰键映射");
    ui.horizontal_wrapped(|ui| {
        field_label(ui, label);
        let caption = modifier_caption(*selected);
        let response = egui::ComboBox::from_id_salt("modifier-layout")
            .width(244.0)
            .height(275.0)
            .selected_text(&caption)
            .show_ui(ui, |ui| {
                for layout in ModifierLayout::MAPPINGS {
                    ui.selectable_value(selected, layout, modifier_caption(layout));
                }
            })
            .response;
        response.widget_info(|| {
            let mut info =
                egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, response.enabled(), label);
            info.current_text_value = Some(modifier_caption(*selected));
            info
        });
    });
    ui.horizontal_wrapped(|ui| {
        theme::hint(ui, "⌃ Control     ⌘ Command     ⌥ Option");
        let key = selected.command_key();
        theme::hint(ui, tf("复制 {}+C，粘贴 {}+V。", &[&key, &key]));
    });
    theme::hint(ui, t("部分 Win 组合键可能由 Windows 先处理。"));
}

fn virtual_display_choice(ui: &mut Ui, selected: &mut VirtualResolution) {
    let (_, label, hint) = VIRTUAL_DISPLAY_OPTIONS
        .iter()
        .find(|(mode, _, _)| mode == selected)
        .expect("every resolution has a display label");
    let caption = t(label);
    let response = egui::ComboBox::from_id_salt("virtual-display-resolution")
        .width(ui.available_width().min(DISPLAY_CHOICE_WIDTH))
        .wrap_mode(egui::TextWrapMode::Truncate)
        .selected_text(caption)
        .show_ui(ui, |ui| {
            for (mode, label, hint) in VIRTUAL_DISPLAY_OPTIONS {
                ui.selectable_value(selected, mode, t(label))
                    .on_hover_text(t(hint));
            }
        })
        .response;
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(
            egui::WidgetType::ComboBox,
            response.enabled(),
            t("虚拟屏分辨率"),
        );
        info.current_text_value = Some(caption.to_owned());
        info
    });
    response.on_hover_text(t(hint));
}

fn display_mode_heading(ui: &mut Ui, screen: ScreenMode, selected: &mut VirtualResolution) {
    if screen == ScreenMode::Original {
        field_label(ui, t("显示方式"));
        return;
    }
    let mut pick = |ui: &mut Ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            virtual_display_choice(ui, selected);
        });
    };
    let fits_inline = ui
        .horizontal(|ui| {
            field_label(ui, t("显示方式"));
            let fits = ui.available_width() >= DISPLAY_CHOICE_WIDTH;
            if fits {
                pick(ui);
            }
            fits
        })
        .inner;
    if !fits_inline {
        pick(ui);
    }
}

impl App {
    /// Only an explicit selection should move the caret. Background saves
    /// and the automatic selection of a single saved Mac use select_profile.
    pub(super) fn choose_profile(&mut self, profile: Profile) {
        self.select_profile(profile);
        self.form_focus = if self.status.is_some() || self.preference_error.is_some() {
            None
        } else {
            self.next_login_field()
        };
    }

    // Clicking the already selected draft is not a request to start over.
    // Keep its endpoint and login together. New Connection still resets both.
    fn resume_draft(&mut self) {
        self.password_visible = false;
        self.form_focus = self.next_login_field();
    }

    fn next_login_field(&self) -> Option<LoginField> {
        if crate::connection::host(&self.profile.host).is_err() {
            Some(LoginField::Address)
        } else if crate::connection::port(&self.profile.port).is_err() {
            Some(LoginField::Port)
        } else if self.profile.auth == Auth::Mac && self.profile.username.trim().is_empty() {
            Some(LoginField::Account)
        } else {
            self.password.is_empty().then_some(LoginField::Password)
        }
    }

    fn required_login_field(&self, action: &FormAction) -> Option<LoginField> {
        let original = match action {
            FormAction::Compatibility => true,
            FormAction::Connect => self.profile.screen == ScreenMode::Original,
            FormAction::Studio => false,
            _ => return None,
        };
        let field = self.next_login_field()?;
        if matches!(field, LoginField::Address | LoginField::Port) {
            return Some(field);
        }
        // Studio can ask for credentials later. Keeping a direct session
        // awake does need the Mac account before Studio starts.
        let awake = matches!(action, FormAction::Connect)
            && self.profile.keep_awake
            && !self.profile.ssh
            && field == LoginField::Account;
        (original || awake).then_some(field)
    }

    fn manual_entry_label(&self) -> &'static str {
        t(if self.profile.id.is_empty() {
            "手动输入"
        } else {
            "手动添加"
        })
    }

    fn manual_entry(&mut self) {
        if self.profile.id.is_empty() {
            // Resume a draft without losing its port, login or display settings.
            self.form_focus = Some(LoginField::Address);
        } else {
            // A single saved Mac may have been selected automatically on startup.
            self.choose_profile(Profile::default());
        }
    }

    pub fn home(&mut self, ctx: &egui::Context) {
        let connecting = self.task.is_some() || self.retry_at.is_some();
        let busy = self.discovery_choice.is_some()
            || self.connection_guide
            || self.delete_confirmation
            || self.confirm_rebind
            || connecting
            || self.verify.is_some()
            || self.studio.is_some()
            || !self.settings.can_leave();
        self.home_commands(ctx, busy);
        self.sidebar(ctx, busy);
        // A profile change can happen before the next event reaches the editor.
        if std::mem::take(&mut self.reset_password_editor) || busy || !ctx.input(|i| i.focused) {
            self.password_visible = false;
            theme::forget_password_edit(ctx, password_id());
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(23, 10)),
            )
            .show(ctx, |ui| self.connection_form(ui, ctx, busy, connecting));
        self.settings.confirm_update(ctx);
        self.show_discovery_choice(ctx);
        if self.connection_guide {
            self.show_connection_guide(ctx);
        }
        if self.confirm_rebind {
            let result = egui::Modal::new(egui::Id::new("confirm-rebind")).show(ctx, |ui| {
                ui.set_width(360.);
                theme::heading(ui, t("更新连接身份？"), 19.);
                theme::hint(
                    ui,
                    t("保存将替换原连接信息和密码绑定。请确认设备地址与登录方式。"),
                );
                ui.label(self.profile.host.trim());
                ui.horizontal(|ui| {
                    let cancel = theme::button(ui, t("取消"), false).clicked();
                    let save = theme::button(ui, t("保存配置"), true).clicked();
                    (save, cancel)
                })
                .inner
            });
            if result.inner.0 {
                self.save_confirmed();
            }
            if result.inner.0 || result.inner.1 || result.should_close() {
                self.confirm_rebind = false;
            }
        }
        if self.delete_confirmation {
            let result = egui::Modal::new(egui::Id::new("delete-connection")).show(ctx, |ui| {
                ui.set_width(340.0);
                theme::heading(ui, t("删除连接配置？"), 19.0);
                theme::hint(
                    ui,
                    tf("将删除「{}」及为它记住的密码。", &[&self.profile.title()]),
                );
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let delete = theme::button(ui, t("删除配置"), true).clicked();
                    let cancel = theme::button(ui, t("取消"), false).clicked();
                    (delete, cancel)
                })
                .inner
            });
            if result.inner.0 {
                self.delete_profile();
            }
            if result.inner.0 || result.inner.1 || result.should_close() {
                self.delete_confirmation = false;
            }
        }
    }

    fn home_commands(&mut self, ctx: &egui::Context, busy: bool) {
        egui::TopBottomPanel::top("home-commands")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(13, 4)),
            )
            .show(ctx, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let current = i18n::current();
                    let mut language = current;
                    let _language_control = egui::ComboBox::from_id_salt("app-language")
                        .selected_text(t("语言"))
                        .width(72.0)
                        .show_ui(ui, |ui| {
                            for choice in Language::ALL {
                                ui.selectable_value(&mut language, choice, choice.label());
                            }
                        })
                        .response
                        .on_hover_text(current.label());
                    #[cfg(feature = "qa")]
                    if let Some(qa) = &mut self.qa {
                        qa.home_language_control(&_language_control, ui.clip_rect());
                    }
                    self.choose_language(ctx, language);
                    let mut windowed = self.placement.windowed_fullscreen;
                    let appearance = theme::command_menu(
                        ui,
                        Glyph::Appearance,
                        t("外观"),
                        |ui| {
                            let choice = theme::appearance_choices(ui);
                            ui.separator();
                            theme::menu_check(ui, &mut windowed, t("窗口化全屏"))
                                .on_hover_text(t("退出全屏后 Windows 分辨率发生变化时可开启。下次全屏时，用普通窗口铺满当前显示器。"));
                            choice
                        },
                    );
                    appearance.response.on_hover_text(t("统一设置首页、原屏和虚拟屏的外观。"));
                    if let Some(choice) = appearance.inner.flatten() {
                        self.choose_appearance(ctx, choice);
                    }
                    if windowed != self.placement.windowed_fullscreen {
                        self.choose_windowed_fullscreen(windowed);
                    }
                    let caption = if self.lock_enabled {
                        t("已启用启动保护")
                    } else {
                        t("启动保护")
                    };
                    if ui
                        .add_enabled_ui(!busy, |ui| theme::command(ui, Glyph::Lock, caption))
                        .inner
                        .on_hover_text(t("启动时通过 Windows Hello 解锁界面。连接配置保存在普通文件中，记住的密码由 Windows 凭据管理器保护。"))
                        .clicked()
                    {
                        self.verify(
                            ctx,
                            if self.lock_enabled {
                                Verification::DisableAppLock
                            } else {
                                Verification::EnableAppLock
                            },
                        );
                    }
                    let compact = current == Language::English && ui.available_width() < 440.;
                    ui.with_layout(
                        Layout::left_to_right(Align::Center).with_main_wrap(true),
                        |ui| {
                            ui.add_enabled_ui(!busy, |ui| {
                                if theme::command(ui, Glyph::Add, t(if compact { "新建" } else { "新建连接" }))
                                    .on_hover_text(t("新建连接"))
                                    .clicked() {
                                    self.choose_profile(Profile::default());
                                }
                                if ui
                                    .add_enabled_ui(self.scanning.is_none(), |ui| {
                                        theme::command(ui, Glyph::Search, t("查找设备"))
                                    })
                                    .inner
                                    .clicked()
                                {
                                    self.scan(ctx);
                                }
                                if ui.add_enabled_ui(self.profile_save.is_none(), |ui| {
                                    theme::command(ui, Glyph::Save, t(if compact { "保存" } else { "保存配置" }))
                                        .on_hover_text(t("保存配置"))
                                }).inner.clicked() {
                                    self.save_profile();
                                }
                                theme::command_menu(ui, Glyph::More, "", |ui| {
                                    let exists = !self.profile.id.is_empty();
                                    if ui
                                        .add_enabled(
                                            exists,
                                            egui::Button::new(t("创建桌面快捷方式")),
                                        )
                                        .clicked()
                                    {
                                        match ard_links::create_named_shortcut(
                                            self.profile.title(),
                                            &self.profile.id,
                                        ) {
                                            Ok(_) => {
                                                self.inform(t("已在 Windows 桌面创建快捷方式。"))
                                            }
                                            Err(error) => {
                                                self.fail(tf("无法创建桌面快捷方式。{}", &[&error]))
                                            }
                                        }
                                        ui.close();
                                    }
                                    if ui
                                        .add_enabled(
                                            exists && self.profile_save.is_none(),
                                            egui::Button::new(
                                                egui::RichText::new(t("删除配置…")).color(palette(ui).danger),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        self.delete_confirmation = true;
                                        ui.close();
                                    }
                                })
                                .response
                                .on_hover_text(t("连接操作"));
                            });
                        },
                    );
                });
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context, busy: bool) {
        egui::SidePanel::left("saved-connections")
            .exact_width(207.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(12, 17)),
            )
            .show(ctx, |ui| {
                egui::TopBottomPanel::bottom("home-footer")
                    .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill))
                    .show_separator_line(false)
                    .show_inside(ui, |ui| {
                        self.home_update(ui, busy);
                        ui.add_space(5.0);
                        let entry = ui
                            .add_enabled_ui(!busy, |ui| {
                                theme::command(ui, Glyph::Info, t("开源许可"))
                            })
                            .inner;
                        #[cfg(feature = "qa")]
                        let capture_view = self
                            .qa
                            .as_mut()
                            .and_then(|qa| qa.open_licenses(&entry, ui.clip_rect()));
                        #[cfg(not(feature = "qa"))]
                        let capture_view = None;
                        if entry.clicked() || capture_view.is_some() {
                            self.licenses =
                                Some(crate::licenses::Page::new(capture_view == Some(true)));
                            ctx.request_repaint();
                        }
                    });
                if self.profiles.len() + self.discovered.len() > 4 || !self.filter.is_empty() {
                    ui.add_sized(
                        [ui.available_width(), 30.],
                        egui::TextEdit::singleline(&mut self.filter).hint_text(t("搜索名称或地址")),
                    );
                    ui.add_space(4.);
                }
                let query = self.filter.trim().to_lowercase();
                let matches = |title: &str, host: &str| {
                    query.is_empty()
                        || title.to_lowercase().contains(&query)
                        || host.to_lowercase().contains(&query)
                };
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let known_device = self
                            .discovered
                            .iter()
                            .any(|device| device.matches(&self.profile.host, &self.profile.port));
                        let manual_selected = self.profile.id.is_empty() && !known_device;
                        if device_row(ui, "manual", t("手动连接"), "", manual_selected, !busy)
                            .clicked()
                        {
                            if manual_selected {
                                self.resume_draft();
                            } else {
                                self.choose_profile(Profile::default());
                            }
                        }
                        ui.add_space(17.0);
                        if self.discovery_started || !self.discovered.is_empty() {
                            section(ui, t("局域网"));
                            if self.scanning.is_some() {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    theme::hint(ui, t("正在查找…"));
                                });
                            } else if !self.discovery_message.is_empty() {
                                theme::hint(ui, &self.discovery_message);
                            } else if self.discovered.is_empty() {
                                theme::hint(ui, t("未发现设备"));
                            }
                            if self.scanning.is_none() && self.discovered.is_empty() {
                                theme::hint(
                                    ui,
                                    t("请确认两台设备在同一网络，且 Mac 已开启屏幕共享。"),
                                );
                                ui.add_enabled_ui(!busy, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        if theme::button(ui, t("重试"), false).clicked() {
                                            self.scan(ctx);
                                        }
                                        if theme::button(ui, self.manual_entry_label(), false)
                                            .clicked()
                                        {
                                            self.manual_entry();
                                        }
                                    });
                                });
                            }
                            let mut discovered_selected = None;
                            for (index, device) in self.discovered.iter().enumerate() {
                                if !matches(&device.name, &device.host)
                                    && !device.hostname.to_lowercase().contains(&query)
                                {
                                    continue;
                                }
                                let selected = self.profile.id.is_empty()
                                    && device.matches(&self.profile.host, &self.profile.port);
                                let id = ("lan", &device.name, &device.hostname, device.port);
                                let host = if device.port == 5900 {
                                    device.host.clone()
                                } else {
                                    format!("{} · {}", device.host, device.port)
                                };
                                if device_row(ui, id, &device.name, &host, selected, !busy)
                                    .clicked()
                                {
                                    discovered_selected = Some(index);
                                }
                            }
                            if let Some(index) = discovered_selected {
                                self.select_discovered(index);
                            }
                            ui.add_space(12.);
                        }
                        section(ui, t("已保存"));
                        if self.profiles.is_empty() {
                            theme::hint(ui, t("暂无连接"));
                        }
                        let mut profile_selected = None;
                        let mut rows: Vec<_> = self
                            .profiles
                            .iter()
                            .filter(|p| matches(p.title(), &p.host))
                            .collect();
                        rows.sort_by_key(|row| std::cmp::Reverse(row.last_used));
                        if rows.is_empty() && !self.profiles.is_empty() {
                            theme::hint(ui, t("没有匹配的设备"));
                        }
                        for profile in rows {
                            let response = device_row(
                                ui,
                                ("saved", &profile.id),
                                profile.title(),
                                &if profile.port == "5900" {
                                    profile.host.clone()
                                } else {
                                    format!("{} · {}", profile.host, profile.port)
                                },
                                profile.id == self.profile.id,
                                !busy,
                            );
                            if response.clicked() {
                                profile_selected =
                                    Some((profile.clone(), response.double_clicked()));
                            }
                        }
                        if let Some((profile, double)) = profile_selected {
                            let selected = profile.id.clone();
                            self.choose_profile(profile);
                            if double
                                && self.profile.id == selected
                                && self.preference_error.is_none()
                                && !self.password.is_empty()
                            {
                                self.connect(ctx);
                            }
                        }
                        ui.add_space(17.0);
                        if !self.discovery_started && self.discovered.is_empty() {
                            section(ui, t("局域网"));
                            ui.add_enabled_ui(!busy, |ui| {
                                if theme::button(ui, t("查找局域网中的 Mac"), false).clicked()
                                {
                                    self.scan(ctx);
                                }
                            });
                        }
                    });
            });
    }

    fn home_update(&mut self, ui: &mut Ui, busy: bool) {
        use crate::settings::Action;

        let view = self.settings.show(ui, !busy);
        #[cfg(feature = "qa")]
        let action = if let Some(qa) = &mut self.qa {
            qa.update_phase(self.settings.phase());
            qa.update_action(&view).unwrap_or(view.action)
        } else {
            view.action
        };
        #[cfg(not(feature = "qa"))]
        let action = view.action;
        match action {
            Action::Check => self.settings.check(ui.ctx()),
            Action::Install => self.settings.install(ui.ctx()),
            Action::None => {}
        }
        #[cfg(feature = "qa")]
        if let Some(qa) = &mut self.qa {
            qa.update_phase(self.settings.phase());
        }
    }

    fn connection_form(&mut self, ui: &mut Ui, ctx: &egui::Context, busy: bool, connecting: bool) {
        let before = self.profile.clone();
        ui.set_max_width(ui.available_width().min(655.0));
        let heading = if self.profile.id.is_empty() {
            t("连接到 Mac")
        } else {
            self.profile.title()
        };
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled_ui(!busy, |ui| theme::command(ui, Glyph::Info, t("连接指南")))
                    .inner
                    .clicked()
                {
                    self.connection_guide = true;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(heading)
                                .size(25.)
                                .strong()
                                .color(palette(ui).text),
                        )
                        .truncate(),
                    )
                    .on_hover_text(heading);
                });
            });
        });
        ui.add_space(3.);
        let mut action = FormAction::None;
        let mut password_enter = false;
        let mut account_enter = false;
        let mut address_enter = false;
        // Leave room for the primary and fallback failures without moving
        // Connect or Cancel below the window at the minimum launcher size.
        const MESSAGE_HEIGHT: f32 = 72.;
        let has_notice = self.preference_error.is_some() || self.status.is_some();
        let footer_space = 62. + if has_notice { MESSAGE_HEIGHT + 5. } else { 0. };
        let max_height = (ui.available_height() - footer_space).max(100.);
        let scroll_id = egui::Id::new(("fields", &self.profile.id));
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(scroll_id)
            .max_height(max_height)
            .auto_shrink([false, true]);
        let focus = self
            .form_focus
            .take()
            .filter(|_| !busy && ctx.input(|i| i.focused));
        if focus.is_some() {
            scroll = scroll.vertical_scroll_offset(0.);
        }
        scroll.show(ui, |ui| {
            let mut card = theme::card(ui);
            if max_height < 400. {
                ui.spacing_mut().item_spacing.y = 3.;
                card = card.inner_margin(egui::Margin::symmetric(16, 8));
            }
            card.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add_enabled_ui(!busy, |ui| {
                    self.mode_picker(ui);
                    ui.add_space(8.0);
                    address_enter = guide::address(ui, &mut self.profile, focus);
                    ui.add_space(5.0);
                    if self.profile.screen == ScreenMode::Original {
                        ui.horizontal(|ui| {
                            field_label(ui, t("登录方式"));
                            ui.selectable_value(&mut self.profile.auth, Auth::Mac, t("Mac 账户"));
                            ui.selectable_value(&mut self.profile.auth, Auth::Vnc, t("VNC 密码"));
                        });
                        ui.add_space(5.0);
                    }
                    let mut password = |ui: &mut Ui, label| {
                        let response = password_field(
                            ui,
                            label,
                            &mut self.password,
                            &mut self.password_visible,
                        );
                        if focus == Some(LoginField::Password) {
                            response.request_focus();
                            response.scroll_to_me(None);
                        }
                        if response.changed() {
                            self.credential_source = None;
                        }
                        password_enter = theme::login_enter(ui, &response);
                    };
                    if self.profile.auth == Auth::Mac {
                        let available = ui.available_width();
                        row(
                            ui,
                            t("账户"),
                            t("密码"),
                            ((available - 12.0) * 0.51).max(154.0),
                            |ui, label| {
                                let account = field(
                                    ui,
                                    label,
                                    &mut self.profile.username,
                                    t("Mac 账户名称"),
                                    256,
                                );
                                account_enter = theme::login_enter(ui, &account);
                                if focus == Some(LoginField::Account) {
                                    account.request_focus();
                                    account.scroll_to_me(None);
                                }
                            },
                            password,
                        );
                    } else {
                        let label = field_label(ui, t("VNC 密码"));
                        password(ui, label);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.profile.remember, t("记住密码"))
                            .on_hover_text(t("自动记密需登录成功。手动保存配置会立即更新。"));
                        if self.profile.read_only {
                            theme::hint(ui, t("仅查看 · 同步已暂停"));
                        }
                        if self.profile.ssh {
                            theme::hint(ui, t("SSH · 标准画质"));
                        }
                        if !self.profile.ssh
                            && self.profile.keep_awake
                            && self.profile.screen == ScreenMode::Dynamic
                        {
                            theme::hint(ui, t("保持唤醒"));
                        }
                        if self.profile.screen == ScreenMode::Dynamic
                            && self.password.is_empty()
                            && !self.profile.keep_awake
                        {
                            theme::hint(ui, t("可在下一步登录"));
                        }
                    });
                    if self.profile.id.is_empty()
                        && self.profile.screen == ScreenMode::Dynamic
                        && !self.profile.ssh
                    {
                        theme::hint(ui, t("高性能模式需要 Apple 芯片和 macOS 14 或更高版本。"));
                    }
                    if self.advanced {
                        if std::mem::take(&mut self.scroll_advanced) {
                            ui.scroll_to_rect(
                                egui::Rect::from_min_size(ui.next_widget_position(), vec2(1., 1.)),
                                Some(Align::Min),
                            );
                        }
                        self.advanced_fields(ui, &mut action);
                        ui.add_space(9.0);
                    }
                });
            });
        });
        let mut discarded = false;
        ui.add_space(3.);
        if has_notice {
            ui.horizontal_top(|ui| {
                if self.preference_error.is_some() {
                    if ui.button(t("放弃更改")).clicked() {
                        self.discard_preferences();
                        discarded = true;
                    }
                    if ui.button(t("重试")).clicked() {
                        match self.flush_preferences() {
                            Ok(()) => self.status = None,
                            Err(e) => self.fail(e),
                        }
                    }
                }
                if let Some(status) = &self.status {
                    let color = if status.error {
                        palette(ui).danger
                    } else if self.retry_at.is_some() {
                        palette(ui).muted
                    } else {
                        palette(ui).good
                    };
                    egui::ScrollArea::vertical()
                        .id_salt(("connection-notice", &status.text))
                        .max_height(MESSAGE_HEIGHT)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let text = egui::RichText::new(&status.text).size(13.).color(color);
                            ui.add(egui::Label::new(text).wrap().selectable(true));
                        });
                }
            });
        }
        egui::Frame::new()
            .fill(palette(ui).surface)
            .corner_radius(9)
            .inner_margin(egui::Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if connecting {
                        let text = if let Some(when) = self.retry_at {
                            ctx.request_repaint_after(std::time::Duration::from_millis(250));
                            let seconds = when
                                .saturating_duration_since(std::time::Instant::now())
                                .as_secs_f32()
                                .ceil() as u32;
                            tf(
                                "{} 秒后重连（{}/{}）",
                                &[&seconds, &self.retries, &crate::MAX_RETRIES],
                            )
                        } else {
                            tf("正在连接 {}", &[&self.label])
                        };
                        if connection_progress(ui, &text, true) {
                            action = FormAction::Cancel;
                        }
                    } else if self.studio.is_some() {
                        if connection_progress(
                            ui,
                            &self.studio_progress,
                            self.studio_cancel.is_some(),
                        ) && let Some(cancel) = &self.studio_cancel
                        {
                            cancel.store(true, std::sync::atomic::Ordering::Release);
                            self.remember_after_login = false;
                        }
                    } else if self.profile_save.is_some() {
                        ui.spinner();
                        theme::hint(ui, t("正在保存连接配置…"));
                    } else {
                        ui.add_enabled_ui(!busy, |ui| {
                            let chevron = if self.advanced {
                                Glyph::ChevronUp
                            } else {
                                Glyph::ChevronDown
                            };
                            if theme::command(ui, chevron, t("高级设置")).clicked() {
                                self.advanced = !self.advanced;
                                self.profile.advanced_open = self.advanced;
                                self.scroll_advanced = self.advanced;
                                ctx.request_repaint();
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let connect = ui
                                    .add_enabled_ui(self.can_connect(), |ui| {
                                        theme::button(ui, t("连接"), true)
                                    })
                                    .inner;
                                #[cfg(feature = "qa")]
                                if let Some(qa) = &mut self.qa {
                                    qa.home_connect_control(&connect, ui.clip_rect());
                                }
                                if connect.clicked() {
                                    action = FormAction::Connect;
                                }
                                if self.profile.screen == ScreenMode::Original
                                    && !self.profile.read_only
                                    && theme::command(ui, Glyph::Folder, t("文件工具"))
                                        .on_hover_text(t("单独打开文件会话，可能需要 Mac 账户。"))
                                        .clicked()
                                {
                                    action = FormAction::Studio;
                                }
                            });
                        });
                    }
                });
            });
        if discarded {
            ctx.request_repaint();
            return;
        }
        if (!self.password.is_empty() && !self.profile.matches_credential(&before))
            || self
                .credential_source
                .as_ref()
                .is_some_and(|source| !self.profile.matches_credential(source))
        {
            self.clear_login_password();
            theme::forget_password_edit(ctx, password_id());
            self.inform(t("连接地址或验证方式已更改，请重新输入密码。"));
        }
        if self.profile.virtual_resolution == VirtualResolution::FixedWindow
            && let Ok(size) = self.fixed_window_size()
        {
            self.profile.fixed_window = size;
        }
        if crate::profiles::preferences_changed(&before, &self.profile)
            && self.preference_error.take().is_some()
        {
            self.status = None;
        }
        if let Some(field) = self.status.as_ref().and_then(|notice| notice.invalid_field)
            && self.next_login_field() != Some(field)
        {
            self.status = None;
        }
        self.record_preferences(before);
        if matches!(action, FormAction::None)
            && !busy
            && self.profile_save.is_none()
            && self.can_connect()
            && !self.delete_confirmation
            && !self.confirm_rebind
            && (password_enter || address_enter || account_enter)
            && !egui::Popup::is_any_open(ctx)
        {
            // Enter on the account edits the password, even if one is saved.
            // The Connect button still allows a separate Studio login.
            match self.next_login_field() {
                Some(field @ (LoginField::Account | LoginField::Password))
                    if !password_enter || self.profile.screen == ScreenMode::Dynamic =>
                {
                    self.form_focus = Some(field);
                    ctx.request_repaint();
                }
                None if account_enter => {
                    self.form_focus = Some(LoginField::Password);
                    ctx.request_repaint();
                }
                _ => action = FormAction::Connect,
            }
        }
        let required = self.required_login_field(&action);
        if (!matches!(action, FormAction::None | FormAction::Cancel)
            || (self.preference_error.is_none()
                && self.preferences_have_saved_host()
                && !ctx.wants_keyboard_input()))
            && let Err(error) = self.flush_preferences()
        {
            self.fail(error);
            ctx.request_repaint();
            if !matches!(action, FormAction::Wake) {
                action = FormAction::None;
            }
        }
        match action {
            FormAction::None => {}
            FormAction::Connect if self.profile.host.trim().is_empty() => {
                self.fail(t("请输入 Mac 地址或查找设备。"));
            }
            FormAction::Connect => self.connect(ctx),
            FormAction::Compatibility => self.connect_native(ctx, true),
            FormAction::Cancel => {
                self.stop(ctx);
                self.inform(t("连接已取消。"));
            }
            FormAction::Wake => self.wake_mac(ctx),
            FormAction::Studio => self.launch_studio(ctx, false),
        }
        // A save can reject the endpoint before a connection is attempted.
        // Keep unrelated configuration or network errors until resolved.
        if let Some(field) = required
            && let Some(notice) = self.status.as_mut().filter(|n| n.error)
            && (matches!(field, LoginField::Address | LoginField::Port)
                || self.preference_error.is_none()
                    && crate::connection::validate(&self.profile).is_ok())
        {
            notice.invalid_field = Some(field);
            self.form_focus = Some(field);
            ctx.request_repaint();
        }
    }

    fn mode_picker(&mut self, ui: &mut Ui) {
        display_mode_heading(
            ui,
            self.profile.screen,
            &mut self.profile.virtual_resolution,
        );
        let fixed = matches!(
            self.profile.virtual_resolution,
            VirtualResolution::FixedWindow | VirtualResolution::Fixed4k
        );
        egui::Frame::new()
            .fill(palette(ui).app)
            .corner_radius(6)
            .inner_margin(3)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 3.0) / 2.0;
                    for (value, label, description) in [
                        (
                            ScreenMode::Dynamic,
                            if fixed {
                                t("创建虚拟屏")
                            } else {
                                t("随窗口创建虚拟屏")
                            },
                            if self.profile.ssh {
                                t("SSH 标准虚拟会话")
                            } else if fixed {
                                t("高性能，固定虚拟屏分辨率")
                            } else {
                                t("高性能，随窗口调整")
                            },
                        ),
                        (
                            ScreenMode::Original,
                            t("使用 Mac 原屏"),
                            t("保持 Mac 分辨率"),
                        ),
                    ] {
                        if mode_tile(ui, width, self.profile.screen == value, label, description)
                            .clicked()
                        {
                            self.profile.screen = value;
                            if value == ScreenMode::Dynamic {
                                self.profile.auth = Auth::Mac;
                            }
                        }
                    }
                });
            });
        if self.profile.screen == ScreenMode::Dynamic
            && self.profile.virtual_resolution == VirtualResolution::FixedWindow
        {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let label = ui.label(
                    egui::RichText::new(t("初始画面区（物理像素）"))
                        .color(palette(ui).text)
                        .size(13.0)
                        .strong(),
                );
                let response = ui
                    .add_sized(
                        [138.0, 34.0],
                        egui::TextEdit::singleline(&mut self.fixed_window_input)
                            .hint_text(t("宽 × 高"))
                            .char_limit(32)
                            .margin(egui::Margin::symmetric(10, 6)),
                    )
                    .labelled_by(label.id);
                underline(ui, &response);
            });
            if let Err(error) = self.fixed_window_size() {
                ui.label(
                    egui::RichText::new(error)
                        .size(13.0)
                        .color(palette(ui).danger),
                );
            }
        }
    }

    fn can_connect(&self) -> bool {
        self.profile.screen != ScreenMode::Dynamic
            || self.profile.virtual_resolution != VirtualResolution::FixedWindow
            || self.fixed_window_size().is_ok()
    }

    fn advanced_fields(&mut self, ui: &mut Ui, action: &mut FormAction) {
        ui.add_space(5.0);
        let name = field_label(ui, t("连接名称"));
        field(ui, name, &mut self.profile.name, t("可选"), 80);
        theme::hint(ui, t("高级选项自动保存。更改已记密设备的连接路径需确认。"));
        egui::CollapsingHeader::new(t("显示与性能")).default_open(true).show(ui,|ui|{
        if self.profile.screen == ScreenMode::Dynamic && !self.profile.ssh {
            let label = |codec| match codec {
                VideoCodec::Auto => t("自动"),
                VideoCodec::H264 => "H.264",
                VideoCodec::Hevc => t("HEVC 4:4:4（实验）"),
            };
            egui::ComboBox::from_label(t("视频格式"))
                .selected_text(label(self.profile.video_codec))
                .show_ui(ui, |ui| {
                    for codec in [VideoCodec::Auto, VideoCodec::H264, VideoCodec::Hevc] {
                        ui.selectable_value(&mut self.profile.video_codec, codec, label(codec));
                    }
                });
            if !cfg!(feature = "legacy") {
                if self.profile.video_codec == VideoCodec::Auto {
                    theme::hint(ui, t("自动模式仅在确认本机支持 HEVC 4:4:4 硬件解码时优先使用该格式，否则使用 H.264。"));
                }
                standard_fallback(ui, &mut self.profile);
                ui.checkbox(&mut self.profile.mute_on_connect, t("连接时静音"));
            }
            ui.checkbox(&mut self.profile.keep_awake, t("会话期间保持 Mac 唤醒"))
                .on_hover_text(t("需要在 Mac 上启用远程登录（SSH），并允许此 Mac 账户登录。会话期间防止 Mac 因空闲熄屏或休眠，实体显示器也可能保持亮起。"));
        }
        crate::quality::preference(ui, &mut self.profile);
        if self.profile.screen == ScreenMode::Dynamic {
            ui.horizontal_wrapped(|ui| {
                if theme::button(ui, t("兼容连接"), false)
                    .on_hover_text(t("高性能连接遇到问题时，使用标准 VNC 协议连接 Mac。"))
                    .clicked()
                {
                    *action = FormAction::Compatibility;
                }
                ui.add_enabled(self.profile.auth == Auth::Mac,
                    egui::Checkbox::new(&mut self.profile.virtual_display, t("兼容连接使用独立会话")))
                    .on_hover_text(t("以标准协议请求 Mac 提供独立的登录会话。"));
            });
        }
        });
        egui::CollapsingHeader::new(t("键鼠与剪贴板"))
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.profile.read_only, t("仅查看"));
                    let control = !self.profile.read_only;
                    ui.add_enabled(
                        control,
                        egui::Checkbox::new(&mut self.profile.clipboard, t("同步剪贴板")),
                    );
                });
                ui.add_enabled_ui(!self.profile.read_only, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.profile.clipboard_to_mac, "Windows → Mac");
                        ui.checkbox(&mut self.profile.clipboard_to_windows, "Mac → Windows");
                    });
                    if self.profile.clipboard && !self.profile.read_only {
                        if self.profile.clipboard_to_mac {
                            ui.weak(t(
                                "切到其他应用或最小化后，新复制的内容仍只发给最近操作的 Mac。",
                            ));
                        }
                        if self.profile.clipboard_to_windows {
                            ui.weak(t("只有前台远程窗口可以更新 Windows 剪贴板。"));
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label(t("滚轮方向"));
                        ui.radio_value(&mut self.profile.reverse_scroll, false, t("Mac 习惯"));
                        ui.radio_value(&mut self.profile.reverse_scroll, true, t("Windows 习惯"));
                    });
                    if !cfg!(feature = "legacy") || self.profile.screen == ScreenMode::Original {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(t("输入法"));
                            ui.radio_value(&mut self.profile.windows_ime, false, t("Mac 输入法"));
                            ui.radio_value(
                                &mut self.profile.windows_ime,
                                true,
                                t("Windows 输入法"),
                            );
                        });
                        ui.weak(if self.profile.windows_ime {
                            t("在 Windows 选字后发送文字，候选框靠近远程指针。")
                        } else {
                            t("在 Mac 上切换输入法，候选框由 Mac 显示。")
                        });
                    }
                    modifier_choice(ui, &mut self.profile.key_layout);
                });
            });
        egui::CollapsingHeader::new(t("网络与唤醒"))
            .default_open(true)
            .show(ui, |ui| {
                ui.checkbox(&mut self.profile.reconnect, t("自动重连"));
                let label = field_label(ui, t("备用地址"));
                ui.add_enabled_ui(!self.profile.ssh, |ui| {
                    field(
                        ui,
                        label,
                        &mut self.profile.fallback,
                        t("可选，主机名或地址:端口"),
                        320,
                    )
                });
                theme::hint(ui, t("备用地址应指向同一台 Mac，仅在直连失败时尝试。"));
                ui.checkbox(&mut self.profile.ssh, t("通过 SSH 隧道连接"));
                if !self.profile.ssh
                    && self.profile.auth == Auth::Mac
                    && let Ok(endpoint) = crate::connection::endpoint(&self.profile)
                {
                    ui.menu_button(t("重置 Mac 身份信任"), |ui| {
                        ui.label(tf(
                            "核实 {} 是你的 Mac 后，再忘记此地址的登录密钥。",
                            &[&endpoint.label()],
                        ));
                        if ui.button(t("忘记登录密钥")).clicked() {
                            match ard_core::identity::HostIdentity::for_endpoint(
                                &endpoint.host,
                                endpoint.port,
                            )
                            .and_then(|identity| identity.forget())
                            {
                                Ok(()) => self.inform(
                                    t("下次连接将重新记住这台 Mac 的登录密钥。").to_owned(),
                                ),
                                Err(_) => self.fail(t(ard_core::identity::UNAVAILABLE).to_owned()),
                            }
                            ui.close();
                        }
                        let ssh_endpoint = crate::connection::Endpoint {
                            host: endpoint.host.clone(),
                            port: 22,
                        };
                        ui.label(tf(
                            "核实 {} 是你的 Mac 后，再忘记防休眠所用的 SSH 主机密钥。",
                            &[&ssh_endpoint.label()],
                        ));
                        if ui.button(t("忘记防休眠 SSH 主机密钥")).clicked() {
                            match ard_core::identity::HostIdentity::for_ssh_endpoint(
                                &ssh_endpoint.host,
                                ssh_endpoint.port,
                            )
                            .and_then(|identity| identity.forget())
                            {
                                Ok(()) => self.inform(t(
                                    "下次保持 Mac 唤醒时将重新记住这台 Mac 的 SSH 主机密钥。",
                                )),
                                Err(_) => self.fail(t("无法重置防休眠 SSH 主机密钥。")),
                            }
                            ui.close();
                        }
                    });
                }
                if self.profile.ssh {
                    row(
                        ui,
                        t("SSH 主机"),
                        t("SSH 端口"),
                        100.0,
                        |ui, label| {
                            field(
                                ui,
                                label,
                                &mut self.profile.ssh_host,
                                t("留空时使用主机地址"),
                                255,
                            );
                        },
                        |ui, label| {
                            field(ui, label, &mut self.profile.ssh_port, "22", 5);
                        },
                    );
                    let label = field_label(ui, t("SSH 用户"));
                    field(
                        ui,
                        label,
                        &mut self.profile.ssh_user,
                        t("远程登录的用户名"),
                        256,
                    );
                    let label = field_label(ui, t("SSH 私钥"));
                    field(
                        ui,
                        label,
                        &mut self.profile.ssh_identity,
                        t("可选，使用 OpenSSH 默认私钥或 ssh-agent"),
                        2048,
                    );
                    theme::hint(
                        ui,
                        t("使用 Windows OpenSSH 建立隧道，并保留已记录的 SSH 主机密钥。"),
                    );
                }
                field_label(ui, t("局域网唤醒"));
                ui.horizontal(|ui| {
                    let available = (ui.available_width() - 115.0).max(170.0);
                    ui.allocate_ui_with_layout(
                        vec2(available, 33.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            field(
                                ui,
                                label,
                                &mut self.profile.wake_mac,
                                t("网卡 MAC 地址，例如 00:11:22:33:44:55"),
                                32,
                            );
                        },
                    );
                    let enabled = self.wake.is_none() && !self.profile.wake_mac.trim().is_empty();
                    if ui
                        .add_enabled(
                            enabled,
                            egui::Button::new(if self.wake.is_some() {
                                t("发送中…")
                            } else {
                                t("唤醒 Mac")
                            }),
                        )
                        .clicked()
                    {
                        *action = FormAction::Wake;
                    }
                });
                if let Some(status) = &self.wake_status {
                    show_notice(ui, status);
                }
            });
    }

    pub fn locked_ui(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill))
            .show(ctx, |_| {});
        egui::Area::new(egui::Id::new("locked"))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                theme::card(ui).show(ui, |ui| {
                    ui.set_width(359.0);
                    theme::heading(ui, t("互已锁定"), 26.0);
                    theme::hint(ui, t("使用 Windows Hello 验证身份，打开已保存的连接。"));
                    ui.add_space(13.0);
                    if ui
                        .add_enabled_ui(self.verify.is_none(), |ui| {
                            theme::button(ui, t("通过 Windows Hello 解锁"), true)
                        })
                        .inner
                        .clicked()
                    {
                        self.verify(ctx, Verification::UnlockApp);
                    }
                    if let Some(status) = &self.status {
                        ui.add_space(8.0);
                        show_notice(ui, status);
                    }
                });
            });
    }

    pub fn unlock_dialog(&mut self, ctx: &egui::Context) {
        let (Some(permit), Some(viewer)) = (self.confirm_type.take(), self.viewer.as_mut()) else {
            return;
        };
        viewer.prepare_dialog();
        if !viewer.can_type() || !permit.valid_for(&viewer.control) {
            viewer.show_notice(ctx, t("会话已改变，未输入密码。"));
            return;
        }
        let (confirm, close) = crate::viewer::confirm_password(ctx);
        if confirm {
            self.verify(ctx, Verification::TypePassword(permit));
        } else if !close {
            self.confirm_type = Some(permit);
        }
    }
}

fn mode_tile(
    ui: &mut Ui,
    width: f32,
    active: bool,
    label: &str,
    description: &str,
) -> egui::Response {
    let colors = palette(ui);
    let wrap = (width - 34.0).max(1.0);
    let title = ui.painter().layout(
        label.to_owned(),
        egui::FontId::proportional(14.0),
        colors.text,
        wrap,
    );
    let body = ui.painter().layout(
        description.to_owned(),
        egui::FontId::proportional(12.0),
        colors.muted,
        wrap,
    );
    let text_height = title.size().y + 3.0 + body.size().y;
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, (text_height + 16.0).max(53.0)), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, active, label)
    });
    let fill = if active {
        colors.surface
    } else if response.hovered() {
        colors.hover
    } else {
        colors.app
    };
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 4, fill);
    if active || response.has_focus() {
        painter.rect_stroke(
            rect,
            4,
            Stroke::new(
                1.0_f32,
                if response.has_focus() {
                    colors.accent
                } else {
                    colors.line
                },
            ),
            egui::StrokeKind::Inside,
        );
    }
    let text_top = rect.center().y - text_height / 2.0;
    let radio = egui::pos2(rect.min.x + 15.0, text_top + 8.0);
    painter.circle_stroke(
        radio,
        4.5,
        Stroke::new(1.0_f32, if active { colors.accent } else { colors.muted }),
    );
    if active {
        painter.circle_filled(radio, 2.5, colors.accent);
    }
    let origin = egui::pos2(rect.min.x + 27.0, text_top);
    let body_offset = title.size().y + 3.0;
    painter.galley(origin, title, colors.text);
    painter.galley(origin + vec2(0.0, body_offset), body, colors.muted);
    response
}

pub(crate) fn standard_fallback(ui: &mut Ui, profile: &mut Profile) {
    if profile.video_codec == VideoCodec::Hevc {
        theme::hint(ui, t("已指定 HEVC 4:4:4，不会自动改用其他格式或标准模式。"));
        return;
    }
    ui.checkbox(
        &mut profile.allow_standard_fallback,
        t("高性能模式不可用时允许切换到标准虚拟屏"),
    );
    theme::hint(
        ui,
        t(if profile.allow_standard_fallback {
            "标准模式没有远程声音。下次手动连接会重新尝试高性能模式。"
        } else {
            "高性能模式不可用时会提示原因。网络中断仍按自动重连设置处理。"
        }),
    );
}

fn device_row(
    ui: &mut Ui,
    identity: impl std::hash::Hash,
    name: &str,
    address: &str,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let colors = palette(ui);
    let height = if address.is_empty() { 38.0 } else { 48.0 };
    // New services may be inserted above a row between mouse down and up.
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), height));
    let response = ui.interact(
        rect,
        ui.make_persistent_id(identity),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, selected, name)
    });
    if selected || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 5, colors.hover);
    }
    if selected {
        let mark =
            egui::Rect::from_center_size(rect.left_center() + vec2(2.0, 0.0), vec2(3.0, 17.0));
        ui.painter().rect_filled(mark, 2, colors.accent);
    }
    theme::draw_glyph(
        ui,
        Glyph::Monitor,
        rect.left_center() + vec2(22.0, 0.0),
        if selected {
            colors.accent
        } else {
            colors.muted
        },
    );
    let painter = ui.painter().with_clip_rect(rect.shrink(5.0));
    let fit = |s: &str, sz: f32| {
        let fits = |text: String| {
            painter
                .layout_no_wrap(text, egui::FontId::proportional(sz), colors.text)
                .size()
                .x
                <= rect.width() - 46.
        };
        let len = s.chars().count();
        if len <= 100 && fits(s.to_owned()) {
            return s.to_owned();
        }
        let shorten = |n: usize| {
            format!(
                "{}…{}",
                s.chars().take(n.div_ceil(2)).collect::<String>(),
                s.chars().skip(len - n / 2).collect::<String>()
            )
        };
        let (mut lo, mut hi) = (0, len.min(100));
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if fits(shorten(mid)) {
                lo = mid
            } else {
                hi = mid - 1
            }
        }
        shorten(lo)
    };
    let offset = if address.is_empty() { 0.0 } else { -9.0 };
    painter.text(
        rect.left_center() + vec2(39.0, offset),
        egui::Align2::LEFT_CENTER,
        fit(name, 14.),
        egui::FontId::proportional(14.0),
        colors.text,
    );
    if !address.is_empty() {
        painter.text(
            rect.left_center() + vec2(39.0, 10.0),
            egui::Align2::LEFT_CENTER,
            fit(address, 12.),
            egui::FontId::proportional(12.0),
            colors.muted,
        );
    }
    if address.is_empty() {
        response
    } else {
        response.on_hover_text(format!("{name}\n{address}"))
    }
}

fn section(ui: &mut Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(13.0)
            .strong()
            .color(palette(ui).muted),
    );
}

fn field_label(ui: &mut Ui, name: &str) -> egui::Id {
    ui.label(
        egui::RichText::new(name)
            .color(palette(ui).text)
            .size(13.0)
            .strong(),
    )
    .id
}

fn field(
    ui: &mut Ui,
    label: egui::Id,
    value: &mut String,
    hint: &str,
    max: usize,
) -> egui::Response {
    let response = ui
        .add_sized(
            [ui.available_width(), 34.0],
            egui::TextEdit::singleline(value)
                .hint_text(egui::RichText::new(hint).color(palette(ui).muted))
                .char_limit(max)
                .margin(egui::Margin::symmetric(10, 6)),
        )
        .labelled_by(label);
    underline(ui, &response);
    response
}

fn underline(ui: &Ui, response: &egui::Response) {
    let line = response.rect.shrink2(vec2(3.5, 0.8));
    let stroke = if response.has_focus() {
        Stroke::new(2.0_f32, palette(ui).accent)
    } else {
        Stroke::new(1.0_f32, palette(ui).underline)
    };
    ui.painter()
        .line_segment([line.left_bottom(), line.right_bottom()], stroke);
}

fn password_field(
    ui: &mut Ui,
    label: egui::Id,
    password: &mut String,
    visible: &mut bool,
) -> egui::Response {
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 46.0).max(80.0);
        let response = ui
            .add_sized(
                [width, 34.0],
                egui::TextEdit::singleline(password)
                    .id(password_id())
                    .hint_text(egui::RichText::new(t("输入密码")).color(palette(ui).muted))
                    .margin(egui::Margin::symmetric(10, 6))
                    .password(!*visible)
                    .char_limit(512),
            )
            .labelled_by(label);
        underline(ui, &response);
        if !response.has_focus() {
            theme::forget_password_edit(ui.ctx(), password_id());
        }
        let glyph = if *visible { Glyph::EyeOff } else { Glyph::Eye };
        if theme::command(ui, glyph, "")
            .on_hover_text(if *visible {
                t("隐藏密码")
            } else {
                t("显示密码")
            })
            .clicked()
        {
            *visible = !*visible;
        }
        response
    })
    .inner
}

fn row(
    ui: &mut Ui,
    left_label: &str,
    right_label: &str,
    right_width: f32,
    left: impl FnOnce(&mut Ui, egui::Id),
    right: impl FnOnce(&mut Ui, egui::Id),
) {
    ui.horizontal_top(|ui| {
        let left_width =
            (ui.available_width() - right_width - ui.spacing().item_spacing.x).max(105.0);
        ui.allocate_ui_with_layout(vec2(left_width, 60.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(left_width);
            let label = field_label(ui, left_label);
            left(ui, label);
        });
        ui.allocate_ui_with_layout(
            vec2(right_width, 60.0),
            Layout::top_down(Align::Min),
            |ui| {
                ui.set_width(right_width);
                let label = field_label(ui, right_label);
                right(ui, label);
            },
        );
    });
}

/// Reserve the action before measuring a potentially long host name.
fn connection_progress(ui: &mut Ui, message: &str, can_cancel: bool) -> bool {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let cancel = can_cancel && theme::button(ui, t("取消"), false).clicked();
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spinner();
            let text = egui::RichText::new(message).color(palette(ui).muted);
            ui.add(egui::Label::new(text).truncate())
                .on_hover_text(message);
        });
        cancel
    })
    .inner
}

fn show_notice(ui: &mut Ui, notice: &Notice) {
    let colors = palette(ui);
    let accent = if notice.error {
        colors.danger
    } else {
        colors.good
    };
    let pale = if notice.error {
        colors.danger_bg
    } else {
        colors.good_bg
    };
    egui::Frame::new()
        .fill(pale)
        .corner_radius(7.0)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(&notice.text).size(13.0).color(accent));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::{Role, TreeUpdate};

    fn render_display_heading(width: f32, mode: ScreenMode) -> TreeUpdate {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut choice = VirtualResolution::FixedWindow;
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(width, 180.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .show(ctx, |ui| display_mode_heading(ui, mode, &mut choice));
            },
        )
        .platform_output
        .accesskit_update
        .unwrap()
    }

    #[test]
    fn display_choice_is_right_aligned_and_wraps_without_a_visible_label() {
        let choice_name = t("虚拟屏分辨率");
        for (width, inline) in [(430.0, true), (205.0, false)] {
            let tree = render_display_heading(width, ScreenMode::Dynamic);
            let title = tree
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.role() == Role::Label && node.value() == Some(t("显示方式")))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap();
            let choice = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::ComboBox)
                .unwrap()
                .1
                .clone();
            assert_eq!(choice.label(), Some(choice_name));
            assert_eq!(choice.value(), Some(t("自定义画面尺寸")));
            assert!(!tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::Label && node.value() == Some(choice_name)
            }));
            let bounds = choice.bounds().unwrap();
            assert!(
                bounds.x1 <= f64::from(width) && bounds.x1 > f64::from(width - 14.0),
                "{bounds:?}"
            );
            if inline {
                assert!(
                    title.x1 < bounds.x0 && bounds.y0 <= title.y0 && bounds.y1 >= title.y1,
                    "{title:?}, {bounds:?}"
                );
            } else {
                assert!(title.y1 <= bounds.y0, "{title:?}, {bounds:?}");
            }
        }
        let original = render_display_heading(430.0, ScreenMode::Original);
        assert!(
            !original
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::ComboBox)
        );
    }

    #[test]
    fn virtual_display_menu_shows_the_individual_description_on_hover() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.style_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });
        ctx.enable_accesskit();
        let mut selected = VirtualResolution::Auto;
        let mut render = |time, events| {
            ctx.run(
                egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(720.0, 480.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if time == 0.0 {
                            let button =
                                ui.make_persistent_id(egui::Id::new("virtual-display-resolution"));
                            egui::Popup::open_id(ctx, button.with("popup"));
                        }
                        virtual_display_choice(ui, &mut selected);
                    });
                },
            )
        };
        render(0.0, vec![]);
        let menu = render(0.05, vec![])
            .platform_output
            .accesskit_update
            .unwrap();
        for (index, (_, label, hint)) in VIRTUAL_DISPLAY_OPTIONS.into_iter().enumerate() {
            let item = menu
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(t(label)))
                        .then(|| node.bounds())
                        .flatten()
                })
                .expect(label);
            let pos = egui::pos2(
                ((item.x0 + item.x1) * 0.5) as f32,
                ((item.y0 + item.y1) * 0.5) as f32,
            );
            let time = 1.0 + 2.0 * index as f64;
            render(
                time - 0.5,
                vec![egui::Event::PointerMoved(egui::pos2(500.0, 300.0))],
            );
            render(time, vec![egui::Event::PointerMoved(pos)]);
            render(time + 0.2, vec![]);
            let output = render(time + 1.0, vec![]);
            fn has_text(shape: &egui::Shape, text: &str) -> bool {
                match shape {
                    egui::Shape::Text(shape) => shape.galley.job.text == text,
                    egui::Shape::Vec(children) => {
                        children.iter().any(|shape| has_text(shape, text))
                    }
                    _ => false,
                }
            }
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|shape| has_text(&shape.shape, t(hint))),
                "{label} at {pos:?}"
            );
        }
        assert_eq!(selected, VirtualResolution::Auto);
    }
}
