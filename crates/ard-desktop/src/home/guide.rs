use super::{App, Profile, Ui, egui, field, row, t, theme, underline};

/// Use the same host and port fields for saved profiles, discovery and
/// manual entry. Normalize before the form checks the credential binding.
pub(super) fn address(ui: &mut Ui, profile: &mut Profile, focus: &mut bool) -> bool {
    let mut active = false;
    let mut finish = false;
    row(
        ui,
        t("Mac 地址"),
        t("端口"),
        85.,
        |ui, label| {
            let host = ui
                .add_sized(
                    [ui.available_width(), 34.],
                    egui::TextEdit::singleline(&mut profile.host)
                        .id_salt("host")
                        .char_limit(280)
                        .hint_text(
                            egui::RichText::new(t("IP、主机名或 vnc:// 地址"))
                                .color(theme::palette(ui).muted),
                        )
                        .margin(egui::Margin::symmetric(10, 6)),
                )
                .labelled_by(label)
                .on_hover_text(t("可在左上角查找设备，或输入 Mac 的地址。"));
            underline(ui, &host);
            if std::mem::take(focus) {
                host.request_focus();
                host.scroll_to_me(Some(egui::Align::Center));
            }
            active = host.has_focus() || host.lost_focus();
            // Don't take the first digit of a port while it is being typed.
            finish = host.lost_focus()
                || host.changed()
                    && ui.input(|i| {
                        i.events
                            .iter()
                            .any(|e| matches!(e, egui::Event::Paste(text) if text == &profile.host))
                    });
        },
        |ui, label| field(ui, label, &mut profile.port, "5900", 5),
    );
    if finish && let Some((name, port)) = crate::connection::entered_address(&profile.host) {
        profile.host = name;
        if let Some(port) = port {
            profile.port = port.to_string();
        }
        ui.ctx().request_repaint();
    }
    if !active && profile.host.contains("://") {
        theme::hint(
            ui,
            t("请只输入主机和端口，例如 vnc://Mac.local 或 Mac.local:5900"),
        );
    }
    active
}

impl App {
    pub(super) fn show_connection_guide(&mut self, ctx: &egui::Context) {
        let guide = egui::Modal::new(egui::Id::new("connection-guide"))
            .frame(egui::Frame::popup(&ctx.style()).inner_margin(16).corner_radius(10))
            .show(ctx, |ui| {
            theme::modal_body(ui, 450., t("连接指南"), |ui| {
                for (title, body) in [
                    ("在 Mac 上开启屏幕共享", "在“系统设置 → 通用 → 共享”里打开“屏幕共享”。点旁边的信息按钮，允许你的 Mac 账户访问。"),
                    ("找到这台 Mac", "在同一局域网内点“查找设备”，或输入 IP 地址、Mac 的本地主机名。也可以粘贴 vnc:// 地址。"),
                    ("选择显示方式", "查看 Mac 当前桌面时，选“使用 Mac 原屏”。虚拟屏可随窗口调整，使用同一账户时 Mac 本机可能熄屏。"),
                ] {
                    ui.add_space(9.);
                    ui.label(egui::RichText::new(t(title)).size(15.).strong());
                    ui.label(egui::RichText::new(t(body)).color(theme::palette(ui).muted));
                    ui.add_space(4.);
                }
            });
            theme::modal_actions(ui, |ui| {
                let find = ui.add_enabled_ui(self.scanning.is_none(), |ui| {
                    theme::button(ui, t("查找设备"), true)
                }).inner.clicked();
                let enter = theme::button(ui, t("手动输入"), false).clicked();
                (find, enter)
            })
        });
        let (find, enter) = guide.inner;
        if find {
            self.filter.clear();
            self.scan(ctx);
        } else if enter {
            self.focus_address = true;
        }
        if find || enter || guide.should_close() {
            self.connection_guide = false;
            ctx.request_repaint();
        }
    }
}
