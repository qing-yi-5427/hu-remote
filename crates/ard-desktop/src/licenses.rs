use std::sync::LazyLock;

use eframe::egui::{self, Align, Button, Label, Layout, RichText, ScrollArea, TextEdit, vec2};
use serde::Deserialize;

use crate::i18n::t;
use crate::theme::{self, Glyph};

#[derive(Deserialize)]
struct Summary {
    name: String,
    usage: String,
    license: String,
}

#[derive(Deserialize)]
struct Component {
    name: String,
    version: String,
    license: String,
    source: String,
    notice: String,
    text: String,
}

#[cfg(feature = "legacy")]
const NOTICES: &str = include_str!("../../../vendor/viewer/licenses/catalog.json");
#[cfg(not(feature = "legacy"))]
const NOTICES: &str = include_str!("../licenses/catalog.json");
#[cfg(feature = "legacy")]
const SUMMARY: &str = include_str!("../../../vendor/viewer/licenses/overview.json");
#[cfg(not(feature = "legacy"))]
const SUMMARY: &str = include_str!("../licenses/overview.json");

static CATALOG: LazyLock<Result<Vec<Component>, serde_json::Error>> =
    LazyLock::new(|| serde_json::from_str(NOTICES));

static OVERVIEW: LazyLock<Result<Vec<Summary>, serde_json::Error>> =
    LazyLock::new(|| serde_json::from_str(SUMMARY));

pub struct Page {
    complete: Option<Complete>,
}

struct Complete {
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
    pub overview_items: usize,
    #[cfg(feature = "qa")]
    pub complete_visible: bool,
    #[cfg(feature = "qa")]
    pub showing_complete: bool,
    #[cfg(feature = "qa")]
    pub components: usize,
    #[cfg(feature = "qa")]
    pub text_scrollable: bool,
}

impl Page {
    pub fn new(show_longest: bool) -> Self {
        Self {
            complete: show_longest.then(|| Complete::new(true)),
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> ViewState {
        let mut state = ViewState::default();
        let complete = self.complete.is_some();
        let mut back_clicked = false;
        let mut open_complete = false;
        egui::TopBottomPanel::top("license-commands")
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(13, 4)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let back = theme::command(
                        ui,
                        Glyph::Back,
                        if complete {
                            t("返回许可摘要")
                        } else {
                            t("返回主页")
                        },
                    );
                    back_clicked = back.clicked();
                    #[cfg(feature = "qa")]
                    {
                        state.back_visible = ui.clip_rect().contains_rect(back.rect);
                    }
                    ui.separator();
                    theme::heading(
                        ui,
                        if complete {
                            t("完整许可")
                        } else {
                            t("开源许可")
                        },
                        23.0,
                    );
                    if !complete {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let details = theme::command(ui, Glyph::Info, t("完整许可"));
                            open_complete = details.clicked();
                            #[cfg(feature = "qa")]
                            {
                                state.complete_visible = ui.clip_rect().contains_rect(details.rect);
                            }
                        });
                    }
                });
            });
        back_clicked |=
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if back_clicked {
            state.back_clicked = self.complete.take().is_none();
            ctx.request_repaint();
        } else if open_complete {
            self.complete = Some(Complete::new(false));
            ctx.request_repaint();
        }

        #[cfg(feature = "qa")]
        {
            state.showing_complete = self.complete.is_some();
        }
        if let Some(details) = &mut self.complete {
            details.show(ctx, &mut state);
        } else {
            show_overview(ctx, &mut state);
        }
        state
    }
}

fn show_overview(ctx: &egui::Context, _state: &mut ViewState) {
    let overview = OVERVIEW.as_deref().unwrap_or_default();
    #[cfg(feature = "qa")]
    {
        _state.overview_items = overview.len();
    }
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(ctx.style().visuals.panel_fill)
                .inner_margin(egui::Margin::symmetric(24, 16)),
        )
        .show(ctx, |ui| {
            show_scroll_thumb(ui);
            ScrollArea::vertical()
                .id_salt("license-overview")
                .show(ui, |ui| {
                    ui.set_max_width(ui.available_width().min(760.0));
                    theme::card(ui).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if overview.is_empty() {
                            theme::hint(ui, t("开源许可暂不可用。"));
                        }
                        for (index, item) in overview.iter().enumerate() {
                            if index != 0 {
                                ui.separator();
                            }
                            ui.add_space(2.0);
                            ui.horizontal_top(|ui| {
                                let width = ui.available_width();
                                let usage_width = width * 0.64;
                                ui.allocate_ui_with_layout(
                                    vec2(usage_width, 0.0),
                                    Layout::top_down(Align::Min),
                                    |ui| {
                                        ui.set_max_width(usage_width);
                                        theme::heading(ui, &item.name, 16.0);
                                        theme::hint(ui, t(&item.usage));
                                    },
                                );
                                ui.with_layout(Layout::top_down(Align::Max), |ui| {
                                    ui.add(
                                        Label::new(
                                            RichText::new(item.license.as_str())
                                                .size(13.0)
                                                .color(ui.visuals().weak_text_color()),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                            ui.add_space(2.0);
                        }
                    });
                });
        });
}

impl Complete {
    fn new(show_longest: bool) -> Self {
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

    fn show(&mut self, ctx: &egui::Context, _state: &mut ViewState) {
        let catalog = CATALOG.as_deref().unwrap_or_default();
        #[cfg(feature = "qa")]
        {
            _state.components = catalog.len();
        }
        if !catalog.is_empty() {
            self.component_list(ctx, catalog);
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                theme::card(ui).show(ui, |ui| {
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
                                    RichText::new(item.text.as_str())
                                        .size(13.0)
                                        .color(ui.visuals().text_color()),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        });
                    #[cfg(feature = "qa")]
                    {
                        _state.text_scrollable =
                            _scroll.content_size.y > _scroll.inner_rect.height();
                    }
                });
            });
    }

    fn component_list(&mut self, ctx: &egui::Context, catalog: &[Component]) {
        const ROW_HEIGHT: f32 = 29.0;
        egui::SidePanel::left("license-components")
            .exact_width(230.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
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

    #[cfg(not(feature = "legacy"))]
    #[test]
    fn native_notices_credit_the_ports_and_replaceable_decoder() {
        let entries = CATALOG.as_ref().unwrap();
        for required in [
            "noVNC-ARD",
            "Mirra H.264 RTP adaptation",
            "Independent JPEG Group IDCT",
            "OpenScreens",
            "Cisco OpenH264",
            "rootshell-vnc",
        ] {
            assert!(entries.iter().any(|e| e.name == required), "{required}");
        }
        let ffmpeg = entries
            .iter()
            .find(|e| e.name.starts_with("FFmpeg"))
            .unwrap();
        assert_eq!(ffmpeg.license, "LGPL-2.1-or-later");
        assert!(ffmpeg.notice.contains("hu-avcodec-aac-source.zip"));
        assert!(ffmpeg.notice.contains("hu-avcodec-aac.dll"));
        assert!(
            !entries
                .iter()
                .any(|e| e.name.contains("WebView2") || e.name.contains("libav.js"))
        );
        assert!(!SUMMARY.contains("libav.js"));
        let overview = OVERVIEW.as_ref().unwrap();
        assert!(
            overview
                .iter()
                .any(|row| { row.name.contains("noVNC-ARD") && row.usage.contains("Rust") })
        );
        let decoder = overview
            .iter()
            .find(|row| row.name.contains("hu-avcodec-aac.dll"))
            .unwrap();
        assert_eq!(decoder.license, ffmpeg.license);
        assert!(decoder.usage.contains("AAC-ELD") && decoder.usage.contains("HEVC"));
    }

    #[test]
    fn overview_has_localized_usage_and_declared_licenses() {
        let entries = OVERVIEW.as_ref().unwrap();
        assert!(!entries.is_empty());
        let translations = include_str!("../locales/ui.tsv");
        for entry in entries {
            assert!(!entry.name.trim().is_empty());
            assert!(!entry.license.trim().is_empty());
            assert!(translations.lines().any(|line| {
                line.split_once('\t')
                    .is_some_and(|(key, _)| key == entry.usage)
            }));
        }
    }

    #[test]
    fn escape_returns_through_the_overview_to_the_connection_page() {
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
        let mut page = Page::new(true);
        let _ = ctx.run(input.clone(), |ctx| {
            assert!(!page.show(ctx).back_clicked);
            assert!(page.complete.is_none());
        });
        let _ = ctx.run(input, |ctx| assert!(page.show(ctx).back_clicked));
    }
}
