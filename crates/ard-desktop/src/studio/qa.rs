//! QA screenshots require a disconnected dummy form or the isolated loopback chrome test.
pub(super) mod cadence;
pub(super) mod chrome;
mod samples;
use super::*;
use samples::Samples;
use serde_json::json;
use std::path::PathBuf;

pub(super) struct Probe {
    root: PathBuf,
    started: Instant,
    duration: Duration,
    chrome: Option<chrome::Chrome>,
    shot: bool,
    account_form: bool,
    form_end: bool,
    answer: Option<(config::Session, Option<profiles::VideoCodec>)>,
    answered: Vec<&'static str>,
    pub(super) quiet: bool,
    pub(super) approval_label: bool,
    first: Option<Duration>,
    first_route: Option<&'static str>,
    connected: Option<Duration>,
    captured: bool,
    samples: Option<Samples>,
    endings: Vec<(u128, &'static str)>,
    closing: bool,
    next: Instant,
}

impl Probe {
    fn disconnected_fixture(config: &Config) -> bool {
        config.profile.host == "qa.invalid"
            && !config.autostart
            && config.profile.username.is_empty()
            && config.password.is_empty()
            && config.requester.is_empty()
            && config.profile.fallback.is_empty()
            && config.discovery.is_none()
            && !config.profile.ssh
    }

    pub(super) fn new(config: &Config) -> Option<Self> {
        let root = PathBuf::from(std::env::var_os("HU_QA_NATIVE_OUTPUT")?);
        if !root.is_dir() {
            return None;
        }
        let duration = std::env::var("HU_QA_NATIVE_SECONDS")
            .ok()?
            .parse::<u64>()
            .ok()?;
        let now = Instant::now();
        let shot = Self::disconnected_fixture(config);
        Some(Self {
            samples: Samples::start(&root).ok(),
            root,
            started: now,
            duration: Duration::from_secs(duration.clamp(2, 86400)),
            chrome: chrome::Chrome::new(config),
            shot,
            approval_label: false,
            form_end: shot && std::env::var_os("HU_QA_FORM_END").is_some(),
            account_form: shot && std::env::var_os("HU_QA_ACCOUNT_FORM").is_some(),
            answer: if config.profile.host == "127.0.0.1"
                && config.profile.username == "fixture"
                && config.profile.fallback.is_empty()
                && config.discovery.is_none()
                && !config.profile.ssh
                && config.profile.read_only
                && config.session == config::Session::Ask
            {
                match std::env::var("HU_QA_DISPLAY_ANSWER").as_deref() {
                    Ok("share") => Some((config::Session::Share, None)),
                    Ok("virtual") => Some((config::Session::Virtual, None)),
                    Ok("h264") => Some((
                        config::Session::HighPerformance,
                        Some(profiles::VideoCodec::H264),
                    )),
                    Ok("hevc") => Some((
                        config::Session::HighPerformance,
                        Some(profiles::VideoCodec::Hevc),
                    )),
                    Ok("auto") => Some((
                        config::Session::HighPerformance,
                        Some(profiles::VideoCodec::Auto),
                    )),
                    _ => None,
                }
            } else {
                None
            },
            answered: Vec::new(),
            first: None,
            first_route: None,
            quiet: true,
            connected: None,
            captured: false,
            endings: vec![],
            closing: false,
            next: now,
        })
    }

    pub(super) fn ended(&mut self, end: connection::End) {
        use connection::End;
        let label = match end {
            End::BeforeLogin { retryable: true } => "dial-failed",
            End::BeforeLogin { retryable: false } => "rejected",
            End::Interrupted => "interrupted",
            End::FirstPictureTimeout => "first-picture-timeout",
            End::RemoteEnded => "remote-end",
            End::VirtualEnded => "virtual-end",
        };
        self.closing = end == End::VirtualEnded;
        self.endings
            .push((self.started.elapsed().as_millis(), label));
    }

    pub(super) fn scroll_to_end(&self) -> bool {
        self.shot && self.form_end
    }

    pub(super) fn input(&mut self, raw: &mut egui::RawInput) {
        if let Some(chrome) = &mut self.chrome {
            chrome.input(raw);
        }
    }

    pub(super) fn tick(&mut self, app: &mut Studio, ctx: &egui::Context) {
        if let Some(chrome) = &mut self.chrome {
            chrome.tick(app, ctx, &self.root);
        }
        let elapsed = self.started.elapsed();
        // A prompt may be edited or submitted between the capture request
        // and the returned frame. Permanently disarm both triggers on input.
        self.shot &= Self::disconnected_fixture(&app.config)
            && app.viewer.is_none()
            && app.task.is_none()
            && app.selection.question.is_none()
            && app.message.is_empty();
        if self.shot && std::mem::take(&mut self.account_form) {
            app.form.sign_in();
            ctx.request_repaint();
            return;
        }
        if let Some((session, choice)) = self.answer
            && let Some(q) = &mut app.selection.question
        {
            q.session = session;
            if let Some(choice) = choice {
                app.config.profile.video_codec = choice;
                if app.codecs.decision(ctx, &app.config) == codec::Decision::Checking {
                    return;
                }
            }
            let result = match app.answer(ctx) {
                Ok(()) => match session {
                    config::Session::Share => "share",
                    config::Session::Virtual => "virtual",
                    config::Session::HighPerformance => match app.config.profile.video_codec {
                        profiles::VideoCodec::Hevc => "hevc",
                        profiles::VideoCodec::H264 => "h264",
                        profiles::VideoCodec::Auto => "auto",
                    },
                    config::Session::Ask => unreachable!(),
                },
                Err(_) => {
                    self.answer = None;
                    "failed"
                }
            };
            self.answered.push(result);
        }
        if self.shot && !self.captured && elapsed > Duration::from_millis(850) {
            let image = ctx.input(|i| {
                i.raw.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(shot) = image {
                let rgba = shot
                    .pixels
                    .iter()
                    .flat_map(|p| p.to_srgba_unmultiplied())
                    .collect::<Vec<_>>();
                self.captured = image::save_buffer(
                    self.root.join("form.png"),
                    &rgba,
                    shot.width() as u32,
                    shot.height() as u32,
                    image::ColorType::Rgba8,
                )
                .is_ok();
            } else {
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::new("hu-qa")));
            }
        }
        let now = Instant::now();
        // External A/B drivers close the same HWND after the peer finishes.
        // Persist counters in that frame even when the watchdog hasn't fired.
        let done = self.closing
            || elapsed >= self.duration
            || ctx.input(|i| i.viewport().close_requested());
        if let Some(v) = app.viewer.as_ref() {
            self.connected.get_or_insert(elapsed);
            if self.first.is_none() && v.has_frame() {
                self.first = Some(elapsed);
                self.first_route = Some(if v.player.is_some() {
                    "video"
                } else if !app.standard_retry {
                    "rfb"
                } else if v.control.virtual_login_granted() {
                    "standard-granted"
                } else {
                    "standard-unconfirmed"
                });
            }
            if now >= self.next || done {
                self.next = now + Duration::from_millis(1000);
                let mut sample = json!({"t":elapsed.as_millis(),"state":format!("{:?}",app.state),
                    "rfb":v.control.rfb_active(),"size":v.control.display_size(),"frame":v.has_frame(),
                    "standard_fallback":app.standard_retry,"retiring":app.retiring.is_some(),
                    "virtual_login":v.control.virtual_login_granted(),
                    "outcome":v.control.video_outcome().map(|outcome|format!("{outcome:?}")),
                    "monitors":v.monitors.len(),"resizing":app.resizing,"minimized":app.minimized,
                    "awake":match app.keep_status {
                        Some(AwakeStatus::Active) => "active",
                        Some(AwakeStatus::Failed(_)) => "failed",
                        None if app.awake.is_some() => "starting",
                        None => "off",
                    },
                    "wire_bytes":v.control.stats().received_bytes,"updates":v.control.stats().decoded_updates});
                if let Some(p) = v.player.as_ref() {
                    let a = p.audio.stats();
                    let s = p.status.lock().unwrap();
                    sample["waiting"] = json!(s.waiting_for);
                    sample["audio"] = json!({"received":a.received,"decoded":a.decoded,"silent":a.silent_samples,
                        "underflows":a.underflows,"rejected":a.rejected,"queue_drops":a.queue_drops,
                        "device":a.device_starts,"skew_us":a.av_skew_us,"errors":a.errors,
                        "decode_errors":a.decode_errors,"concealed":a.concealed,"unavailable":a.unavailable,
                        "queue":a.queued_samples,"reserve":a.reserve_samples,"dropped":a.dropped_samples});
                    if let Some(trim) = a.trim {
                        sample["audio"]["trim"] = json!(trim);
                    }
                    if let Some(estimate) = a.estimated_video_skew_us {
                        sample["audio"]["estimated_video_skew_us"] = json!(estimate);
                        sample["audio"]["estimate_generation"] = json!(a.generation);
                    }
                    if let Some(n) = s.network.as_ref() {
                        sample["network"] = json!({"packets":n.packets,"rejected":n.rejected,"malformed":n.malformed,
                            "skipped":n.assembly.skipped,"bytes":n.bytes,
                            "receive_pauses":n.receive_pauses_until.is_some_and(|until| now < until),
                            "discarded":n.assembly.discarded,"pictures":n.assembly.pictures,
                            "assembly_malformed":n.assembly.malformed,"duplicates":n.assembly.duplicates,
                            "audio_late":n.audio.late,"audio_lost":n.audio.lost,
                            "audio_duplicates":n.audio.duplicates,"rtcp":n.rtcp,
                            "retries":n.retries,"feedback":n.feedback_sent,
                            "sender_reports":n.sender_reports,"media_units":n.media_units,
                            "correlated_units":n.correlated_units});
                        if let Some(clocks) = &n.stripe_clocks {
                            let pairs = clocks.by_source().map(|(stripes, p)| json!({
                                "stripes":stripes, "overlap":p.overlap, "equal_rtp":p.equal_rtp,
                                "different_offset":p.different_offset,
                                "largest_shift_ticks":p.largest_shift_ticks,
                                "one_mapped":p.one_mapped, "both_mapped":p.both_mapped
                            })).collect::<Vec<_>>();
                            sample["network"]["stripe_clocks"] = json!({
                                "generation":n.generation, "unique":clocks.unique,
                                "repeats":clocks.repeats,"changed_repeats":clocks.changed_repeats,
                                "too_old":clocks.too_old, "pairs":pairs
                            });
                            if let Some(e) = clocks.estimate {
                                sample["network"]["stripe_clocks"]["estimate"] = json!({
                                    "units":e.units,"consistent_intervals":e.consistent_intervals,
                                    "suspect_intervals":e.suspect_intervals,"contradicted":e.contradicted
                                });
                            }
                        }
                    }
                    if let Some(last) = s.last {
                        let video = last.stream;
                        sample["video"] = json!({"gen":last.stream.generation,"backend":last.backend,"codec":format!("{:?}",last.stream.codec),
                            "pixels":[video.width,video.height],"stripes":video.stripes,
                            "submitted":last.queue.submitted,"decoded":last.queue.decoded,
                            "late":last.queue.late,"superseded":last.queue.superseded,
                            "retired":last.queue.retired,"catch_ups":last.queue.catch_ups,
                            "presented":last.queue.presented,"arrival_timing":s.cadence.report(),
                            "commits":last.queue.commits,"quantiles_ms":s.quantiles(),
                            "correlated_commits":last.queue.correlated_commits,
                            "first_correlated_commits":last.queue.first_correlated_commits});
                        if let Some(info) = v
                            .control
                            .video_control_stats(video.generation)
                            .and_then(super::diagnostics::recovery_info)
                        {
                            sample["video"]["mediaRecovery"] = info;
                        }
                    }
                    if let Some(e) = s.failed {
                        sample["failure"] = json!(e);
                    }
                }
                if let Some(dst) = &mut self.samples
                    && dst.push(&sample).is_err()
                {
                    // A truncated file must never appear as a complete run.
                    self.samples = None;
                }
            }
        }
        if done {
            let physical = (app.content(ctx) * ctx.pixels_per_point()).round();
            let result = json!({"ui_capture":self.captured,"elapsed_ms":elapsed.as_millis(),
                "content_px":[physical.x as u32,physical.y as u32],"ppp":ctx.pixels_per_point(),
                "chrome": self.chrome.as_ref().map(chrome::Chrome::report),
                "connected_ms":self.connected.map(|t|t.as_millis()),"first_ready_ms":self.first.map(|t|t.as_millis()),
                "first_route":self.first_route,"ended":app.viewer.is_none(),"retries":app.failures,
                "approval_label":self.approval_label,
                "display_answers":self.answered, "endings": self.endings});
            if let Some(stream) = self.samples.take() {
                let _ = stream.finish(&self.root, result);
            }
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        ctx.request_repaint_after(if self.first.is_none() {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(500)
        });
    }
}
