//! A single Android presenter per ARD connection. Network reception never
//! waits for the JVM, a display pulse, MediaCodec or AudioTrack. Compressed
//! bytes remain in Rust until an actual codec input buffer is available.

mod aac;
mod burst;
mod clock;
#[cfg(target_os = "android")]
mod hevc;
#[cfg(target_os = "android")]
mod library;
mod presentation;
pub(super) mod quality;
#[cfg(any(target_os = "android", test))]
mod texture_slots;

use super::{connection, jni_result};
use ard_core::{
    SessionControl, VideoOptions,
    hp_control::{AvcLayout, ControlStats, Failure},
    hp_media::{AvcColor, CaptureQueue, MediaEvent, MediaStats, StreamConfig, VideoCodec},
};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JByteBuffer, JObject, JValue},
    sys::{jboolean, jint, jlong},
};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_BYTES: usize = 16 << 20;
const MAX_UNITS: usize = 192;

// Match Android's THREAD_PRIORITY_DISPLAY. Neither the main/UI thread nor
// any other process is modified. Sandboxed devices can deny a negative nice.
#[cfg(target_os = "android")]
fn display_priority() -> bool {
    // SAFETY: zero selects the calling Linux thread only, no pointer inputs.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -4) == 0 }
}

#[derive(Default)]
struct Packets {
    generation: u64,
    bytes: usize,
    units: HashMap<jint, Vec<u8>>,
}

impl Packets {
    fn put(&mut self, token: jint, data: Vec<u8>) -> Result<(), ()> {
        if self.bytes + data.len() > MAX_BYTES
            || self.units.len() >= MAX_UNITS
            || token == 0
            || data.is_empty()
            || self.units.contains_key(&token)
        {
            return Err(());
        }
        self.bytes += data.len();
        self.units.insert(token, data);
        Ok(())
    }

    /// AAC uses decreasing negative tokens. Leave compressed input in the
    /// bounded generation mailbox until actual PCM output confirms delivery.
    /// A replacement decoder can then re-read the outstanding suffix in order.
    fn audio(&mut self, generation: u64, token: jint, completed: jint) -> Option<&[u8]> {
        if self.generation != generation
            || token >= 0
            || completed > 0
            || completed <= token
            || !self.units.contains_key(&token)
        {
            return None;
        }
        if completed < 0 {
            self.units.retain(|&index, bytes| {
                if index < 0 && index >= completed {
                    self.bytes -= bytes.len();
                    return false;
                }
                true
            });
        }
        self.units.get(&token).map(Vec::as_slice)
    }

    fn take(&mut self, generation: u64, token: jint) -> Option<Vec<u8>> {
        if self.generation != generation {
            return None;
        }
        let packet = self.units.remove(&token)?;
        self.bytes -= packet.len();
        Some(packet)
    }
}

enum Work {
    Wake,
    Tick,
    Event(MediaEvent, usize),
    Feedback(u64, jint, [jint; 3]),
    Stop,
}

impl Work {
    fn bytes(&self) -> usize {
        if let Self::Event(_, size) = self {
            *size
        } else {
            0
        }
    }
}

/// Deliberately does not own a SessionControl. The media worker owns this
/// callback, so retaining a control here would create a session lifetime cycle.
pub(super) struct Sink {
    send: SyncSender<Work>,
    queued: AtomicUsize,
    overflow: AtomicU64,
    stalls: AtomicU64,
    stopped: AtomicBool,
    authority: presentation::Mailbox,
    input: AtomicBool,
    packets: Mutex<Packets>,
    quality: Mutex<quality::Adaptive>,
    priority: std::sync::OnceLock<bool>,
    foreground: AtomicBool,
    #[cfg(target_os = "android")]
    software: Mutex<Option<aac::Decoder>>,
}

impl Sink {
    fn post(&self, generation: u64, work: Work) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let bytes = work.bytes();
        let pending = self.queued.fetch_add(bytes, Ordering::AcqRel);
        if pending + bytes > MAX_BYTES || self.send.try_send(work).is_err() {
            self.queued.fetch_sub(bytes, Ordering::AcqRel);
            // A missing access unit can invalidate later references. Restart
            // coherently instead of silently dropping compressed data.
            self.overflow.fetch_max(generation, Ordering::AcqRel);
        }
    }

    fn receive(&self, event: MediaEvent) {
        #[cfg(target_os = "android")]
        self.priority
            .get_or_init(|| thread::current().name() == Some("hu-media") && display_priority());
        let (generation, bytes) = match &event {
            MediaEvent::Video(v) => (v.generation, v.data.len()),
            MediaEvent::Audio(a) => (a.generation, a.data.len()),
            MediaEvent::Stats(_) => {
                // Losing an optional report cannot break a reference chain.
                let _ = self.send.try_send(Work::Event(event, 0));
                return;
            }
            MediaEvent::Stalled { .. } => {
                self.stalls.fetch_add(1, Ordering::Relaxed);
                return;
            }
            // Recovery and transport signals already go to the core.
            _ => return,
        };
        self.post(generation, Work::Event(event, bytes));
    }

    fn wake(&self) {
        // A full channel also guarantees a wakeup. Control state remains
        // available separately until the presenter actually reads it.
        let _ = self.send.try_send(Work::Wake);
    }

    pub(super) fn configure(&self, config: StreamConfig) {
        self.authority
            .publish(presentation::Notice::Activate(config), || self.wake())
    }

    pub(super) fn hold(&self) {
        self.authority
            .publish(presentation::Notice::Hold, || self.wake())
    }

    pub(super) fn retry(&self, generation: u64) {
        self.authority
            .publish(presentation::Notice::Ready(generation), || self.wake())
    }

    pub(super) fn resize_started(&self, control: &SessionControl) -> u8 {
        let requested = control.hp_requested_display();
        self.quality
            .lock()
            .unwrap()
            .resize_started(requested, Instant::now())
    }

    pub(super) fn note_input(&self) {
        if !self.input.swap(true, Ordering::AcqRel) {
            self.wake()
        }
    }

    pub(super) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.send.try_send(Work::Stop);
    }
}

// NativeVideo.kt supplies checked platform capabilities. Preserve the
// Android AVC preference except when only HEVC can use a hardware decoder.
fn select(choice: &str, formats: u8) -> Option<(VideoCodec, bool)> {
    let requested = match choice {
        "h264" => Some(VideoCodec::H264),
        "hevc" => Some(VideoCodec::Hevc),
        "auto" => None,
        _ => return None,
    };
    let mut available = Vec::new();
    if formats & 1 != 0 {
        available.push(VideoCodec::H264);
    }
    if formats & 2 != 0 {
        available.push(VideoCodec::Hevc);
    }
    let selected = VideoCodec::choose(&available, requested, formats & 4 != 0)?;
    let fallback = requested.is_none() && selected == VideoCodec::Hevc && formats & 1 != 0;
    Some((selected, fallback))
}

pub(super) struct Setup {
    pub sink: Arc<Sink>,
    rx: Receiver<Work>,
    vm: JavaVM,
    listener: GlobalRef,
}

impl Setup {
    pub(super) fn new(env: &JNIEnv, listener: &JObject) -> Result<Self, ()> {
        let (send, rx) = mpsc::sync_channel(384);
        Ok(Self {
            sink: Arc::new(Sink {
                send,
                queued: AtomicUsize::new(0),
                overflow: AtomicU64::new(0),
                stalls: AtomicU64::new(0),
                stopped: AtomicBool::new(false),
                authority: presentation::Mailbox::default(),
                input: AtomicBool::new(false),
                packets: Mutex::default(),
                quality: Mutex::default(),
                priority: std::sync::OnceLock::new(),
                foreground: AtomicBool::new(true),
                #[cfg(target_os = "android")]
                software: Mutex::default(),
            }),
            rx,
            vm: env.get_java_vm().map_err(|_| ())?,
            listener: env.new_global_ref(listener).map_err(|_| ())?,
        })
    }

    pub(super) fn options(&self, codec: &str, formats: u8) -> Option<VideoOptions> {
        let output = self.sink.clone();
        let (format, fallback) = select(codec, formats)?;
        let mut options = VideoOptions::new(format, Arc::new(move |event| output.receive(event)));
        options.auto_hevc_fallback = fallback;
        // Bit 3 prefers four stripes for size limits or usable band hardware.
        // The normal one-layout retry remains available on Mac refusal.
        options.avc_layout = if formats & 8 != 0 {
            AvcLayout::FourStripes
        } else {
            AvcLayout::Single
        };
        Some(options)
    }

    pub(super) fn start(self, control: SessionControl) -> Result<(), ()> {
        thread::Builder::new()
            .name("hu-present".into())
            .spawn(move || {
                if let Ok(mut env) = self.vm.attach_current_thread() {
                    #[cfg(target_os = "android")]
                    display_priority();
                    let mut worker = Presenter {
                        control: &control,
                        sink: &self.sink,
                        output: Output {
                            env: &mut env,
                            listener: &self.listener,
                            layers: presentation::Layers::default(),
                        },
                        stream: None,
                    };
                    worker.run(&self.rx);
                    // Release the JNI global reference before detaching this thread.
                    drop(worker);
                    drop(self.listener);
                } else {
                    control.disconnect();
                }
            })
            .map(|_| ())
            .map_err(|_| ())
    }
}

// The 3 numeric arguments avoid arrays for all input units. Small IntArrays
// are reserved for sparse commits, batch discards and rate-limited diagnostics.
struct Output<'a, 'b> {
    env: &'a mut JNIEnv<'b>,
    listener: &'a GlobalRef,
    layers: presentation::Layers,
}

impl Output<'_, '_> {
    fn withdraw(&mut self, through: u64, control: &SessionControl) -> Result<bool, ()> {
        let retained = self.layers.withdraw(through, |id| {
            // A different, still-live decoder may be awaiting a same-generation
            // reveal. Do not retire it based on its predecessor's authority.
            (id == through
                || control
                    .video_config()
                    .is_none_or(|c| c.generation != through))
                && control.video_frozen(id)
        });
        let args = retained.map_or([3, 0, 0], |id| [4, (id >> 32) as jint, id as jint]);
        self.call(through, 9, args, &[])?;
        Ok(retained.is_some())
    }

    fn call(
        &mut self,
        generation: u64,
        kind: jint,
        [a, b, c]: [jint; 3],
        words: &[jint],
    ) -> Result<(), ()> {
        self.env
            .with_local_frame(3, |env| -> jni::errors::Result<()> {
                let data: JObject = if words.is_empty() {
                    JObject::null()
                } else {
                    let array = env.new_int_array(words.len() as jint)?;
                    env.set_int_array_region(&array, 0, words)?;
                    array.into()
                };
                env.call_method(
                    self.listener.as_obj(),
                    "media",
                    "(JIIII[I)V",
                    &[
                        JValue::Long(generation as jlong),
                        JValue::Int(kind),
                        JValue::Int(a),
                        JValue::Int(b),
                        JValue::Int(c),
                        JValue::Object(&data),
                    ],
                )?;
                Ok(())
            })
            .map_err(|_| ())
    }
}

/// A queue eviction returns the codec output unless a presentation already
/// took ownership. This list is drained on the same presenter thread.
struct Slot {
    token: jint,
    discarded: Rc<RefCell<Vec<jint>>>,
}

impl Slot {
    fn take(mut self) -> jint {
        std::mem::take(&mut self.token)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.token != 0 {
            self.discarded.borrow_mut().push(self.token);
        }
    }
}

struct Pending {
    don: u64,
    omitted: bool,
    restart: bool,
    burst: bool,
    submitted: Instant,
}

struct Commit {
    serial: jint,
    source: i64,
    first_at: Instant,
    submitted: Instant,
}

#[derive(Default)]
struct Samples {
    last: Option<Instant>,
    accepted: u64,
    burst: u64,
    skipped_before_decode: u64,
    peak_pending: usize,
    decoder_us: VecDeque<jint>,
    assembly_us: VecDeque<jint>,
    decode_to_commit_us: VecDeque<jint>,
    packet_to_commit_us: VecDeque<jint>,
    network: Option<Box<MediaStats>>,
}

fn interval_us(older: Instant, now: Instant) -> jint {
    now.saturating_duration_since(older)
        .as_micros()
        .min(jint::MAX as u128) as jint
}

fn remember(samples: &mut VecDeque<jint>, value: jint) {
    if samples.len() == 120 {
        samples.pop_front();
    }
    samples.push_back(value)
}

fn percentile(samples: &VecDeque<jint>, percent: usize) -> jint {
    if samples.is_empty() {
        return 0;
    }
    let mut ordered: Vec<_> = samples.iter().copied().collect();
    ordered.sort_unstable();
    ordered[(ordered.len() * percent).div_ceil(100) - 1]
}

// Generation metadata only. Keep these small reason codes in sync with
// SessionStats.reason, without sending server text or adding frame callbacks.
fn recovery_reason(failure: Option<Failure>) -> jint {
    use Failure::*;
    match failure {
        None => 0,
        Some(AssemblyGap) => 1,
        Some(GpuPressure | Overloaded) => 2,
        Some(MediaClosed | MediaStopped | MediaConnect) => 3,
        Some(NoPicture | Stalled) => 4,
        Some(Decoder | UnsupportedVideo) => 5,
        Some(Presentation) => 6,
        Some(_) => 7,
    }
}

struct Stream {
    config: StreamConfig,
    control_stats: ControlStats,
    queue: CaptureQueue<Slot>,
    discarded: Rc<RefCell<Vec<jint>>>,
    pending: HashMap<jint, Pending>,
    arrivals: HashMap<jint, Instant>,
    commits: VecDeque<Commit>,
    serial: jint,
    video_token: jint,
    audio_token: jint,
    muted: bool,
    started: bool,
    recovery: burst::Recovery,
    direct: bool,
    placement: Option<jint>,
    ready: bool,
    visible: bool,
    gate: presentation::Gate,
    failed: bool,
    startup: VecDeque<(jint, [jint; 3])>,
    samples: Samples,
    trace: Option<Box<clock::Trace>>,
}

impl Stream {
    fn new(config: StreamConfig, control_stats: ControlStats) -> Result<Self, ()> {
        Ok(Self {
            config,
            control_stats,
            queue: CaptureQueue::new(config).map_err(|_| ())?,
            discarded: Rc::default(),
            pending: HashMap::new(),
            arrivals: HashMap::new(),
            commits: VecDeque::new(),
            serial: 0,
            video_token: 0,
            audio_token: 0,
            muted: false,
            started: false,
            recovery: burst::Recovery::default(),
            direct: false,
            placement: None,
            ready: false,
            visible: false,
            gate: presentation::Gate::default(),
            failed: false,
            startup: VecDeque::new(),
            samples: Samples::default(),
            trace: None,
        })
    }

    fn event(&mut self, output: &mut Output, sink: &Sink, event: MediaEvent) -> Result<(), ()> {
        let generation = self.config.generation;
        let mut burst_pair = None;
        let (kind, token, flags, data) = match event {
            MediaEvent::Video(video) => {
                if !self.started {
                    self.started = true;
                    let info = self.config.answer.video;
                    let flags = (jint::from(self.config.codec == VideoCodec::Hevc) << 4)
                        | (jint::from(self.config.alternate_presenter) << 3)
                        | (jint::from(video.display_p3()) << 1);
                    output.call(
                        generation,
                        1,
                        [info.width.into(), info.height.into(), info.stripes.into()],
                        &[
                            flags,
                            jint::from(self.config.capture_without_cursor),
                            self.control_stats.recoveries.min(jint::MAX as u64) as jint,
                            recovery_reason(self.control_stats.last_recovery),
                            recovery_reason(self.control_stats.codec_fallback),
                        ],
                    )?;
                }
                let now = Instant::now();
                remember(
                    &mut self.samples.assembly_us,
                    interval_us(video.first_at, now),
                );
                self.queue.submit(&video).map_err(|_| ())?;
                self.samples.peak_pending = self.samples.peak_pending.max(self.pending.len() + 1);
                self.video_token = self.video_token.checked_add(1).ok_or(())?;
                if let Some(trace) = self.trace.as_mut() {
                    trace.bind(self.video_token, video.stamp);
                }
                // An intra picture is not necessarily an IDR. Resolve the slice's
                // PPS and SPS with an empty parser, never using previous frames.
                let restart = video.random_access
                    && video.codec == VideoCodec::H264
                    && self.direct
                    && self.config.answer.video.stripes == 1
                    && self.visible
                    && self.queue.stats.commits > 0
                    && !self.gate.blocked()
                    && sink.foreground.load(Ordering::Acquire)
                    && self.pending.len() >= 12
                    && AvcColor::default()
                        .metadata_for_picture(&video.data)
                        .is_some();
                self.pending.insert(
                    self.video_token,
                    Pending {
                        don: video.don,
                        omitted: false,
                        restart,
                        burst: false,
                        submitted: now,
                    },
                );
                if self.direct && self.config.answer.video.stripes == 1 {
                    let stable = self.visible
                        && !self.gate.blocked()
                        && !self.queue.catching_up()
                        && self.queue.stats.commits > 0
                        && self.commits.len() < 3
                        && sink.foreground.load(Ordering::Acquire);
                    burst_pair = self.recovery.picture(
                        now,
                        if stable { self.placement } else { None },
                        video.frame,
                        video.don,
                        self.video_token,
                    );
                }
                let flags = jint::from(video.key) | (jint::from(restart) << 1);
                (2, self.video_token, flags, video.data)
            }
            MediaEvent::Audio(audio) => {
                // Don't expose audio while the virtual-display identity gate
                // is waiting for its first authorized on-screen picture.
                // Keep receiving and acknowledging audio, but don't allocate
                // a decoder token or cross JNI just to discard a muted unit.
                if !self.visible || self.muted {
                    return Ok(());
                }
                self.audio_token = self.audio_token.checked_sub(1).ok_or(())?;
                if let Some(trace) = self.trace.as_mut() {
                    trace.bind(self.audio_token, audio.stamp);
                }
                (
                    3,
                    self.audio_token,
                    audio.conceal_samples() as jint,
                    audio.data,
                )
            }
            MediaEvent::Stats(stats) => {
                self.samples.network = Some(stats);
                return self.report(output, Instant::now(), sink);
            }
            _ => return Ok(()),
        };
        let args = [token, flags, data.len() as jint];
        sink.packets.lock().unwrap().put(token, data)?;
        if !self.ready {
            self.startup.push_back((kind, args));
            return Ok(());
        }
        output.call(generation, kind, args, &[])?;
        if let Some(tokens) = burst_pair
            && !self.queue.catching_up()
            && tokens
                .iter()
                .all(|id| self.pending.get(id).is_some_and(|p| !p.omitted))
        {
            for id in tokens {
                let frame = self.pending.get_mut(&id).unwrap();
                frame.omitted = true;
                frame.burst = true;
            }
            output.call(generation, 6, [0; 3], &tokens)?;
        }
        if kind == 2 && self.pending.len() >= 5 {
            let now = Instant::now();
            let omit = self.queue.reference_only(now, true);
            if !omit.is_empty() {
                let (tokens, dons): (Vec<_>, Vec<_>) = self
                    .pending
                    .iter_mut()
                    .filter_map(|(&id, p)| {
                        if !p.omitted && omit.contains(&p.don) {
                            p.omitted = true;
                            Some((id, p.don))
                        } else {
                            None
                        }
                    })
                    .unzip();
                if !tokens.is_empty() {
                    output.call(generation, 6, [0; 3], &tokens)?;
                    // Protect the selected complete picture until its ACK.
                    // Otherwise each following stripe can move the target
                    // again, starving a busy decoder of visible frames.
                    self.queue.commit_reference_only(now, true, &dons);
                }
            }
        }
        Ok(())
    }

    fn feedback(
        &mut self,
        sink: &Sink,
        output: &mut Output,
        control: &SessionControl,
        kind: jint,
        [token, width, height]: [jint; 3],
    ) -> Result<(), ()> {
        let generation = self.config.generation;
        let now = Instant::now();
        match kind {
            1 => {
                self.ready = true;
                self.direct = token == 1;
                while let Some((command, args)) = self.startup.pop_front() {
                    output.call(generation, command, args, &[])?;
                }
            }
            2 | 13 => {
                let Some(picture) = self.pending.remove(&token) else {
                    return Ok(());
                };
                control.decoded(generation);
                remember(
                    &mut self.samples.decoder_us,
                    interval_us(picture.submitted, now),
                );
                if picture.omitted || kind == 13 {
                    if self.queue.retire(picture.don) && picture.burst {
                        self.samples.burst += 1;
                    }
                } else {
                    let slot = Slot {
                        token,
                        discarded: self.discarded.clone(),
                    };
                    self.queue
                        .decoded(picture.don, width as u32, height as u32, slot, now)
                        .map_err(|_| ())?;
                    self.arrivals.insert(token, picture.submitted);
                }
            }
            3 => {
                let commit = self.commits.pop_front().ok_or(())?;
                if commit.serial != token || !self.queue.acknowledge(commit.source, now) {
                    return Err(());
                }
                remember(
                    &mut self.samples.decode_to_commit_us,
                    interval_us(commit.submitted, now),
                );
                remember(
                    &mut self.samples.packet_to_commit_us,
                    interval_us(commit.first_at, now),
                );
                if self.visible && !control.presented(generation) {
                    self.withdraw(output, control, false)?;
                }
            }
            4 => {
                if width != 0 && !self.gate.confirm(token) {
                    return Ok(());
                }
                self.placement = (width != 0).then_some(token);
                if width == 0 {
                    self.visible = false;
                } else if control.presented(generation) {
                    self.visible = true;
                    output.layers.shown(generation);
                    let (w, h) = control.display_size();
                    let draw = !control.cursor_capture().hide_local(true, false);
                    output.call(generation, 8, [w.into(), h.into(), draw.into()], &[])?;
                } else {
                    self.withdraw(output, control, false)?;
                }
            }
            5 => return Err(()),
            14 if self.gate.place(token, width, self.serial) => self.placement = None,
            15 if self.direct && self.config.answer.video.stripes == 1 => {
                self.trace.get_or_insert_with(Box::default);
            }
            16 | 17 if self.visible => {
                if let Some(trace) = self.trace.as_mut() {
                    let ns = (u64::from(width as u32) << 32) | u64::from(height as u32);
                    trace.observe(token, ns, kind == 17, now);
                }
            }
            18 => {
                if let Some(trace) = self.trace.as_mut() {
                    trace.reset();
                }
            }
            19 => self.muted = token != 0,
            20 => {
                // One FIFO range confirmed by the decoder worker. Packets that
                // have entered the codec already left this generation's mailbox.
                let end = width;
                if token <= 0
                    || token >= end
                    || end - token > MAX_UNITS as jint
                    || !self.pending.get(&end).is_some_and(|p| p.restart)
                {
                    return Err(());
                }
                let mut packets = sink.packets.lock().unwrap();
                for id in token..end {
                    packets.take(generation, id).ok_or(())?;
                    let picture = self.pending.remove(&id).ok_or(())?;
                    if !self.queue.skip_before_decode(picture.don) {
                        return Err(());
                    }
                    self.samples.skipped_before_decode += 1;
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn withdraw(
        &mut self,
        output: &mut Output,
        control: &SessionControl,
        explicit: bool,
    ) -> Result<(), ()> {
        self.visible = false;
        self.placement = None;
        self.gate.withdraw(self.serial);
        if output.withdraw(self.config.generation, control)? {
            self.gate.freeze();
        } else if !explicit {
            // A rejected placement is not a grant. before_present must
            // still recheck ownership before any later presentation.
            self.gate.activate(false);
        }
        Ok(())
    }

    fn drain(&mut self, output: &mut Output, control: &SessionControl) -> Result<(), ()> {
        if !self.ready || self.failed || self.gate.frozen() {
            return Ok(());
        }
        let generation = self.config.generation;
        if !self.gate.blocked() && !self.arrivals.is_empty() {
            if control.before_present(generation) {
                while self.commits.len() < 3
                    && let Some(frame) = self.queue.poll(Instant::now())
                {
                    self.serial = self.serial.checked_add(1).ok_or(())?;
                    let mut words = Vec::with_capacity(2 + frame.stripes.len() * 2);
                    words.extend_from_slice(&[self.serial, frame.stripe_height as jint]);
                    let mut submitted = Instant::now();
                    for (row, slot) in frame.stripes {
                        let id = slot.take();
                        submitted = submitted.min(self.arrivals.remove(&id).ok_or(())?);
                        words.extend_from_slice(&[row.into(), id]);
                    }
                    self.commits.push_back(Commit {
                        serial: self.serial,
                        source: frame.source,
                        first_at: frame.first_at,
                        submitted,
                    });
                    output.call(generation, 4, [self.serial, 0, 0], &words)?;
                }
            } else {
                self.gate.wait_for_metadata();
            }
        }
        let mut release = self.discarded.borrow_mut();
        if !release.is_empty() {
            for token in release.iter() {
                self.arrivals.remove(token);
            }
            output.call(generation, 5, [0; 3], &release)?;
            release.clear();
        }
        control.media_backlog(generation, self.queue.backlog(), self.pending.len());
        Ok(())
    }

    fn report(&mut self, output: &mut Output, now: Instant, sink: &Sink) -> Result<(), ()> {
        let samples = &mut self.samples;
        let Some(network) = &samples.network else {
            return Ok(());
        };
        let stats = &self.queue.stats;
        let pending = self.queue.backlog();
        let counts = quality::Counts {
            submitted: stats.submitted,
            decoded: stats.decoded + stats.retired,
            references: stats.retired,
            burst: samples.burst,
        };
        sink.quality.lock().unwrap().record(
            network,
            counts,
            pending,
            self.config.answer.video.stripes,
            now,
        );
        let count = |n: u64| n.min(jint::MAX as u64) as jint;
        let elapsed = samples
            .last
            .map_or(1.0, |t| now.duration_since(t).as_secs_f64().max(0.001));
        let fps = ((stats.commits - samples.accepted) as f64 * 1000.0 / elapsed).round() as jint;
        samples.last = Some(now);
        samples.accepted = stats.commits;
        let lost = network
            .video_network
            .iter()
            .flatten()
            .map(|s| s.lost)
            .sum::<u64>();
        let mut report = [0; 36 + clock::WORDS + 1];
        report[..36].copy_from_slice(&[
            count(network.packets[1]),
            count(lost),
            count(network.rejected.iter().sum()),
            count(
                samples.skipped_before_decode
                    + stats.retired
                    + stats.late
                    + stats.superseded
                    + network.assembly.discarded,
            ),
            percentile(&samples.decode_to_commit_us, 95),
            percentile(&samples.packet_to_commit_us, 50),
            percentile(&samples.packet_to_commit_us, 95),
            percentile(&samples.packet_to_commit_us, 99),
            count(stats.submitted),
            count(stats.decoded),
            count(stats.retired),
            count(stats.late),
            count(stats.superseded),
            count(network.assembly.discarded),
            count(network.packets[0]),
            count(network.retries),
            count(network.malformed),
            count(network.feedback_sent),
            count(network.rejected[0]),
            count(network.rejected[1]),
            count(network.rejected_port.iter().sum()),
            count(network.assembly.pictures),
            count(sink.stalls.load(Ordering::Relaxed)),
            count(network.assembly.skipped),
            count(network.assembly.malformed),
            count(network.assembly.keys),
            count(samples.burst),
            count(samples.peak_pending as u64),
            percentile(&samples.decoder_us, 95),
            percentile(&samples.assembly_us, 95),
            jint::from(sink.priority.get().copied().unwrap_or(false)),
            count(stats.catch_ups),
            count(network.sender_reports[0]),
            count(network.sender_reports[1]),
            count(network.correlated_units[0]),
            count(network.correlated_units[1]),
        ]);
        // Append a relative lifetime after the optional QA clocks. Keep the
        // original indices stable and never send a platform timestamp.
        let end = if let Some(trace) = &self.trace {
            report[36..36 + clock::WORDS].copy_from_slice(&trace.report());
            36 + clock::WORDS
        } else {
            36
        };
        report[end] = network.receive_pauses_until.map_or(0, |until| {
            until.saturating_duration_since(now).as_millis() as jint
        });
        let words = &report[..=end];
        output.call(
            self.config.generation,
            7,
            [fps, count(stats.commits), self.queue.backlog() as jint],
            words,
        )
    }
}

struct Presenter<'a, 'b> {
    control: &'a SessionControl,
    sink: &'a Sink,
    output: Output<'a, 'b>,
    stream: Option<Stream>,
}

impl Presenter<'_, '_> {
    fn configure(&mut self, config: StreamConfig) -> Result<(), ()> {
        if self
            .stream
            .as_ref()
            .is_some_and(|s| s.config.generation >= config.generation)
        {
            return Ok(());
        }
        *self.sink.packets.lock().unwrap() = Packets {
            generation: config.generation,
            ..Packets::default()
        };
        self.sink
            .quality
            .lock()
            .unwrap()
            .begin(config.generation, Instant::now());
        let control_stats = self
            .control
            .video_control_stats(config.generation)
            .unwrap_or_default();
        self.stream = Some(Stream::new(config, control_stats)?);
        Ok(())
    }

    fn apply_notices(&mut self) -> Result<(), ()> {
        if let Some(notices) = self.sink.authority.take() {
            if let Some(through) = notices.hide_through {
                if let Some(s) = self
                    .stream
                    .as_mut()
                    .filter(|s| s.config.generation == through)
                {
                    s.withdraw(&mut self.output, self.control, true)?;
                } else {
                    // Decoder setup may precede the pump's activation notice.
                    // Withdraw any old Android layer even when that stream no
                    // longer exists in the presenter.
                    self.output.withdraw(through, self.control)?;
                }
            }
            if let Some(config) = notices.config {
                self.configure(config)?;
                if let Some(s) = self
                    .stream
                    .as_mut()
                    .filter(|s| s.config.generation == config.generation)
                {
                    s.gate.activate(notices.held);
                }
            }
        }
        if self.sink.input.load(Ordering::Acquire)
            && self.sink.input.swap(false, Ordering::AcqRel)
            && let Some(s) = &self.stream
        {
            s.queue.note_input(Instant::now());
        }
        Ok(())
    }

    fn handle(&mut self, work: Work) -> Result<(), ()> {
        self.apply_notices()?;
        match work {
            Work::Wake => {}
            Work::Tick => {
                if let Some(s) = self.stream.as_mut() {
                    s.gate.tick();
                }
            }
            Work::Event(event, _) => {
                let generation = match &event {
                    MediaEvent::Video(v) => v.generation,
                    MediaEvent::Audio(a) => a.generation,
                    MediaEvent::Stats(stats) => stats.generation,
                    _ => return Ok(()),
                };
                // First packets may beat the event-pump's configuration notice.
                if self
                    .stream
                    .as_ref()
                    .is_none_or(|s| s.config.generation < generation)
                    && let Some(config) = self.control.video_config()
                {
                    self.configure(config)?;
                }
                if let Some(s) = self
                    .stream
                    .as_mut()
                    .filter(|s| !s.failed && !s.gate.frozen() && s.config.generation == generation)
                {
                    s.event(&mut self.output, self.sink, event)?;
                }
            }
            Work::Feedback(generation, kind, args) => {
                if let Some(s) = self
                    .stream
                    .as_mut()
                    .filter(|s| !s.failed && !s.gate.frozen() && s.config.generation == generation)
                {
                    s.feedback(self.sink, &mut self.output, self.control, kind, args)?;
                }
            }
            Work::Stop => return Ok(()),
        }
        if let Some(s) = self.stream.as_mut() {
            s.drain(&mut self.output, self.control)?;
        }
        Ok(())
    }

    fn run(&mut self, rx: &Receiver<Work>) {
        while !self.sink.stopped.load(Ordering::Acquire) {
            let now = Instant::now();
            let timeout = self
                .stream
                .as_ref()
                .filter(|s| s.ready && !s.failed && !s.gate.blocked() && s.commits.len() < 3)
                .and_then(|s| s.queue.deadline(now))
                .map_or(Duration::from_secs(2), |t| t.saturating_duration_since(now));
            let work = match rx.recv_timeout(timeout) {
                Ok(Work::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(work) => {
                    self.sink.queued.fetch_sub(work.bytes(), Ordering::AcqRel);
                    work
                }
                Err(RecvTimeoutError::Timeout) => Work::Tick,
            };
            let result = self.handle(work);
            // A dropped packet may belong to a future generation whose
            // activation has not reached this thread yet. Keep that marker.
            let overflow = self.sink.overflow.load(Ordering::Acquire);
            if overflow != 0
                && self
                    .stream
                    .as_ref()
                    .is_some_and(|s| s.config.generation >= overflow)
            {
                let _ = self.sink.overflow.compare_exchange(
                    overflow,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            } else if result.is_ok() {
                continue;
            }
            if self.output.env.exception_check().unwrap_or(true) {
                // An uncaught callback exception poisons this JNI environment.
                // Never continue posting into a partially destroyed Activity.
                let _ = self.output.env.exception_clear();
                self.control.disconnect();
                break;
            }
            if let Some(s) = self.stream.as_mut() {
                let generation = s.config.generation;
                if s.failed || s.gate.frozen() || result.is_ok() && overflow != generation {
                    continue;
                }
                s.failed = true;
                self.control.video_interrupted(generation);
                s.queue.hold();
                *self.sink.packets.lock().unwrap() = Packets::default();
                let _ = self.output.call(generation, 10, [0; 3], &[]);
                if result.is_ok() && s.visible {
                    let _ = self.control.video_queue_overflow(generation);
                } else {
                    let _ = self.control.decoder_failed(generation);
                }
            } else {
                self.control.disconnect();
                break;
            }
        }
    }
}

fn sink(id: jlong, epoch: jint) -> Option<Arc<Sink>> {
    connection(id, epoch)?.media.clone()
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_feedback(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    generation: jlong,
    kind: jint,
    token: jint,
    first: jint,
    second: jint,
) {
    if let Some(sink) = sink(id, epoch) {
        let work = Work::Feedback(generation as u64, kind, [token, first, second]);
        if (15..=18).contains(&kind) {
            // Optional timestamps never trigger pressure recovery.
            let _ = sink.send.try_send(work);
        } else {
            sink.post(generation as u64, work);
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_fill(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    generation: jlong,
    token: jint,
    target: JByteBuffer,
    completed_audio: jint,
) -> jint {
    jni_result(env, "Invalid codec input", |env| {
        let Some(sink) = sink(id, epoch) else {
            return Ok(0);
        };
        let generation = generation as u64;
        if target.is_null() {
            sink.packets.lock().unwrap().take(generation, token);
            return Ok(0);
        }
        let capacity = env.get_direct_buffer_capacity(&target).map_err(|_| ())?;
        let address = env.get_direct_buffer_address(&target).map_err(|_| ())?;
        let copy = |packet: &[u8]| {
            if capacity < packet.len() {
                return -1;
            }
            // SAFETY: Kotlin passes an exclusively owned, writable and
            // cleared codec input buffer. JNI supplied the destination
            // capacity. The independent source stays live until return.
            unsafe {
                std::ptr::copy_nonoverlapping(packet.as_ptr(), address, packet.len());
            }
            packet.len() as jint
        };
        if token < 0 {
            let mut units = sink.packets.lock().unwrap();
            return Ok(units
                .audio(generation, token, completed_audio)
                .map_or(0, copy));
        }
        // Never keep the mailbox locked while copying a large picture.
        let packet = sink.packets.lock().unwrap().take(generation, token);
        Ok(packet.as_deref().map_or(0, copy))
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_adaptiveLevel(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    generation: jlong,
    original: jlong,
) -> jint {
    jni_result(env, "Invalid automatic display", |_| {
        let Some(c) = connection(id, epoch) else {
            return Ok(-1);
        };
        let Some(sink) = c.media.as_ref() else {
            return Ok(-1);
        };
        let Some(config) = c.control.video_config() else {
            return Ok(-1);
        };
        if config.generation != generation as u64 || original <= 0 {
            return Ok(-1);
        }
        let video = config.answer.video;
        let base = ard_core::hp_control::DisplayRequest::new(
            (original >> 24) as u32,
            ((original >> 8) & 65535) as u32,
            original as u8,
        );
        let level = sink.quality.lock().unwrap().consider(
            config.generation,
            base,
            (video.width, video.height),
            Instant::now(),
            |request| c.control.resize_display(request).is_ok(),
        );
        Ok(level.into())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_resize(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    width: jint,
    height: jint,
    scale: jint,
) -> jboolean {
    let Some(c) = connection(id, epoch) else {
        return 0;
    };
    let Ok(scale) = scale.try_into() else {
        return 0;
    };
    (width > 0
        && height > 0
        && c.control
            .resize_virtual(width as u32, height as u32, scale)
            .is_ok())
    .into()
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_videoVisible(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    visible: jboolean,
) {
    if let Some(c) = connection(id, epoch) {
        if let Some(sink) = c.media.as_ref() {
            sink.foreground.store(visible != 0, Ordering::Release);
        }
        let _ = c.control.video_visible(visible != 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_respects_platform_availability_and_never_rewrites_an_explicit_choice() {
        use VideoCodec::{H264, Hevc};
        assert_eq!(select("auto", 0), None);
        assert_eq!(select("auto", 1), Some((H264, false)));
        assert_eq!(select("auto", 2), Some((Hevc, false)));
        assert_eq!(select("auto", 3), Some((H264, false)));
        assert_eq!(select("auto", 7), Some((Hevc, true)));
        assert_eq!(select("h264", 2), None);
        assert_eq!(select("hevc", 1), None);
        assert_eq!(select("hevc", 7), Some((Hevc, false)));
        assert_eq!(select("h264", 7), Some((H264, false)));
        assert_eq!(select("auto", 11), Some((H264, false)));
        assert_eq!(select("other", 7), None);
    }

    #[test]
    fn codec_packets_are_typed_bounded_and_single_consumer() {
        let mut p = Packets {
            generation: 2,
            ..Default::default()
        };
        assert!(p.put(0, vec![1]).is_err());
        assert!(p.put(2, vec![]).is_err());
        assert!(p.put(-1, vec![1]).is_ok());
        assert!(p.put(1, vec![2, 3]).is_ok());
        assert!(p.put(1, vec![3, 4]).is_err());
        assert_eq!(p.take(1, 1), None);
        assert_eq!(p.take(2, 1), Some(vec![2, 3]));
        assert_eq!(p.take(2, 1), None);
        assert_eq!(p.bytes, 1);
        assert_eq!(p.take(2, -1), Some(vec![1]));
        assert_eq!(p.bytes, 0);
        for i in 1..=MAX_UNITS {
            p.put(i as jint, vec![1]).unwrap();
        }
        assert!(p.put(-1, vec![5]).is_err());
    }

    #[test]
    fn audio_retries_only_unconfirmed_units_without_touching_video_or_other_generations() {
        let mut packets = Packets {
            generation: 9,
            ..Default::default()
        };
        packets.put(1, vec![88]).unwrap();
        for token in 1..=5 {
            packets.put(-token, vec![token as u8; 2]).unwrap();
        }
        assert_eq!(packets.audio(9, -1, 0), Some(&[1, 1][..]));
        assert_eq!(packets.audio(9, -2, 0), Some(&[2, 2][..]));
        assert_eq!(packets.audio(9, -1, 0), Some(&[1, 1][..]));
        assert_eq!(packets.audio(9, -2, -2), None);
        assert_eq!(packets.audio(8, -5, -4), None);
        assert_eq!(packets.audio(9, -6, -5), None);
        assert_eq!(packets.audio(9, 1, 0), None);
        assert_eq!(packets.bytes, 11);
        assert_eq!(packets.audio(9, -3, -1), Some(&[3, 3][..]));
        assert_eq!(packets.audio(9, -1, 0), None);
        assert_eq!(packets.audio(9, -2, -1), Some(&[2, 2][..]));
        assert_eq!(packets.audio(9, -5, -3), Some(&[5, 5][..]));
        assert_eq!(packets.bytes, 5);
        assert_eq!(packets.take(9, 1), Some(vec![88]));
        assert_eq!(packets.take(9, -4), Some(vec![4, 4]));
        assert_eq!(packets.take(9, -5), Some(vec![5, 5]));
        assert_eq!(packets.bytes, 0);
    }

    #[test]
    fn superseded_tokens_return_exactly_once() {
        let discarded = Rc::new(RefCell::new(Vec::new()));
        let slot = |token| Slot {
            token,
            discarded: discarded.clone(),
        };
        drop(slot(1));
        assert_eq!(slot(2).take(), 2);
        assert_eq!(&*discarded.borrow(), &[1]);
    }
}
