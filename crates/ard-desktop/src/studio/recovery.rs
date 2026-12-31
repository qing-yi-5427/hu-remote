// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard.html and ard/reconnect-delay.js.

//! Studio HP recovery decisions. Normal RFB, pre-login errors, session end,
//! guest mode and the global retry budget are handled by the window owner.
use super::{Duration, State, Studio, egui, profiles::VideoCodec, t};
use crate::i18n::tf;
use ard_core::{VideoOutcome, VideoRecovery as Next, hp_control::Failure, reconnect::Reason};

fn explanation(outcome: Option<VideoOutcome>) -> &'static str {
    match outcome {
        Some(VideoOutcome::Failed(failure)) => failure_label(failure),
        _ => t("高性能连接已中断"),
    }
}

pub(super) fn failure_label(failure: Failure) -> &'static str {
    use Failure::*;
    t(match failure {
        NoMessage1 | BadMessage1 => "Mac 未提供高性能模式",
        NoAnswer | BadAnswer | Offer => "Mac 没有响应高性能请求",
        MediaConnect | MediaClosed => "媒体通道已关闭",
        NoEncryption => "未能及时启用连接加密",
        NoPicture => "未收到画面",
        NoVirtualDisplay => "Mac 未提供可用的虚拟屏幕",
        UnsupportedVideo => "Mac 发送了不受支持的视频格式",
        Decoder => "视频无法解码",
        Presentation => "无法显示视频画面",
        Overloaded => "本机处理速度不足",
        GpuPressure => "视频处理队列已满",
        AssemblyGap => "画面数据不完整",
        MediaStopped | Stalled => "画面更新中断",
    })
}

impl Studio {
    pub(super) fn using_hp(&self) -> bool {
        self.config.hp() && !self.standard_retry
    }

    pub(super) fn interrupted(&mut self, ctx: &egui::Context, reason: String) {
        let Some(v) = self.viewer.as_ref().filter(|_| self.using_hp()) else {
            self.end(ctx, reason, Some(Reason::Interrupted));
            return;
        };
        let (outcome, action) = v.control.video_recovery(
            self.config.profile.video_codec == VideoCodec::Hevc,
            self.failures > 0,
        );
        #[cfg(feature = "qa")]
        self.config
            .signal(&format!("HP_END:{outcome:?}:{action:?}"));
        let timeout = outcome == Some(VideoOutcome::StartupTimeout);
        let message = match action {
            Next::RequireHevc => tf("HEVC 4:4:4 连接失败（{}）。", &[&explanation(outcome)]),
            Next::RequireHp => tf(
                "高性能连接失败（{}）。已按设置停用标准模式切换。",
                &[&explanation(outcome)],
            ),
            Next::Unconfirmed => t("Mac 未提供可用的虚拟屏幕。请点“连接”重试。").into(),
            Next::TimedOut | Next::Same if timeout => {
                t("等待 Mac 启动高性能会话超时。请点“连接”重试。").into()
            }
            _ if matches!(outcome, Some(VideoOutcome::Failed(_))) => {
                tf("高性能连接失败（{}）。", &[&explanation(outcome)])
            }
            _ => reason,
        };
        let retry = match action {
            Next::Same if timeout => Some(Reason::FirstPicture),
            Next::Same | Next::Standard => Some(Reason::Interrupted),
            _ => None,
        };
        self.end(ctx, message, retry);
        if self.retry_at.is_some() {
            if action == Next::Standard {
                // Scope the change to this reconnect chain only. The user's
                // next manual login still uses the originally chosen codec.
                self.standard_retry = true;
                self.message = tf(
                    "高性能连接失败（{}）。将申请标准虚拟屏幕。",
                    &[&explanation(outcome)],
                );
            } else if timeout {
                self.message = t("等待高性能会话超时。将按原设置重试一次。").into();
            }
        }
    }

    /// A controlled fallback can keep the same connection. Stop WASAPI and
    /// revoke the old surface, even though the media callback is still owned
    /// by the live connection. Reap the worker before reusing the HWND.
    pub(super) fn standard_handoff(&mut self, ctx: &egui::Context) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        if viewer.player.is_none() || !viewer.control.rfb_active() {
            return;
        }
        debug_assert_eq!(viewer.control.video_outcome(), Some(VideoOutcome::Standard));
        debug_assert!(self.retiring.is_none());
        viewer.prepare_dialog();
        if let Some(surface) = self.surface.take() {
            surface.revoke();
        }
        self.retiring = viewer.player.take().map(|player| player.retire());
        self.standard_retry = true;
        viewer.clock = viewer.clock.interrupted(std::time::Instant::now());
        self.state = State::Idle;
        #[cfg(feature = "qa")]
        self.config.signal("HP_STANDARD");
        viewer.notice_for(
            ctx,
            t("已切换到标准虚拟屏幕。该模式没有远程声音。"),
            Duration::from_secs(8),
        );
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}
