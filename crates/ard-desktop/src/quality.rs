//! Standard desktop colors. The saved setting and the wire encoding are
//! separate so automatic mode can follow the endpoint used on a retry.
use crate::{
    i18n::{t, tf},
    profiles::{Auth, Profile},
    theme,
    viewer::Viewer,
};
use ard_core::FrameQuality::{self, *};
use eframe::egui::{self, Ui};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

pub fn parse(reduced: bool, code: Option<&str>) -> Option<FrameQuality> {
    if reduced {
        return Some(ReducedColor);
    }
    code.and_then(FrameQuality::from_code)
}

// Keep the original Boolean visible to older installations. A single
// in-memory field prevents split preferences during concurrent saves.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Stored {
    reduced_color: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    standard_quality: Option<String>,
}

pub fn serialize<S: serde::Serializer>(
    value: &Option<FrameQuality>,
    s: S,
) -> Result<S::Ok, S::Error> {
    Stored {
        reduced_color: *value == Some(ReducedColor),
        standard_quality: value
            .filter(|c| *c != ReducedColor)
            .map(|c| c.code().into()),
    }
    .serialize(s)
}

pub fn deserialize<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<FrameQuality>, D::Error> {
    let value = Stored::deserialize(d)?;
    Ok(parse(
        value.reduced_color,
        value.standard_quality.as_deref(),
    ))
}

pub fn resolve(
    setting: Option<FrameQuality>,
    peer: IpAddr,
    ssh: bool,
    local: FrameQuality,
) -> FrameQuality {
    if let Some(chosen) = setting {
        return chosen;
    }
    if ssh || ard_links::prefers_reduced_color(peer) {
        ReducedColor
    } else {
        local
    }
}

pub(crate) fn label(quality: Option<FrameQuality>) -> &'static str {
    t(match quality {
        None => "自动选择",
        Some(FullColor) => "全彩",
        Some(Adaptive) => "自适应",
        Some(ReducedColor) => "数千色",
        Some(Gray16) => "16 阶灰度",
        Some(Halftone) => "半色调",
    })
}

fn choices(ui: &mut Ui, selected: &mut Option<FrameQuality>) {
    for choice in std::iter::once(None).chain(FrameQuality::PRESETS.map(Some)) {
        if ui
            .selectable_value(selected, choice, label(choice))
            .clicked()
        {
            ui.close();
        }
    }
}

pub fn preference(ui: &mut Ui, p: &mut Profile) {
    if p.auth != Auth::Mac {
        return;
    }
    if cfg!(feature = "legacy") {
        let mut reduced = p.quality == Some(ReducedColor);
        if ui
            .add_enabled(!p.ssh, egui::Checkbox::new(&mut reduced, t("降低色彩带宽")))
            .changed()
        {
            p.quality = reduced.then_some(ReducedColor);
        }
        return;
    }
    egui::ComboBox::from_label(t("标准画质"))
        .selected_text(label(p.quality))
        .show_ui(ui, |ui| choices(ui, &mut p.quality));
    theme::hint(
        ui,
        t(match p.quality {
            None => "自动选择会在 SSH 或公网连接时降低色彩带宽。高性能视频不受影响。",
            Some(FullColor) => "标准画面保留全彩，可能需要更多带宽。",
            Some(Adaptive) => "允许 Mac 按画面内容压缩色彩，减少带宽占用。",
            _ => "仅降低标准画面的色彩带宽，不影响高性能视频。",
        }),
    );
}

impl Viewer {
    pub(crate) fn quality_menu(&mut self, ui: &mut Ui) {
        let Some(current) = self.control.standard_quality() else {
            return;
        };
        let mut next = self.profile.quality;
        let title = tf("标准画质 · {}", &[&label(Some(current))]);
        // Scrolling can move this row under a stationary pointer. If a flyout
        // would cover its parent, require a deliberate click to open it.
        use egui::containers::menu::{MenuState, SubMenu, SubMenuButton};
        let button = ui.add(egui::Button::new(title).right_text(SubMenuButton::RIGHT_ARROW));
        let id = SubMenu::id_from_widget_id(button.id);
        let open = MenuState::from_ui(ui, |state, _| state.open_item == Some(id));
        let viewport = ui.ctx().content_rect();
        let room =
            (button.rect.left() - viewport.left()).max(viewport.right() - button.rect.right());
        let width = ui.available_width();
        let margin = egui::Frame::menu(ui.style()).total_margin().sum().x;
        if !open && !button.clicked() && room < width + 2.0 * margin {
            return;
        }
        SubMenu::new().show(ui, &button, |ui| {
            ui.set_width(width);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            choices(ui, &mut next);
            theme::hint(ui, t("只影响本次连接，自动重连时保留。"));
        });
        if next == self.profile.quality {
            return;
        }
        match self.control.set_standard_quality(next) {
            Ok(target) => {
                self.profile.quality = next;
                self.show_notice(ui.ctx(), tf("已请求标准画质 · {}", &[&label(Some(target))]));
            }
            Err(error) => self.show_notice(ui.ctx(), t(&error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_choices_keep_legacy_color_bandwidth_and_override_network_advice() {
        let home = "192.168.50.1".parse().unwrap();
        let public = "203.0.113.9".parse().unwrap();
        assert_eq!(resolve(None, home, false, Adaptive), Adaptive);
        assert_eq!(resolve(None, home, true, FullColor), ReducedColor);
        assert_eq!(resolve(None, public, false, Adaptive), ReducedColor);
        for legacy in [true, false] {
            let old: Profile =
                serde_json::from_value(serde_json::json!({"reduced_color":legacy})).unwrap();
            assert_eq!(old.quality, legacy.then_some(ReducedColor));
        }
        for choice in std::iter::once(None).chain(FrameQuality::PRESETS.map(Some)) {
            let p = Profile {
                quality: choice,
                ..Default::default()
            };
            let v = serde_json::to_value(&p).unwrap();
            assert_eq!(v["reduced_color"], choice == Some(ReducedColor));
            assert_eq!(
                serde_json::from_value::<Profile>(v).unwrap().quality,
                choice
            );
            if let Some(q) = choice {
                assert_eq!(resolve(choice, public, true, Adaptive), q);
            }
        }
    }
}
