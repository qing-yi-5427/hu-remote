//! High-performance ARD session boundary. TCP and the decoded surface are
//! different clocks. The renderer must obtain a permit for its generation,
//! then acknowledge a visible frame before virtual input is allowed.
pub(crate) mod driver;
use crate::{
    Error, Event, SessionControl, StudioEvent,
    hp_control::{DisplayRequest, GateAction, StreamConfig, VideoCodec, VirtualGate},
    hp_cursor::Capture,
    hp_media::MediaEvent,
    protocol::Input,
    session::Shared,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

pub type MediaDelivery = Arc<dyn Fn(MediaEvent) + Send + Sync>;

#[derive(Clone)]
pub struct VideoOptions {
    pub codec: VideoCodec,
    pub local_cursor: bool,
    pub deliver: MediaDelivery,
    /// Android decoders generally use a single surface, Windows may accept
    /// a four-stripe stream. This selects negotiation, not a resize.
    pub single_stream: bool,
    pub auto_hevc_fallback: bool,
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
            single_stream: cfg!(target_os = "android"),
            auto_hevc_fallback: false,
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
    pub packets: AtomicU64,
    pub commits: AtomicU64,
    pub decoder: AtomicU64,
    pub buffered: AtomicU64,
    pub backlog: AtomicU64,
    pub stalled: AtomicBool,
    pub unsupported: AtomicBool,
    pub closed: AtomicBool,
    pub audible: AtomicBool,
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
                MediaEvent::Audio(a)
                    if a.generation == active && counters.audible.load(Ordering::Acquire) =>
                {
                    ()
                }
                MediaEvent::Stalled { generation, .. } if *generation == active => {
                    counters.stalled.store(true, Ordering::Release)
                }
                MediaEvent::UnsupportedVideo { generation, .. } if *generation == active => {
                    counters.unsupported.store(true, Ordering::Release)
                }
                MediaEvent::TransportError(_) => counters.closed.store(true, Ordering::Release),
                MediaEvent::Stats(report) if report.generation == active => {
                    counters.packets.store(report.packets[1], Ordering::Release)
                }
                _ => return,
            }
            sink(event);
        })
    }
}

struct Ownership {
    gate: VirtualGate,
    active: Option<StreamConfig>,
    visible: bool,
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
        self.visible = true;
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
    pub quiet: AtomicBool,
    pub fallback: AtomicBool,
    inner: Mutex<Ownership>,
    pending_cursor: Mutex<Option<Event>>,
    exchange: AtomicBool,
    input: AtomicBool,
    pixels: AtomicBool,
}

pub(crate) enum Signal {
    Negotiation { message1: bool, bytes: Vec<u8> },
    Gate(GateAction),
    Presented(u64),
    Resize(DisplayRequest),
    Visible(bool),
    LocalCursor(bool),
    NeedKey,
    DecoderError(u64),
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
            quiet: AtomicBool::new(false),
            fallback: AtomicBool::new(false),
            pending_cursor: Mutex::new(None),
            inner: Mutex::new(Ownership {
                gate,
                active: None,
                visible: false,
                acknowledged: 0,
                capture: Capture::default(),
                held: false,
                permitted: false,
            }),
            exchange: AtomicBool::new(false),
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
        self.exchange.load(Ordering::Acquire)
    }
    pub fn input(&self) -> bool {
        self.input.load(Ordering::Acquire)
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
    pub fn rfb_presented(&self) {
        self.inner.lock().unwrap().gate.rfb_presented();
    }
    fn sync(&self, state: &Ownership) {
        let valid = !state.held;
        self.pixels.store(
            valid && state.gate.allow_rfb_pixels() && (!self.hp() || !state.visible),
            Ordering::Release,
        );
        self.exchange
            .store(valid && state.gate.allow_exchange(), Ordering::Release);
        self.input
            .store(valid && state.gate.allow_input(), Ordering::Release);
        self.progress.audible.store(
            valid && state.visible && state.gate.allow_exchange(),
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
        state.active = None;
        state.capture = Capture::default();
        self.progress.generation.store(0, Ordering::Release);
        self.sync(&state);
    }

    pub fn activated(&self, stream: StreamConfig) {
        let mut state = self.inner.lock().unwrap();
        state.gate.activated(stream.answer.video);
        state.active = Some(stream);
        state.permitted = false;
        self.progress
            .generation
            .store(stream.generation, Ordering::Release);
        self.sync(&state);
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
            GateAction::Hold | GateAction::Reject => {
                state.held = true;
                state.permitted = false;
            }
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
    pub fn select_rfb(&self) -> bool {
        let mut state = self.inner.lock().unwrap();
        if !state.gate.can_fallback_to_standard() {
            return false;
        }
        state.active = None;
        state.capture = Capture::default();
        state.visible = false;
        state.held = false;
        self.fallback.store(true, Ordering::Release);
        self.quiet.store(false, Ordering::Release);
        self.progress.generation.store(0, Ordering::Release);
        self.sync(&state);
        true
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

    /// Whether the session received a virtual login or actually presented
    /// its confirmed virtual display. Only used to classify remote shutdown.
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
            state.held = true;
        }
        route.sync(&state);
        drop(state);
        if action != GateAction::None {
            let _ = self.shared.signal(Signal::Gate(action));
        }
        false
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
        if state.visible && state.acknowledged == generation && !state.held {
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

    pub fn video_visible(&self, visible: bool) -> Result<(), Error> {
        self.shared.signal(Signal::Visible(visible))
    }
    pub fn request_intra(&self) -> Result<(), Error> {
        self.shared.signal(Signal::NeedKey)
    }
    pub fn set_local_cursor(&self, enabled: bool) -> Result<(), Error> {
        self.shared.signal(Signal::LocalCursor(enabled))
    }
    pub fn decoder_failed(&self, generation: u64) -> Result<(), Error> {
        self.shared.signal(Signal::DecoderError(generation))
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
    pub fn resize_virtual(&self, width: u32, height: u32, scale: u8) -> Result<(), Error> {
        let request = DisplayRequest::new(width, height, scale);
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
        route.activated(stream);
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
