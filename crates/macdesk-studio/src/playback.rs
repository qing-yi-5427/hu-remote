//! Session-owned Windows video worker. Network delivery never blocks on the
//! GPU or a window message. Supersession and capture timing are shared with
//! Android. The window never sees a video buffer or calls into CUDA.

use crate::native_video::{BATCH, GpuDecoder, Layer, Output, Position, VideoSurface};
use ard_core::{
    MediaDelivery, SessionControl,
    hp_media::{CaptureQueue, CaptureStats, MediaEvent, MediaStamp, StreamConfig, VideoPicture},
};
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

const MAX_INPUT: usize = 128;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Presented {
    pub stream: StreamConfig,
    pub source: i64,
    pub first_at: Instant,
    pub stamp: MediaStamp,
    pub shown_at: Instant,
    pub queue: CaptureStats,
    pub waiting: usize,
}

pub enum Notice {
    Waiting(&'static str),
    Presented(Presented),
    Failed {
        generation: u64,
        detail: &'static str,
    },
}

pub type Observer = Arc<dyn Fn(Notice) + Send + Sync>;

#[derive(Default)]
struct Pending {
    stop: bool,
    dirty: bool,
    input: Option<Instant>,
    position: Option<Position>,
    pictures: VecDeque<VideoPicture>,
    bytes: usize,
    overflow: Option<u64>,
}

#[derive(Default)]
struct Inbox {
    pending: Mutex<Pending>,
    wake: Condvar,
}

#[derive(Clone, Default)]
pub struct VideoInput(Arc<Inbox>);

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
            if pending.stop || pending.overflow == Some(picture.generation) {
                return;
            }
            if pending
                .pictures
                .back()
                .is_some_and(|p| p.generation != picture.generation)
            {
                pending.pictures.clear();
                pending.bytes = 0;
            }
            if pending.pictures.len() >= MAX_INPUT || picture.data.len() > MAX_BYTES - pending.bytes
            {
                // Never skip an arbitrary inter-coded picture then continue
                // decoding a corrupted chain. Ask for a fresh generation.
                pending.overflow = Some(picture.generation);
                pending.pictures.clear();
                pending.bytes = 0;
            } else {
                pending.bytes += picture.data.len();
                pending.pictures.push_back(picture);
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
        observe: Observer,
    ) -> io::Result<Playback> {
        let inbox = self.0.clone();
        let worker = thread::Builder::new()
            .name("hu-video".into())
            .spawn(move || {
                run(inbox, control, surface, wide, observe);
            })?;
        Ok(Playback {
            input: self,
            worker: Some(worker),
        })
    }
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
        self.input.0.pending.lock().unwrap().stop = true;
        self.input.0.wake.notify_one();
    }

    /// For a test harness or session owner outside the UI event loop.
    pub fn finish(mut self) -> thread::Result<()> {
        self.cancel();
        self.worker.take().unwrap().join()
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
    gpu: GpuDecoder,
    attached: bool,
    waiting_for: Option<&'static str>,
    prepared: Option<Presented>,
}

impl Stream {
    fn open(config: StreamConfig, surface: &VideoSurface, wide: bool) -> Result<Self> {
        let queue = CaptureQueue::new(config).map_err(|_| "invalid negotiated geometry")?;
        let gpu = GpuDecoder::new(surface, config, wide)?;
        Ok(Self {
            config,
            queue,
            gpu,
            attached: false,
            waiting_for: None,
            prepared: None,
        })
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
                self.waiting_for = None;
                observe(Notice::Presented(present));
            } else {
                // A hold / replacement can arrive during the driver call.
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
        waiting: usize,
        observe: &Observer,
    ) -> Result<()> {
        if dirty && (self.prepared.is_some() || self.attached) {
            self.publish(control, position, true, observe)?;
        }
        while let Some(mut frame) = self.queue.poll(Instant::now()) {
            if !frame.complete {
                return Err("incomplete first video frame");
            }
            if self.attached && !control.before_present(frame.generation) {
                self.gpu.place(None)?;
                self.attached = false;
            }
            self.gpu.commit(frame.stripe_height, &mut frame.stripes)?;
            let committed = Instant::now();
            if !self.queue.acknowledge(frame.source, committed) {
                return Err("out-of-order GPU commit");
            }
            self.prepared = Some(Presented {
                stream: self.config,
                source: frame.source,
                first_at: frame.first_at,
                stamp: frame.stamp,
                shown_at: committed,
                queue: self.queue.stats,
                waiting,
            });
            self.publish(control, position, false, observe)?;
        }
        control.media_backlog(self.config.generation, self.queue.backlog() + waiting, 0);
        Ok(())
    }
}

fn run(
    inbox: Arc<Inbox>,
    control: SessionControl,
    surface: VideoSurface,
    wide: bool,
    observe: Observer,
) {
    let mut batch = Vec::with_capacity(BATCH);
    let mut failed = None;
    let mut position = None;
    let mut stream: Option<Stream> = None;
    loop {
        batch.clear();
        let now = Instant::now();
        let timeout = stream
            .as_ref()
            .and_then(|s| s.queue.deadline(now))
            .map_or(Duration::from_millis(250), |at| {
                at.saturating_duration_since(now)
            });
        let wait = || {
            let state = inbox.pending.lock().unwrap();
            inbox
                .wake
                .wait_timeout_while(state, timeout, |s| {
                    !s.stop && !s.dirty && s.pictures.is_empty() && s.overflow.is_none()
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
        let overflow = pending.overflow.take();
        let input = pending.input.take();
        while batch.len() < BATCH {
            let Some(picture) = pending.pictures.pop_front() else {
                break;
            };
            pending.bytes -= picture.data.len();
            batch.push(picture);
        }
        let waiting = pending.pictures.len();
        drop(pending);
        let Some(config) = control.video_config() else {
            stream = None;
            continue;
        };
        let generation = config.generation;
        if failed == Some(generation) {
            continue;
        }
        batch.retain(|p| p.generation == generation);
        let result = (|| {
            if overflow == Some(generation) {
                return Err("GPU input queue overflow");
            }
            if stream
                .as_ref()
                .is_none_or(|s| s.config.generation != generation)
            {
                // Destruction pops the old CUDA context. Do this before
                // creating the new context on this same worker thread.
                drop(stream.take());
                stream = Some(Stream::open(config, &surface, wide)?);
            }
            let active = stream.as_mut().unwrap();
            if let Some(input) = input {
                active.queue.note_input(input);
            }
            if !batch.is_empty() {
                active.decode(&control, &batch)?;
            }
            active.pump(&control, position.as_ref(), dirty, waiting, &observe)
        })();
        if let Err(detail) = result {
            stream = None;
            failed = Some(generation);
            observe(Notice::Failed { generation, detail });
            let _ = control.decoder_failed(generation);
        }
    }
}
