//! The RFB writer is the sole control-plane owner. UDP callbacks never take
//! the writer lock or wait for a decoder. Tick samples their atomic counters.
use super::{Route, Signal, VideoOutcome, publish_video};
use crate::{
    Error, Event, StudioEvent,
    hp_control::{
        Action, Config, Failure, GateAction, HpSession, Input, State, virtual_display_message,
    },
    hp_cursor::{Capture, CursorPolicy},
    hp_media::{AnswerPending, MediaSession, MediaWorker},
    protocol::{self, PointerState},
    session::Shared,
    wire::Outbound,
};
use std::{
    net::TcpStream,
    sync::{Mutex, atomic::Ordering},
    time::Instant,
};

type Writer = Mutex<Outbound<TcpStream>>;
pub(crate) struct Driver<'a> {
    shared: &'a Shared,
    writer: &'a Writer,
    route: &'a Route,
    hp: Option<HpSession>,
    media: Option<MediaWorker>,
    committed: Option<u64>,
    restore_control: bool,
    cursor: CursorPolicy,
    configured_cursor: Capture,
    last_pictures: u64,
    last_packets: [u64; 2],
    last_load: Instant,
}

impl<'a> Driver<'a> {
    pub fn start(shared: &'a Shared, writer: &'a Writer, route: &'a Route) -> Result<Self, Error> {
        // An HP route is created only for a requested virtual display.
        // Its startup gate can temporarily force observation while the
        // user's intended mode remains interactive.
        let cursor = CursorPolicy::new(
            true,
            route.options.as_ref().is_some_and(|opts| opts.local_cursor),
            shared.advanced.view_only.get(),
        );
        let mut driver = Self {
            shared,
            writer,
            route,
            hp: None,
            media: None,
            committed: None,
            restore_control: route.needs_observe(),
            configured_cursor: cursor.offer(),
            cursor,
            last_pictures: 0,
            last_packets: [0; 2],
            last_load: Instant::now(),
        };
        if let Some(opts) = &route.options {
            let mut cfg = Config::for_display(opts.codec, route.request, opts.avc_layout);
            cfg.capture_without_cursor = driver.configured_cursor.without_cursor;
            cfg.capture_on_virtual_display = driver.configured_cursor.on_virtual_display;
            cfg.auto_hevc_fallback = opts.auto_hevc_fallback;
            cfg.allow_stripe_fallback &= opts.allow_stripe_fallback;
            driver.hp = Some(HpSession::new(cfg, route.now()));
            if route.media_only {
                driver.feed(Input::InitialDisplayReady(false))?;
            }
            driver.bind()?;
            opts.wait_for_decoder();
            driver.feed(Input::Encrypted)?;
        }
        Ok(driver)
    }

    fn bind(&mut self) -> Result<(), Error> {
        self.media.take();
        self.committed = None;
        let opts = self.route.options.as_ref().ok_or(Error::Closed)?;
        let (local, peer) = self.shared.media_addresses()?;
        self.media = Some(MediaWorker::start(
            MediaSession::bind(local, peer)?.with_feedback_gate(&self.route.feedback),
            self.route.progress.callback(opts.deliver.clone()),
        )?);
        self.feed(Input::MediaReady)
    }

    fn worker(&self) -> Result<&MediaWorker, Error> {
        self.media.as_ref().ok_or(Error::Closed)
    }
    fn send(&self, data: &[u8]) -> Result<(), Error> {
        let mut writer = self.writer.lock().unwrap();
        if writer.tunnel.is_none() {
            return Err(Error::Protocol("高性能协商需要加密连接。"));
        }
        writer.send(data)?;
        Ok(())
    }
    pub fn note_input(&self) {
        if let Some(media) = &self.media {
            let _ = media.note_input();
        }
    }
    fn feed(&mut self, input: Input<'_>) -> Result<(), Error> {
        self.apply(input, None)
    }

    fn apply(&mut self, input: Input<'_>, mut pending: Option<AnswerPending>) -> Result<(), Error> {
        let Some(hp) = &mut self.hp else {
            return Ok(());
        };
        let display_hold = matches!(input, Input::Hold);
        let actions = hp.handle(input, self.route.now());
        let stats = hp.stats();
        self.route.quiet.store(hp.quiet(), Ordering::Release);
        for action in actions {
            match action {
                Action::Offer {
                    generation,
                    wire,
                    keys,
                } => {
                    self.route.offered(generation);
                    self.worker()?.stage(generation, &keys)?;
                    self.send(&wire)?;
                }
                Action::Ports(ports) => self.worker()?.set_ports(ports)?,
                Action::Activate(stream) => {
                    // The reader's answer guard now follows the worker commit.
                    self.route.feedback.end_resize();
                    if self.route.activated(stream, stats) {
                        publish_video(self.shared, stream);
                        self.worker()?.commit_answer(stream, pending.take())?;
                        self.committed = Some(stream.generation);
                    } else {
                        // The reader saw a contradiction while this answer
                        // was queued. Discard staged datagrams as well.
                        self.worker()?.abort(stream.generation)?;
                    }
                }
                Action::RequestIntra { generation } => self.worker()?.full_intra(generation)?,
                Action::Abandon { generation } => {
                    self.route.feedback.end_resize();
                    self.route.abandoned(generation);
                    if let Some(worker) = &self.media {
                        let _ = worker.abort(generation);
                    }
                }
                Action::SilenceFeedback { generation } => {
                    if let Some(worker) = &self.media {
                        let _ = worker.silence_feedback(generation);
                    }
                }
                Action::HoldPicture => {
                    if !display_hold {
                        self.route.retire_picture();
                    }
                    self.shared
                        .send_event(Event::Studio(StudioEvent::VideoHeld));
                }
                Action::Resize { active, presented } => {
                    if !active {
                        self.route.resize_done(presented);
                    }
                    self.shared
                        .send_event(Event::Studio(StudioEvent::Resizing(active)));
                }
                Action::State(state) => {
                    let failure = match state {
                        State::Failed(reason) => {
                            Some((reason, self.route.finish_hp(reason, stats.message1_grace)))
                        }
                        _ => None,
                    };
                    self.shared
                        .send_event(Event::Studio(StudioEvent::VideoState(state)));
                    if let Some((reason, outcome)) = failure {
                        self.media.take();
                        if outcome != VideoOutcome::Standard {
                            return Err(Error::Protocol(reason.code()));
                        }
                        protocol::resume_rfb(self.writer, self.shared)?;
                    }
                }
                Action::ReopenMedia => self.bind()?,
            }
        }
        Ok(())
    }

    fn gate(&mut self, action: GateAction, pointer: &mut PointerState) -> Result<(), Error> {
        match action {
            GateAction::None => (),
            GateAction::RemoteEnded => {
                #[cfg(feature = "qa")]
                if std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some() {
                    eprintln!("HU:ROUTE:{} display sleep timeout", self.route.now());
                }
                return Err(Error::RemoteEnded);
            }
            GateAction::Reject => {
                if self.route.hp() {
                    self.route.finish_hp(Failure::NoVirtualDisplay, false);
                }
                return Err(Error::Protocol("Mac 未确认虚拟显示画面。"));
            }
            GateAction::Hold => {
                self.restore_control = true;
                if self.route.active().is_none()
                    && let Some(generation) = self.committed
                {
                    self.worker()?.silence_feedback(generation)?;
                }
                protocol::Input::ViewOnly(true).send(self.writer, self.shared, pointer)?;
                self.feed(Input::Hold)?;
            }
            GateAction::Restart => self.feed(Input::Restart)?,
            GateAction::Reveal => {
                self.feed(Input::Reveal)?;
                if let Some(stream) = self.route.active() {
                    self.shared
                        .send_event(Event::Studio(StudioEvent::VideoReady(stream.generation)));
                    self.feed(Input::RequestIntra(stream.generation))?;
                }
            }
        }
        Ok(())
    }

    fn conditions(&mut self) -> Result<(), Error> {
        if self.route.media_only && self.hp.as_ref().is_some_and(|s| s.state() == State::Idle) {
            self.feed(Input::InitialDisplayReady(
                self.route.reported_virtual() == Some(true),
            ))?;
        }
        self.feed(Input::CanWaitForVirtual(self.route.can_wait()))?;
        self.feed(Input::GeometryPending(self.route.geometry_pending()))
    }
    fn tick(&mut self, pointer: &mut PointerState) -> Result<(), Error> {
        self.gate(self.route.tick(), pointer)?;
        if !self.route.hp() {
            return Ok(());
        }
        if self.route.progress.closed.swap(false, Ordering::AcqRel) {
            self.feed(Input::MediaClosed { recoverable: true })?;
        }
        self.conditions()?;
        let p = &self.route.progress;
        let id = p.generation.load(Ordering::Acquire);
        if id != 0 {
            let pictures = p.pictures.load(Ordering::Acquire);
            let [audio, video] = p.packets.each_ref().map(|n| n.load(Ordering::Acquire));
            if pictures != self.last_pictures {
                self.feed(Input::Picture(id))?;
                self.last_pictures = pictures;
            }
            if video != 0 && video != self.last_packets[1] {
                self.feed(Input::Video(id))?;
            } else if audio != 0 && audio != self.last_packets[0] {
                // Coalesce authenticated RTP on muted and audible sessions.
                // Audio can distinguish a quiet desktop from a dead link,
                // but cannot establish or keep a picture alive.
                self.feed(Input::Media(id))?;
            }
            self.last_packets = [audio, video];
            if p.stalled.swap(false, Ordering::AcqRel) {
                self.feed(Input::Fault {
                    generation: id,
                    reason: Failure::AssemblyGap,
                })?;
            }
            if p.unsupported.swap(false, Ordering::AcqRel) {
                self.feed(Input::Fault {
                    generation: id,
                    reason: Failure::UnsupportedVideo,
                })?;
            }
            if self.last_load.elapsed().as_millis() >= 1000 {
                let commits = p.commits.load(Ordering::Acquire);
                let decoder = p.decoder.load(Ordering::Acquire);
                self.feed(Input::Load {
                    generation: id,
                    pictures: p.buffered.load(Ordering::Acquire) as usize,
                    packets: p.backlog.load(Ordering::Acquire) as usize,
                    commits,
                    decoder,
                    switch_pending: self.route.geometry_pending(),
                })?;
                self.last_load = Instant::now();
            }
        }
        self.feed(Input::Tick)
    }

    fn configure_cursor(&mut self) -> Result<(), Error> {
        if !self.route.hp() {
            return Ok(());
        }
        if let Some(reported) = self.route.reported_virtual() {
            self.cursor.reported(reported);
        }
        self.cursor
            .set_read_only(self.shared.advanced.view_only.get());
        let capture = self.cursor.offer();
        if capture != self.configured_cursor {
            self.configured_cursor = capture;
            self.feed(Input::Cursor {
                without: capture.without_cursor,
                on_virtual: capture.on_virtual_display,
            })?;
        }
        Ok(())
    }

    fn sync_cursor_offer(&mut self) -> Result<(), Error> {
        if self.route.hp()
            && self.route.exchange()
            && let Some(hp) = &self.hp
            && self
                .cursor
                .take_reoffer(hp.state() == State::Streaming, hp.reoffering())
                .is_some()
        {
            self.feed(Input::Reoffer)?;
        }
        Ok(())
    }

    pub fn handle(&mut self, signal: Signal, pointer: &mut PointerState) -> Result<(), Error> {
        self.configure_cursor()?;
        match signal {
            Signal::Negotiation {
                message1,
                bytes,
                pending,
                #[cfg(feature = "feedback-clock")]
                read,
            } => {
                #[cfg(feature = "feedback-clock")]
                let (before, dispatch) = (self.committed, crate::hp_media::feedback_clock::ticks());
                if !self.route.hp() {
                    return Ok(());
                }
                self.conditions()?;
                let negotiation = if message1 {
                    Input::Message1(&bytes)
                } else {
                    Input::Answer(&bytes)
                };
                self.apply(negotiation, pending)?;
                #[cfg(feature = "feedback-clock")]
                if !message1
                    && before != self.committed
                    && let Some(generation) = self.committed
                    && let Ok((_, peer)) = self.shared.media_addresses()
                {
                    crate::hp_media::feedback_clock::received(peer, generation, read, dispatch);
                }
            }
            Signal::Gate(action) => self.gate(action, pointer)?,
            Signal::Tick => self.tick(pointer)?,
            Signal::Presented(generation) => {
                let Some(stream) = self.route.active().filter(|c| c.generation == generation)
                else {
                    return Ok(());
                };
                self.cursor.presented(&stream);
                self.configure_cursor()?;
                self.feed(Input::Presented(generation))?;
                if self.restore_control && self.route.exchange() {
                    self.restore_control = false;
                    if !self.shared.advanced.view_only.get() {
                        self.send(&[0x0a, 0, 0, 1])?;
                        if self.shared.advanced.sync_requested.load(Ordering::Acquire) {
                            self.send(&[21, 0, 0, 1, 0, 0, 0, 0])?;
                            self.shared.clipboard_sync.store(true, Ordering::Release);
                        }
                    }
                }
            }
            Signal::Resize(request) => {
                if self
                    .hp
                    .as_ref()
                    .is_some_and(|s| s.state() == State::Streaming && !s.reoffering())
                    && self.route.begin_resize(request, pointer.buttons_down())?
                {
                    self.route.feedback.begin_resize(Instant::now());
                    self.send(&virtual_display_message(Some(request))?)?;
                    self.feed(Input::Reoffer)?;
                } else if !self.route.hp() && self.route.exchange() {
                    self.send(&virtual_display_message(Some(request))?)?;
                }
            }
            Signal::Visible(visible) => self.feed(Input::Visible(visible))?,
            Signal::LocalCursor(enabled) => {
                self.cursor.set_local(enabled);
                self.configure_cursor()?;
            }
            Signal::NeedKey(generation) => self.feed(Input::Refresh(generation))?,
            Signal::VideoFault(generation, reason) => {
                self.feed(Input::Fault { generation, reason })?
            }
        }
        self.sync_cursor_offer()
    }
}
