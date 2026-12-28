// SPDX-License-Identifier: MPL-2.0
// User avatar and connection fields follow vendor/viewer/ard.html and
// vendor/viewer/ard/ard-patch.js. See vendor/viewer/LICENSE.

//! Optional live diagnostics are scoped to one open panel. Do not persist
//! remote names, pictures, keyboard metadata or server text to the profile.
use super::{Duration, State, Studio, Viewer, egui, t, theme, vec2};
use ard_core::{FrameQuality, RemoteInfo};
use egui::{Align, ColorImage, Context, Layout, TextureHandle, Ui};
use std::{io::Cursor, sync::Arc};

#[derive(Default)]
pub(super) struct Panel {
    source: Option<Arc<[u8]>>,
    texture: Option<TextureHandle>,
}

fn decode(bytes: &[u8], png: bool) -> Option<ColorImage> {
    if bytes.is_empty() || bytes.len() > 32 * 1024 {
        return None;
    }
    let (size, mut rgba) = if png {
        let mut reader =
            image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(2048);
        limits.max_image_height = Some(2048);
        limits.max_alloc = Some(32 * 1024 * 1024);
        reader.limits(limits);
        let decoded = reader.decode().ok()?;
        let (width, height) = (decoded.width(), decoded.height());
        if width == 0 || height == 0 || width.max(height) > 2048 {
            return None;
        }
        let small = if width.max(height) > 128 {
            decoded.thumbnail(128, 128)
        } else {
            decoded
        };
        (
            [small.width() as usize, small.height() as usize],
            small.into_rgba8().into_raw(),
        )
    } else {
        let side = (bytes.len() / 4).isqrt();
        if side == 0 || side * side * 4 != bytes.len() {
            return None;
        }
        ([side, side], bytes.to_vec())
    };
    // ARD stores B and R reversed in a PNG. Raw ARD squares with byte
    // three set to FF are BGRA. Raw transparency is ignored by v0.3.5.
    let swap = png || rgba[3] == 255;
    for pixel in rgba.as_chunks_mut::<4>().0 {
        if swap {
            pixel.swap(0, 2);
        }
        if !png {
            pixel[3] = 255;
        }
    }
    Some(ColorImage::from_rgba_unmultiplied(size, &rgba))
}

fn source(info: &RemoteInfo) -> Option<&Arc<[u8]>> {
    if info.username.is_empty() || info.username.eq_ignore_ascii_case("system administrator") {
        return None;
    }
    info.avatar_png.as_ref().or(info.avatar_raw.as_ref())
}

impl Panel {
    #[cfg(feature = "qa")]
    pub(super) fn has_icon(&self) -> bool {
        self.texture.is_some()
    }

    fn header(&mut self, ui: &mut Ui, viewer: &Viewer, info: &RemoteInfo) {
        if let Some(data) = source(info) {
            if !self
                .source
                .as_ref()
                .is_some_and(|prev| Arc::ptr_eq(prev, data))
            {
                self.source = Some(data.clone());
                self.texture = decode(data, info.avatar_png.is_some()).map(|image| {
                    ui.ctx()
                        .load_texture("session-avatar", image, egui::TextureOptions::LINEAR)
                });
            }
        } else {
            *self = Self::default();
        }
        ui.horizontal(|ui| {
            if let Some(icon) = &self.texture {
                ui.add(egui::Image::new((icon.id(), vec2(46., 46.))).corner_radius(23));
            } else {
                let (rect, _) = ui.allocate_exact_size(vec2(46., 46.), egui::Sense::hover());
                let p = theme::palette(ui);
                let center = rect.center();
                ui.painter().circle_filled(center, 23., p.selected);
                ui.painter()
                    .circle_filled(center - vec2(0., 7.), 6.5, p.accent);
                ui.painter().rect_filled(
                    egui::Rect::from_center_size(center + vec2(0., 8.), vec2(25., 12.)),
                    6,
                    p.accent,
                );
            }
            ui.vertical(|ui| {
                let name = if info.username.is_empty() {
                    t("登录界面")
                } else {
                    &info.username
                };
                ui.add(egui::Label::new(egui::RichText::new(name).size(16.).strong()).truncate());
                ui.add(egui::Label::new(viewer.server_name()).truncate());
            });
        });
    }

    fn body(&mut self, ui: &mut Ui, app: &Studio, v: &Viewer) {
        let Some(info) = v.control.remote_info() else {
            *self = Self::default();
            theme::hint(ui, t("正在等待确认虚拟屏画面。"));
            return;
        };
        self.header(ui, v, &info);
        ui.separator();
        let session = if v.player.is_some() {
            "高性能虚拟屏幕与声音"
        } else if app.config.is_virtual() {
            "专用虚拟屏幕"
        } else {
            "共享 Mac 当前屏幕"
        };
        let mode = if v.profile.read_only {
            "仅查看"
        } else {
            "共享控制"
        };
        ui.label(format!("{} · {}", t(session), t(mode)));
        let quality = info.quality.map(|q| {
            t(match q {
                FrameQuality::FullColor => "全彩",
                FrameQuality::ReducedColor => "数千色",
                FrameQuality::Adaptive => "自适应",
                FrameQuality::Gray16 => "16 阶灰度",
                FrameQuality::Halftone => "半色调",
            })
        });
        let tunnel = if info.encrypted {
            "ARD · AES-128-CBC"
        } else {
            "RFB"
        };
        ui.label(quality.map_or_else(|| tunnel.to_owned(), |q| format!("{tunnel} · RFB {q}")));
        if let Some(ver) = info.device_version {
            ui.label(format!("{}  {ver}", t("设备版本")));
        }
        if let Some(input) = info.input {
            ui.label(format!(
                "{}  {}  ({})",
                t("输入源"),
                input.name,
                input.sources
            ));
        }
        for (i, m) in app.monitors.iter().enumerate() {
            let selected = if app.selected == Some(m.id) {
                "✓ "
            } else {
                ""
            };
            let primary = if m.main {
                t("主显示器")
            } else {
                t("显示器")
            };
            ui.label(format!(
                "{selected}{primary} {}   {} × {}   {:.0}%   ({}, {})",
                i + 1,
                m.width,
                m.height,
                m.scale * 100.,
                m.x,
                m.y
            ));
        }
        if let Some(player) = &v.player {
            ui.separator();
            let title = t(match app.state {
                State::Idle => "等待连接",
                State::Offering => "正在协商",
                State::Waiting => "正在等待画面",
                State::Streaming => "正在传输",
                State::Failed(_) => "失败",
                State::Closed => "已关闭",
            });
            ui.strong(title);
            let status = player.status.lock().unwrap();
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
                    "{} {} · {} {} · {} {} · {} {}",
                    p.queue.decoded,
                    t("解码"),
                    p.queue.commits,
                    t("提交"),
                    p.queue.late,
                    t("迟到"),
                    p.queue.superseded,
                    t("替换")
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
            drop(status);
            let audio = player.audio.stats();
            ui.label(format!(
                "AAC-ELD {} · {} {} · {} {}",
                audio.decoded,
                audio.underflows,
                t("欠载"),
                audio.decode_errors,
                t("解码错误")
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
    }

    pub(super) fn show(&mut self, ctx: &Context, app: &Studio) -> bool {
        let Some(viewer) = &app.viewer else {
            return true;
        };
        ctx.request_repaint_after(Duration::from_millis(500));
        let bounds = ctx.content_rect().size();
        let outcome = egui::Modal::new("studio-diagnostics".into()).show(ctx, |ui| {
            ui.set_width((bounds.x - 54.).clamp(130., 416.));
            theme::heading(ui, t("会话诊断"), 20.);
            theme::menu_scroll(ui);
            egui::ScrollArea::vertical()
                .max_height((bounds.y - 144.).max(48.))
                .auto_shrink([false, true])
                .show(ui, |ui| self.body(ui, app, viewer));
            ui.add_space(6.);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                theme::button(ui, t("关闭"), true).clicked()
            })
            .inner
        });
        outcome.inner || outcome.should_close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Color32;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut data = Vec::new();
        let px = [10, 80, 211, 255].repeat(w as usize * h as usize);
        PngEncoder::new(&mut data)
            .write_image(&px, w, h, ExtendedColorType::Rgba8)
            .unwrap();
        data
    }

    #[test]
    fn channel_order_matches_ard_for_raw_and_png() {
        let expected = Color32::from_rgb(211, 80, 10);
        for px in [&[10, 80, 211, 255], &[211, 80, 10, 0]] {
            assert_eq!(decode(px, false).unwrap().pixels, [expected]);
        }
        let image = decode(&png(2, 1), true).unwrap();
        assert_eq!(image.size, [2, 1]);
        assert_eq!(image.pixels, [expected; 2]);
        let scaled = decode(&png(256, 128), true).unwrap();
        assert_eq!(scaled.size, [128, 64]);
        assert!(scaled.pixels.iter().all(|p| *p == expected));
    }

    #[test]
    fn only_display_bounded_valid_avatars() {
        assert!(decode(&[], false).is_none());
        assert!(decode(&[0; 7], false).is_none());
        assert!(decode(&[0; 8], false).is_none());
        assert!(decode(&[0; 32769], false).is_none());
        assert!(decode(b"\x89PNG\r\n\x1a\n", true).is_none());
        assert!(decode(&png(2049, 1), true).is_none());
        assert!(decode(&png(1, 2049), true).is_none());
    }

    #[test]
    fn login_and_system_administrator_never_display_a_supplied_avatar() {
        let mut info = RemoteInfo {
            avatar_png: Some(png(1, 1).into()),
            ..RemoteInfo::default()
        };
        assert!(source(&info).is_none());
        info.username = "system ADMINISTRATOR".into();
        assert!(source(&info).is_none());
        info.username = "session".into();
        assert!(Arc::ptr_eq(
            source(&info).unwrap(),
            info.avatar_png.as_ref().unwrap()
        ));
    }
}
