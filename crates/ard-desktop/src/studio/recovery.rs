// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard.html and ard/reconnect-delay.js.

//! Studio HP recovery decisions. Normal RFB, pre-login errors, session end,
//! guest mode and the global retry budget are handled by the window owner.
use super::{Duration, State, Studio, egui, profiles::VideoCodec, t};
use crate::i18n::tf;
use ard_core::{VideoOutcome, hp_control::Failure};

pub(super) const MAX_RETRIES: usize = 10;
pub(super) const STABLE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Same,
    Standard,
    TimedOut,
    RequireHevc,
    RequireHp,
    Unconfirmed,
}

struct Lost {
    codec: VideoCodec,
    allow_standard_fallback: bool,
    outcome: Option<VideoOutcome>,
    login_granted: bool,
    presented: bool,
    streaming: Option<Duration>,
    retries: usize,
}

impl Lost {
    fn next(&self) -> Next {
        if self.outcome == Some(VideoOutcome::StartupTimeout) {
            return if self.retries == 0 && self.streaming.is_none() {
                Next::Same
            } else {
                Next::TimedOut
            };
        }
        if self.codec == VideoCodec::Hevc {
            // A transport interruption after confirmed playback says nothing
            // about HEVC support. Redial only with the same explicit codec.
            return if self.presented && self.streaming.is_some() && self.outcome.is_none() {
                Next::Same
            } else {
                Next::RequireHevc
            };
        }
        if self.outcome == Some(VideoOutcome::Failed(Failure::NoVirtualDisplay)) {
            return Next::Unconfirmed;
        }
        if !self.login_granted {
            // Only the visible HP route has been confirmed. A new virtual
            // HP negotiation is safe after a transport loss. RFB is not.
            return if self.presented && self.outcome.is_none() {
                Next::Same
            } else {
                Next::Unconfirmed
            };
        }
        if !self.allow_standard_fallback {
            return if self.outcome.is_none() {
                Next::Same
            } else {
                Next::RequireHp
            };
        }
        if self.outcome.is_some() || self.streaming.is_none_or(|age| age < STABLE) {
            Next::Standard
        } else {
            Next::Same
        }
    }
}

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
            self.end(ctx, reason, true, true);
            return;
        };
        let loss = Lost {
            codec: self.config.profile.video_codec,
            allow_standard_fallback: self.config.profile.allow_standard_fallback,
            outcome: v.control.video_outcome(),
            login_granted: v.control.virtual_login_granted(),
            presented: v.control.had_virtual_display(),
            streaming: v.clock.ready_since.map(|time| time.elapsed()),
            retries: self.failures,
        };
        let action = loss.next();
        #[cfg(feature = "qa")]
        self.config
            .signal(&format!("HP_END:{:?}:{action:?}", loss.outcome));
        let timeout = loss.outcome == Some(VideoOutcome::StartupTimeout);
        let message = match action {
            Next::RequireHevc => tf("HEVC 4:4:4 连接失败（{}）。", &[&explanation(loss.outcome)]),
            Next::RequireHp => tf(
                "高性能连接失败（{}）。已按设置停用标准模式切换。",
                &[&explanation(loss.outcome)],
            ),
            Next::Unconfirmed => t("Mac 未提供可用的虚拟屏幕。请点“连接”重试。").into(),
            Next::TimedOut | Next::Same if timeout => {
                t("等待 Mac 启动高性能会话超时。请点“连接”重试。").into()
            }
            _ if matches!(loss.outcome, Some(VideoOutcome::Failed(_))) => {
                tf("高性能连接失败（{}）。", &[&explanation(loss.outcome)])
            }
            _ => reason,
        };
        self.end(
            ctx,
            message,
            true,
            matches!(action, Next::Same | Next::Standard),
        );
        if self.retry_at.is_some() {
            if action == Next::Standard {
                // Scope the change to this reconnect chain only. The user's
                // next manual login still uses the originally chosen codec.
                self.standard_retry = true;
                self.message = tf(
                    "高性能连接失败（{}）。将申请标准虚拟屏幕。",
                    &[&explanation(loss.outcome)],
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

#[cfg(test)]
mod tests {
    use super::*;

    fn granted(codec: VideoCodec) -> Lost {
        Lost {
            codec,
            allow_standard_fallback: true,
            outcome: None,
            login_granted: true,
            presented: true,
            streaming: None,
            retries: 0,
        }
    }

    #[test]
    fn recovery_clock_starts_at_streaming_and_changes_at_sixty_seconds() {
        for codec in [VideoCodec::Auto, VideoCodec::H264] {
            let mut loss = granted(codec);
            assert_eq!(loss.next(), Next::Standard);
            for ms in [0, 1, 59_999] {
                loss.streaming = Some(Duration::from_millis(ms));
                assert_eq!(loss.next(), Next::Standard);
            }
            for ms in [60_000, 80_000] {
                loss.streaming = Some(Duration::from_millis(ms));
                assert_eq!(loss.next(), Next::Same);
            }
        }
    }

    #[test]
    fn startup_timeout_has_exactly_one_same_settings_retry() {
        for codec in [VideoCodec::Auto, VideoCodec::H264, VideoCodec::Hevc] {
            for granted_login in [true, false] {
                let mut loss = granted(codec);
                loss.outcome = Some(VideoOutcome::StartupTimeout);
                loss.login_granted = granted_login;
                loss.presented = granted_login;
                assert_eq!(loss.next(), Next::Same);
                for retries in [1, 2, 10] {
                    loss.retries = retries;
                    assert_eq!(loss.next(), Next::TimedOut);
                }
                loss.retries = 0;
                loss.streaming = Some(Duration::ZERO);
                assert_eq!(loss.next(), Next::TimedOut);
            }
        }
    }

    #[test]
    fn strict_hevc_cannot_change_codec_after_login_or_decode_failure() {
        for outcome in [None, Some(VideoOutcome::Failed(Failure::Decoder))] {
            let mut loss = granted(VideoCodec::Hevc);
            loss.outcome = outcome;
            for age in [None, Some(Duration::ZERO), Some(STABLE)] {
                loss.streaming = age;
                let expected = if outcome.is_none() && age.is_some() {
                    Next::Same
                } else {
                    Next::RequireHevc
                };
                assert_eq!(loss.next(), expected);
                loss.presented = false;
                assert_eq!(loss.next(), Next::RequireHevc);
                loss.presented = true;
            }
        }
    }

    #[test]
    fn high_performance_only_redials_transport_but_stops_on_media_failure() {
        for codec in [VideoCodec::Auto, VideoCodec::H264] {
            let mut loss = granted(codec);
            loss.allow_standard_fallback = false;
            assert_eq!(loss.next(), Next::Same);
            loss.outcome = Some(VideoOutcome::Failed(Failure::Decoder));
            assert_eq!(loss.next(), Next::RequireHp);
            loss.outcome = Some(VideoOutcome::StartupTimeout);
            assert_eq!(loss.next(), Next::Same);
            loss.retries = 1;
            assert_eq!(loss.next(), Next::TimedOut);
        }
    }

    #[test]
    fn presentation_alone_can_retry_hp_but_never_authorizes_rfb() {
        for codec in [VideoCodec::Auto, VideoCodec::H264] {
            let mut loss = granted(codec);
            loss.login_granted = false;
            for age in [None, Some(Duration::ZERO), Some(STABLE)] {
                loss.streaming = age;
                loss.outcome = None;
                loss.presented = false;
                assert_eq!(loss.next(), Next::Unconfirmed);
                loss.presented = true;
                assert_eq!(loss.next(), Next::Same);
                for failure in [
                    Failure::NoMessage1,
                    Failure::Decoder,
                    Failure::NoVirtualDisplay,
                ] {
                    loss.outcome = Some(VideoOutcome::Failed(failure));
                    assert_eq!(loss.next(), Next::Unconfirmed);
                }
            }
        }
    }

    #[test]
    fn terminal_outcome_takes_priority_over_stable_connection() {
        let mut loss = granted(VideoCodec::Auto);
        loss.streaming = Some(STABLE);
        for outcome in [
            VideoOutcome::Standard,
            VideoOutcome::Failed(Failure::BadAnswer),
            VideoOutcome::Failed(Failure::MediaStopped),
        ] {
            loss.outcome = Some(outcome);
            assert_eq!(loss.next(), Next::Standard);
        }
        loss.outcome = Some(VideoOutcome::Failed(Failure::NoVirtualDisplay));
        assert_eq!(loss.next(), Next::Unconfirmed);
    }
}
