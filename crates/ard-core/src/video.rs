//! High-performance ARD session boundary. TCP and the decoded surface are
//! different clocks. The renderer must obtain a permit for its generation,
//! then acknowledge a visible frame before virtual input is allowed.
pub(crate) mod driver;
mod recovery;
use crate::{
    Error, Event, SessionControl, StudioEvent,
    hp_control::{
        AvcLayout, ControlStats, DisplayRequest, Failure, GateAction, StreamConfig, VideoCodec,
        VirtualGate,
    },
    hp_cursor::Capture,
    hp_media::{AnswerPending, FeedbackGate, MediaEvent},
    protocol::Input,
    session::{AccessFlag, Shared},
};
pub use recovery::{STABLE_PLAYBACK, VideoRecovery};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

pub type MediaDelivery = Arc<dyn Fn(MediaEvent) + Send + Sync>;

/// Terminal HP decision. Set before the failed-state event and preserved
/// through socket teardown. This is diagnostic history, never a permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoOutcome {
    /// The additional Message 1 grace interval elapsed on a provisioning
    /// virtual screen. A caller may retry this startup once, with the same HP options.
    StartupTimeout,
    /// The server granted a dedicated login and did not start HP negotiation.
    /// The existing encrypted session can continue on the ordinary framebuffer.
    Standard,
    /// No standard framebuffer has been selected.
    Failed(Failure),
}

#[derive(Clone)]
pub struct VideoOptions {
    pub codec: VideoCodec,
    pub local_cursor: bool,
    pub deliver: MediaDelivery,
    /// Decoder layout for the first offer. The backing resolution is unchanged.
    pub avc_layout: AvcLayout,
    /// Only an automatically selected HEVC codec can change to another
    /// codec or standard RFB. Explicit HEVC never permits either change.
    pub auto_hevc_fallback: bool,
    /// Allow a granted virtual login to continue without high-performance
    /// media. Independent of codec negotiation within a high-performance stream.
    pub allow_standard_fallback: bool,
    pub allow_stripe_fallback: bool,
    /// Optional read-only timing diagnostics for this connection's handshake.
    #[cfg(windows)]
    pub control_timing: Option<crate::hp_media::ControlTiming>,
    readiness: Option<Arc<Mutex<std::sync::mpsc::Receiver<()>>>>,
}

impl VideoOptions {
    pub fn new(codec: VideoCodec, deliver: MediaDelivery) -> Self {
        Self {
            codec,
            local_cursor: true,
            deliver,
            avc_layout: if cfg!(target_os = "android") {
                AvcLayout::Single
            } else {
                AvcLayout::BySize
            },
            auto_hevc_fallback: false,
            allow_standard_fallback: true,
            allow_stripe_fallback: true,
            #[cfg(windows)]
            control_timing: None,
            readiness: None,
        }
    }

    /// Let the platform initialize its decoder in parallel with dial and
    /// authentication. Completing or dropping the sender releases the initial
    /// media offer. No session state or secret is sent through this channel.
    pub fn prepare_decoder(&mut self) -> std::sync::mpsc::SyncSender<()> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.readiness = Some(Arc::new(Mutex::new(rx)));
        tx
    }

    fn wait_for_decoder(&self) {
        // The writer has already finished authentication. Do not wait under
        // an I/O or route lock, and never extend the session's deadlines.
        if let Some(rx) = &self.readiness {
            let _ = rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_millis(350));
        }
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    pub generation: AtomicU64,
    pub pictures: AtomicU64,
    pub packets: [AtomicU64; 2],
    pub commits: AtomicU64,
    pub decoder: AtomicU64,
    pub buffered: AtomicU64,
    pub backlog: AtomicU64,
    pub stalled: AtomicBool,
    pub unsupported: AtomicBool,
    pub closed: AtomicBool,
    pub audible: AtomicBool,
    early_audio: AtomicU64,
}

impl Progress {
    pub fn callback(self: &Arc<Self>, sink: MediaDelivery) -> MediaDelivery {
        let counters = self.clone();
        Arc::new(move |event| {
            let active = counters.generation.load(Ordering::Acquire);
            match &event {
                MediaEvent::Video(p) if p.generation == active => {
                    counters.pictures.fetch_add(1, Ordering::Relaxed);
                }
                MediaEvent::Audio(a) if a.generation == active => {
                    if !counters.audible.load(Ordering::Acquire) {
                        // Only the generation number survives the gate.
                        counters.early_audio.store(active, Ordering::Release);
                        return;
                    }
                }
                MediaEvent::Stalled { generation, .. } if *generation == active => {
                    counters.stalled.store(true, Ordering::Release)
                }
                MediaEvent::UnsupportedVideo { generation, .. } if *generation == active => {
                    counters.unsupported.store(true, Ordering::Release)
                }
                MediaEvent::TransportError(_) => counters.closed.store(true, Ordering::Release),
                MediaEvent::Stats(report) if report.generation == active => {
                    for (dest, value) in counters.packets.iter().zip(report.packets) {
                        dest.store(value, Ordering::Release);
                    }
                }
                _ => return,
            }
            sink(event);
        })
    }
}

struct Ownership {
    gate: VirtualGate,
    outcome: Option<VideoOutcome>,
    // The reader can revoke a display before the writer processes Hold.
    // Keep the outstanding offer and its display authority under one lock.
    offered: Option<u64>,
    active: Option<StreamConfig>,
    control_stats: ControlStats,
    first_presented: Option<Instant>,
    acknowledged: u64,
    capture: Capture,
    held: bool,
    permitted: bool,
}

impl Ownership {
    fn acknowledge(&mut self, generation: u64) -> Option<(u16, u16)> {
        let stream = self
            .active
            .as_ref()
            .filter(|s| self.permitted && s.generation == generation)?;
        self.gate.presented();
        if !self.gate.allow_exchange() {
            return None;
        }
        let size = self.gate.picture_size()?;
        self.held = false;
        self.first_presented.get_or_insert_with(Instant::now);
        self.acknowledged = generation;
        self.capture = Capture::from(stream);
        Some(size)
    }
}

pub(crate) struct Route {
    pub options: Option<VideoOptions>,
    pub request: Option<DisplayRequest>,
    /// Without an ARD command 2 grant, the HP request must be sent in
    /// the tunnel and the first offer must await encrypted DisplayInfo2.
    pub media_only: bool,
    pub started: Instant,
    pub progress: Arc<Progress>,
    feedback: FeedbackGate,
    pub quiet: AtomicBool,
    pub fallback: AtomicBool,
    inner: Mutex<Ownership>,
    pending_cursor: Mutex<Option<Event>>,
    exchange: AccessFlag,
    pub(crate) uninterrupted: AccessFlag,
    input: AtomicBool,
    pixels: AtomicBool,
}

pub(crate) enum Signal {
    Negotiation {
        message1: bool,
        bytes: Vec<u8>,
        pending: Option<AnswerPending>,
        #[cfg(feature = "feedback-clock")]
        read: i64,
    },
    Gate(GateAction),
    Presented(u64),
    Resize(DisplayRequest),
    Visible(bool),
    LocalCursor(bool),
    NeedKey(u64),
    VideoFault(u64, Failure),
    Tick,
}

impl Route {
    pub fn new(
        granted: bool,
        options: Option<VideoOptions>,
        request: Option<DisplayRequest>,
    ) -> Result<Self, Error> {
        let gate = VirtualGate::new(true, granted, options.is_some(), request)?;
        Ok(Self {
            media_only: !granted && options.is_some(),
            options,
            request,
            started: Instant::now(),
            progress: Arc::default(),
            feedback: FeedbackGate::default(),
            quiet: AtomicBool::new(false),
            fallback: AtomicBool::new(false),
            pending_cursor: Mutex::new(None),
            inner: Mutex::new(Ownership {
                gate,
                outcome: None,
                offered: None,
                active: None,
                control_stats: ControlStats::default(),
                first_presented: None,
                acknowledged: 0,
                capture: Capture::default(),
                held: false,
                permitted: false,
            }),
            exchange: AccessFlag::new(false),
            uninterrupted: AccessFlag::default(),
            input: AtomicBool::new(false),
            pixels: AtomicBool::new(false),
        })
    }

    pub fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
    pub fn hp(&self) -> bool {
        self.options.is_some() && !self.fallback.load(Ordering::Acquire)
    }
    pub fn needs_observe(&self) -> bool {
        self.inner.lock().unwrap().gate.needs_observe()
    }
    pub fn exchange(&self) -> bool {
        self.exchange.get()
    }
    pub(crate) fn exchange_revision(&self) -> u64 {
        self.exchange.revision()
    }
    pub fn input(&self) -> bool {
        self.input.load(Ordering::Acquire)
    }
    /// A retained picture may still accept normal controls during recovery.
    /// A fresh confirmation requires the user to see its exact target.
    pub(crate) fn confirmed_input(&self, generation: u64) -> bool {
        if !self.input() {
            return false;
        }
        if !self.hp() {
            return generation == 0;
        }
        let state = self.inner.lock().unwrap();
        state.first_presented.is_some()
            && state.permitted
            && self.uninterrupted.get()
            && !state.held
            && state.outcome.is_none()
            && state.acknowledged == generation
            && state.active.is_some_and(|s| s.generation == generation)
    }
    pub fn pixels(&self) -> bool {
        self.pixels.load(Ordering::Acquire)
    }
    pub fn may_keep_awake(&self) -> bool {
        self.inner.lock().unwrap().gate.may_keep_awake()
    }
    pub fn can_wait(&self) -> bool {
        self.inner.lock().unwrap().gate.can_wait_for_virtual()
    }
    pub fn geometry_pending(&self) -> bool {
        self.inner.lock().unwrap().gate.geometry_awaiting_picture()
    }
    pub(crate) fn reported_virtual(&self) -> Option<bool> {
        self.inner.lock().unwrap().gate.reported_virtual()
    }
    // Serialize the first visible-frame handoff with the reader. A delayed
    // flush must not replace a newer shape. Never call send_event with the
    // ownership lock held: closing the receiver may stop the session.
    pub(crate) fn cursor_event(&self, shared: &Shared, event: Option<Event>) {
        let mut pending = self.pending_cursor.lock().unwrap();
        if self.media_only && self.reported_virtual() != Some(true) {
            *pending = None;
            return;
        }
        if event.is_some() {
            *pending = event;
        }
        if self.exchange()
            && let Some(event) = pending.take()
        {
            shared.send_event(event);
        }
    }

    fn cursor_capture(&self) -> Capture {
        self.inner.lock().unwrap().capture
    }
    pub fn active(&self) -> Option<StreamConfig> {
        self.inner.lock().unwrap().active
    }
    /// A broken prediction chain can never resume. Drop admission for that
    /// decoder, but keep the last acknowledged surface until its replacement.
    /// A virtual-display hold is different: the same stream can be revealed
    /// when the missing display metadata arrives.
    pub(crate) fn retire_picture(&self) {
        let mut state = self.inner.lock().unwrap();
        state.active = None;
        state.permitted = false;
        self.progress.generation.store(0, Ordering::Release);
    }

    fn video_frozen(&self, generation: u64) -> bool {
        let state = self.inner.lock().unwrap();
        state.first_presented.is_some()
            && state.acknowledged == generation
            && !state.held
            && state.outcome.is_none()
            && state.gate.allow_exchange()
            && state.active.is_none_or(|s| s.generation != generation)
    }

    pub fn rfb_presented(&self) {
        self.inner.lock().unwrap().gate.rfb_presented();
    }
    fn sync(&self, state: &Ownership) {
        let valid = !state.held;
        self.pixels.store(
            valid
                && state.gate.allow_rfb_pixels()
                && (!self.hp() || state.first_presented.is_none()),
            Ordering::Release,
        );
        self.exchange.set(valid && state.gate.allow_exchange());
        self.input
            .store(valid && state.gate.allow_input(), Ordering::Release);
        self.progress.audible.store(
            valid && state.first_presented.is_some() && state.gate.allow_exchange(),
            Ordering::Release,
        );
    }

    pub fn encrypted(&self) {
        let mut state = self.inner.lock().unwrap();
        state.gate.encrypted();
        self.sync(&state);
    }

    pub fn close(&self) {
        let mut state = self.inner.lock().unwrap();
        state.gate.close();
        state.offered = None;
        state.active = None;
        state.permitted = false;
        state.capture = Capture::default();
        self.progress.generation.store(0, Ordering::Release);
        self.sync(&state);
    }

    /// Called by the reader after the complete rectangle, before queueing it.
    /// An offer alone, 1110 greeting or 1010 port update must not defer ACKs.
    pub(crate) fn negotiation(&self, message1: bool, bytes: Vec<u8>) -> Signal {
        #[cfg(feature = "feedback-clock")]
        let read = crate::hp_media::feedback_clock::ticks();
        let pending = (!message1 && crate::hp_control::parse_stream_ports(&bytes).is_none())
            .then(|| self.feedback.answer());
        Signal::Negotiation {
            message1,
            bytes,
            pending,
            #[cfg(feature = "feedback-clock")]
            read,
        }
    }

    pub(crate) fn offered(&self, generation: u64) {
        let mut state = self.inner.lock().unwrap();
        state.offered =
            (state.outcome.is_none() && state.gate.accepts_offer()).then_some(generation);
    }

    fn abandoned(&self, generation: u64) {
        let mut state = self.inner.lock().unwrap();
        if state.offered == Some(generation) {
            state.offered = None;
        }
    }

    pub(crate) fn activated(&self, stream: StreamConfig, stats: ControlStats) -> bool {
        let mut state = self.inner.lock().unwrap();
        if state.offered != Some(stream.generation)
            || state.outcome.is_some()
            || !state.gate.accepts_offer()
        {
            return false;
        }
        state.offered = None;
        state.gate.activated(stream.answer.video);
        state.active = Some(stream);
        state.control_stats = stats;
        state.permitted = false;
        self.progress
            .generation
            .store(stream.generation, Ordering::Release);
        self.sync(&state);
        true
    }

    fn hold(&self, state: &mut Ownership) {
        state.held = true;
        state.permitted = false;
        // A matching delayed first report can reveal the same decoder.
        // An explicit loss of authority can never revive it or its successor.
        if !state.gate.accepts_offer() {
            state.offered = None;
            state.active = None;
            self.progress.generation.store(0, Ordering::Release);
        }
    }

    pub fn sleep(&self, asleep: bool) {
        #[cfg(feature = "qa")]
        if std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some() {
            eprintln!("HU:ROUTE:{} sleep={asleep}", self.now());
        }
        let mut state = self.inner.lock().unwrap();
        if asleep {
            state.gate.sleep(self.now());
        } else {
            state.gate.wake();
        }
    }
    pub fn tick(&self) -> GateAction {
        let mut state = self.inner.lock().unwrap();
        let action = state.gate.tick(self.now());
        if matches!(action, GateAction::Reject | GateAction::RemoteEnded) {
            self.hold(&mut state);
        }
        self.sync(&state);
        action
    }

    pub fn display_info(&self, info: &crate::display::DisplayInfo, rect: (u16, u16)) -> GateAction {
        let mut state = self.inner.lock().unwrap();
        let action = state.gate.display_info(
            info.version,
            info.flags,
            info.width,
            info.height,
            rect.0,
            rect.1,
            self.now(),
        );
        match action {
            GateAction::Hold | GateAction::Reject => self.hold(&mut state),
            GateAction::Reveal => state.permitted = true,
            _ => (),
        }
        self.sync(&state);
        action
    }
    pub fn begin_resize(&self, request: DisplayRequest, buttons: bool) -> Result<bool, Error> {
        let mut state = self.inner.lock().unwrap();
        if state.gate.requested() == Some(request) {
            return Ok(false);
        }
        let accepted = state.gate.begin_resize(request, buttons)?;
        self.sync(&state);
        Ok(accepted)
    }
    pub fn resize_done(&self, shown: bool) {
        let mut state = self.inner.lock().unwrap();
        state.gate.resize_done(shown);
        self.sync(&state);
    }
    pub fn finish_hp(&self, reason: Failure, grace: bool) -> VideoOutcome {
        let mut state = self.inner.lock().unwrap();
        if let Some(outcome) = state.outcome {
            return outcome;
        }
        // Keep the decision and the ownership transition under the same lock
        // as display reports. No stale timeout can expose a later picture.
        let initial = reason == Failure::NoMessage1
            && self.hp()
            && state.active.is_none()
            && !state.held
            && state.acknowledged == 0;
        let fallback_allowed = self.options.as_ref().is_some_and(|opts| {
            opts.allow_standard_fallback
                && (opts.codec != VideoCodec::Hevc || opts.auto_hevc_fallback)
        });
        let outcome = if initial && grace && state.gate.can_wait_for_virtual() {
            VideoOutcome::StartupTimeout
        } else if initial
            && fallback_allowed
            && state.gate.can_fallback_to_standard()
            && state.gate.allow_rfb_pixels()
        {
            state.capture = Capture::default();
            self.fallback.store(true, Ordering::Release);
            self.quiet.store(false, Ordering::Release);
            VideoOutcome::Standard
        } else {
            VideoOutcome::Failed(reason)
        };
        if outcome != VideoOutcome::Standard {
            // Stop admitting input or a late decoded picture before posting
            // the failure event, even if the UI takes time to drain its queue.
            state.held = true;
            state.permitted = false;
            state.active = None;
        }
        self.progress.generation.store(0, Ordering::Release);
        self.sync(&state);
        state.offered = None;
        state.outcome = Some(outcome);
        outcome
    }
}

impl Shared {
    pub(crate) fn signal(&self, signal: Signal) -> Result<(), Error> {
        if self.advanced.route.is_none() {
            return Err(Error::Input("此会话未请求虚拟屏。"));
        }
        self.queue(Input::Video(signal))
    }
}

impl SessionControl {
    pub fn display_size(&self) -> (u16, u16) {
        self.shared.dimensions()
    }

    /// Final high-performance decision, including a controlled switch to RFB.
    /// This remains available after the terminal event has been drained.
    pub fn video_outcome(&self) -> Option<VideoOutcome> {
        self.shared
            .advanced
            .route
            .as_ref()?
            .inner
            .lock()
            .unwrap()
            .outcome
    }

    /// Only the server's login grant counts here. Presenting an HP virtual
    /// screen can never authorize an ordinary RFB retry on a console login.
    pub fn virtual_login_granted(&self) -> bool {
        self.shared
            .advanced
            .route
            .as_ref()
            .is_some_and(|route| route.inner.lock().unwrap().gate.virtual_login_granted())
    }

    /// Whether the session received a virtual login or actually presented
    /// its confirmed virtual display. Historical evidence for recovery and
    /// remote shutdown only, never proof of a standard virtual login.
    pub fn had_virtual_display(&self) -> bool {
        self.shared
            .advanced
            .route
            .as_ref()
            .is_some_and(|route| route.inner.lock().unwrap().gate.confirmed_virtual())
    }

    pub fn can_keep_awake(&self) -> bool {
        self.shared
            .advanced
            .route
            .as_ref()
            .is_some_and(|route| route.may_keep_awake())
    }

    pub fn video_config(&self) -> Option<StreamConfig> {
        self.shared.advanced.route.as_ref().and_then(Route::active)
    }

    /// Cumulative decisions at activation. Never label a retained image with
    /// the pending replacement's diagnostics or use these as an input grant.
    pub fn video_control_stats(&self, generation: u64) -> Option<ControlStats> {
        let route = self.shared.advanced.route.as_ref()?;
        let state = route.inner.lock().unwrap();
        (state.active?.generation == generation).then_some(state.control_stats)
    }

    /// True only for the last acknowledged surface during recovery or
    /// replacement. It may stay visible, but must never take another frame.
    /// Recheck on every hold: losing display authority also revokes the still.
    pub fn video_frozen(&self, generation: u64) -> bool {
        self.shared
            .advanced
            .route
            .as_ref()
            .is_some_and(|route| route.video_frozen(generation))
    }

    /// Cursor policy of the visible picture, including during a handoff.
    /// The default value applies before HP presentation and after fallback.
    pub fn cursor_capture(&self) -> Capture {
        self.shared
            .advanced
            .route
            .as_ref()
            .map(Route::cursor_capture)
            .unwrap_or_default()
    }

    pub fn before_present(&self, generation: u64) -> bool {
        let Some(route) = &self.shared.advanced.route else {
            return false;
        };
        let mut state = route.inner.lock().unwrap();
        let Some(config) = state.active.filter(|c| c.generation == generation) else {
            return false;
        };
        if state.permitted {
            return true;
        }
        let action = state.gate.before_reveal(config.answer.video, route.now());
        if action == GateAction::Reveal {
            state.permitted = true;
            return true;
        }
        if action == GateAction::Hold {
            route.hold(&mut state);
        }
        route.sync(&state);
        drop(state);
        if action != GateAction::None {
            let _ = self.shared.signal(Signal::Gate(action));
        }
        false
    }

    /// Revoke confirmations when the producer loses compressed input and
    /// when the GPU owner retires the last in-flight presentation. Ordinary
    /// control and file transfer grants stay independent.
    pub fn video_interrupted(&self, generation: u64) {
        if let Some(route) = &self.shared.advanced.route {
            let state = route.inner.lock().unwrap();
            if state.active.is_some_and(|s| s.generation == generation) {
                route.uninterrupted.set(false);
            }
        }
    }

    /// Call only after the target surface accepted the prepared picture.
    pub fn presented(&self, generation: u64) -> bool {
        let Some(route) = &self.shared.advanced.route else {
            return false;
        };
        let mut state = route.inner.lock().unwrap();
        if !state.permitted || !state.active.is_some_and(|c| c.generation == generation) {
            return false;
        }
        route.progress.commits.fetch_add(1, Ordering::Relaxed);
        route.uninterrupted.set(true);
        if state.first_presented.is_some() && state.acknowledged == generation && !state.held {
            return true;
        }
        let Some((w, h)) = state.acknowledge(generation) else {
            return false;
        };
        drop(state);
        self.shared.accept_video_size(w, h);
        let state = route.inner.lock().unwrap();
        if !state.permitted || !state.active.is_some_and(|c| c.generation == generation) {
            return false;
        }
        route.sync(&state);
        drop(state);
        route.cursor_event(&self.shared, None);
        self.shared.signal(Signal::Presented(generation)).is_ok()
    }

    /// Hint for output preparation after a successful presentation. Never
    /// grants access to media received before the display was authorized.
    pub fn had_audio_before_reveal(&self, generation: u64) -> bool {
        self.shared.advanced.route.as_ref().is_some_and(|route| {
            let p = &route.progress;
            generation != 0
                && p.generation.load(Ordering::Acquire) == generation
                && p.audible.load(Ordering::Acquire)
                && p.early_audio.load(Ordering::Acquire) == generation
        })
    }

    pub fn video_visible(&self, visible: bool) -> Result<(), Error> {
        self.shared.signal(Signal::Visible(visible))
    }
    pub fn request_intra(&self) -> Result<(), Error> {
        if let Some(stream) = self.video_config() {
            self.shared.signal(Signal::NeedKey(stream.generation))?;
        }
        Ok(())
    }
    pub fn set_local_cursor(&self, enabled: bool) -> Result<(), Error> {
        self.shared.signal(Signal::LocalCursor(enabled))
    }
    pub fn decoder_failed(&self, generation: u64) -> Result<(), Error> {
        self.shared
            .signal(Signal::VideoFault(generation, Failure::Decoder))
    }

    /// A bounded input queue overflowed after the decoder proved it could
    /// present this generation. Restart the prediction chain without treating
    /// a burst of input as evidence that the codec is unsupported.
    pub fn video_queue_overflow(&self, generation: u64) -> Result<(), Error> {
        self.shared
            .signal(Signal::VideoFault(generation, Failure::GpuPressure))
    }
    pub fn media_backlog(&self, generation: u64, pictures: usize, packets: usize) {
        if let Some(route) = &self.shared.advanced.route
            && route.progress.generation.load(Ordering::Acquire) == generation
        {
            route
                .progress
                .buffered
                .store(pictures as u64, Ordering::Release);
            route
                .progress
                .backlog
                .store(packets as u64, Ordering::Release);
        }
    }
    pub fn decoded(&self, generation: u64) {
        if let Some(route) = &self.shared.advanced.route
            && route.progress.generation.load(Ordering::Acquire) == generation
        {
            route.progress.decoder.fetch_add(1, Ordering::Relaxed);
        }
    }
    /// On a confirmed HP route, the writer's latest request (even in flight).
    /// Queue admission is not an acknowledgement. A rejected or unchanged
    /// first resize can restore the previous request when Resizing(false)
    /// arrives. Never infer input or presentation permission from this value.
    pub fn hp_requested_display(&self) -> Option<DisplayRequest> {
        let route = self.shared.advanced.route.as_ref()?;
        let state = route.inner.lock().unwrap();
        if !route.hp() || !state.gate.allow_exchange() {
            return None;
        }
        state.gate.requested()
    }

    pub fn resize_virtual(&self, width: u32, height: u32, scale: u8) -> Result<(), Error> {
        self.resize_display(DisplayRequest::new(width, height, scale))
    }

    /// Enqueue the mode without discarding the caller's DPI comparison hints.
    pub fn resize_display(&self, request: DisplayRequest) -> Result<(), Error> {
        request.mode()?;
        self.shared.signal(Signal::Resize(request))
    }
}

pub(crate) fn publish_video(shared: &Shared, stream: StreamConfig) {
    shared.send_event(Event::Studio(StudioEvent::Video(stream)));
}

#[cfg(test)]
#[test]
fn cursor_changes_only_after_the_permitted_generation_is_visible() {
    let options = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
    let route = Route::new(true, Some(options), None).unwrap();
    route.encrypted();
    let mut stream = StreamConfig {
        generation: 1,
        capture_without_cursor: true,
        capture_on_virtual_display: true,
        ..StreamConfig::default()
    };
    stream.answer.video.width = 1280;
    stream.answer.video.height = 720;
    for generation in 1..=2 {
        stream.generation = generation;
        stream.capture_without_cursor = generation == 1;
        let old = route.cursor_capture();
        route.offered(stream.generation);
        assert!(route.activated(stream, Default::default()));
        assert_eq!(route.cursor_capture(), old);
        let mut state = route.inner.lock().unwrap();
        assert!(state.acknowledge(generation).is_none());
        assert_eq!(
            state.gate.before_reveal(stream.answer.video, 0),
            GateAction::Reveal
        );
        state.permitted = true;
        assert!(state.acknowledge(generation - 1).is_none());
        assert_eq!(state.capture, old);
        assert_eq!(state.acknowledge(generation), Some((1280, 720)));
        drop(state);
        assert_eq!(route.cursor_capture(), Capture::from(&stream));
    }
    route.close();
    assert_eq!(route.cursor_capture(), Capture::default());
}

#[cfg(test)]
mod fallback_tests {
    use super::*;
    use Failure::NoMessage1;
    use VideoCodec::{H264, Hevc};
    use VideoOutcome::{Failed, Standard, StartupTimeout};

    fn route(granted: bool, codec: VideoCodec, auto: bool) -> Route {
        let mut opts = VideoOptions::new(codec, Arc::new(|_| {}));
        opts.auto_hevc_fallback = auto;
        Route::new(granted, Some(opts), None).unwrap()
    }

    #[test]
    fn only_answer_candidates_defer_media_feedback() {
        let r = route(true, H264, false);
        let mut ports = vec![0; 22];
        ports[..4].copy_from_slice(&[0, 20, 0, 1]);
        for signal in [r.negotiation(true, vec![]), r.negotiation(false, ports)] {
            assert!(matches!(signal, Signal::Negotiation { pending: None, .. }));
        }
        // Even malformed answers need a decision on the writer thread.
        assert!(matches!(
            r.negotiation(false, vec![0, 0]),
            Signal::Negotiation {
                pending: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn only_a_non_strict_granted_ordinary_login_can_accept_standard_pixels() {
        for (codec, auto) in [(H264, false), (Hevc, false), (Hevc, true)] {
            for granted in [false, true] {
                for encrypted in [false, true] {
                    for grace in [false, true] {
                        let r = route(granted, codec, auto);
                        if encrypted {
                            r.encrypted();
                        }
                        let expected = if grace && encrypted {
                            StartupTimeout
                        } else if granted && encrypted && (codec != Hevc || auto) {
                            Standard
                        } else {
                            Failed(NoMessage1)
                        };
                        let outcome = r.finish_hp(NoMessage1, grace);
                        assert_eq!(
                            outcome, expected,
                            "{codec:?} {auto} {granted} {encrypted} {grace}"
                        );
                        assert_eq!(!r.hp() && r.pixels(), expected == Standard);
                        assert_eq!(r.exchange(), expected == Standard);
                        assert_eq!(r.input(), expected == Standard);
                        assert_eq!(
                            r.inner.lock().unwrap().gate.virtual_login_granted(),
                            granted
                        );
                        // A late failure or teardown cannot change history.
                        assert_eq!(r.finish_hp(Failure::BadAnswer, false), expected);
                        r.close();
                        assert_eq!(r.inner.lock().unwrap().outcome, Some(expected));
                        assert!(!r.pixels());
                    }
                }
            }
        }
    }

    #[test]
    fn high_performance_only_keeps_the_granted_standard_display_closed() {
        for codec in [H264, Hevc] {
            let mut opts = VideoOptions::new(codec, Arc::new(|_| {}));
            opts.auto_hevc_fallback = codec == Hevc;
            opts.allow_standard_fallback = false;
            let r = Route::new(true, Some(opts), None).unwrap();
            r.encrypted();
            assert_eq!(r.finish_hp(NoMessage1, false), Failed(NoMessage1));
            assert!(!r.pixels() && !r.input() && !r.exchange());
        }
    }

    #[test]
    fn message_grace_does_not_authorize_an_ungranted_console() {
        for granted in [false, true] {
            let r = route(granted, H264, false);
            r.encrypted();
            // The current report no longer describes a provisioning screen.
            r.inner
                .lock()
                .unwrap()
                .gate
                .display_info(5, 6, 1920, 1080, 0, 0, 1);
            assert!(!r.can_wait());
            let expected = if granted {
                Standard
            } else {
                Failed(NoMessage1)
            };
            assert_eq!(r.finish_hp(NoMessage1, true), expected);
            assert_eq!(r.pixels() && !r.hp(), granted);
        }
    }

    #[test]
    fn later_failures_and_closed_or_active_routes_never_enter_standard() {
        for reason in [
            Failure::NoPicture,
            Failure::BadMessage1,
            Failure::MediaClosed,
            Failure::Decoder,
        ] {
            let r = route(true, H264, false);
            r.encrypted();
            assert_eq!(r.finish_hp(reason, false), Failed(reason));
            assert!(r.hp());
        }
        let r = route(true, H264, false);
        r.encrypted();
        r.close();
        assert_eq!(r.finish_hp(NoMessage1, false), Failed(NoMessage1));
        let r = route(true, H264, false);
        r.encrypted();
        let mut stream = StreamConfig {
            generation: 1,
            ..StreamConfig::default()
        };
        stream.answer.video.width = 1280;
        stream.answer.video.height = 720;
        r.offered(stream.generation);
        assert!(r.activated(stream, Default::default()));
        assert_eq!(r.finish_hp(NoMessage1, true), Failed(NoMessage1));
        assert!(r.hp());
        assert!(r.active().is_none());
        r.offered(stream.generation);
        assert!(!r.activated(stream, Default::default()));
        assert!(r.active().is_none());
        assert!(!r.input() && !r.exchange());
    }
}
