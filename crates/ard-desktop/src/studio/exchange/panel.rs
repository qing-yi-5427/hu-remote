// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Native modal UI mirroring the Windows viewer's transfer actions.
use super::{
    Exchange, Op, Page, Progress, Purpose, Read, Type,
    files::{self, Owner},
};
use crate::{
    i18n::t,
    profiles::Profile,
    theme::{self, Glyph},
};
use ard_core::SessionControl;
use clipboard_win::raw;
use eframe::egui::{self, Button, TextEdit, Ui};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

impl Exchange {
    pub fn send_button(&mut self, ui: &mut Ui, c: &SessionControl, p: &Profile) {
        self.setup(ui.ctx(), c, p);
        ui.add_enabled_ui(
            self.writable && !self.blocking() && !self.cancelling,
            |ui| {
                if theme::command(ui, Glyph::Folder, "")
                    .on_hover_text(t("发送文件"))
                    .clicked()
                {
                    self.open(Page::Upload, p);
                }
            },
        );
    }

    pub fn menu(&mut self, ui: &mut Ui, c: &SessionControl, p: &Profile) {
        self.setup(ui.ctx(), c, p);
        let enabled = self.writable && !self.blocking() && !self.cancelling;
        for (caption, kind) in [
            ("发送文件", Page::Upload),
            ("接收文件", Page::Download),
            ("图片和文本剪贴板", Page::Clipboard),
        ] {
            if ui.add_enabled(enabled, Button::new(t(caption))).clicked() {
                self.open(kind, p);
                ui.close();
            }
        }
    }
    pub fn panel(&mut self, ctx: &egui::Context, c: &SessionControl) {
        let Some(page) = self.page else {
            return;
        };
        let mut close = false;
        let response = egui::Modal::new(egui::Id::new("studio-exchange")).show(ctx, |ui| {
            let area = ctx.content_rect().size();
            let width = (area.x - 60.0).clamp(260.0, 520.0);
            ui.set_width(width);
            ui.heading(t(match page {
                Page::Upload => "发送文件到 Mac",
                Page::Download => "从 Mac 接收文件",
                Page::Clipboard => "剪贴板",
            }));
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height((area.y - 172.0).max(100.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add_enabled_ui(!self.busy() && self.writable && self.focused, |ui| {
                        match page {
                            Page::Upload => self.upload_ui(ui, c),
                            Page::Download => self.download_ui(ui, c),
                            Page::Clipboard => self.clipboard_ui(ui, c),
                        }
                        if self.receipt.is_some() {
                            self.receipt_ui(ui, c);
                        }
                    });
                });
            ui.separator();
            if let Some(p) = &self.progress {
                p.show(ui, self.uploaded.len(), self.selected.len());
            } else {
                if self.busy() {
                    ui.spinner();
                }
                if !self.message.is_empty() {
                    egui::ScrollArea::vertical()
                        .id_salt("feedback")
                        .max_height(58.0)
                        .show(ui, |ui| {
                            ui.label(&self.message);
                        });
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui
                    .button(t(if self.busy() { "取消" } else { "关闭" }))
                    .clicked();
            });
        });
        if close || response.should_close() {
            self.close(c);
        }
    }

    fn upload_ui(&mut self, ui: &mut Ui, c: &SessionControl) {
        ui.label(t("可多选并依次发送，每个文件最多 128 MiB。"));
        if ui.button(t("选择 Windows 文件…")).clicked()
            && let Some(files) = Owner(self.hwnd).dialog("Windows 文件").pick_files()
        {
            self.selected = files.into();
            self.uploaded.clear();
            self.message.clear();
        }
        if !self.selected.is_empty() {
            let mut names = self
                .selected
                .iter()
                .take(12)
                .filter_map(|p| p.file_name())
                .map(|s| s.to_string_lossy())
                .collect::<Vec<_>>()
                .join("、");
            if self.selected.len() > 12 {
                names.push('…');
            }
            ui.label(format!("{} · {}", self.selected.len(), names));
        }
        if let Some(home) = &self.home {
            ui.horizontal_wrapped(|ui| {
                for (label, folder) in [
                    ("下载", "Downloads"),
                    ("桌面", "Desktop"),
                    ("文稿", "Documents"),
                ] {
                    if ui.button(t(label)).clicked() {
                        self.folder = format!("{home}/{folder}");
                    }
                }
            });
        }
        ui.label(t("Mac 目标文件夹（完整路径）"));
        ui.add(
            TextEdit::singleline(&mut self.folder)
                .hint_text("/Users/name/Downloads")
                .char_limit(2048)
                .desired_width(f32::INFINITY),
        );
        if ui.button(t("发送")).clicked() {
            self.next_upload(ui.ctx(), c);
        }
    }

    fn download_ui(&mut self, ui: &mut Ui, c: &SessionControl) {
        ui.label(t("单个文件最多 128 MiB。关闭面板将清除未保存的结果。"));
        ui.add_enabled_ui(self.receipt.is_none(), |ui| {
            if ui.button(t("读取 Finder 中选中的文件")).clicked() {
                self.finder.clear();
                let mut success = true;
                for (sym, down) in [
                    (0xffe9, true),
                    (0xffeb, true),
                    (99, true),
                    (99, false),
                    (0xffeb, false),
                    (0xffe9, false),
                ] {
                    success &= c.key(sym, down).is_ok();
                }
                if success {
                    self.finder_due = Some(Instant::now() + Duration::from_millis(160));
                    self.status("正在等待 Mac…");
                    ui.ctx().request_repaint();
                } else {
                    self.status("操作失败。");
                }
            }
            for path in &self.finder {
                if ui.selectable_label(&self.path == path, path).clicked() {
                    self.path = path.clone();
                }
            }
            ui.label(t("Mac 文件（完整路径）"));
            ui.add(
                TextEdit::singleline(&mut self.path)
                    .hint_text("/Users/name/Documents/example.pdf")
                    .char_limit(2048)
                    .desired_width(f32::INFINITY),
            );
            if ui.button(t("接收")).clicked() {
                let path = self.path.trim();
                match c.download_file(path.to_owned()) {
                    Ok(()) => {
                        self.progress = Some(Progress::new(
                            false,
                            path.rsplit('/').next().unwrap_or_default().to_owned(),
                            0,
                        ))
                    }
                    Err(e) => self.status(&e.to_string()),
                }
            }
        });
    }

    fn clipboard_ui(&mut self, ui: &mut Ui, c: &SessionControl) {
        ui.label(t("图片剪贴板"));
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.to_mac, Button::new(t("选择图片发送")))
                .clicked()
                && let Some(path) = Owner(self.hwnd)
                    .dialog("选择图片发送")
                    .add_filter("PNG / JPEG", &["png", "jpg", "jpeg"])
                    .pick_file()
            {
                self.status("正在读取 Windows 文件…");
                self.start_work(ui.ctx(), c, Op::ImagePath(path));
            }
            if ui
                .add_enabled(self.to_mac, Button::new(t("发送 Windows 剪贴板图片")))
                .clicked()
            {
                if let Some(seq) = macdesk_studio::image_sequence() {
                    self.images.0.borrow_mut().queue(seq, Purpose::Manual);
                    self.status("正在读取 Windows 剪贴板…");
                    ui.ctx().request_repaint();
                } else {
                    self.status("Windows 剪贴板中没有 PNG 或 JPEG 图片。");
                }
            }
            if ui
                .add_enabled(self.to_windows, Button::new(t("读取 Mac 剪贴板图片")))
                .clicked()
            {
                self.receipt = None;
                self.request(c, Read::Image);
                ui.ctx().request_repaint();
            }
        });
        ui.separator();
        ui.label(t("文本剪贴板"));
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.to_mac, Button::new(t("发送 Windows 文本")))
                .clicked()
            {
                match crate::clipboard::read_selected_text(self.hwnd)
                    .and_then(|text| c.clipboard(&text).map_err(|_| "操作失败。"))
                {
                    Ok(()) => {
                        self.images.new_text();
                        self.status("已发送 Windows 剪贴板文本。");
                    }
                    Err(e) => self.status(e),
                }
            }
            for (label, kind) in [
                ("接收至 Windows", Read::Receive),
                ("读取到面板", Read::Preview),
            ] {
                if ui
                    .add_enabled(self.to_windows, Button::new(t(label)))
                    .clicked()
                {
                    self.receipt = None;
                    self.request(c, kind);
                    ui.ctx().request_repaint();
                }
            }
        });
        if self.to_mac {
            ui.collapsing(t("输入要发送的文字"), |ui| {
                ui.add(
                    TextEdit::multiline(&mut *self.draft)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY)
                        .char_limit(1 << 20),
                );
                if ui
                    .add_enabled(!self.draft.is_empty(), Button::new(t("发送到 Mac")))
                    .clicked()
                {
                    match c.clipboard(&self.draft) {
                        Ok(()) => {
                            self.images.new_text();
                            self.draft = Zeroizing::default();
                            self.status("已发送到 Mac 剪贴板。");
                        }
                        Err(e) => self.status(&e.to_string()),
                    }
                }
            });
        }
    }

    fn receipt_ui(&mut self, ui: &mut Ui, c: &SessionControl) {
        let Some(r) = self.receipt.as_ref() else {
            return;
        };
        ui.separator();
        ui.strong(format!("{} · {} KiB", r.name, r.bytes.len().div_ceil(1024)));
        if r.kind == Type::Text
            && let Ok(mut text) = std::str::from_utf8(&r.bytes)
        {
            egui::ScrollArea::vertical()
                .id_salt("text")
                .max_height(116.0)
                .show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(&mut text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(5),
                    );
                });
        }
        let label = match r.kind {
            Type::Image => "另存图片…",
            Type::Text => "另存文本…",
            Type::File => "另存到 Windows…",
        };
        let mut save = false;
        let mut copy = false;
        let mut discard = false;
        ui.horizontal_wrapped(|ui| {
            save = ui.button(t(label)).clicked();
            if r.kind == Type::Image {
                copy = ui
                    .add_enabled(self.to_windows, Button::new(t("复制到 Windows")))
                    .clicked();
            }
            discard = ui.button(t("清除接收结果")).clicked();
        });
        if discard {
            self.receipt = None;
            self.message.clear();
        } else if save {
            if let Some(path) = Owner(self.hwnd)
                .dialog(label)
                .set_file_name(&r.name)
                .save_file()
            {
                let data = r.bytes.clone();
                match files::Destination::selected(path) {
                    Ok(dest) => {
                        self.status("正在保存到 Windows…");
                        self.start_work(ui.ctx(), c, Op::Save(dest, data));
                    }
                    Err(_) => self.status("保存失败，请重新选择位置。"),
                }
            } else {
                self.status("已取消保存，仍可重新选择位置。");
            }
        } else if copy {
            if let Some(seq) = raw::seq_num() {
                let bytes = r.bytes.clone();
                self.start_work(
                    ui.ctx(),
                    c,
                    Op::Publish {
                        seq: seq.get(),
                        bytes,
                        manual: true,
                        baseline: false,
                    },
                );
            } else {
                self.status("无法读取 Windows 剪贴板状态。");
            }
        }
    }
}

impl Progress {
    fn show(&self, ui: &mut Ui, sent: usize, remaining: usize) {
        if self.upload {
            ui.label(format!("{}/{} · {}", sent + 1, sent + remaining, self.name));
        } else {
            ui.label(&self.name);
        }
        let f = self.done as f32 / self.total.max(1) as f32;
        ui.add(egui::ProgressBar::new(f).show_percentage());
        let mib = 1048576.0;
        let rate = self.done as f64 / self.started.elapsed().as_secs_f64().max(0.001);
        let status = if self.done == self.total {
            t(if self.upload || self.total != 0 {
                "等待 Mac 确认…"
            } else {
                "正在等待 Mac…"
            })
            .to_owned()
        } else {
            let eta = (self.total - self.done) as f64 / rate.max(1.0);
            format!("{:.1} MiB/s · {:.0} s", rate / mib, eta.ceil())
        };
        ui.label(format!(
            "{:.1} / {:.1} MiB · {status}",
            self.done as f64 / mib,
            self.total as f64 / mib
        ));
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
}
