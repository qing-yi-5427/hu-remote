//! In-session display settings. Preview sizing against the protocol's own
//! scaling rules without sending an incomplete or unconfirmed desktop request.
use super::{
    AwakeStatus, Config, DisplayRequest, Studio, VirtualResolution, egui, form, profiles, t, theme,
};
use egui::{Context, Ui, Vec2};
use macdesk_studio::keep_awake::Failure;
use profiles::FixedWindowSize;

fn awake_text(status: AwakeStatus) -> &'static str {
    t(match status {
        AwakeStatus::Active => "虚拟屏已启用防休眠。",
        AwakeStatus::Failed(Failure::Connection) => {
            "未能防止 Mac 休眠。请确认 Mac 已开启“远程登录”，并检查 SSH 地址和网络。"
        }
        AwakeStatus::Failed(Failure::HostKey) => {
            "未能防止 Mac 休眠。请核实 Mac 的身份，再到高级设置中重置防休眠 SSH 主机密钥。"
        }
        AwakeStatus::Failed(Failure::Authentication) => {
            "未能防止 Mac 休眠。请检查 Mac 账户、密码或 SSH 密钥，并确认该账户获准远程登录。"
        }
        AwakeStatus::Failed(Failure::Assertion) => {
            "未能防止 Mac 休眠。请检查 SSH 用户是否可以在 Mac 上运行 caffeinate。"
        }
    })
}

pub(super) fn report_awake(ctx: &Context, viewer: &mut super::Viewer, status: AwakeStatus) {
    let millis = if status == AwakeStatus::Active {
        2500
    } else {
        10_000
    };
    viewer.notice_for(
        ctx,
        awake_text(status),
        std::time::Duration::from_millis(millis),
    );
}

#[derive(Clone)]
struct Size {
    resolution: VirtualResolution,
    fixed: String,
    held: Option<(VirtualResolution, DisplayRequest)>,
}

impl Size {
    fn new(cfg: &Config) -> Self {
        Self {
            resolution: cfg.profile.virtual_resolution,
            fixed: cfg.profile.fixed_window.to_string(),
            held: None,
        }
    }

    fn held(&self) -> Option<DisplayRequest> {
        self.held
            .filter(|(mode, _)| *mode == self.resolution)
            .map(|(_, request)| request)
    }

    fn preview(&self, ctx: &Context, size: Vec2) -> Result<DisplayRequest, &'static str> {
        if let Some(held) = self.held() {
            return Ok(held);
        }
        let fixed = if self.resolution == VirtualResolution::FixedWindow {
            FixedWindowSize::parse(&self.fixed)
                .ok_or(t("请输入 640 × 480 至 16384 × 16384 像素的内容区尺寸。"))?
        } else {
            FixedWindowSize::default()
        };
        Config::display_request(ctx, size, self.resolution, fixed)
            .filter(|req| req.mode().is_ok())
            .ok_or(t("虚拟屏幕尺寸无效。"))
    }

    fn apply(&self, cfg: &mut Config) -> bool {
        if !cfg.is_virtual() {
            return false;
        }
        if self.resolution == VirtualResolution::FixedWindow {
            let Some(size) = FixedWindowSize::parse(&self.fixed) else {
                return false;
            };
            cfg.profile.fixed_window = size;
            cfg.fixed = size.to_string();
        }
        cfg.profile.virtual_resolution = self.resolution;
        true
    }

    fn fields(&mut self, ui: &mut Ui, size: Vec2) -> bool {
        form::resolution(ui, &mut self.resolution);
        if self.resolution == VirtualResolution::FixedWindow {
            form::size_entry(ui, &mut self.fixed);
        }
        match self.preview(ui.ctx(), size) {
            Ok(request) => {
                if self.held().is_some() {
                    theme::hint(
                        ui,
                        t("已保持当前分辨率。更改虚拟屏尺寸或在“工具”中取消保持即可恢复调整。"),
                    );
                }
                let mode = request.mode().expect("validated desktop mode");
                theme::hint(
                    ui,
                    format!(
                        "{}  {} × {} px  ({}×)",
                        t("预计 Mac 画面"),
                        mode.pixel_width,
                        mode.pixel_height,
                        request.scale
                    ),
                );
                true
            }
            Err(message) => {
                ui.colored_label(theme::palette(ui).danger, message);
                false
            }
        }
    }
}

pub(super) struct Dialog {
    size: Size,
    local_cursor: bool,
    keep_awake: bool,
    muted: bool,
    volume: f32,
}

impl Dialog {
    pub(super) fn new(cfg: &Config, local_cursor: bool, muted: bool, volume: f32) -> Self {
        Self {
            size: Size::new(cfg),
            local_cursor,
            keep_awake: cfg.profile.keep_awake,
            muted,
            volume,
        }
    }

    // A dropped connection ends a live preview without an Apply or
    // Cancel gesture. Retain reductions only, so reconnect cannot get louder.
    pub(super) fn interrupted(&self, muted: &mut bool, volume: &mut f32) {
        *muted |= self.muted;
        *volume = volume.min(self.volume);
    }

    fn audio_options(&mut self, ui: &mut Ui) -> (bool, bool) {
        let compact = ui.available_width() < 316.;
        let controls = |ui: &mut Ui| {
            let mute = ui.checkbox(&mut self.muted, t("静音")).changed();
            let mut percent = self.volume * 100.;
            let slider = egui::Slider::new(&mut percent, 0.0..=100.)
                .suffix("%")
                .max_decimals(2);
            let changed = if compact {
                let label = ui.label(t("音量"));
                ui.spacing_mut().slider_width = (ui.available_width() - 84.).clamp(28., 140.);
                ui.add(slider).labelled_by(label.id).changed()
            } else {
                ui.add(slider.text(t("音量"))).changed()
            };
            if changed {
                self.volume = percent / 100.;
            }
            (mute, changed)
        };
        if compact {
            ui.vertical(controls).inner
        } else {
            ui.horizontal(controls).inner
        }
    }

    fn options(&mut self, ui: &mut Ui, app: &Studio) {
        let Some(v) = &app.viewer else { return };
        if let Some(p) = &v.player {
            ui.separator();
            let (mute, volume) = self.audio_options(ui);
            if mute {
                p.audio.set_muted(self.muted);
            }
            if volume {
                p.audio.set_volume(self.volume);
            }
            if let Some((_, message)) = super::diagnostics::audio_issue(&p.audio.stats()) {
                theme::hint(ui, t(message));
            }
            ui.checkbox(&mut self.local_cursor, t("本地光标"));
        }
        if !app.config.profile.ssh {
            ui.add_enabled_ui(v.control.can_keep_awake() || self.keep_awake, |ui| {
                ui.checkbox(&mut self.keep_awake, t("会话期间保持 Mac 唤醒"));
            });
            if self.keep_awake && app.config.profile.keep_awake {
                match app.keep_status {
                    Some(AwakeStatus::Active) => theme::hint(ui, t("已启用")),
                    Some(status @ AwakeStatus::Failed(_)) => theme::hint(ui, awake_text(status)),
                    None => {}
                }
            }
        }
    }

    fn editor(
        &mut self,
        ctx: &Context,
        content: Vec2,
        options: impl FnOnce(&mut Self, &mut Ui),
    ) -> egui::ModalResponse<(egui::Response, egui::Response)> {
        egui::Modal::new("studio-display".into()).show(ctx, |ui| {
            let ready = theme::modal_body(ui, 394., t("显示与音频设置"), |ui| {
                let ready = self.size.fields(ui, content);
                options(self, ui);
                ready
            });
            theme::modal_actions(ui, |ui| {
                let apply = ui
                    .add_enabled_ui(ready, |ui| theme::button(ui, t("应用"), true))
                    .inner;
                let cancel = theme::button(ui, t("取消"), false);
                (apply, cancel)
            })
        })
    }

    /// Audio previews are immediate. A backdrop click or Escape restores the
    /// values from before opening, just like the explicit cancel button.
    pub(super) fn show(&mut self, ctx: &Context, app: &mut Studio) -> bool {
        let content = app.content(ctx);
        let selected = app.config.profile.virtual_resolution;
        self.size.held = app
            .follow
            .fixed_request()
            .filter(|_| selected.follows_window())
            .map(|req| (selected, req));
        let outcome = self.editor(ctx, content, |dialog, ui| dialog.options(ui, app));
        let apply = outcome.inner.0.clicked();
        let cancel = outcome.inner.1.clicked();
        let Some(viewer) = &mut app.viewer else {
            return true;
        };
        let previous = (
            app.config.profile.virtual_resolution,
            app.config.profile.fixed_window,
        );
        if apply && self.size.apply(&mut app.config) {
            let profile = &app.config.profile;
            if previous != (profile.virtual_resolution, profile.fixed_window) {
                app.follow
                    .select(app.config.request(ctx, content), profile.virtual_resolution);
            }
            if !app.config.profile.ssh && (!self.keep_awake || viewer.control.can_keep_awake()) {
                app.config.profile.keep_awake = self.keep_awake;
            }
            if viewer.player.is_some() && self.local_cursor != app.local_cursor {
                match viewer.control.set_local_cursor(self.local_cursor) {
                    Ok(()) => app.local_cursor = self.local_cursor,
                    Err(err) => viewer.show_notice(ctx, err.to_string()),
                }
            }
            app.muted = self.muted;
            app.volume = self.volume;
            ctx.request_repaint();
            true
        } else if cancel || outcome.should_close() {
            if let Some(p) = &viewer.player {
                p.audio.set_volume(app.volume);
                p.audio.set_muted(app.muted);
            }
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(session: &str) -> Config {
        Config::parse(
            [
                "--host",
                "qa.invalid",
                "--session",
                session,
                "--density",
                "4k",
            ]
            .into_iter()
            .map(str::to_owned),
            &[][..],
        )
        .unwrap()
    }

    #[test]
    fn disconnect_during_preview_never_unmutes_or_increases_volume() {
        let cfg = config("highperf");
        let mut settings = (false, 0.8);
        Dialog::new(&cfg, true, true, 0.4).interrupted(&mut settings.0, &mut settings.1);
        assert_eq!(settings, (true, 0.4));
        Dialog::new(&cfg, true, false, 1.0).interrupted(&mut settings.0, &mut settings.1);
        assert_eq!(settings, (true, 0.4));
    }

    #[test]
    fn modal_display_preserves_actions_with_valid_or_invalid_size() {
        let mut dialog = Dialog::new(&config("highperf"), true, false, 0.9987);
        dialog.size.resolution = VirtualResolution::FixedWindow;
        for fixed in ["3840x2160", "640x"] {
            dialog.size.fixed = fixed.to_owned();
            theme::modal_tests::check([fixed == "3840x2160", true], |ctx| {
                let panel = dialog.editor(ctx, ctx.content_rect().size(), |dialog, ui| {
                    dialog.audio_options(ui);
                    ui.checkbox(&mut dialog.local_cursor, t("本地光标"));
                    ui.checkbox(&mut dialog.keep_awake, t("会话期间保持 Mac 唤醒"));
                    theme::hint(ui, awake_text(AwakeStatus::Failed(Failure::HostKey)));
                });
                (panel.response.rect, [panel.inner.0, panel.inner.1])
            });
        }
    }

    #[test]
    fn preview_does_not_resize_either_virtual_route_before_apply() {
        let ctx = Context::default();
        let viewport = egui::vec2(1200., 700.);
        for session in ["virtual", "highperf"] {
            let mut cfg = config(session);
            let original = cfg.request(&ctx, viewport);
            let mut draft = Size::new(&cfg);
            draft.resolution = VirtualResolution::FixedWindow;
            draft.fixed = "640x".into();
            assert!(draft.preview(&ctx, viewport).is_err());
            assert!(!draft.apply(&mut cfg));
            assert_eq!(cfg.request(&ctx, viewport), original);
            assert!(cfg.fixed_size().is_none());
            draft.fixed = "1600x900".into();
            let preview = draft.preview(&ctx, viewport).unwrap();
            assert_eq!(cfg.request(&ctx, viewport), original);
            assert!(draft.apply(&mut cfg));
            assert_eq!(cfg.request(&ctx, viewport), Some(preview));
            assert_eq!(cfg.fixed_size(), FixedWindowSize::new(1600, 900));
            assert_eq!(cfg.fixed, "1600 × 900");
            assert_eq!(cfg.request(&ctx, viewport * 0.5), Some(preview));
            draft.resolution = VirtualResolution::Fixed4k;
            draft.fixed.clear();
            assert!(draft.apply(&mut cfg));
            assert_eq!(cfg.request(&ctx, viewport), original);
            assert_eq!(cfg.fixed, "1600 × 900");
            assert!(cfg.fixed_size().is_none());
        }
    }

    #[test]
    fn session_settings_do_not_promote_shared_to_virtual() {
        let mut cfg = config("share");
        let mut draft = Size::new(&cfg);
        draft.resolution = VirtualResolution::FixedWindow;
        draft.fixed = "1920x1080".into();
        assert!(!draft.apply(&mut cfg));
        assert!(!cfg.is_virtual() && cfg.fixed_size().is_none());
        assert_eq!(cfg.profile.virtual_resolution, VirtualResolution::Fixed4k);
    }

    #[test]
    fn six_resolution_modes_use_the_same_policy_in_preview_and_wire_request() {
        let ctx = Context::default();
        let viewport = egui::vec2(1024., 630.);
        for ppp in [1., 1.25, 1.5, 2.] {
            ctx.set_pixels_per_point(ppp);
            let _ = ctx.run(egui::RawInput::default(), |_| {});
            for (mode, _, _) in crate::home::VIRTUAL_DISPLAY_OPTIONS {
                let mut cfg = config("highperf");
                let mut draft = Size::new(&cfg);
                draft.resolution = mode;
                let size = draft.preview(&ctx, viewport).unwrap();
                assert!(draft.apply(&mut cfg));
                assert_eq!(cfg.request(&ctx, viewport), Some(size));
            }
        }
    }
}
