// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Native modal UI mirroring the Windows viewer's transfer actions.
use super::{
    Discard, Exchange, Op, Page, Progress, Purpose, Read, Type,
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

fn actions(ui: &mut Ui, buttons: impl FnOnce(&mut Ui)) {
    if ui.available_width() < 284. {
        ui.vertical_centered_justified(buttons);
    } else {
        ui.horizontal_wrapped(buttons);
    }
}

fn confirm_discard(
    ctx: &egui::Context,
    name: &str,
    action: Discard,
) -> egui::ModalResponse<[egui::Response; 2]> {
    let title = if matches!(action, Discard::Window) {
        "放弃文件并关闭窗口？"
    } else {
        "放弃接收的文件？"
    };
    egui::Modal::new(egui::Id::new("discard-download")).show(ctx, |ui| {
        theme::modal_body(ui, 420., t(title), |ui| {
            ui.strong(name);
            ui.label(t("文件尚未保存到 Windows。放弃后需要重新接收。"));
        });
        theme::modal_actions(ui, |ui| {
            [
                theme::button(ui, t("返回"), true),
                theme::button(ui, t("放弃"), false),
            ]
        })
    })
}

impl Exchange {
    pub fn send_button(&mut self, ui: &mut Ui, c: &SessionControl, p: &Profile) {
        self.setup(ui.ctx(), c, p);
        ui.add_enabled_ui(
            self.writable_for(c) && !self.blocking() && !self.cancelling,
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

    #[cfg(feature = "qa")]
    pub(in crate::studio) fn current_panel(&self) -> Option<&'static str> {
        Some(match self.page? {
            Page::Upload => "upload",
            Page::Download => "download",
            Page::Clipboard => "clipboard",
        })
    }

    pub fn menu(&mut self, ui: &mut Ui, c: &SessionControl, p: &Profile) -> [egui::Response; 3] {
        self.setup(ui.ctx(), c, p);
        let enabled = self.writable_for(c) && !self.blocking() && !self.cancelling;
        [
            ("发送文件", Page::Upload),
            ("接收文件", Page::Download),
            ("图片和文本剪贴板", Page::Clipboard),
        ]
        .map(|(caption, kind)| {
            let button = ui.add_enabled(enabled, Button::new(t(caption)));
            if button.clicked() {
                self.open(kind, p);
                ui.close();
            }
            button
        })
    }

    fn modal(
        &mut self,
        ctx: &egui::Context,
        page: Page,
        contents: impl FnOnce(&mut Self, &mut Ui),
    ) -> egui::ModalResponse<egui::Response> {
        egui::Modal::new(egui::Id::new("studio-exchange")).show(ctx, |ui| {
            let title = t(match page {
                Page::Upload => "发送文件到 Mac",
                Page::Download => "从 Mac 接收文件",
                Page::Clipboard => "剪贴板",
            });
            theme::modal_body(ui, 520., title, |ui| {
                self.feedback(ui);
                if page == Page::Upload
                    && !self.focused
                    && !self.busy()
                    && !self.selected.is_empty()
                {
                    theme::hint(ui, t("请先激活查看窗口。"));
                }
                ui.add_enabled_ui(
                    !self.busy()
                        && self
                            .permit
                            .as_ref()
                            .is_some_and(ard_core::ExchangePermit::valid)
                        && self.focused,
                    |ui| {
                        contents(self, ui);
                    },
                );
            });
            theme::modal_actions(ui, |ui| {
                let label = if self.busy() { "取消" } else { "关闭" };
                theme::button(ui, t(label), false)
            })
        })
    }

    pub fn panel(&mut self, ctx: &egui::Context, c: &SessionControl) {
        let Some(page) = self.page else {
            return;
        };
        if !self.writable_for(c) {
            self.revoke(c);
            return;
        }
        // A system close (including Alt+F4) bypasses the panel's own Close
        // button. Keep the file and the current grant alive until confirmed.
        if page == Page::Download
            && self.receipt.is_some()
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.worker.is_some() {
                self.status("正在保存文件。请在保存完成后关闭窗口。");
            } else {
                self.discard = Some(Discard::Window);
            }
        }
        if let (Some(action), Some(file)) = (self.discard, &self.receipt) {
            let prompt = confirm_discard(ctx, &file.name, action);
            if prompt.inner[0].clicked() || prompt.should_close() {
                self.discard = None;
            } else if prompt.inner[1].clicked() {
                self.discard = None;
                match action {
                    Discard::Close => self.close(c),
                    Discard::Window => {
                        self.close(c);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Discard::Clear => {
                        self.receipt = None;
                        self.message.clear();
                    }
                }
            }
            return;
        }
        let response = self.modal(ctx, page, |panel, ui| {
            if panel.receipt.is_some() {
                ui.push_id("receipt", |ui| panel.receipt_ui(ui, c));
                if page == Page::Download {
                    return;
                }
                ui.separator();
            }
            match page {
                Page::Upload => panel.upload_ui(ui, c),
                Page::Download => panel.download_ui(ui, c),
                Page::Clipboard => panel.clipboard_ui(ui, c),
            }
        });
        if self.busy() && response.backdrop_response.clicked() {
            return;
        }
        if response.inner.clicked() || response.should_close() {
            if page == Page::Download && self.receipt.is_some() {
                if let Some(worker) = &self.worker {
                    worker.cancel_save();
                } else {
                    self.discard = Some(Discard::Close);
                }
            } else {
                self.close(c);
            }
        }
    }

    fn feedback(&mut self, ui: &mut Ui) {
        // Reveal a new message or transfer once. Repeated progress updates
        // must not take the scroll position away from the user.
        if std::mem::take(&mut self.reveal_feedback) {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        if let Some(p) = &self.progress {
            p.show(ui, self.uploaded.len(), self.selected.len());
            ui.separator();
        } else {
            if self.busy() {
                ui.spinner();
            }
            if !self.message.is_empty() {
                ui.label(&self.message);
                ui.separator();
            }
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
            actions(ui, |ui| {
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
        if ui.button(t("读取 Finder 中选中的文件")).clicked() {
            self.finder.clear();
            if Self::finder_chord(c) {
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
        if ui
            .add_enabled(!self.path.trim().is_empty(), Button::new(t("接收")))
            .clicked()
        {
            self.download(ui.ctx(), c);
        }
    }

    fn clipboard_ui(&mut self, ui: &mut Ui, c: &SessionControl) {
        if !self.to_mac && !self.to_windows {
            ui.label(t(
                "剪贴板已暂停。请在会话的「剪贴板」菜单开启同步，并在高级设置中选择同步方向。",
            ));
            return;
        }
        ui.label(t("图片剪贴板"));
        actions(ui, |ui| {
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
        actions(ui, |ui| {
            if ui
                .add_enabled(self.to_mac, Button::new(t("发送 Windows 文本")))
                .clicked()
            {
                match crate::clipboard::read_selected_text(self.hwnd, self.permit.as_ref())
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
            theme::modal_section(ui, t("输入要发送的文字"), |ui| {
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
        ui.strong(format!("{} · {} KiB", r.name, r.bytes.len().div_ceil(1024)));
        if r.kind == Type::Text
            && let files::Content::Memory(bytes) = &r.bytes
            && let Ok(mut text) = std::str::from_utf8(bytes)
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
        actions(ui, |ui| {
            save = ui.button(t(label)).clicked();
            if r.kind == Type::Image {
                copy = ui
                    .add_enabled(self.to_windows, Button::new(t("复制到 Windows")))
                    .clicked();
            }
            discard = ui.button(t("清除接收结果")).clicked();
        });
        if discard {
            if r.kind == Type::File {
                self.discard = Some(Discard::Clear);
            } else {
                self.receipt = None;
                self.message.clear();
            }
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
        } else if copy && let files::Content::Memory(image) = &r.bytes {
            if let Some(seq) = raw::seq_num() {
                let bytes = image.clone();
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
        let name = if self.upload {
            format!("{}/{} · {}", sent + 1, sent + remaining, self.name)
        } else {
            self.name.clone()
        };
        ui.add(egui::Label::new(name).truncate());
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

#[test]
fn modal_exchange_keeps_cancel_visible_for_long_names_and_clipboard_actions() {
    let mut exchange = Exchange::new(0);
    let name = "长文件名_archive_".repeat(16);
    theme::modal_tests::check([true, true], |ctx| {
        let prompt = confirm_discard(ctx, &name, Discard::Window);
        (prompt.response.rect, prompt.inner)
    });
    for page in [Page::Upload, Page::Download, Page::Clipboard] {
        exchange.reveal_feedback = true;
        exchange.progress = (page != Page::Clipboard)
            .then(|| Progress::new(page == Page::Upload, name.clone(), 134217728));
        theme::modal_tests::check([true], |ctx| {
            let panel = exchange.modal(ctx, page, |_, ui| {
                if page == Page::Clipboard {
                    actions(ui, |ui| {
                        for label in [
                            "选择图片发送",
                            "发送 Windows 剪贴板图片",
                            "读取 Mac 剪贴板图片",
                        ] {
                            ui.add(Button::new(t(label)));
                        }
                    });
                    theme::modal_section(ui, t("输入要发送的文字"), |_| {});
                } else {
                    ui.label(name.repeat(12));
                    ui.add(TextEdit::singleline(&mut "/Users/Test").desired_width(f32::INFINITY));
                }
            });
            (panel.response.rect, [panel.inner])
        });
    }
}
