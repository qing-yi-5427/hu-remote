//! Native HP sound. One worker per active session owns the decoder, PCM
//! reserve and WASAPI apartment. Packet callbacks never call FFmpeg or COM.

mod decoder;
mod deferral;
mod device;
mod endpoint;
#[cfg(feature = "qa")]
mod low_water;
mod playout;
mod preparation;
#[cfg(feature = "qa")]
mod terminal;
#[cfg(feature = "qa")]
mod trace;
#[cfg(feature = "qa")]
mod trim;

use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ard_core::hp_media::{AUDIO_SAMPLES, AudioFrame, ControlTiming, MediaStamp};

use decoder::Decoder;
use device::{Apartment, Device, Signal, Standby, Wake};
use playout::{Playout, gain};

type Stereo = [f32; 2];
const MAX_FRAMES: usize = 25;
const RETRY: Duration = Duration::from_millis(500);
const SILENCE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    Library,
    Abi,
    Decoder,
    Device(i32),
    DeviceTimeout,
    ShutdownTimeout,
    WorkerPanicked,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct AudioDiagnostics {
    pub generation: Option<u64>,
    pub received: u64,
    pub rejected: u64,
    pub queue_drops: u64,
    pub decoded: u64,
    pub decode_errors: u64,
    pub concealed: u64,
    pub unavailable: u64,
    pub underflows: u64,
    pub dropped_samples: u64,
    pub queued_samples: usize,
    pub reserve_samples: usize,
    pub played_samples: u64,
    pub rendered_samples: u64,
    pub silent_samples: u64,
    pub device_buffer_samples: u32,
    pub device_padding_samples: u32,
    pub device_position_samples: u64,
    #[cfg(feature = "qa")]
    pub device_elapsed_us: u64,
    #[cfg(feature = "qa")]
    pub(crate) trim: Option<trim::Counts>,
    pub wait: deferral::WaitStats,
    #[cfg(feature = "qa")]
    pub startup: preparation::Startup,
    pub device_starts: u64,
    pub errors: u64,
    pub last_error: Option<AudioError>,
    pub active: bool,
    pub muted: bool,
    pub volume: f32,
    /// Positive when the picture trails the sound. Requires SRs on both streams.
    pub av_skew_us: Option<i64>,
    #[cfg(feature = "qa")]
    pub estimated_video_skew_us: Option<i64>,
}

struct Inbox {
    generation: Option<u64>,
    input: VecDeque<AudioFrame>,
    shown: Option<(MediaStamp, Instant)>,
    warm_output: bool,
    received: u64,
    rejected: u64,
    dropped: u64,
    #[cfg(feature = "qa")]
    boundary: terminal::Boundary,
    stats: AudioDiagnostics,
}

impl Default for Inbox {
    fn default() -> Self {
        Self {
            generation: None,
            input: VecDeque::with_capacity(MAX_FRAMES),
            shown: None,
            warm_output: false,
            received: 0,
            rejected: 0,
            dropped: 0,
            #[cfg(feature = "qa")]
            boundary: terminal::Boundary::default(),
            stats: AudioDiagnostics::default(),
        }
    }
}

struct Shared {
    control_timing: Option<ControlTiming>,
    inbox: Mutex<Inbox>,
    revision: AtomicU64,
    closing: AtomicBool,
    muted: AtomicBool,
    // QA must exercise real decoding and device clocks without emitting sound.
    force_silence: bool,
    volume: AtomicU32,
    wake: Signal,
}

impl Shared {
    fn change(&self, inbox: &mut Inbox, generation: Option<u64>) {
        #[cfg(feature = "qa")]
        if self.control_timing.is_some() {
            inbox.changing(
                generation,
                self.revision.load(Ordering::Acquire),
                self.closing.load(Ordering::Acquire),
            );
        }
        inbox.generation = generation;
        inbox.input.clear();
        inbox.shown = None;
        inbox.warm_output = false;
        inbox.stats.active = false;
        if !self.closing.load(Ordering::Acquire) {
            inbox.stats.last_error = None;
        }
        inbox.stats.av_skew_us = None;
        #[cfg(feature = "qa")]
        {
            inbox.stats.estimated_video_skew_us = None;
        }
        inbox.stats.queued_samples = 0;
        self.revision.fetch_add(1, Ordering::Release);
    }

    fn silent(&self) -> bool {
        self.force_silence || self.muted.load(Ordering::Acquire)
    }

    fn level(&self) -> f32 {
        if self.silent() {
            0.0
        } else {
            f32::from_bits(self.volume.load(Ordering::Acquire))
        }
    }

    fn current(&self, revision: u64) -> bool {
        !self.closing.load(Ordering::Acquire) && self.revision.load(Ordering::Acquire) == revision
    }
}

pub struct WindowsAudio {
    shared: Arc<Shared>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl WindowsAudio {
    /// Decoder and mixer start only on authorized audio, never on a setting change.
    pub fn new(muted: bool, volume: f32) -> io::Result<Self> {
        let probe = cfg!(feature = "qa") && std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some();
        Self::open(muted, volume, probe)
    }

    fn open(muted: bool, volume: f32, force_silence: bool) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            control_timing: (cfg!(feature = "qa")
                && force_silence
                && std::env::var("HU_QA_AUDIO_TIMING").as_deref() == Ok("1")
                && std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some())
            .then(ControlTiming::default),
            inbox: Mutex::new(Inbox::default()),
            revision: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            muted: AtomicBool::new(muted),
            force_silence,
            volume: AtomicU32::new(gain(volume).to_bits()),
            wake: Signal::new().map_err(io::Error::other)?,
        });
        let audio = shared.clone();
        let join = thread::Builder::new()
            .name("hu-audio".into())
            .spawn(move || {
                if let Err(err) = run(&audio) {
                    let mut inbox = audio.inbox.lock().unwrap();
                    inbox.stats.errors += 1;
                    inbox.stats.last_error = Some(err);
                    inbox.stats.active = false;
                    audio.closing.store(true, Ordering::Release);
                }
            })?;
        Ok(Self {
            shared,
            join: Mutex::new(Some(join)),
        })
    }

    /// Only enabled in QA when the caller opted into per-connection timing.
    pub fn control_timing(&self) -> Option<ControlTiming> {
        self.shared.control_timing.clone()
    }

    pub fn submit(&self, frame: AudioFrame) -> bool {
        let mut inbox = self.shared.inbox.lock().unwrap();
        if self.shared.closing.load(Ordering::Acquire) {
            return false;
        }
        if frame.generation == 0 || inbox.generation.is_some_and(|g| g > frame.generation) {
            inbox.rejected += 1;
            return false;
        }
        if inbox.generation != Some(frame.generation) {
            self.shared.change(&mut inbox, Some(frame.generation));
        }
        // The transport still accounts for authenticated packets. Do not wake
        // the worker, retain audio or build a backlog to play when unmuted.
        if self.shared.muted.load(Ordering::Acquire) {
            return true;
        }
        if inbox.input.len() == MAX_FRAMES {
            inbox.input.pop_front();
            inbox.dropped += 1;
        }
        let notify = inbox.input.is_empty();
        inbox.received += 1;
        inbox.input.push_back(frame);
        drop(inbox);
        if notify {
            self.shared.wake.set();
        }
        true
    }

    pub fn shown(&self, generation: u64, stamp: MediaStamp, at: Instant, early_audio: bool) {
        let mut inbox = self.shared.inbox.lock().unwrap();
        if self.shared.closing.load(Ordering::Acquire)
            || generation == 0
            || inbox.generation.is_some_and(|g| g > generation)
        {
            return;
        }
        if inbox.generation != Some(generation) {
            self.shared.change(&mut inbox, Some(generation));
            inbox.warm_output = early_audio && !self.shared.muted.load(Ordering::Acquire);
            self.shared.wake.set();
        }
        inbox.shown = Some((stamp, at));
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(gain(volume).to_bits(), Ordering::Release);
    }

    pub fn set_muted(&self, muted: bool) {
        let mut inbox = self.shared.inbox.lock().unwrap();
        let was_muted = self.shared.muted.swap(muted, Ordering::AcqRel);
        if !muted || was_muted {
            return;
        }
        // Invalidate in-flight PCM before an immediate unmute. A fresh packet
        // resumes this generation without waiting for another video refresh.
        let generation = inbox.generation;
        self.shared.change(&mut inbox, generation);
        drop(inbox);
        self.shared.wake.set();
    }

    /// Disconnect, abandon a display, or hold during renegotiation. Pending
    /// old media is never played after a generation change has been processed.
    pub fn reset(&self) {
        self.shared
            .change(&mut self.shared.inbox.lock().unwrap(), None);
        self.shared.wake.set();
    }

    /// Permanently stop this session, even if a delivery callback still owns
    /// an Arc. Concurrent callers wait for the same bounded teardown. Never
    /// wait while holding the input lock used by the audio worker.
    pub fn shutdown(&self) {
        let mut lifecycle = self
            .join
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(join) = lifecycle.take() else {
            return;
        };
        self.shared.closing.store(true, Ordering::Release);
        {
            let mut inbox = self
                .shared
                .inbox
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.shared.change(&mut inbox, None);
            inbox.stats.device_padding_samples = 0;
            inbox.stats.device_buffer_samples = 0;
        }
        self.shared.wake.set();
        if join.thread().id() == thread::current().id() {
            return;
        }
        // A faulty endpoint driver must not keep the viewer alive.
        let deadline = Instant::now() + Duration::from_millis(150);
        while !join.is_finished() && Instant::now() < deadline {
            thread::park_timeout(Duration::from_millis(1));
        }
        let error = if !join.is_finished() {
            Some(AudioError::ShutdownTimeout)
        } else if join.join().is_err() {
            Some(AudioError::WorkerPanicked)
        } else {
            None
        };
        if let Some(error) = error {
            let mut inbox = self
                .shared
                .inbox
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inbox.stats.errors += 1;
            inbox.stats.last_error = Some(error);
        }
    }

    pub fn stats(&self) -> AudioDiagnostics {
        let inbox = self.shared.inbox.lock().unwrap();
        AudioDiagnostics {
            generation: inbox.generation,
            received: inbox.received,
            rejected: inbox.rejected,
            queue_drops: inbox.dropped,
            muted: self.shared.silent(),
            volume: f32::from_bits(self.shared.volume.load(Ordering::Acquire)),
            ..inbox.stats
        }
    }
}

impl Drop for WindowsAudio {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Playback {
    decoder: Option<Decoder>,
    device: Option<Device>,
    standby: Option<Standby>,
    pcm: Playout,
    stats: AudioDiagnostics,
    retry: Instant,
    last_input: Instant,
}

impl Playback {
    fn close_output(&mut self) {
        self.device = None;
        self.standby = None;
        self.stats.active = false;
        self.stats.device_buffer_samples = 0;
        self.stats.device_padding_samples = 0;
        self.stats.device_position_samples = 0;
        #[cfg(feature = "qa")]
        {
            self.stats.device_elapsed_us = 0;
        }
    }

    fn reset(&mut self) {
        self.close_output();
        self.decoder = None;
        self.pcm.reset();
        self.stats.last_error = None;
        self.retry = Instant::now();
    }

    fn fail(&mut self, err: AudioError) {
        self.reset();
        self.stats.errors += 1;
        self.stats.last_error = Some(err);
        self.retry += RETRY;
    }

    fn input(&mut self, frame: AudioFrame) {
        self.last_input = Instant::now();
        if self.last_input < self.retry {
            self.stats.unavailable += 1;
            return;
        }
        if self.decoder.is_none() {
            #[cfg(feature = "qa")]
            let decoder_open = {
                if self.stats.device_starts != 0 && self.standby.is_none() {
                    self.stats.startup = preparation::Startup::default();
                }
                Instant::now()
            };
            match Decoder::open() {
                Ok(decoder) => {
                    self.decoder = Some(decoder);
                    #[cfg(feature = "qa")]
                    {
                        self.stats.startup.decoder_us = decoder_open.elapsed().as_micros() as u64;
                    }
                }
                Err(err) => {
                    self.fail(err);
                    self.stats.unavailable += 1;
                    return;
                }
            }
        }
        self.pcm.observe_arrival(frame.arrivals);
        let missing = frame.conceal_samples() / AUDIO_SAMPLES;
        self.pcm.conceal(missing);
        self.stats.concealed += missing as u64;
        let mut pcm = [[0.0; 2]; AUDIO_SAMPLES];
        let good = self.decoder.as_mut().unwrap().decode(&frame.data, &mut pcm);
        if good {
            self.pcm.write(&pcm, Some(frame.stamp));
            self.stats.decoded += 1;
        } else {
            self.stats.decode_errors += 1;
        }
        #[cfg(feature = "qa")]
        if let Some(trial) = &mut self.pcm.trial {
            trial.meter.arrival(frame.first_at, good && frame.lost == 0);
        }
        if self.device.is_none() {
            self.open_device();
        }
    }

    fn open_device(&mut self) {
        match Device::open(
            self.standby.take(),
            #[cfg(feature = "qa")]
            &mut self.stats.startup,
        ) {
            Ok(device) => {
                self.device = Some(device);
                self.stats.device_starts += 1;
                self.stats.active = true;
                self.stats.last_error = None;
            }
            Err(error) => self.fail(error.into()),
        }
    }

    fn follow_output(&mut self, wake: Wake) -> Wake {
        if !self
            .device
            .as_ref()
            .and_then(|d| d.output.as_ref())
            .is_some_and(endpoint::DefaultOutput::changed)
        {
            return wake;
        }
        // Stop the old endpoint before opening the current default. The AAC
        // stream and PCM not yet submitted to WASAPI remain in order.
        self.close_output();
        self.pcm.reset_clock();
        self.open_device();
        // Never treat a pending event on the old handle as a new pull.
        Wake::Control
    }
}

fn run(shared: &Shared) -> Result<(), AudioError> {
    let _com = Apartment::enter()?;
    #[cfg(feature = "qa")]
    let mut trace = trace::Trace::open(shared.control_timing.clone());
    let mut playback = Playback {
        decoder: None,
        device: None,
        standby: None,
        pcm: Playout::default(),
        stats: AudioDiagnostics::default(),
        retry: Instant::now(),
        last_input: Instant::now(),
    };
    #[cfg(feature = "qa")]
    if trace.is_some() && shared.silent() && std::env::var("HU_QA_AUDIO_TRIM").as_deref() == Ok("1")
    {
        playback.pcm.trial = Some(trim::Trial::new());
    }
    #[cfg(feature = "qa")]
    let mut prepared = {
        let now = Instant::now();
        let ready = preparation::Prepared::new();
        if ready.is_some() {
            playback.stats.startup.prepare_us = now.elapsed().as_micros() as u64;
        }
        ready
    };
    let mut batch = VecDeque::with_capacity(MAX_FRAMES);
    let mut revision = 0;
    let mut awaiting_audio = false;
    while !shared.closing.load(Ordering::Acquire) {
        let timeout = if awaiting_audio {
            // One AAC interval. The normal first packet wakes us immediately.
            10
        } else if playback.device.is_some() {
            500
        } else if playback.standby.is_some() {
            250
        } else {
            u32::MAX
        };
        let wake = shared.wake.wait(playback.device.as_ref(), timeout)?;
        if shared.closing.load(Ordering::Acquire) {
            break;
        }
        let (next, shown, warm_output) = {
            let mut inbox = shared.inbox.lock().unwrap();
            let next = shared.revision.load(Ordering::Acquire);
            #[cfg(feature = "qa")]
            if let Some(t) = &mut trace {
                // The shutdown owner may have cleared the inbox while we
                // waited for its lock. Do not reset the live ring to the
                // shutdown revision before recording it.
                if shared.closing.load(Ordering::Acquire) {
                    break;
                }
                if next != revision {
                    t.reset(next, inbox.generation);
                }
            }
            std::mem::swap(&mut batch, &mut inbox.input);
            (
                next,
                inbox.shown.take(),
                std::mem::take(&mut inbox.warm_output),
            )
        };
        if next != revision {
            revision = next;
            playback.reset();
            awaiting_audio = warm_output && batch.is_empty();
        } else if std::mem::take(&mut awaiting_audio)
            && matches!(wake, Wake::Timeout)
            && batch.is_empty()
            && shared.current(revision)
        {
            // The stream carried audio before reveal, but a first burst
            // is late. Overlap shared-mode initialization with the gap.
            // Start only after actual authorized input, never on a timer.
            #[cfg(feature = "qa")]
            if playback.stats.device_starts != 0 {
                playback.stats.startup = preparation::Startup::default();
            }
            playback.standby = Standby::prepare(
                #[cfg(feature = "qa")]
                &mut playback.stats.startup,
            )
            .ok();
        } else if batch.is_empty() {
            playback.standby = None;
        }
        #[cfg(feature = "qa")]
        if let Some(trial) = &mut playback.pcm.trial
            && (!shared.silent() || !trace.as_ref().is_some_and(trace::Trace::recording))
        {
            trial.stop();
        }
        if let Some((stamp, at)) = shown {
            playback.pcm.shown(stamp, at);
            #[cfg(feature = "qa")]
            if let Some(t) = &mut trace {
                t.shown(stamp, at, &playback);
            }
        }
        #[cfg(feature = "qa")]
        let mut left = batch.len();
        for frame in batch.drain(..) {
            if !shared.current(revision) {
                #[cfg(feature = "qa")]
                if let Some(t) = &mut trace {
                    t.abandon(left, shared.closing.load(Ordering::Acquire));
                }
                break;
            }
            #[cfg(feature = "qa")]
            if let Some(t) = &mut trace {
                left -= 1;
                t.packet(&frame, &playback);
            }
            playback.input(frame);
            #[cfg(feature = "qa")]
            drop(prepared.take());
        }
        if !shared.current(revision) {
            continue;
        }
        let now = Instant::now();
        let wake = playback.follow_output(wake);
        let render = matches!(wake, Wake::Render)
            || playback
                .device
                .as_ref()
                .is_some_and(|d| d.deadline().is_some());
        if let Some(device) = &mut playback.device {
            if now.duration_since(playback.last_input) > SILENCE_LIMIT {
                playback.reset();
            } else if render {
                if let Err(e) =
                    device.render(wake, &mut playback.pcm, shared.level(), &mut playback.stats)
                {
                    playback.fail(e.into());
                }
            } else if now.duration_since(device.last_event) > Duration::from_secs(1) {
                playback.fail(AudioError::DeviceTimeout);
            }
        }
        playback.pcm.stats(now, &mut playback.stats);
        #[cfg(feature = "qa")]
        if render && let Some(t) = &mut trace {
            t.render(wake, now, &playback.stats);
        }
        let mut inbox = shared.inbox.lock().unwrap();
        if shared.current(revision) {
            inbox.stats = playback.stats;
        }
    }
    #[cfg(feature = "qa")]
    if let Some(t) = &mut trace {
        // No more dispatch or render can occur on this worker. The inbox
        // lock serializes a submit that passed its gate just before close.
        let cut = {
            let mut inbox = shared.inbox.lock().unwrap();
            inbox.freeze(shared.revision.load(Ordering::Acquire))
        };
        t.finish(cut, &playback);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
