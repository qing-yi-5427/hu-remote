mod sampling;
use crate::native_audio::WindowsAudio;
use ard_core::{
    SessionControl, VideoOptions,
    hp_control::DisplayRequest,
    hp_media::{MediaEvent, MediaStats},
};
use eframe::egui;
use macdesk_studio::{
    native_video::VideoSurface,
    playback::{Notice, Playback, Presented, Standby, VideoInput},
};
pub(super) use sampling::Snapshot;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Status {
    pub last: Option<Presented>,
    visible: Option<u64>,
    pub cursor_hidden: bool,
    pub network: Option<Box<MediaStats>>,
    pub failed: Option<&'static str>,
    pub waiting_for: Option<&'static str>,
    times: VecDeque<Instant>,
    sampling: sampling::Sampling,
    #[cfg(feature = "qa")]
    pub(super) cadence: super::qa::cadence::Captures,
}

impl Status {
    /// Timing samples outlive their composition target. Only the actual
    /// root reported by the decoder thread may enable local interaction.
    pub fn has_frame(&self) -> bool {
        self.last
            .is_some_and(|p| self.visible == Some(p.stream.generation))
    }

    fn surface(&mut self, visible: Option<u64>) {
        self.visible = visible;
        if self.has_frame() {
            self.waiting_for = None;
        } else {
            self.cursor_hidden = false;
        }
    }

    fn failure(&mut self, generation: u64, detail: &'static str, retaining_picture: bool) {
        self.cursor_hidden = false;
        self.failed = Some(detail);
        // A failed replacement can leave an older acknowledged root
        // visible. Queue pressure can also preserve the current one.
        if !retaining_picture && (self.visible == Some(generation) || !self.has_frame()) {
            self.last = None;
            self.visible = None;
        }
    }

    #[cfg(feature = "qa")]
    pub fn quantiles(&self) -> Option<[f64; 3]> {
        sampling::quantiles(self.times.iter().copied())
    }

    fn report(&mut self, stats: Box<MediaStats>, at: Instant) {
        let frame = self.last.map(|p| (p.stream.generation, p.queue, p.backlog));
        self.sampling.record(at, &stats, frame);
        self.network = Some(stats);
    }
}

pub struct Output {
    pub surface: VideoSurface,
    pub wide: bool,
    pub request: DisplayRequest,
}

pub struct Pending {
    input: Standby,
    audio: Arc<WindowsAudio>,
    status: Arc<Mutex<Status>>,
}

pub struct Player {
    pub playback: Playback,
    pub audio: Arc<WindowsAudio>,
    pub status: Arc<Mutex<Status>>,
}

/// One DirectComposition target is allowed above the content of a window.
/// Retain ownership through the worker's last Commit and the driver cleanup.
/// Reconnect polls this handle without blocking message dispatch.
pub(crate) struct Retiring {
    worker: std::thread::JoinHandle<()>,
    since: Instant,
    audio_closed: bool,
}

impl Retiring {
    fn new(worker: std::thread::JoinHandle<()>, audio: &WindowsAudio) -> Self {
        // Delivery may still hold another Arc. Stop WASAPI now so that an old
        // session cannot resume audio or keep its device on the next login.
        use crate::native_audio::AudioError;
        audio.shutdown();
        let audio_closed = !matches!(
            audio.stats().last_error,
            Some(AudioError::ShutdownTimeout | AudioError::WorkerPanicked)
        );
        Self {
            audio_closed,
            worker,
            since: Instant::now(),
        }
    }

    pub fn done(&self) -> bool {
        self.worker.is_finished()
    }

    pub fn expired(&self) -> bool {
        self.since.elapsed() >= Duration::from_secs(2)
    }

    pub fn finish(self) -> bool {
        while !self.done() && !self.expired() {
            std::thread::park_timeout(Duration::from_millis(2));
        }
        self.done() && self.worker.join().is_ok() && self.audio_closed
    }
}

impl Player {
    pub fn retire(self) -> Retiring {
        Retiring::new(self.playback.retire(), &self.audio)
    }
}

impl Pending {
    pub fn retire(self) -> Retiring {
        Retiring::new(self.input.retire(), &self.audio)
    }

    pub(super) fn prepare(
        plan: super::codec::Plan,
        read_only: bool,
        local_cursor: bool,
        muted: bool,
        volume: f32,
        graphics: Output,
    ) -> Result<(Self, VideoOptions), String> {
        let input = VideoInput::default();
        let status: Arc<Mutex<Status>> = Arc::default();
        let audio = Arc::new(WindowsAudio::new(muted, volume).map_err(|e| e.to_string())?);
        let output = audio.clone();
        let events = status.clone();
        let delivery = input.delivery(Arc::new(move |event| match event {
            MediaEvent::Audio(frame) => {
                output.submit(frame);
            }
            MediaEvent::Stats(stats) => events.lock().unwrap().report(stats, Instant::now()),
            _ => (),
        }));
        let mut video = VideoOptions::new(plan.codec, delivery);
        video.control_timing = audio.control_timing();
        video.auto_hevc_fallback = plan.auto_fallback;
        video.local_cursor = local_cursor && !read_only;
        let input = input
            .prepare(
                graphics.surface,
                graphics.wide,
                plan.nvdec,
                Some((&mut video, graphics.request)),
            )
            .map_err(|e| e.to_string())?;
        Ok((
            Self {
                input,
                audio,
                status,
            },
            video,
        ))
    }

    pub fn start(self, ctx: &egui::Context, control: SessionControl) -> Result<Player, String> {
        let ctx = ctx.clone();
        let events = self.status.clone();
        let output = self.audio.clone();
        let session = control.clone();
        let observer = Arc::new(move |event| {
            let mut state = events.lock().unwrap();
            match event {
                Notice::Surface(visible) => state.surface(visible),
                Notice::CursorHidden(hidden) => state.cursor_hidden = hidden,
                Notice::Waiting(reason) => state.waiting_for = Some(reason),
                Notice::Presented(shown) => {
                    state.waiting_for = None;
                    let fresh = state
                        .last
                        .is_none_or(|last| last.stream.generation != shown.stream.generation);
                    let generation = shown.stream.generation;
                    output.shown(
                        generation,
                        shown.stamp,
                        shown.shown_at,
                        fresh && session.had_audio_before_reveal(generation),
                    );
                    if fresh {
                        state.cursor_hidden = false;
                        state.times.clear();
                    }
                    #[cfg(feature = "qa")]
                    {
                        if fresh {
                            state.cadence.reset();
                        }
                        state.cadence.record(shown.first_at, shown.shown_at);
                    }
                    while state.times.len() >= 4096
                        || state.times.front().is_some_and(|&t| {
                            shown.shown_at.saturating_duration_since(t) > Duration::from_secs(10)
                        })
                    {
                        state.times.pop_front();
                    }
                    state.times.push_back(shown.shown_at);
                    state.last = Some(shown);
                    state.failed = None;
                    if !fresh {
                        return;
                    }
                }
                Notice::Failed {
                    generation,
                    detail,
                    retaining_picture,
                } => {
                    // Only a predefined &'static str. Failures may close the
                    // stream before the next one-second sample is taken.
                    #[cfg(feature = "qa")]
                    eprintln!("HU:VIDEO_FAILURE:{detail}");
                    if !retaining_picture {
                        output.reset();
                    }
                    state.failure(generation, detail, retaining_picture);
                }
            }
            drop(state);
            // The D3D chain presents independently. Wake egui only for
            // transitions, never once per decoded stripe or packet.
            ctx.request_repaint();
        });
        let playback = self.input.start(control, observer).map_err(|e| {
            self.audio.shutdown();
            e.to_string()
        })?;
        Ok(Player {
            playback,
            audio: self.audio,
            status: self.status,
        })
    }
}

use macdesk_studio::native_video::Position;

fn pixels(rect: egui::Rect, scale: f32) -> Option<[i32; 4]> {
    if !rect.is_finite() || !rect.is_positive() {
        return None;
    }
    let [l, t, r, b] =
        [rect.left(), rect.top(), rect.right(), rect.bottom()].map(|n| (n * scale).round() as i32);
    (r > l && b > t && (r - l) <= 32768 && (b - t) <= 32768).then_some([l, t, r - l, b - t])
}

pub fn position(screen: &crate::input::Screen, scale: f32) -> Option<Position> {
    Some(Position {
        image: pixels(screen.image, scale)?,
        clip: pixels(screen.clip, scale)?,
        exclusions: Vec::new(),
        rounded_menu: None,
    })
}

/// DirectComposition draws above the OpenGL surface. Exclude the exact popup
/// areas on the same frame, including tooltips and the native text dialog.
pub fn composite(
    ctx: &egui::Context,
    player: &Player,
    mut view: Option<Position>,
    extra: &[egui::Rect],
) {
    if ctx.input(|i| i.viewport().minimized == Some(true)) {
        player.playback.position(None);
        return;
    }
    if let Some(pos) = &mut view {
        let scale = ctx.pixels_per_point();
        let mut regions = ctx.memory(|m| {
            m.areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|id| {
                    matches!(
                        id.order,
                        egui::Order::Foreground | egui::Order::Middle | egui::Order::Tooltip
                    )
                })
                .filter_map(|id| m.area_rect(id.id))
                .collect::<Vec<_>>()
        });
        regions.extend_from_slice(extra);
        let mut list = regions
            .into_iter()
            .filter_map(|r| pixels(r.expand(1.), scale))
            .collect::<Vec<_>>();
        list.sort_unstable();
        list.dedup();
        if list.len() > 8 {
            view = None;
        } else {
            pos.exclusions = list;
        }
    }
    player.playback.position(view);
}

#[test]
fn hidden_surfaces_disallow_input_until_an_acknowledged_picture_is_visible() {
    let now = Instant::now();
    let capture = |generation| Presented {
        stream: ard_core::hp_control::StreamConfig {
            generation,
            ..Default::default()
        }
        .into(),
        backend: "fixture",
        source: 1,
        first_at: now,
        stamp: ard_core::hp_media::MediaStamp::arrival(now),
        shown_at: now,
        queue: Default::default(),
        waiting: 0,
        backlog: 0,
        queue_ms: 0,
    };
    let mut state = Status::default();
    state.surface(Some(1));
    assert!(!state.has_frame());
    state.last = Some(capture(1));
    state.times.push_back(now);
    assert!(state.has_frame());
    state.cursor_hidden = true;
    state.waiting_for = Some("window");
    state.surface(None);
    assert!(!state.has_frame() && !state.cursor_hidden);
    assert_eq!(state.waiting_for, Some("window"));
    state.surface(Some(1));
    assert!(state.has_frame() && state.waiting_for.is_none());
    assert_eq!(state.times.len(), 1);
    state.surface(None);
    assert!(!state.has_frame());
    state.surface(Some(2));
    assert!(!state.has_frame());
    state.last = Some(capture(2));
    state.failure(2, "input queue", true);
    assert!(state.has_frame());
    state.failure(3, "replacement", false);
    assert!(state.has_frame());
    state.failure(2, "decoder", false);
    assert!(!state.has_frame());
    state.surface(None);
    assert!(!state.has_frame());
}
