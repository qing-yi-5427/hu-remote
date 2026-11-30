use std::time::{Duration, Instant};

use ard_core::{Cursor, DesktopInfo, Event, Frame, Rect as Damage, SessionControl};
use eframe::egui::{
    self, Color32, ColorImage, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};

use crate::clipboard::Clipboard;
use crate::i18n::t;
use crate::input::{self, InputOptions, RemoteInput, Screen};
use crate::profiles::Profile;
use crate::theme::{self, Glyph};

pub enum Action {
    Return,
    Fullscreen,
    Mini,
    Pin,
    Unlock,
    Studio,
}

pub struct Viewer {
    pub control: SessionControl,
    info: DesktopInfo,
    profile: Profile,
    label: String,
    texture: Option<TextureHandle>,
    cursor: Option<CursorImage>,
    cursor_icon: egui::CursorIcon,
    input: RemoteInput,
    clipboard: Clipboard,
    actual_size: bool,
    full_toolbar: bool,
    pan: Vec2,
    zoom_dragging: bool,
    text_entry: bool,
    text: String,
    notice: Option<(String, Instant)>,
    #[cfg(feature = "qa")]
    qa: crate::qa::Frames,
}

struct CursorImage {
    texture: Option<TextureHandle>,
    hotspot: Vec2,
}

#[derive(Clone, Copy, Default)]
pub struct Mode {
    pub fullscreen: bool,
    pub mini: bool,
    pub pin: bool,
}

impl Viewer {
    pub fn new(info: DesktopInfo, control: SessionControl, profile: Profile, hwnd: isize) -> Self {
        let title = profile.title();
        let label = if title.is_empty() {
            info.name.clone()
        } else {
            title.to_owned()
        };
        Self {
            info,
            control,
            profile,
            label,
            texture: None,
            cursor: None,
            cursor_icon: egui::CursorIcon::Default,
            input: RemoteInput::default(),
            clipboard: Clipboard::new(hwnd),
            actual_size: false,
            pan: Vec2::ZERO,
            full_toolbar: false,
            zoom_dragging: false,
            text_entry: false,
            text: String::new(),
            notice: None,
            #[cfg(feature = "qa")]
            qa: crate::qa::Frames::default(),
        }
    }

    pub fn stop(&mut self) {
        self.input
            .release(&self.control, self.profile.mac_shortcuts);
        self.control.disconnect();
    }

    fn notice(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        let duration = Duration::from_secs(3);
        let message = message.into();
        self.notice = Some((t(&message).to_owned(), Instant::now() + duration));
        ctx.request_repaint_after(duration);
    }

    pub fn show_notice(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        self.notice(ctx, message);
    }

    pub fn event(&mut self, ctx: &egui::Context, event: Event) {
        match event {
            Event::FrameReady => {
                if let Some(frame) = self.control.take_frame() {
                    self.update_frame(ctx, frame);
                }
            }
            Event::Clipboard(text) => self.receive_clipboard(ctx, Some(text)),
            Event::ClipboardUnavailable => self.receive_clipboard(ctx, None),
            Event::ClipboardChanged => {
                self.update_clipboard_focus(ctx);
                self.clipboard.changed();
            }
            Event::Cursor(cursor) => self.cursor = Some(cursor_texture(ctx, cursor)),
            Event::SystemCursor(cursor) => {
                self.cursor = None;
                self.cursor_icon = standard_cursor(cursor);
            }
            Event::Bell => self.notice(ctx, t("Mac 发出提示音")),
            _ => {}
        }
    }

    fn receive_clipboard(&mut self, ctx: &egui::Context, text: Option<String>) {
        self.update_clipboard_focus(ctx);
        if let Some(notice) = self.clipboard.incoming(&self.control, text) {
            self.notice(ctx, notice);
        }
    }

    fn update_clipboard_focus(&mut self, ctx: &egui::Context) {
        self.clipboard.update_focus(
            ctx,
            &self.control,
            self.profile.clipboard && !self.profile.read_only,
        );
    }

    fn update_frame(&mut self, ctx: &egui::Context, frame: Frame) {
        let width = usize::from(frame.width);
        let height = usize::from(frame.height);
        if width == 0 || height == 0 || frame.bgra.len() != width * height * 4 {
            return;
        }
        let changed_size = self.info.width != frame.width || self.info.height != frame.height;
        self.info.width = frame.width;
        self.info.height = frame.height;
        if changed_size {
            self.pan = Vec2::ZERO;
        }
        let options = TextureOptions::LINEAR;
        let damage: Vec<_> = frame
            .damage
            .iter()
            .filter(|rect| valid_damage(rect, width, height))
            .collect();
        let damaged_area: usize = damage
            .iter()
            .map(|rect| usize::from(rect.width) * usize::from(rect.height))
            .sum();
        if let Some(texture) = &mut self.texture {
            if changed_size
                || damage.is_empty()
                || damage.len() > 24
                || damaged_area > width * height / 2
            {
                texture.set(full_frame(&frame), options);
            } else {
                for rect in damage {
                    let x = usize::from(rect.x);
                    let y = usize::from(rect.y);
                    let w = usize::from(rect.width);
                    let h = usize::from(rect.height);
                    let mut pixels = Vec::with_capacity(w * h);
                    for row in y..y + h {
                        let offset = (row * width + x) * 4;
                        pixels.extend(
                            frame.bgra[offset..offset + w * 4]
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .map(opaque),
                        );
                    }
                    texture.set_partial([x, y], ColorImage::new([w, h], pixels), options);
                }
            }
        } else {
            self.texture = Some(ctx.load_texture("macdesk-desktop", full_frame(&frame), options));
        }
        #[cfg(feature = "qa")]
        self.qa.observe(frame.width, frame.height);
        self.control.recycle_frame(frame);
    }

    fn toggle_actual(&mut self) {
        self.actual_size = !self.actual_size;
        self.pan = Vec2::ZERO;
    }

    pub fn can_type(&self) -> bool {
        !self.profile.read_only && self.texture.is_some()
    }

    #[cfg(feature = "qa")]
    pub fn qa_frames(&self) -> &crate::qa::Frames {
        &self.qa
    }

    pub fn prepare_dialog(&mut self) {
        self.input
            .release(&self.control, self.profile.mac_shortcuts);
    }

    pub fn type_verified_password(&mut self, value: &str) {
        self.prepare_dialog();
        let _ = self.control.type_text(value);
    }

    pub fn ui(&mut self, ctx: &egui::Context, mode: Mode, modal_open: bool) -> Option<Action> {
        let mut action = None;
        let pointer = ctx.input(|input| input.pointer.hover_pos());
        let show_toolbar = !mode.fullscreen || self.full_toolbar || self.text_entry || modal_open;
        if mode.fullscreen
            && ctx.input(|input| input.key_pressed(egui::Key::F10) && input.modifiers.is_none())
            && !modal_open
            && !self.text_entry
        {
            self.full_toolbar = !self.full_toolbar;
            ctx.request_repaint();
        }
        if ctx.input(|input| input.key_pressed(egui::Key::F11) && input.modifiers.is_none())
            && !modal_open
            && !self.text_entry
        {
            action = Some(Action::Fullscreen);
        }
        if show_toolbar {
            self.toolbar(ctx, mode, &mut action);
        }
        let blocked = egui::Popup::is_any_open(ctx) || self.text_entry || modal_open;
        self.update_clipboard_focus(ctx);
        self.canvas(ctx, blocked, pointer, mode.fullscreen);
        if self.text_entry {
            self.text_window(ctx);
        }
        if let Some(notice) = self.clipboard.poll(ctx, &self.control) {
            self.notice(ctx, notice);
        }
        if let Some((message, until)) = &self.notice {
            if Instant::now() <= *until {
                egui::Area::new(egui::Id::new("viewer-notice"))
                    .anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -23.0))
                    .interactable(false)
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(theme::SURFACE)
                            .corner_radius(8)
                            .inner_margin(10)
                            .show(ui, |ui| {
                                ui.label(message);
                            });
                    });
            } else {
                self.notice = None;
            }
        }
        action
    }

    fn toolbar(&mut self, ctx: &egui::Context, mode: Mode, action: &mut Option<Action>) {
        egui::TopBottomPanel::top("viewer-toolbar")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::APP)
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(ctx, |ui| {
                let icon_only = mode.mini || ui.available_width() < 795.0;
                let label_for = |label: &'static str| if icon_only { "" } else { label };
                ui.horizontal(|ui| {
                    if theme::command(ui, Glyph::Back, label_for(t("断开")))
                        .on_hover_text(t("断开并返回连接列表"))
                        .clicked()
                    {
                        *action = Some(Action::Return);
                    }
                    if !mode.mini {
                        ui.separator();
                        let (rect, _) = ui.allocate_exact_size(vec2(8.0, 24.0), Sense::hover());
                        theme::status_dot(ui, rect.center(), theme::GOOD);
                        let device_width = (ui.available_width() - 480.0).clamp(70.0, 174.0);
                        ui.allocate_ui_with_layout(
                            vec2(device_width, 25.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&self.label).size(14.0).strong(),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        if !icon_only && ui.available_width() >= 590.0 {
                            theme::hint(ui, format!("{} × {}", self.info.width, self.info.height));
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let fullscreen = if mode.fullscreen {
                            t("退出全屏")
                        } else {
                            t("全屏")
                        };
                        if theme::command(ui, Glyph::Fullscreen, label_for(fullscreen))
                            .on_hover_text(format!("{fullscreen} (F11)"))
                            .clicked()
                        {
                            *action = Some(Action::Fullscreen);
                        }
                        theme::command_menu(ui, Glyph::Window, label_for(t("窗口")), |ui| {
                            if ui
                                .button(if mode.mini {
                                    t("恢复窗口")
                                } else {
                                    t("小窗模式")
                                })
                                .clicked()
                            {
                                *action = Some(Action::Mini);
                                ui.close();
                            }
                            if ui
                                .button(if mode.pin {
                                    t("取消置顶")
                                } else {
                                    t("窗口置顶")
                                })
                                .clicked()
                            {
                                *action = Some(Action::Pin);
                                ui.close();
                            }
                            if ui.button(t("刷新画面")).clicked() {
                                let _ = self.control.refresh();
                                ui.close();
                            }
                        })
                        .response
                        .on_hover_text(t("窗口选项"));
                        if theme::command(
                            ui,
                            Glyph::Fit,
                            label_for(if self.actual_size {
                                "1∶1"
                            } else {
                                t("适应窗口")
                            }),
                        )
                        .on_hover_text(if self.actual_size {
                            t("原始像素尺寸。按住 Alt 并拖动可平移。")
                        } else {
                            t("单击切换为原始像素尺寸。")
                        })
                        .clicked()
                        {
                            self.toggle_actual();
                        }
                        if self.profile.read_only {
                            theme::hint(ui, t("仅查看"));
                        } else {
                            self.clipboard_menu(ui, ctx, label_for(t("剪贴板")));
                            self.keys_menu(ui, action, label_for(t("按键")));
                            if theme::command(ui, Glyph::Folder, label_for(t("文件工具")))
                                .on_hover_text(t("打开文件发送与接收工具"))
                                .clicked()
                            {
                                *action = Some(Action::Studio);
                            }
                        }
                    });
                });
            });
    }

    fn canvas(
        &mut self,
        ctx: &egui::Context,
        blocked: bool,
        pointer: Option<Pos2>,
        fullscreen: bool,
    ) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::VIEW))
            .show(ctx, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
                let Some(texture) = &self.texture else {
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        t("正在等待 Mac 画面…"),
                        egui::FontId::proportional(16.0),
                        Color32::WHITE,
                    );
                    return;
                };
                let size = vec2(f32::from(self.info.width), f32::from(self.info.height));
                let zoom = if self.actual_size {
                    ctx.pixels_per_point().recip()
                } else {
                    (rect.width() / size.x).min(rect.height() / size.y)
                };
                let pixel_size = size * zoom;
                let excess = (pixel_size - rect.size()).max(Vec2::ZERO) / 2.0;
                if self.actual_size {
                    let pointer = ctx.input(|input| input.pointer.interact_pos());
                    let alt_drag =
                        ctx.input(|input| input.modifiers.alt && input.pointer.primary_down());
                    if !alt_drag {
                        self.zoom_dragging = false;
                    } else if self.zoom_dragging || pointer.is_some_and(|pos| rect.contains(pos)) {
                        self.zoom_dragging = true;
                        self.pan += ctx.input(|input| input.pointer.delta());
                    }
                }
                self.pan = self.pan.clamp(-excess, excess);
                let image = Rect::from_center_size(rect.center() + self.pan, pixel_size);
                let image = if self.actual_size {
                    let pixels = ctx.pixels_per_point();
                    let origin = (image.min.to_vec2() * pixels).round() / pixels;
                    Rect::from_min_size(origin.to_pos2(), pixel_size)
                } else {
                    image
                };
                let visible = image.intersect(rect);
                let painter = ui.painter().with_clip_rect(rect);
                let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                painter.image(texture.id(), image, uv, Color32::WHITE);
                let screen = Screen {
                    image,
                    clip: visible,
                    width: self.info.width,
                    height: self.info.height,
                };
                let blocked = blocked || self.zoom_dragging;
                if let Some(pos) = pointer
                    .filter(|&pos| !blocked && !self.profile.read_only && screen.contains(pos))
                {
                    if let Some(cursor) = &self.cursor {
                        ctx.set_cursor_icon(egui::CursorIcon::None);
                        if let Some(texture) = &cursor.texture {
                            let cursor_rect = Rect::from_min_size(
                                pos - cursor.hotspot * zoom,
                                texture.size_vec2() * zoom,
                            );
                            painter.with_clip_rect(visible).image(
                                texture.id(),
                                cursor_rect,
                                uv,
                                Color32::WHITE,
                            );
                        }
                    } else {
                        ctx.set_cursor_icon(self.cursor_icon);
                    }
                }
                self.input.process(
                    ctx,
                    &self.control,
                    &screen,
                    &InputOptions {
                        read_only: self.profile.read_only,
                        blocked,
                        mac_shortcuts: self.profile.mac_shortcuts,
                        sync_clipboard: self.profile.clipboard,
                        fullscreen,
                        send_modifiers: !(self.actual_size
                            && ctx.input(|input| input.modifiers.alt)),
                    },
                    &mut self.clipboard,
                );
            });
    }

    fn clipboard_menu(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, label: &str) {
        theme::command_menu(ui, Glyph::Clipboard, label, |ui| {
            if ui
                .checkbox(&mut self.profile.clipboard, t("同步文本"))
                .changed()
            {
                self.update_clipboard_focus(ctx);
                self.notice(
                    ctx,
                    if self.profile.clipboard {
                        t("文本剪贴板同步已开启")
                    } else {
                        t("文本剪贴板同步已暂停")
                    },
                );
            }
            let available = self.profile.clipboard;
            if ui
                .add_enabled(available, egui::Button::new(t("发送 Windows 剪贴板")))
                .clicked()
            {
                let message = self.clipboard.send(&self.control, true);
                self.notice(
                    ctx,
                    message
                        .err()
                        .unwrap_or_else(|| t("已发送剪贴板文本").into()),
                );
                ui.close();
            }
            if ui
                .add_enabled(available, egui::Button::new(t("接收 Mac 剪贴板")))
                .clicked()
            {
                let result = self.clipboard.request(ctx, &self.control);
                self.notice(
                    ctx,
                    result.map_or_else(|err| err.to_string(), |_| t("已请求 Mac 剪贴板").into()),
                );
                ui.close();
            }
        })
        .response
        .on_hover_text(t("剪贴板"));
    }

    fn keys_menu(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>, label: &str) {
        theme::command_menu(ui, Glyph::Keyboard, label, |ui| {
            if ui.button(t("输入文字…")).clicked() {
                self.text_entry = true;
                ui.close();
            }
            if ui.button(t("输入 Mac 密码…")).clicked() {
                *action = Some(Action::Unlock);
                ui.close();
            }
            ui.separator();
            for (label, modifiers, symbol) in [
                (t("⌘ + 空格    Spotlight"), &[input::COMMAND][..], 0x20),
                (t("⌘ + Tab    切换应用"), &[input::COMMAND][..], 0xff09),
                (t("⌘ + 反引号    切换窗口"), &[input::COMMAND][..], 0x60),
                (
                    t("⌘ + Option + Esc    强制退出"),
                    &[input::COMMAND, input::OPTION][..],
                    0xff1b,
                ),
                (
                    t("⌘ + Control + Q    锁定屏幕"),
                    &[input::COMMAND, input::CONTROL][..],
                    u32::from(b'q'),
                ),
            ] {
                if ui.button(label).clicked() {
                    self.input
                        .chord(&self.control, self.profile.mac_shortcuts, modifiers, symbol);
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text(t("Mac 快捷键与文字输入"));
    }

    fn text_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut send = false;
        egui::Window::new(t("向 Mac 输入文字"))
            .id(egui::Id::new("remote-text-entry"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                theme::hint(ui, t("把文字输入到 Mac 当前焦点位置。"));
                let field = ui.add(
                    egui::TextEdit::multiline(&mut self.text)
                        .desired_rows(4)
                        .desired_width(350.0)
                        .char_limit(4096),
                );
                if !ctx.memory(|memory| memory.focused().is_some()) {
                    field.request_focus();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    send = ui
                        .add_enabled_ui(!self.text.is_empty(), |ui| {
                            theme::button(ui, t("输入到 Mac"), true)
                        })
                        .inner
                        .clicked();
                });
            });
        if send {
            self.prepare_dialog();
            if let Err(error) = self.control.type_text(&self.text) {
                self.notice(ctx, error.to_string());
            }
            self.text.clear();
        }
        self.text_entry = open && !send;
    }

    pub fn fullscreen_changed(&mut self, ctx: &egui::Context, fullscreen: bool) {
        self.full_toolbar = false;
        if fullscreen {
            self.notice(ctx, t("F11 退出全屏 · F10 显示工具栏"));
        }
    }
}

fn opaque(pixel: &[u8; 4]) -> Color32 {
    Color32::from_rgb(pixel[2], pixel[1], pixel[0])
}

fn full_frame(frame: &Frame) -> ColorImage {
    let size = [usize::from(frame.width), usize::from(frame.height)];
    ColorImage::new(
        size,
        frame.bgra.as_chunks::<4>().0.iter().map(opaque).collect(),
    )
}

fn valid_damage(rect: &Damage, width: usize, height: usize) -> bool {
    rect.width != 0
        && rect.height != 0
        && usize::from(rect.x) + usize::from(rect.width) <= width
        && usize::from(rect.y) + usize::from(rect.height) <= height
}

fn cursor_texture(ctx: &egui::Context, cursor: Cursor) -> CursorImage {
    let width = usize::from(cursor.width);
    let height = usize::from(cursor.height);
    let texture = if width == 0 || height == 0 || cursor.bgra.len() != width * height * 4 {
        None
    } else {
        let pixels = cursor
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| Color32::from_rgba_unmultiplied(pixel[2], pixel[1], pixel[0], pixel[3]))
            .collect();
        Some(ctx.load_texture(
            "macdesk-cursor",
            ColorImage::new([width, height], pixels),
            TextureOptions::LINEAR,
        ))
    };
    CursorImage {
        texture,
        hotspot: vec2(f32::from(cursor.hotspot_x), f32::from(cursor.hotspot_y)),
    }
}

fn standard_cursor(id: u8) -> egui::CursorIcon {
    use egui::CursorIcon::*;
    match id {
        1 => Text,
        2 => Crosshair,
        3 => Grabbing,
        4 => Grab,
        5 => PointingHand,
        6 => Wait,
        7 => Help,
        8 => NotAllowed,
        9 => Move,
        10 => ResizeVertical,
        11 => ResizeHorizontal,
        _ => Default,
    }
}
