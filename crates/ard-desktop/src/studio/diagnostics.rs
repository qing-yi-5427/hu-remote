// SPDX-License-Identifier: MPL-2.0
// User avatar and connection fields follow vendor/viewer/ard.html and
// vendor/viewer/ard/ard-patch.js. See vendor/viewer/LICENSE.

//! Optional live diagnostics are scoped to one open panel. Do not persist
//! remote names, pictures, keyboard metadata or server text to the profile.
mod report;
use super::{
    Duration, State, Studio, Viewer, egui,
    exchange::{Destination, Owner},
    t, theme, vec2,
};
use crate::i18n::tf;
use ard_core::RemoteInfo;
use ard_core::hp_control::{ControlStats, Failure, VideoCodec, feedback::NetworkStats};
use egui::{ColorImage, Context, TextureHandle, Ui};
use report::Report;
use std::{io::Cursor, sync::Arc};

// Keep driver codes and paths local. A prior failure is not a fault after recovery.
pub(super) fn audio_issue(
    audio: &crate::native_audio::AudioDiagnostics,
) -> Option<(&'static str, &'static str)> {
    use crate::native_audio::AudioError::*;
    if audio.active || audio.muted {
        return None;
    }
    Some(match audio.last_error? {
        Library | Abi => (
            "component",
            "声音组件缺失或版本不匹配。请重新解压完整的 Windows 版本后再打开。",
        ),
        Device(_) | DeviceTimeout => (
            "output",
            "Windows 无法播放声音。请检查扬声器、耳机和默认输出设备。",
        ),
        Decoder => ("decoder", "音频解码器未能启动。请重新连接。"),
        ShutdownTimeout | WorkerPanicked => ("worker", "本机音频播放已中断。请重新连接。"),
    })
}

/// Only fixed reason codes and a connection-local retry count. Keep the
/// more specific assembly failure separate from the public "stalled" error.
pub(super) fn recovery_info(stats: ControlStats) -> Option<serde_json::Value> {
    if stats.recoveries == 0 && stats.codec_fallback.is_none() {
        return None;
    }
    let cause = |f: Failure| match f {
        Failure::AssemblyGap => "assembly-gap",
        _ => f.code(),
    };
    Some(serde_json::json!({
        "attempts": stats.recoveries,
        "lastTrigger": stats.last_recovery.map(cause),
        "autoH264Trigger": stats.codec_fallback.map(cause),
    }))
}

#[derive(Default)]
pub(super) struct Panel {
    source: Option<Arc<[u8]>>,
    texture: Option<TextureHandle>,
    report: Option<Report>,
    saving: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    notice: Option<&'static str>,
    reveal_notice: bool,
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

    #[cfg(feature = "qa")]
    pub(super) fn preview(&self) -> Option<&str> {
        self.report.as_ref().map(|s| s.json.as_str())
    }

    fn export(&mut self, ctx: &Context, hwnd: isize) {
        let Some(report) = self.report.as_ref() else {
            return;
        };
        let Some(path) = Owner(hwnd)
            .dialog("导出会话诊断")
            .add_filter("JSON", &["json"])
            .set_file_name("互-session.json")
            .save_file()
        else {
            self.notice = None;
            return;
        };
        self.reveal_notice = true;
        let Ok(dest) = Destination::selected(path) else {
            self.notice = Some("保存失败，请重新选择位置。");
            return;
        };
        let json = report.json.clone();
        self.notice = Some("正在保存到 Windows…");
        self.saving = Some(crate::background(ctx, move || {
            dest.save(json.as_bytes(), || true)
                .map_err(|_| String::new())
        }));
    }

    fn stream_line(ui: &mut Ui, label: &str, n: NetworkStats) {
        ui.label(format!(
            "{}  ·  {} {}  ·  {} {}  ·  {} {:.2} ms",
            label,
            t("已接收"),
            n.received,
            t("丢包"),
            n.lost,
            t("抖动"),
            n.jitter_ms
        ));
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
            self.source = None;
            self.texture = None;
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
            self.source = None;
            self.texture = None;
            self.report = None;
            theme::hint(ui, t("正在等待确认虚拟屏画面。"));
            return;
        };
        self.header(ui, v, &info);
        if self.report.as_ref().is_none_or(|r| {
            r.at.elapsed() >= Duration::from_millis(500) || r.video.is_some() != v.player.is_some()
        }) {
            self.report = Some(Report::capture(app, v, &info));
        }
        let report = self.report.as_ref().unwrap();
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
        if matches!(app.state, State::Streaming)
            && report
                .video
                .as_ref()
                .and_then(|s| s.network.as_ref()?.receive_pauses_until)
                .is_some_and(|until| report.at < until)
        {
            ui.label(t(
                "最近多次超过 50 毫秒没收到音视频数据。若画面卡顿，可让 Mac 接网线试试。",
            ));
        }
        let quality = info.quality.map(|q| crate::quality::label(Some(q)));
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
        for (i, m) in v.monitors.iter().enumerate() {
            let selected = if v.selected == Some(m.id) { "✓ " } else { "" };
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
        if let Some(status) = &report.video {
            ui.separator();
            v.clock.diagnostics(ui);
            let title = t(match app.state {
                State::Idle => "等待连接",
                State::Offering => "正在协商",
                State::Waiting => "正在等待画面",
                State::Streaming => "正在传输",
                State::Failed(_) => "失败",
                State::Closed => "已关闭",
            });
            ui.strong(title);
            if let Some(stats) = report.control {
                if let Some(trigger) = stats.codec_fallback {
                    ui.label(tf(
                        "自动模式已改用 H.264（{}）。仅对本次连接生效。",
                        &[&super::recovery::failure_label(trigger)],
                    ));
                }
                if let Some(trigger) = stats.last_recovery {
                    ui.label(tf(
                        "尝试恢复了 {} 次。最近一次是因为{}。",
                        &[
                            &stats.recoveries.to_string(),
                            &super::recovery::failure_label(trigger),
                        ],
                    ));
                }
            }
            if let Some(p) = status.last {
                let video = p.stream;
                ui.label(format!(
                    "{} · {} · {} × {} · {}",
                    match video.codec {
                        VideoCodec::H264 => "H.264",
                        VideoCodec::Hevc => "HEVC",
                    },
                    p.backend,
                    video.width,
                    video.height,
                    if video.stripes == 1 {
                        t("单分区").to_owned()
                    } else {
                        format!("{} {}", video.stripes, t("分区"))
                    }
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
                ui.label(format!(
                    "{} {}  ·  {} {}  ·  {} {}",
                    t("输入后提前提交"),
                    p.queue.input_waits,
                    t("自适应提交"),
                    p.queue.adaptive_waits,
                    t("延长等待"),
                    p.queue.guarded_waits
                ));
            }
            if let Some([a, b, c]) = status.intervals {
                ui.label(format!(
                    "{} · P50/95/99  {a:.1}/{b:.1}/{c:.1} ms",
                    t("10 秒提交间隔")
                ));
            } else {
                theme::hint(ui, t("等待更多画面更新以统计间隔"));
            }
            if let Some(window) = status.pipeline {
                ui.label(format!(
                    "{} {} ms  ·  {} {}  ·  {} {}  ·  {} {}  ·  {} {}",
                    t("最近"),
                    window.ms,
                    t("收包"),
                    window.packets,
                    t("组装"),
                    window.assembled,
                    t("解码"),
                    window.decoded,
                    t("提交"),
                    window.commits
                ));
            }
            if let Some(net) = &status.network {
                ui.separator();
                ui.strong(t("网络 · 最近一次报告"));
                ui.label(format!(
                    "UDP {} · {} {} · {} {}",
                    net.packets.iter().sum::<u64>(),
                    net.assembly.skipped,
                    t("跳过"),
                    net.assembly_stalls,
                    t("组装停顿")
                ));
                if let Some(n) = net.audio_network {
                    Self::stream_line(ui, t("音频流"), n);
                }
                for (i, n) in net.video_network.iter().enumerate() {
                    if let Some(n) = n {
                        Self::stream_line(ui, &tf("视频分区 {}", &[&(i + 1)]), *n);
                    }
                }
            }
            if let Some(error) = status.failed {
                ui.label(error);
            }
            if let Some(audio) = report.audio {
                ui.separator();
                if let Some((_, message)) = audio_issue(&audio) {
                    theme::hint(ui, t(message));
                }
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
                    t("已接收"),
                    audio.received,
                    t("拒绝"),
                    audio.rejected,
                    t("丢弃"),
                    audio.queue_drops
                ));
                let volume = format!("{:.0}", audio.volume * 100.);
                ui.label(format!(
                    "{} {} · {} · {} {:.1} ms",
                    t("音频流"),
                    audio.generation.unwrap_or(0),
                    if audio.muted {
                        tf("音量 {}%（已静音）", &[&volume])
                    } else {
                        format!("{} {volume}%", t("音量"))
                    },
                    t("音频队列"),
                    audio.queued_samples as f64 * 1000. / f64::from(ard_core::hp_media::AUDIO_RATE)
                ));
                match audio.av_skew_us {
                    Some(us) => {
                        ui.label(format!("A/V {:.1} ms", us as f64 / 1000.));
                        theme::hint(ui, t("正值表示画面较晚，负值表示声音较晚。"));
                    }
                    None => {
                        theme::hint(ui, t("暂无可对齐的音画时间戳。"));
                    }
                }
            }
        } else {
            v.diagnostics(ui);
        }
        if app.standard_retry {
            theme::hint(
                ui,
                t("高性能模式不可用。标准虚拟屏没有远程声音。下次手动连接会重试高性能模式。"),
            );
        }
        let keep_awake = match app.keep_status {
            Some(super::AwakeStatus::Active) => "防休眠已启用",
            Some(super::AwakeStatus::Failed(_)) => "防休眠未生效",
            None if app.awake.is_some() => "正在启用防休眠…",
            None => "防休眠未启用",
        };
        ui.label(t(keep_awake));
        ui.separator();
        theme::modal_section(ui, t("JSON 预览"), |ui| {
            ui.add(egui::Label::new(egui::RichText::new(&report.json).monospace()).wrap());
        });
        theme::hint(ui, t("导出文件只包含连接状态和运行统计。"));
    }

    fn modal(
        ctx: &Context,
        contents: impl FnOnce(&mut Ui) -> bool,
    ) -> egui::ModalResponse<(egui::Response, egui::Response)> {
        egui::Modal::new("studio-diagnostics".into()).show(ctx, |ui| {
            let enabled = theme::modal_body(ui, 416., t("会话诊断"), contents);
            theme::modal_actions(ui, |ui| {
                let close = theme::button(ui, t("关闭"), true);
                let export = ui
                    .add_enabled_ui(enabled, |ui| theme::button(ui, t("导出 JSON"), false))
                    .inner;
                (close, export)
            })
        })
    }

    pub(super) fn show(&mut self, ctx: &Context, app: &Studio) -> bool {
        let Some(viewer) = &app.viewer else {
            return true;
        };
        if let Some(result) = self.saving.as_ref().and_then(crate::poll_background) {
            self.notice = Some(if result.is_ok() {
                "已导出会话诊断。"
            } else {
                "保存失败，请重新选择位置。"
            });
            self.saving = None;
            self.reveal_notice = true;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        let outcome = Self::modal(ctx, |ui| {
            if let Some(notice) = self.notice {
                if std::mem::take(&mut self.reveal_notice) {
                    ui.scroll_to_cursor(Some(egui::Align::TOP));
                }
                theme::hint(ui, t(notice));
            }
            self.body(ui, app, viewer);
            self.report.is_some() && self.saving.is_none()
        });
        if outcome.inner.1.clicked() {
            self.export(ctx, app.hwnd);
        }
        outcome.inner.0.clicked() || outcome.should_close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Color32;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    #[test]
    fn recovery_report_ignores_regular_offers_and_keeps_distinct_triggers() {
        let mut stats = ControlStats {
            offers: 3,
            ..Default::default()
        };
        assert!(recovery_info(stats).is_none());
        stats.codec_fallback = Some(Failure::Decoder);
        assert!(recovery_info(stats).unwrap()["lastTrigger"].is_null());
        stats.recoveries = 1;
        stats.last_recovery = Some(Failure::AssemblyGap);
        assert_eq!(
            recovery_info(stats),
            Some(serde_json::json!({
                "attempts": 1, "lastTrigger": "assembly-gap", "autoH264Trigger": "decoder"
            }))
        );
    }

    #[test]
    fn modal_diagnostics_keeps_export_in_reach_above_a_long_report() {
        theme::modal_tests::check([true, true], |ctx| {
            let panel = Panel::modal(ctx, |ui| {
                theme::hint(ui, t("保存失败，请重新选择位置。"));
                for _ in 0..20 {
                    ui.label("3840 × 2160 · NVDEC · 60 FPS · 9.22 / 16.67 / 28.16 ms");
                }
                theme::modal_section(ui, t("JSON 预览"), |ui| {
                    ui.label("{}");
                });
                true
            });
            (panel.response.rect, [panel.inner.0, panel.inner.1])
        });
    }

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
