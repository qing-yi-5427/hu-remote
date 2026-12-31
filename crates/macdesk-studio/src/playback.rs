//! Session-owned Windows video worker. Network delivery never blocks on the
//! GPU or a window message. Supersession and capture timing are shared with
//! Android. The window never sees a video buffer or calls into CUDA.

mod backend;
#[cfg(feature = "qa")]
mod pressure;
use crate::native_video::{BATCH, GpuDecoder, Layer, LocalPointer, Output, Position, VideoSurface};
use ard_core::{
    MediaDelivery, SessionControl, VideoOptions,
    hp_control::{Config, DisplayRequest},
    hp_cursor::{Capture, CursorOverlay},
    hp_media::{
        CaptureQueue, CaptureStats, MediaEvent, MediaStamp, StreamConfig, VideoCodec, VideoPicture,
    },
};
use backend::Backend;
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Condvar, Mutex, Weak, mpsc},
    thread,
    time::{Duration, Instant},
};

const MAX_INPUT: usize = 128;
const REFRESH_LIMIT: Duration = Duration::from_millis(200);
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Only the negotiated picture details are needed at the presentation
/// boundary. SSRCs, feedback settings and transport state stay on the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentedStream {
    pub generation: u64,
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub stripes: u8,
}

impl From<StreamConfig> for PresentedStream {
    fn from(config: StreamConfig) -> Self {
        let video = config.answer.video;
        Self {
            generation: config.generation,
            codec: config.codec,
            width: video.width,
            height: video.height,
            stripes: video.stripes,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Presented {
    pub stream: PresentedStream,
    pub backend: &'static str,
    pub source: i64,
    pub first_at: Instant,
    pub stamp: MediaStamp,
    pub shown_at: Instant,
    pub queue: CaptureStats,
    pub waiting: u16,
    pub backlog: u16,
    /// Age of the oldest remaining input after taking the last decoder batch.
    pub queue_ms: u32,
}

// The desktop observer runs synchronously and keeps only the most recent
// snapshot. The command-line observer can also transfer it by value. Bound
// it explicitly so additional per-frame counters force another review.
const _: () = assert!(size_of::<Notice>() <= 256);

#[allow(
    clippy::large_enum_variant,
    reason = "Boxing Presented would allocate for every committed frame"
)]
pub enum Notice {
    /// Generation actually covering the viewport, including a retained
    /// root. Hiding or restoring a static picture is not a new capture.
    Surface(Option<u64>),
    Waiting(&'static str),
    CursorHidden(bool),
    Presented(Presented),
    Failed {
        generation: u64,
        detail: &'static str,
        retaining_picture: bool,
    },
}

pub type Observer = Arc<dyn Fn(Notice) + Send + Sync>;

#[derive(Default)]
struct Coverage(Option<u64>);

impl Coverage {
    fn update(&mut self, live: Option<u64>, retained: Option<u64>, observe: &Observer) {
        let visible = live.or(retained);
        if self.0 != visible {
            self.0 = visible;
            observe(Notice::Surface(visible));
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Overflow {
    generation: u64,
    refresh_until: Option<Instant>,
}

#[derive(Default)]
struct Pending {
    stop: bool,
    dirty: bool,
    input: Option<Instant>,
    pointer: Option<(u16, u16, bool)>,
    overlay: Option<LocalPointer>,
    moved: bool,
    position: Option<Position>,
    pictures: VecDeque<VideoPicture>,
    bytes: usize,
    // The media sink also belongs to this session. Never keep it alive
    // through its own input queue.
    control: Weak<SessionControl>,
    refreshable: Option<u64>,
    overflow: Option<Overflow>,
    #[cfg(feature = "qa")]
    pressure: pressure::Arrivals,
}

impl Pending {
    fn pop(&mut self) -> Option<VideoPicture> {
        let picture = self.pictures.pop_front()?;
        self.bytes -= picture.data.len();
        #[cfg(feature = "qa")]
        self.pressure.pop();
        Some(picture)
    }

    fn collect(
        &mut self,
        batch: &mut Vec<VideoPicture>,
        stream: Option<&mut Stream>,
    ) -> Option<Overflow> {
        if self.overflow.is_some() {
            // Do not drain any response before the owner observes the loss.
            return self.overflow.take();
        }
        self.refreshable = stream.as_ref().and_then(|s| s.refreshable());
        if let Some(active) = stream
            && let Some(until) = active.refresh_until
            && self
                .pictures
                .front()
                .is_none_or(|p| p.generation == active.config.generation)
        {
            // Keep at most an incomplete candidate between wakes. A stripe
            // is not a safe point to restart a shared prediction chain.
            let stripes = usize::from(active.config.answer.video.stripes);
            while self.pictures.len() >= stripes && !active.queue.mark_restart(&self.pictures) {
                self.pop();
            }
            if self.pictures.len() < stripes {
                if Instant::now() < until {
                    return None;
                }
                self.clear_pictures();
                return Some(Overflow {
                    generation: active.config.generation,
                    refresh_until: None,
                });
            }
            active.refresh_until = None;
        }
        self.take_batch(batch);
        None
    }

    fn take_batch(&mut self, batch: &mut Vec<VideoPicture>) {
        while batch.len() < BATCH {
            let Some(picture) = self.pop() else {
                break;
            };
            batch.push(picture);
        }
    }

    fn clear_pictures(&mut self) {
        self.pictures.clear();
        self.bytes = 0;
        #[cfg(feature = "qa")]
        self.pressure.clear();
    }
}

#[derive(Default)]
struct Inbox {
    pending: Mutex<Pending>,
    wake: Condvar,
}

#[derive(Clone, Default)]
pub struct VideoInput(Arc<Inbox>);

/// Owns the waiting thread until credentials have been accepted. Dropping
/// Standby on cancel or error closes the channel and releases GPU resources.
pub struct Standby {
    send: mpsc::SyncSender<(Arc<SessionControl>, Observer)>,
    playback: Playback,
}

impl Standby {
    /// Disconnect the credential handoff before waiting for a prewarmed
    /// decoder. Otherwise the worker could still be waiting on recv().
    pub fn retire(self) -> thread::JoinHandle<()> {
        drop(self.send);
        self.playback.retire()
    }

    pub fn start(self, control: SessionControl, observe: Observer) -> io::Result<Playback> {
        let control = Arc::new(control);
        self.playback.input.0.pending.lock().unwrap().control = Arc::downgrade(&control);
        self.send
            .send((control, observe))
            .map_err(|_| io::Error::other("video worker stopped"))?;
        Ok(self.playback)
    }
}

pub struct Playback {
    input: VideoInput,
    worker: Option<thread::JoinHandle<()>>,
}

impl VideoInput {
    /// Pass non-video events (including audio) straight to the other sinks.
    pub fn delivery(&self, other: MediaDelivery) -> MediaDelivery {
        let queue = self.0.clone();
        Arc::new(move |event| {
            let MediaEvent::Video(picture) = event else {
                other(event);
                return;
            };
            let mut pending = queue.pending.lock().unwrap();
            if pending.stop
                || pending.overflow.as_ref().is_some_and(|lost| {
                    lost.generation == picture.generation && lost.refresh_until.is_none()
                })
            {
                return;
            }
            if pending
                .pictures
                .back()
                .is_some_and(|p| p.generation != picture.generation)
            {
                pending.clear_pictures();
            }
            if pending.pictures.len() >= MAX_INPUT || picture.data.len() > MAX_BYTES - pending.bytes
            {
                // The GPU may be blocked. Start the bounded refresh now and
                // retain the response in the same FIFO. A second overflow
                // before recovery has no permission to ask again.
                let generation = picture.generation;
                if let Some(control) = pending.control.upgrade() {
                    control.video_interrupted(generation);
                }
                let refresh_until = (pending.refreshable.take() == Some(generation)).then(|| {
                    picture.assembly.request_decoder_refresh();
                    Instant::now() + REFRESH_LIMIT
                });
                pending.overflow = Some(Overflow {
                    generation,
                    refresh_until,
                });
                pending.clear_pictures();
            } else {
                pending.bytes += picture.data.len();
                pending.pictures.push_back(picture);
                #[cfg(feature = "qa")]
                pending.pressure.push();
            }
            drop(pending);
            queue.wake.notify_one();
        })
    }

    pub fn start(
        self,
        control: SessionControl,
        surface: VideoSurface,
        wide: bool,
        nvdec: bool,
        observe: Observer,
    ) -> io::Result<Playback> {
        self.prepare(surface, wide, nvdec, None)?
            .start(control, observe)
    }

    pub fn prepare(
        self,
        surface: VideoSurface,
        wide: bool,
        nvdec: bool,
        initial: Option<(&mut VideoOptions, DisplayRequest)>,
    ) -> io::Result<Standby> {
        let inbox = self.0.clone();
        let (send, receive) = mpsc::sync_channel(1);
        let warm = initial.and_then(|(video, request)| {
            let hint = predict(video, request, nvdec)?;
            Some((hint, video.prepare_decoder()))
        });
        let worker = thread::Builder::new()
            .name("hu-video".into())
            .spawn(move || {
                let prepared = warm.and_then(|(hint, ready)| {
                    let result = GpuDecoder::new(&surface, hint, wide).ok();
                    let _ = ready.send(());
                    result
                });
                if let Ok((control, observe)) = receive.recv() {
                    run(inbox, control, surface, wide, nvdec, observe, prepared);
                }
            })?;
        Ok(Standby {
            send,
            playback: Playback {
                input: self,
                worker: Some(worker),
            },
        })
    }
}

/// Predict only the output resources. No speculative generation can decode
/// a picture, change the composition tree or authorize a display.
fn predict(video: &VideoOptions, request: DisplayRequest, nvdec: bool) -> Option<StreamConfig> {
    if !nvdec {
        return None;
    }
    let stripes =
        Config::for_display(video.codec, Some(request), video.avc_layout).requested_stripes;
    if stripes != 4 {
        return None;
    }
    let (width, height) = request.mode().ok()?.pixels();
    let mut stream = StreamConfig {
        codec: video.codec,
        ..StreamConfig::default()
    };
    stream.answer.video = ard_core::hp_control::Video {
        width,
        height,
        stripes,
        ssrc: 0,
    };
    Some(stream)
}

impl Playback {
    /// Called in physical pixels after layout, also when a panel obscures
    /// the video. An unchanged placement does not wake the worker.
    pub fn position(&self, position: Option<Position>) {
        let mut state = self.input.0.pending.lock().unwrap();
        if state.position != position {
            state.position = position;
            state.dirty = true;
            drop(state);
            self.input.0.wake.notify_one();
        }
    }

    /// Coalesce UI motion without queuing GPU work on every mouse packet.
    /// None also invalidates a previous decision upon focus/authority loss.
    pub fn pointer(&self, next: Option<(u16, u16, bool)>) {
        self.pointer_with_image(next, None);
    }

    pub fn pointer_with_image(
        &self,
        next: Option<(u16, u16, bool)>,
        overlay: Option<LocalPointer>,
    ) {
        let mut pending = self.input.0.pending.lock().unwrap();
        if pending.pointer != next || pending.overlay != overlay {
            pending.pointer = next;
            pending.overlay = overlay;
            pending.moved = true;
            drop(pending);
            self.input.0.wake.notify_one();
        }
    }

    pub fn note_input(&self) {
        let mut state = self.input.0.pending.lock().unwrap();
        state.input = Some(Instant::now());
    }

    /// A gate change can release an already decoded, static first picture.
    pub fn refresh(&self) {
        self.input.0.pending.lock().unwrap().dirty = true;
        self.input.0.wake.notify_one();
    }

    fn cancel(&self) {
        if self.worker.is_none() {
            return;
        }
        let mut inbox = self
            .input
            .0
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inbox.stop = true;
        inbox.clear_pictures();
        drop(inbox);
        self.input.0.wake.notify_one();
    }

    /// Stop accepting pictures immediately. A window owner can reap this
    /// handle while it continues to service native messages during teardown.
    pub fn retire(mut self) -> thread::JoinHandle<()> {
        self.cancel();
        self.worker.take().unwrap()
    }

    /// For a test harness or session owner outside the UI event loop.
    pub fn finish(self) -> thread::Result<()> {
        self.retire().join()
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.cancel();
    }
}

type Result<T> = std::result::Result<T, &'static str>;

struct Stream {
    config: StreamConfig,
    queue: CaptureQueue<Layer>,
    gpu: Backend,
    cursor: CursorOverlay,
    attached: bool,
    acknowledged: bool,
    waiting_for: Option<&'static str>,
    prepared: Option<Presented>,
    refresh_until: Option<Instant>,
    last_damage: Option<(Instant, u64)>,
}

impl Stream {
    fn open(
        config: StreamConfig,
        surface: &VideoSurface,
        wide: bool,
        nvdec: bool,
        prepared: Option<GpuDecoder>,
    ) -> Result<Self> {
        let queue = CaptureQueue::new(config).map_err(|_| "invalid negotiated geometry")?;
        let gpu = match prepared.and_then(|decoder| decoder.activate(config)) {
            Some(gpu) => Backend::Nvdec(Box::new(gpu)),
            None => Backend::open(surface, config, wide, nvdec)?,
        };
        Ok(Self {
            config,
            queue,
            gpu,
            cursor: CursorOverlay::default(),
            attached: false,
            acknowledged: false,
            waiting_for: None,
            prepared: None,
            refresh_until: None,
            last_damage: None,
        })
    }

    fn visible(&self) -> Option<u64> {
        (self.attached && self.acknowledged && self.waiting_for.is_none())
            .then_some(self.config.generation)
    }

    fn refreshable(&self) -> Option<u64> {
        self.visible().filter(|_| {
            self.prepared.is_none()
                && self.refresh_until.is_none()
                && !self.queue.holding()
                && self.config.feedback.full_intra
                && matches!(self.config.answer.video.stripes, 1 | 4)
        })
    }

    /// Only a known picture error on an established stream is repairable.
    /// Delayed outputs, repeat faults or an incomplete refresh use normal
    /// decoder failure handling, including the user's fallback policy.
    fn repair_picture(&mut self, control: &SessionControl, batch: &[VideoPicture]) -> Result<bool> {
        let Some(generation) = self.refreshable() else {
            return Ok(false);
        };
        let Some(first) = batch.first() else {
            return Ok(false);
        };
        if self.config.codec != VideoCodec::Hevc
            || self.queue.backlog() != batch.len()
            || self.last_damage.is_some_and(|(time, commits)| {
                time.elapsed() < Duration::from_secs(5) || commits == self.queue.stats.commits
            })
            || !control.before_present(generation)
        {
            return Ok(false);
        }
        let Backend::Nvdec(decoder) = &mut self.gpu else {
            return Ok(false);
        };
        if !decoder.restart_damaged()? {
            return Ok(false);
        }
        // decode() submits all input metadata before touching NVDEC and
        // publishes no layer on a failed batch. Retire the whole batch.
        if !batch.iter().all(|p| self.queue.retire(p.don)) {
            return Ok(false);
        }
        self.cursor.reset();
        self.gpu.pointer(None)?;
        let now = Instant::now();
        self.last_damage = Some((now, self.queue.stats.commits));
        self.refresh_until = Some(now + REFRESH_LIMIT);
        first.assembly.request_decoder_refresh();
        Ok(true)
    }

    fn sample_cursor(
        &mut self,
        control: &SessionControl,
        pointer: Option<(u16, u16, bool)>,
        now_ms: u64,
        observe: &Observer,
    ) {
        let video = self.config.answer.video;
        let size = (video.width, video.height);
        let Some((x, y, dragging)) = pointer.filter(|&(x, y, _)| {
            self.attached
                && self.waiting_for.is_none()
                && x < size.0
                && y < size.1
                && Capture::from(&self.config).overlay_enabled()
                && control.accepts_input()
        }) else {
            if self.cursor.hidden() {
                observe(Notice::CursorHidden(false));
            }
            self.cursor.reset();
            return;
        };
        self.cursor.moved(x, y, dragging, now_ms);
        if self.cursor.poll(now_ms, size, true, &mut self.gpu) {
            observe(Notice::CursorHidden(self.cursor.hidden()));
        }
    }

    fn decode(&mut self, control: &SessionControl, pictures: &[VideoPicture]) -> Result<()> {
        for picture in pictures {
            self.queue
                .submit(picture)
                .map_err(|_| "video decoder input order or capacity")?;
        }
        self.gpu.decode(pictures)?;
        while let Some(output) = self.gpu.next_output() {
            match output {
                Output::Frame {
                    don,
                    width,
                    height,
                    layer,
                } => {
                    self.queue
                        .decoded(don, width, height, layer, Instant::now())
                        .map_err(|_| "decoder output dimensions or capacity")?;
                    control.decoded(self.config.generation);
                }
                Output::Reference { don } => {
                    self.queue.retire(don);
                }
            }
        }
        Ok(())
    }

    fn publish(
        &mut self,
        control: &SessionControl,
        position: Option<&Position>,
        dirty: bool,
        observe: &Observer,
    ) -> Result<()> {
        let generation = self.config.generation;
        let permitted = position.is_some() && control.before_present(generation);
        if !permitted {
            if self.attached
                && position.is_some()
                && self.prepared.is_none()
                && control.video_frozen(generation)
            {
                // A replacement arrived while the worker was preparing
                // geometry. Leave the acknowledged root for the handoff.
                return Ok(());
            }
            let reason = if position.is_none() {
                "window"
            } else {
                "virtual-display"
            };
            if self.waiting_for.replace(reason) != Some(reason) {
                observe(Notice::Waiting(reason));
            }
            if self.attached {
                self.gpu.place(None)?;
                self.attached = false;
            }
            return Ok(());
        }
        if !self.attached || dirty {
            self.attached = self.gpu.place(position)?;
            if !self.attached && self.waiting_for.replace("composition") != Some("composition") {
                observe(Notice::Waiting("composition"));
            }
        }
        if self.attached
            && let Some(mut present) = self.prepared.take()
        {
            present.shown_at = Instant::now();
            if control.presented(generation) {
                self.acknowledged = true;
                self.waiting_for = None;
                observe(Notice::Presented(present));
            } else {
                // A hold / replacement can arrive during the driver call.
                self.gpu.place(None)?;
                self.attached = false;
                self.acknowledged = false;
            }
        } else if self.attached && self.acknowledged && self.waiting_for.is_some() {
            // The compositing backend replayed the last complete picture
            // when its target was reattached. Do not acknowledge it twice.
            if control.before_present(generation) {
                self.waiting_for = None;
            } else {
                self.gpu.place(None)?;
                self.attached = false;
            }
        }
        Ok(())
    }

    fn pump(
        &mut self,
        control: &SessionControl,
        position: Option<&Position>,
        dirty: bool,
        (waiting, queue_ms): (usize, u32),
        observe: &Observer,
    ) -> Result<()> {
        if dirty && (self.prepared.is_some() || self.attached || self.acknowledged) {
            self.publish(control, position, true, observe)?;
        }
        while let Some(mut frame) = self.queue.poll(Instant::now()) {
            if !frame.complete {
                return Err("incomplete first video frame");
            }
            if self.attached && !control.before_present(frame.generation) {
                if control.video_frozen(frame.generation) {
                    // A late decoder completion must not touch a retired chain.
                    return Ok(());
                }
                self.gpu.place(None)?;
                self.attached = false;
            }
            self.gpu.commit(frame.stripe_height, &mut frame.stripes)?;
            let committed = Instant::now();
            if !self.queue.acknowledge(frame.source, committed) {
                return Err("out-of-order GPU commit");
            }
            self.prepared = Some(Presented {
                stream: self.config.into(),
                backend: self.gpu.name(),
                source: frame.source,
                first_at: frame.first_at,
                stamp: frame.stamp,
                shown_at: committed,
                queue: self.queue.stats,
                // The inbox holds at most 128 pictures. The capture queue
                // adds up to 256 pending decode tokens and 16 acknowledgements.
                waiting: waiting as u16,
                backlog: (self.queue.backlog() + waiting) as u16,
                queue_ms,
            });
            self.publish(control, position, false, observe)?;
        }
        control.media_backlog(self.config.generation, self.queue.backlog() + waiting, 0);
        Ok(())
    }
}

fn run(
    inbox: Arc<Inbox>,
    control: Arc<SessionControl>,
    surface: VideoSurface,
    wide: bool,
    nvdec: bool,
    observe: Observer,
    mut prepared: Option<GpuDecoder>,
) {
    let mut batch = Vec::with_capacity(BATCH);
    let started = Instant::now();
    let mut failed = None;
    let mut position = None;
    let mut stream: Option<Stream> = None;
    let mut retained = None;
    let mut coverage = Coverage::default();
    loop {
        batch.clear();
        let now = Instant::now();
        let mut required = 1;
        let timeout = stream
            .as_ref()
            .and_then(|s| {
                if let Some(until) = s.refresh_until {
                    required = usize::from(s.config.answer.video.stripes);
                    return Some(until);
                }
                let sample = s
                    .cursor
                    .deadline()
                    .and_then(|ms| started.checked_add(Duration::from_millis(ms)));
                s.queue.deadline(now).into_iter().chain(sample).min()
            })
            .map_or(Duration::from_millis(250), |at| {
                at.saturating_duration_since(now)
            });
        let wait = || {
            let state = inbox.pending.lock().unwrap();
            inbox
                .wake
                .wait_timeout_while(state, timeout, |s| {
                    !s.stop
                        && !s.dirty
                        && !s.moved
                        && s.pictures.len() < required
                        && s.overflow.is_none()
                })
                .unwrap()
                .0
        };
        let mut pending = match &mut stream {
            Some(s) => s.gpu.wait(wait),
            None => wait(),
        };
        if pending.stop {
            return;
        }
        let dirty = std::mem::take(&mut pending.dirty);
        if dirty {
            position.clone_from(&pending.position);
        }
        let input = pending.input.take();
        pending.moved = false;
        let pointer = pending.pointer;
        let overlay = pending.overlay.clone();
        #[cfg(feature = "qa")]
        if !dirty
            && pending.overflow.is_none()
            && let Some(active) = &mut stream
            && active.refresh_until.is_none()
            && active.attached
            && active.waiting_for.is_none()
        {
            pending
                .pressure
                .consider(&pending.pictures, &mut active.queue, &mut active.gpu);
        }
        let overflow = pending.collect(&mut batch, stream.as_mut());
        let age = pending.pictures.front().map_or(0, |p| {
            p.first_at.elapsed().as_millis().min(u128::from(u32::MAX)) as u32
        });
        let waiting = (pending.pictures.len(), age);
        drop(pending);
        let config = control.video_config();
        if stream
            .as_ref()
            .is_some_and(|old| config.is_none_or(|c| old.config.generation != c.generation))
        {
            // Drop all decoder and CUDA resources before opening another
            // context on this thread. Only a previously acknowledged swap
            // chain can outlive its decoder, and only within this session.
            let mut old = stream.take().unwrap();
            let generation = old.config.generation;
            old.queue.hold();
            if old.cursor.hidden() {
                observe(Notice::CursorHidden(false));
            }
            if old.attached
                && old.waiting_for.is_none()
                && old.prepared.is_none()
                && control.video_frozen(generation)
                && let Ok(Some(still)) = old.gpu.freeze()
            {
                retained = Some((generation, still));
            }
        }
        if let Some((generation, still)) = &mut retained
            && (!control.video_frozen(*generation)
                || !still.place(position.as_ref()).unwrap_or(false))
        {
            retained = None;
        }
        // Losing a still must reach the UI even if no replacement has
        // arrived yet, or opening the next decoder takes a long time.
        coverage.update(
            stream.as_ref().and_then(Stream::visible),
            retained.as_ref().map(|(generation, _)| *generation),
            &observe,
        );
        let Some(config) = config else {
            continue;
        };
        let generation = config.generation;
        if failed == Some(generation) {
            continue;
        }
        batch.retain(|p| p.generation == generation);
        let result = (|| {
            if let Some(lost) = overflow.filter(|lost| lost.generation == generation) {
                const OVERFLOW: &str = "GPU input queue overflow";
                let Some(active) = stream.as_mut() else {
                    return Err(OVERFLOW);
                };
                if !active.queue.holding() {
                    let retry = active.refresh_until.take().is_some();
                    if active
                        .last_damage
                        .is_some_and(|(_, commits)| commits == active.queue.stats.commits)
                    {
                        return Err("incomplete NVDEC picture refresh");
                    }
                    if !retry {
                        // An older presentation could have finished after the
                        // producer reported the gap. Invalidate that too.
                        control.video_interrupted(generation);
                        if active.visible().is_none() || active.prepared.is_some() {
                            return Err(OVERFLOW);
                        }
                        active.cursor.reset();
                        active.gpu.pointer(None)?;
                        observe(Notice::Failed {
                            generation,
                            detail: OVERFLOW,
                            retaining_picture: true,
                        });
                    }
                    // Keep the attached surface and audio running while a
                    // complete refresh can still repair this generation. A
                    // second overflow or timeout uses normal bounded recovery.
                    if !retry && lost.refresh_until.is_some() {
                        active.refresh_until = lost.refresh_until;
                    } else {
                        active.queue.hold();
                        control
                            .video_queue_overflow(generation)
                            .map_err(|_| OVERFLOW)?;
                    }
                }
            }
            if stream.is_none() {
                stream = Some(Stream::open(
                    config,
                    &surface,
                    wide,
                    nvdec,
                    prepared.take(),
                )?);
            }
            let active = stream.as_mut().unwrap();
            if active.queue.holding() || active.refresh_until.is_some() {
                // Still honor clipping, window withdrawal and virtual-display
                // revocation. Do not submit another access unit or frame.
                return active.publish(&control, position.as_ref(), dirty, &observe);
            }
            if let Some(input) = input {
                active.queue.note_input(input);
            }
            if !batch.is_empty()
                && let Err(detail) = active.decode(&control, &batch)
            {
                // The visible desktop is stale now. Revoke pending typing
                // confirmations before potentially blocking driver teardown.
                control.video_interrupted(generation);
                if !active.repair_picture(&control, &batch)? {
                    return Err(detail);
                }
                observe(Notice::Failed {
                    generation,
                    detail,
                    retaining_picture: true,
                });
                return active.publish(&control, position.as_ref(), dirty, &observe);
            }
            active.pump(&control, position.as_ref(), dirty, waiting, &observe)?;
            if active.attached {
                retained = None;
            }
            if batch.is_empty() && !dirty && active.attached && control.before_present(generation) {
                // A static desktop can move to another monitor without
                // producing a new capture or changing the client geometry.
                active.gpu.refresh_display()?;
            }
            active.sample_cursor(
                &control,
                pointer,
                started.elapsed().as_millis() as u64,
                &observe,
            );
            let local = overlay.as_ref().filter(|_| {
                active.attached
                    && active.waiting_for.is_none()
                    && control.accepts_input()
                    && !Capture::from(&active.config).hide_local(true, active.cursor.hidden())
            });
            active.gpu.pointer(local)?;
            Ok(())
        })();
        if let Err(detail) = result {
            stream = None;
            failed = Some(generation);
            observe(Notice::Failed {
                generation,
                detail,
                retaining_picture: false,
            });
            let _ = control.decoder_failed(generation);
        }
        coverage.update(
            stream.as_ref().and_then(Stream::visible),
            retained.as_ref().map(|(generation, _)| *generation),
            &observe,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ard_core::hp_media::VideoCodec;

    #[test]
    fn coverage_tracks_visible_roots_through_recovery_and_static_reattachment() {
        let (tx, rx) = std::sync::mpsc::channel();
        let observe: Observer = Arc::new(move |notice| {
            let Notice::Surface(visible) = notice else {
                panic!("unexpected media event")
            };
            tx.send(visible).unwrap();
        });
        let mut coverage = Coverage::default();
        coverage.update(None, None, &observe);
        coverage.update(Some(1), None, &observe);
        coverage.update(None, Some(1), &observe);
        coverage.update(None, Some(1), &observe);
        coverage.update(None, None, &observe); // hidden viewport drops the still
        coverage.update(None, None, &observe); // restored without new video
        coverage.update(Some(2), None, &observe);
        coverage.update(None, None, &observe); // hide the live stream
        coverage.update(Some(2), None, &observe); // same static picture
        coverage.update(None, Some(2), &observe);
        coverage.update(Some(3), Some(2), &observe);
        coverage.update(Some(3), None, &observe);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [Some(1), None, Some(2), None, Some(2), Some(3)]
        );
    }

    #[test]
    fn cancelling_a_standby_unblocks_the_credential_wait_without_a_device() {
        let surface = VideoSurface::new(1).unwrap();
        let input = VideoInput::default();
        let monitor = input.clone();
        let pending = input.prepare(surface, false, false, None).unwrap();
        pending.retire().join().unwrap();
        assert!(monitor.0.pending.lock().unwrap().stop);
    }

    #[test]
    fn only_preallocate_matching_four_stripe_geometry() {
        let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
        let retina = DisplayRequest::new(1920, 1080, 2);
        let small = DisplayRequest::new(1920, 1080, 1);
        assert!(predict(&video, retina, false).is_none());
        assert!(predict(&video, small, true).is_none());
        assert!(predict(&video, DisplayRequest::new(0, 0, 1), true).is_none());
        let hint = predict(&video, retina, true).unwrap();
        assert_eq!(hint.generation, 0);
        assert_eq!(hint.answer.video.width, 3840);
        assert_eq!(hint.answer.video.height, 2160);
        assert_eq!(hint.answer.video.stripes, 4);
    }

    #[test]
    fn hevc_uses_four_stripes_at_smaller_sizes_too() {
        let video = VideoOptions::new(VideoCodec::Hevc, Arc::new(|_| {}));
        let request = DisplayRequest::new(1280, 720, 1);
        let hint = predict(&video, request, true).unwrap();
        assert_eq!(hint.codec, VideoCodec::Hevc);
        assert_eq!(hint.answer.video.stripes, 4);
        assert_eq!(hint.answer.video.width, 1280);
    }
}
