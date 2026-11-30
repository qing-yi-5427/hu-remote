use std::sync::LazyLock;

use eframe::egui::{self, Button, Label, RichText, ScrollArea, TextEdit};
use serde::Deserialize;

use crate::i18n::t;
use crate::theme::{self, APP, Glyph, RAIL, TEXT};

#[derive(Deserialize)]
struct Component {
    name: String,
    version: String,
    license: String,
    source: String,
    notice: String,
    text: String,
}

static CATALOG: LazyLock<Result<Vec<Component>, serde_json::Error>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../vendor/viewer/licenses/catalog.json"))
});

pub struct Page {
    selected: Option<usize>,
    initial_index: Option<usize>,
    query: String,
}

#[derive(Default)]
pub struct ViewState {
    pub back_clicked: bool,
    #[cfg(feature = "qa")]
    pub back_visible: bool,
    #[cfg(feature = "qa")]
    pub components: usize,
    #[cfg(feature = "qa")]
    pub text_scrollable: bool,
}

impl Page {
    pub fn new(show_longest: bool) -> Self {
        let selected = CATALOG.as_ref().ok().and_then(|catalog| {
            if show_longest {
                catalog
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, entry)| entry.text.len())
                    .map(|(index, _)| index)
            } else {
                catalog.first().map(|_| 0)
            }
        });
        Self {
            selected,
            initial_index: selected,
            query: String::new(),
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> ViewState {
        let mut state = ViewState::default();
        egui::TopBottomPanel::top("license-commands")
            .frame(
                egui::Frame::new()
                    .fill(APP)
                    .inner_margin(egui::Margin::symmetric(13, 4)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let back = theme::command(ui, Glyph::Back, t("返回主页"));
                    state.back_clicked = back.clicked();
                    #[cfg(feature = "qa")]
                    {
                        state.back_visible = ui.clip_rect().contains_rect(back.rect);
                    }
                    ui.separator();
                    theme::heading(ui, t("开源许可"), 23.0);
                });
            });
        state.back_clicked |=
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));

        let catalog = CATALOG.as_deref().unwrap_or_default();
        #[cfg(feature = "qa")]
        {
            state.components = catalog.len();
        }
        if !catalog.is_empty() {
            self.component_list(ctx, catalog);
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(APP)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                theme::card().show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    show_scroll_thumb(ui);
                    let Some(index) = self.selected else {
                        theme::hint(
                            ui,
                            if catalog.is_empty() {
                                t("开源许可暂不可用。")
                            } else {
                                t("未找到匹配的组件。")
                            },
                        );
                        return;
                    };
                    let item = &catalog[index];
                    theme::heading(ui, &item.name, 22.0);
                    theme::hint(
                        ui,
                        if item.version.is_empty() {
                            item.license.clone()
                        } else {
                            format!("{} · {}", item.version, item.license)
                        },
                    );
                    ui.separator();
                    let _scroll = ScrollArea::vertical()
                        .id_salt(("license-text", index))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if !item.source.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    ui.strong(t("来源"));
                                    ui.add(
                                        Label::new(item.source.as_str()).wrap().selectable(true),
                                    );
                                });
                            }
                            if !item.notice.is_empty() {
                                theme::hint(ui, &item.notice);
                            }
                            ui.add_space(8.0);
                            ui.add(
                                Label::new(
                                    RichText::new(item.text.as_str()).size(13.0).color(TEXT),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        });
                    #[cfg(feature = "qa")]
                    {
                        state.text_scrollable =
                            _scroll.content_size.y > _scroll.inner_rect.height();
                    }
                });
            });
        state
    }

    fn component_list(&mut self, ctx: &egui::Context, catalog: &[Component]) {
        const ROW_HEIGHT: f32 = 29.0;
        egui::SidePanel::left("license-components")
            .exact_width(230.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(RAIL)
                    .inner_margin(egui::Margin::symmetric(12, 12)),
            )
            .show(ctx, |ui| {
                show_scroll_thumb(ui);
                let search = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text(t("搜索组件"))
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(7.0);
                let query = self.query.trim().to_lowercase();
                let matches: Vec<_> = catalog
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| {
                        query.is_empty()
                            || entry.name.to_lowercase().contains(&query)
                            || entry.license.to_lowercase().contains(&query)
                    })
                    .collect();
                if !matches
                    .iter()
                    .any(|(index, _)| Some(*index) == self.selected)
                {
                    self.selected = matches.first().map(|(index, _)| *index);
                }
                let mut list = ScrollArea::vertical()
                    .id_salt("license-index")
                    .auto_shrink([false, false]);
                if search.changed() {
                    list = list.vertical_scroll_offset(0.0);
                } else if let Some(index) = self.initial_index.take() {
                    list = list.vertical_scroll_offset(
                        index.saturating_sub(2) as f32 * (ROW_HEIGHT + ui.spacing().item_spacing.y),
                    );
                }
                list.show_rows(ui, ROW_HEIGHT, matches.len(), |ui, range| {
                    for &(index, item) in &matches[range] {
                        let caption = if item.version.is_empty() {
                            item.name.clone()
                        } else {
                            format!("{}  {}", item.name, item.version)
                        };
                        let button = Button::selectable(self.selected == Some(index), &caption)
                            .truncate()
                            .min_size(egui::vec2(ui.available_width(), ROW_HEIGHT));
                        if ui.add(button).on_hover_text(&caption).clicked() {
                            self.selected = Some(index);
                        }
                    }
                });
            });
    }
}

fn show_scroll_thumb(ui: &mut egui::Ui) {
    ui.spacing_mut().scroll = egui::style::ScrollStyle {
        foreground_color: true,
        dormant_handle_opacity: 0.30,
        ..egui::style::ScrollStyle::solid()
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_contains_complete_license_texts() {
        let entries = CATALOG.as_ref().unwrap();
        assert!(!entries.is_empty());
        for entry in entries {
            assert!(!entry.name.trim().is_empty());
            assert!(!entry.license.trim().is_empty(), "{}", entry.name);
            assert!(!entry.text.trim().is_empty(), "{}", entry.name);
        }
    }

    #[test]
    fn escape_returns_to_the_connection_page() {
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut page = Page::new(false);
        let _ = ctx.run(input, |ctx| assert!(page.show(ctx).back_clicked));
    }
}
