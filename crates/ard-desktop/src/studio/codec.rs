//! Decide on one codec before an offer. HEVC software support is relevant
//! only to an explicit HEVC choice, never to automatic selection.
//! Probe a driver or optional library in a separate, credential-free process.
use super::{profiles::VideoCodec as Preference, t};
use ard_core::hp_media::VideoCodec;
use eframe::egui::Context;
use std::{
    io,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub codec: VideoCodec,
    pub nvdec: bool,
    pub auto_fallback: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Checking,
    Ready(Plan),
    Unavailable,
    Inconclusive,
}

impl Decision {
    pub fn message(self) -> &'static str {
        match self {
            Self::Checking => t("正在检查 HEVC 解码支持…"),
            Self::Unavailable => t("本机没有可用的 HEVC 4:4:4 解码器。请改用“自动选择”或 H.264。"),
            Self::Inconclusive => t("无法确认本机的 HEVC 解码能力。请重试或选择 H.264。"),
            Self::Ready(_) => "",
        }
    }

    pub fn plan(self) -> Result<Plan, String> {
        match self {
            Self::Ready(plan) => Ok(plan),
            _ => Err(self.message().into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Hardware,
    Software,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Available,
    Missing,
    Failed,
}

impl Status {
    fn from_exit(code: Option<i32>) -> Self {
        match code {
            Some(0) => Self::Available,
            Some(1) => Self::Missing,
            _ => Self::Failed,
        }
    }
}

fn choose(
    preference: Preference,
    direct: bool,
    mut probe: impl FnMut(Kind) -> Option<Status>,
) -> Decision {
    let h264 = |nvdec| {
        Decision::Ready(Plan {
            codec: VideoCodec::H264,
            nvdec,
            auto_fallback: false,
        })
    };
    if preference == Preference::H264 {
        return h264(direct);
    }
    let hardware = if direct {
        let Some(status) = probe(Kind::Hardware) else {
            return Decision::Checking;
        };
        status
    } else {
        Status::Missing
    };
    if hardware == Status::Available {
        return Decision::Ready(Plan {
            codec: VideoCodec::Hevc,
            nvdec: true,
            auto_fallback: preference == Preference::Auto,
        });
    }
    if preference == Preference::Auto {
        // Lack of 4:4:4 support does not disqualify an AVC-capable device.
        // If the isolated driver actually failed, use the non-CUDA AVC path.
        return h264(direct && hardware != Status::Failed);
    }
    match probe(Kind::Software) {
        None => Decision::Checking,
        Some(Status::Available) => Decision::Ready(Plan {
            codec: VideoCodec::Hevc,
            nvdec: false,
            auto_fallback: false,
        }),
        Some(Status::Missing) if hardware == Status::Missing => Decision::Unavailable,
        Some(_) => Decision::Inconclusive,
    }
}

#[derive(Default)]
enum Probe {
    #[default]
    Idle,
    Waiting(Receiver<Status>, Arc<OnceLock<Context>>),
    Finished(Status),
}

impl Probe {
    fn start(kind: Kind) -> Self {
        let (send, receive) = mpsc::channel();
        let wake = Arc::new(OnceLock::<Context>::new());
        let notify = Arc::clone(&wake);
        let worker = std::thread::Builder::new()
            .name("hu-video-capabilities".into())
            .spawn(move || {
                let status = run(kind).unwrap_or(Status::Failed);
                if send.send(status).is_ok()
                    && let Some(ctx) = notify.get()
                {
                    ctx.request_repaint();
                }
            });
        if worker.is_ok() {
            Self::Waiting(receive, wake)
        } else {
            Self::Finished(Status::Failed)
        }
    }

    fn check(&mut self, ctx: Option<&Context>, kind: Kind) -> Option<Status> {
        if matches!(self, Self::Idle) {
            *self = Self::start(kind);
        }
        let status = match self {
            Self::Waiting(result, wake) => {
                // Autostart may precede window creation. Register before
                // reading so a completion cannot fall between poll and wake.
                if let Some(ctx) = ctx {
                    wake.get_or_init(|| ctx.clone());
                }
                match result.try_recv() {
                    Ok(status) => status,
                    Err(TryRecvError::Empty) => return None,
                    Err(TryRecvError::Disconnected) => Status::Failed,
                }
            }
            Self::Finished(status) => return Some(*status),
            Self::Idle => unreachable!(),
        };
        *self = Self::Finished(status);
        Some(status)
    }
}

#[derive(Default)]
pub(super) struct Capabilities {
    hardware: Probe,
    software: Probe,
}

impl Capabilities {
    pub(super) fn for_launch(config: &super::Config) -> Self {
        let mut checks = Self::default();
        if config.autostart && config.hp() {
            checks.resolve(None, config);
        }
        checks
    }

    pub fn decision(&mut self, ctx: &Context, config: &super::Config) -> Decision {
        self.resolve(Some(ctx), config)
    }

    fn resolve(&mut self, ctx: Option<&Context>, config: &super::Config) -> Decision {
        choose(config.profile.video_codec, config.direct_gpu, |kind| {
            match kind {
                Kind::Hardware => &mut self.hardware,
                Kind::Software => &mut self.software,
            }
            .check(ctx, kind)
        })
    }
}

fn run(kind: Kind) -> io::Result<Status> {
    #[cfg(feature = "qa")]
    if std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some() {
        eprintln!("HU:DECODER_CHECK:{kind:?}");
    }
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("--hu-probe-hevc");
    if kind == Kind::Software {
        command.arg("--software");
    }
    let mut child = command
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(6);
    let failure = loop {
        match child.try_wait() {
            Ok(Some(exit)) => return Ok(Status::from_exit(exit.code())),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(15)),
            Ok(None) => break Ok(Status::Failed),
            Err(error) => break Err(error),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    failure
}

pub fn probe_hevc(software: bool) -> ! {
    // Keep the original hardware-only invocation and its exit status stable.
    let task = std::thread::spawn(move || {
        if software {
            macdesk_studio::avc_native::hevc_software_supported()
        } else {
            std::env::var_os("HU_REMOTE_DISABLE_NVDEC").is_none()
                && macdesk_studio::native_video::supported(VideoCodec::Hevc)
        }
    });
    std::process::exit(match task.join() {
        Ok(ready) => i32::from(!ready),
        Err(_) => 2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected(codec: VideoCodec, nvdec: bool, auto_fallback: bool) -> Decision {
        Decision::Ready(Plan {
            codec,
            nvdec,
            auto_fallback,
        })
    }

    #[test]
    fn explicit_avc_and_disabled_auto_never_touch_a_hevc_driver_or_library() {
        for direct in [true, false] {
            assert_eq!(
                choose(Preference::H264, direct, |_| panic!("unused probe")),
                expected(VideoCodec::H264, direct, false),
            );
        }
        assert_eq!(
            choose(Preference::Auto, false, |_| panic!("disabled probe")),
            expected(VideoCodec::H264, false, false),
        );
    }

    #[test]
    fn only_confirmed_hardware_enables_auto_hevc() {
        for (status, decision) in [
            (None, Decision::Checking),
            (
                Some(Status::Missing),
                expected(VideoCodec::H264, true, false),
            ),
            (
                Some(Status::Failed),
                expected(VideoCodec::H264, false, false),
            ),
            (
                Some(Status::Available),
                expected(VideoCodec::Hevc, true, true),
            ),
        ] {
            assert_eq!(
                choose(Preference::Auto, true, |kind| {
                    assert_eq!(kind, Kind::Hardware);
                    status
                }),
                decision,
            );
        }
        assert_eq!(
            choose(Preference::Hevc, true, |kind| {
                assert_eq!(kind, Kind::Hardware);
                Some(Status::Available)
            }),
            expected(VideoCodec::Hevc, true, false),
        );
    }

    #[test]
    fn explicit_hevc_never_renegotiates_chroma_or_falls_back_to_h264() {
        for direct in [true, false] {
            for hardware in [Status::Missing, Status::Failed] {
                for software in [
                    None,
                    Some(Status::Missing),
                    Some(Status::Failed),
                    Some(Status::Available),
                ] {
                    let mut probes = Vec::new();
                    let decision = choose(Preference::Hevc, direct, |kind| {
                        probes.push(kind);
                        match kind {
                            Kind::Hardware => Some(hardware),
                            Kind::Software => software,
                        }
                    });
                    let expected_kinds = if direct {
                        vec![Kind::Hardware, Kind::Software]
                    } else {
                        vec![Kind::Software]
                    };
                    assert_eq!(probes, expected_kinds);
                    let wanted = match software {
                        None => Decision::Checking,
                        Some(Status::Available) => expected(VideoCodec::Hevc, false, false),
                        Some(Status::Missing) if hardware == Status::Missing || !direct => {
                            Decision::Unavailable
                        }
                        _ => Decision::Inconclusive,
                    };
                    assert_eq!(decision, wanted);
                    assert_eq!(
                        decision.plan().is_ok(),
                        matches!(wanted, Decision::Ready(_))
                    );
                }
            }
        }
    }

    #[test]
    fn in_flight_driver_check_does_not_hold_a_later_avc_choice() {
        let ctx = Context::default();
        let mut cfg = super::super::Config::parse(
            "--host qa.invalid --codec auto"
                .split_whitespace()
                .map(str::to_owned),
            &[][..],
        )
        .unwrap();
        cfg.direct_gpu = true;
        let (tx, rx) = mpsc::channel();
        let wake = Arc::new(OnceLock::new());
        let mut checks = Capabilities {
            hardware: Probe::Waiting(rx, wake.clone()),
            software: Probe::Idle,
        };
        assert_eq!(checks.resolve(None, &cfg), Decision::Checking);
        assert!(wake.get().is_none());
        assert_eq!(checks.decision(&ctx, &cfg), Decision::Checking);
        assert!(wake.get().is_some());
        cfg.profile.video_codec = Preference::H264;
        assert_eq!(
            checks.decision(&ctx, &cfg),
            expected(VideoCodec::H264, true, false)
        );
        tx.send(Status::Available).unwrap();
        cfg.profile.video_codec = Preference::Auto;
        assert_eq!(
            checks.decision(&ctx, &cfg),
            expected(VideoCodec::Hevc, true, true)
        );
        cfg.profile.video_codec = Preference::Hevc;
        assert_eq!(
            checks.decision(&ctx, &cfg),
            expected(VideoCodec::Hevc, true, false)
        );
        assert!(matches!(checks.software, Probe::Idle));
    }

    #[test]
    fn failed_probe_is_distinct_from_a_clean_negative_result() {
        assert_eq!(Status::from_exit(Some(0)), Status::Available);
        assert_eq!(Status::from_exit(Some(1)), Status::Missing);
        for code in [Some(2), Some(-1), None] {
            assert_eq!(Status::from_exit(code), Status::Failed);
        }
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let mut pending = Probe::Waiting(rx, Arc::default());
        assert_eq!(pending.check(None, Kind::Hardware), Some(Status::Failed));
        assert!(matches!(pending, Probe::Finished(Status::Failed)));
    }
}
