// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Event-driven equivalent of hp/session.js. One owner serializes the RFB
//! stream and all media callbacks. Every asynchronous event carries the
//! generation that produced it. No timers, sockets, or threads are created
//! here, so replay uses the same code as Windows and Android.

use super::{
    DisplayRequest, Endpoint, Feedback, Ports, StreamConfig, StreamKeys, Video, VideoCodec,
    negotiation::{Secrets, build_offer},
    ntp_from_unix_ms, parse_answer, parse_message1, parse_stream_ports,
};
use std::{
    collections::VecDeque,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

mod recovery;
#[cfg(test)]
pub(super) mod replay;
#[cfg(test)]
mod tests;

const MEDIA_CONNECT_MS: u64 = 3000;
const MESSAGE1_MS: u64 = 5000;
const ENCRYPTION_MS: u64 = 5000;
const ANSWER_MS: u64 = 5000;
const FIRST_FRAME_MS: u64 = 5000;
const RESIZE_PICTURE_MS: u64 = 2500;
const AVC_IDR_GRACE_MS: u64 = 300;
const STALL_MS: u64 = 3000;
const REFRESH_AFTER_MS: u64 = STALL_MS - 750;
const RECOVERY_MAX: usize = 3;
const RECOVERY_WINDOW_MS: u64 = 30000;

/// Initial AVC offer. A rejected layout may still use the existing single
/// retry with the other layout. HEVC 4:4:4 always requires four stripes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvcLayout {
    BySize,
    Single,
    FourStripes,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub codec: VideoCodec,
    pub requested_stripes: u8,
    pub allow_stripe_fallback: bool,
    /// Enable exclusively for an automatic HEVC choice on a target also
    /// supporting H.264. An explicit HEVC selection is never downgraded.
    pub auto_hevc_fallback: bool,
    pub capture_without_cursor: bool,
    pub capture_on_virtual_display: bool,
    /// A second native presenter must support the same geometry and codec.
    pub allow_alternate_presenter: bool,
    pub feedback: Feedback,
    pub endpoint: Endpoint,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            codec: VideoCodec::H264,
            requested_stripes: 4,
            allow_stripe_fallback: false,
            auto_hevc_fallback: false,
            capture_without_cursor: false,
            capture_on_virtual_display: false,
            allow_alternate_presenter: false,
            feedback: Feedback::default(),
            endpoint: Endpoint::default(),
        }
    }
}

impl Config {
    pub fn for_display(
        codec: VideoCodec,
        request: Option<DisplayRequest>,
        layout: AvcLayout,
    ) -> Self {
        let avc = codec == VideoCodec::H264;
        let split = !avc
            || match layout {
                AvcLayout::Single => false,
                AvcLayout::FourStripes => true,
                AvcLayout::BySize => request.and_then(|r| r.mode().ok()).is_some_and(|m| {
                    u32::from(m.pixel_width) * u32::from(m.pixel_height) >= 3840 * 2000
                }),
            };
        Self {
            codec,
            requested_stripes: if split { 4 } else { 1 },
            allow_stripe_fallback: avc,
            capture_on_virtual_display: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    MediaConnect,
    MediaClosed,
    NoMessage1,
    BadMessage1,
    NoEncryption,
    NoVirtualDisplay,
    Offer,
    NoAnswer,
    BadAnswer,
    NoPicture,
    UnsupportedVideo,
    Decoder,
    Presentation,
    Overloaded,
    MediaStopped,
    Stalled,
    AssemblyGap,
    GpuPressure,
}

impl Failure {
    /// Preserve the existing diagnostic/reconnect identifiers.
    pub const fn code(self) -> &'static str {
        match self {
            Self::MediaConnect => "media-connect",
            Self::MediaClosed => "media-closed",
            Self::NoMessage1 => "no-message1",
            Self::BadMessage1 => "bad-message1",
            Self::NoEncryption => "no-encryption",
            Self::NoVirtualDisplay => "no-virtual-display",
            Self::Offer => "offer",
            Self::NoAnswer => "no-answer",
            Self::BadAnswer => "bad-answer",
            Self::NoPicture => "no-picture",
            Self::UnsupportedVideo => "unsupported-video",
            Self::Decoder => "decoder",
            Self::Presentation => "presentation",
            Self::Overloaded => "overloaded",
            Self::MediaStopped => "media-stopped",
            Self::Stalled | Self::AssemblyGap => "stalled",
            Self::GpuPressure => "gpu-pressure",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Offering,
    Waiting,
    Streaming,
    Failed(Failure),
    Closed,
}

pub enum Input<'a> {
    MediaReady,
    Encrypted,
    Message1(&'a [u8]),
    Answer(&'a [u8]),
    CanWaitForVirtual(bool),
    /// Without a virtual login, hold the first offer until the encrypted
    /// display identity is known. Independent of the decoded picture gate.
    InitialDisplayReady(bool),
    Tick,
    Reoffer,
    Hold,
    Reveal,
    Restart,
    Presented(u64),
    Visible(bool),
    /// Authenticated RTP on either channel, valid video, assembled picture.
    /// These can be coalesced to the most recent timestamp per tick.
    Media(u64),
    Video(u64),
    Picture(u64),
    Fault {
        generation: u64,
        reason: Failure,
    },
    Load {
        generation: u64,
        pictures: usize,
        packets: usize,
        commits: u64,
        decoder: u64,
        switch_pending: bool,
    },
    /// Mark a submitted four-stripe decoder group, to distinguish a primed
    /// decoder rejecting its first picture from a missing reference chain.
    Primed(u64),
    /// Ask for an initial AVC key frame after a virtual-display reveal.
    RequestIntra(u64),
    /// Refresh an already displayed desktop without invoking the startup watchdog.
    Refresh(u64),
    IdrReady(u64),
    GeometryPending(bool),
    Cursor {
        without: bool,
        on_virtual: bool,
    },
    MediaClosed {
        recoverable: bool,
    },
    Close,
}

/// Apply actions in order. For an offer, stage the keys with the media
/// worker before writing the complete message to the encrypted RFB tunnel.
/// Neither this type nor the secret material implements Debug.
pub enum Action {
    Offer {
        generation: u64,
        wire: Zeroizing<Vec<u8>>,
        keys: Box<StreamKeys>,
    },
    Ports(Ports),
    Activate(StreamConfig),
    RequestIntra {
        generation: u64,
    },
    Abandon {
        generation: u64,
    },
    SilenceFeedback {
        generation: u64,
    },
    HoldPicture,
    Resize {
        active: bool,
        presented: bool,
    },
    State(State),
    ReopenMedia,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControlStats {
    pub message1_grace: bool,
    pub offers: u64,
    pub startup_retry: bool,
    pub avc_restart: bool,
    pub avc_refresh: bool,
    pub codec_fallback: Option<Failure>,
    pub presentation_fallback: bool,
    pub recoveries: u64,
    /// Trigger before the retry policy groups e.g. a missing picture and a full GPU queue.
    pub last_recovery: Option<Failure>,
    pub media_restarts: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Resize,
    Recovery,
    Startup,
    Transport,
}

struct Pending {
    sent_at: u64,
    /// Snapshot at offer time. Cursor and presenter settings may change
    /// asynchronously, but only take effect when matched to a new image.
    stream: StreamConfig,
    stripes: u8,
}

pub struct HpSession {
    config: Config,
    state: State,
    stats: ControlStats,
    started: u64,
    now: u64,
    media_connect_at: Option<u64>,
    media_ready: bool,
    encrypted: bool,
    message_at: Option<u64>,
    can_wait: bool,
    display_ready: bool,
    visible: bool,
    held: bool,
    restart_pending: bool,
    geometry_pending: bool,
    ports: Option<Ports>,
    pending: Option<Pending>,
    active: Option<StreamConfig>,
    change: Option<Change>,
    deferred_answer: Option<Failure>,
    deferred_fault: Option<Failure>,
    picture_wait: Option<(u64, u64)>,
    last_media: u64,
    last_picture: u64,
    refresh_requested: bool,
    valid_video: bool,
    primed: bool,
    idr_at: Option<u64>,
    alternate_presenter: bool,
    presenter_pending: bool,
    recoveries: VecDeque<u64>,
    last_reopen: Option<u64>,
    overload_at: Option<u64>,
    output: Option<(u64, u64, u64)>,
    actions: Vec<Action>,
}

impl HpSession {
    pub fn new(mut config: Config, now_ms: u64) -> Self {
        config.auto_hevc_fallback &= config.codec == VideoCodec::Hevc;
        Self {
            config,
            state: State::Idle,
            stats: ControlStats::default(),
            started: now_ms,
            now: now_ms,
            media_connect_at: Some(now_ms),
            media_ready: false,
            encrypted: false,
            message_at: None,
            can_wait: false,
            display_ready: true,
            visible: true,
            held: false,
            restart_pending: false,
            geometry_pending: false,
            ports: None,
            pending: None,
            active: None,
            change: None,
            deferred_answer: None,
            deferred_fault: None,
            picture_wait: None,
            last_media: now_ms,
            last_picture: now_ms,
            refresh_requested: false,
            valid_video: false,
            primed: false,
            idr_at: None,
            alternate_presenter: false,
            presenter_pending: false,
            recoveries: VecDeque::new(),
            last_reopen: None,
            overload_at: None,
            output: None,
            actions: Vec::new(),
        }
    }

    pub fn state(&self) -> State {
        self.state
    }
    pub fn reoffering(&self) -> bool {
        self.change.is_some()
    }
    pub fn stream(&self) -> Option<StreamConfig> {
        self.active
    }
    pub fn video(&self) -> Option<Video> {
        self.active.map(|s| s.answer.video)
    }
    pub fn stats(&self) -> ControlStats {
        self.stats
    }
    pub fn requested_stripes(&self) -> u8 {
        self.config.requested_stripes
    }
    pub fn codec(&self) -> VideoCodec {
        self.config.codec
    }
    /// Keep AutoFBUpdate active for cursor/metadata even when this returns true.
    pub fn quiet(&self) -> bool {
        matches!(self.state, State::Waiting | State::Streaming)
    }

    fn current(&self, generation: u64) -> bool {
        self.active.is_some_and(|s| s.generation == generation)
    }

    /// now_ms is monotonic session time, independent of the wall clock
    /// sampled during NTP offer construction.
    pub fn handle(&mut self, input: Input<'_>, now_ms: u64) -> Vec<Action> {
        self.now = self.now.max(now_ms);
        if self.state == State::Closed {
            return Vec::new();
        }
        if matches!(input, Input::Close) {
            self.finish(State::Closed);
        } else if !matches!(self.state, State::Failed(_)) {
            self.receive(input);
        }
        std::mem::take(&mut self.actions)
    }

    fn receive(&mut self, input: Input<'_>) {
        match input {
            Input::MediaReady if !self.media_ready => {
                self.media_ready = true;
                self.media_connect_at = None;
                if let Some(ports) = self.ports {
                    self.actions.push(Action::Ports(ports));
                }
                if self.change == Some(Change::Transport) {
                    self.offer();
                } else {
                    self.maybe_offer();
                }
            }
            Input::Encrypted => {
                self.encrypted = true;
                self.maybe_offer();
            }
            Input::Message1(payload) if self.state == State::Idle && self.message_at.is_none() => {
                if parse_message1(payload).is_err() {
                    self.fail(Failure::BadMessage1);
                    return;
                }
                self.message_at = Some(self.now);
                self.maybe_offer();
            }
            Input::Answer(payload) => self.answer(payload),
            Input::CanWaitForVirtual(value) => self.can_wait = value,
            Input::InitialDisplayReady(ready) if self.state == State::Idle => {
                self.display_ready = ready;
                self.maybe_offer();
            }
            Input::Tick => self.tick(),
            Input::Reoffer
                if self.state == State::Streaming && !self.reoffering() && !self.held =>
            {
                self.change_stream(Change::Resize);
            }
            Input::Hold => {
                if !self.held {
                    self.actions.push(Action::HoldPicture);
                }
                self.held = true;
            }
            Input::Reveal if self.held && !self.restart_pending => {
                self.held = false;
                self.reset_watchdogs();
                if let Some((since, _)) = self.picture_wait.as_mut() {
                    *since = self.now;
                }
            }
            Input::Restart if self.quiet() || self.state == State::Offering => {
                self.restart_pending = true;
                self.maybe_restart();
            }
            Input::Presented(generation)
                if self.current(generation) && self.pending.is_none() && !self.restart_pending =>
            {
                self.held = false;
                self.picture_wait = None;
                self.idr_at = None;
                self.presenter_pending = false;
                self.note_picture();
                self.end_change(true);
                self.set_state(State::Streaming);
            }
            Input::Visible(value) if self.visible != value => {
                self.visible = value;
                if value {
                    self.resume();
                }
            }
            Input::Media(generation) if self.current(generation) => self.last_media = self.now,
            Input::Video(generation) if self.current(generation) => {
                self.last_media = self.now;
                self.valid_video = true;
            }
            Input::Picture(generation) if self.current(generation) => {
                self.note_picture();
                self.valid_video = true;
            }
            Input::Fault { generation, reason } if self.current(generation) => self.fault(reason),
            Input::Load {
                generation,
                pictures,
                packets,
                commits,
                decoder,
                switch_pending,
            } if self.current(generation) => {
                self.load(pictures, packets, commits, decoder, switch_pending);
            }
            Input::Primed(generation) if self.current(generation) => self.primed = true,
            Input::RequestIntra(generation) if self.current(generation) => self.intra(generation),
            Input::Refresh(generation) if self.current(generation) => self.refresh(generation),
            Input::IdrReady(generation) if self.current(generation) => self.idr_at = None,
            Input::GeometryPending(pending) => self.geometry_pending = pending,
            Input::Cursor {
                without,
                on_virtual,
            } => {
                self.config.capture_without_cursor = without;
                self.config.capture_on_virtual_display = on_virtual;
            }
            Input::MediaClosed { recoverable } => self.media_closed(recoverable),
            _ => (),
        }
    }

    fn set_state(&mut self, state: State) {
        if self.state != state {
            self.state = state;
            self.actions.push(Action::State(state));
        }
    }

    fn abandon(&mut self) {
        if let Some(offer) = self.pending.take() {
            self.actions.push(Action::Abandon {
                generation: offer.stream.generation,
            });
        }
        self.deferred_answer = None;
    }

    fn finish(&mut self, state: State) {
        self.abandon();
        self.end_change(false);
        self.active = None;
        self.picture_wait = None;
        self.deferred_fault = None;
        self.media_ready = false;
        self.set_state(state);
    }

    fn fail(&mut self, reason: Failure) {
        self.finish(State::Failed(reason));
    }

    fn maybe_offer(&mut self) {
        if self.state == State::Idle
            && self.display_ready
            && self.media_ready
            && self.encrypted
            && self.message_at.is_some()
        {
            self.set_state(State::Offering);
            self.offer();
        }
    }

    fn offer(&mut self) {
        if !self.encrypted
            || !self.display_ready
            || !self.media_ready
            || self.message_at.is_none()
            || self.pending.is_some()
        {
            self.fail(Failure::Offer);
            return;
        }
        let ntp = ntp_from_unix_ms(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        );
        let Ok(secrets) = Secrets::generate() else {
            self.fail(Failure::Offer);
            return;
        };
        let stripes = self.config.requested_stripes;
        let Ok(wire) = build_offer(
            &secrets,
            ntp,
            &self.config.endpoint,
            &[self.config.codec],
            stripes,
            self.config.capture_without_cursor,
        ) else {
            self.fail(Failure::Offer);
            return;
        };
        self.stats.offers += 1;
        let generation = self.stats.offers;
        let stream = StreamConfig {
            generation,
            codec: self.config.codec,
            feedback: self.config.feedback,
            audio_ssrc: secrets.audio_ssrc,
            video_ssrc: secrets.video_ssrc,
            initial: self.active.is_none(),
            capture_without_cursor: self.config.capture_without_cursor,
            capture_on_virtual_display: self.config.capture_on_virtual_display,
            alternate_presenter: self.alternate_presenter,
            ..StreamConfig::default()
        };
        self.pending = Some(Pending {
            sent_at: self.now,
            stream,
            stripes,
        });
        self.actions.push(Action::Offer {
            generation,
            wire,
            keys: secrets.keys,
        });
    }

    fn answer(&mut self, payload: &[u8]) {
        if let Some(ports) = parse_stream_ports(payload) {
            self.ports = Some(ports);
            if self.media_ready {
                self.actions.push(Action::Ports(ports));
            }
            return;
        }
        let Some(offer) = &self.pending else {
            return;
        };
        if self.deferred_answer.is_some() {
            return;
        }
        let Ok(answer) = parse_answer(payload, offer.stripes) else {
            self.reject(Failure::BadAnswer);
            return;
        };
        // Answers carry no local generation tag. Consume the outstanding
        // answer before sending its successor, without ever activating it.
        if self.restart_pending {
            self.abandon();
            self.maybe_restart();
            return;
        }
        let stream = StreamConfig {
            answer,
            ..offer.stream
        };
        self.pending = None;
        self.active = Some(stream);
        self.valid_video = false;
        self.primed = false;
        self.idr_at = None;
        self.deferred_fault = None;
        self.reset_watchdogs();
        if self.state == State::Offering {
            self.set_state(State::Waiting);
        }
        self.picture_wait = Some((
            self.now,
            if self.state == State::Waiting {
                FIRST_FRAME_MS
            } else {
                RESIZE_PICTURE_MS
            },
        ));
        self.actions.push(Action::Activate(stream));
    }

    fn maybe_restart(&mut self) {
        if !self.restart_pending || self.pending.is_some() || !self.media_ready {
            return;
        }
        self.restart_pending = false;
        self.held = false;
        self.change_stream(Change::Recovery);
    }

    fn change_stream(&mut self, kind: Change) {
        if self.change.is_none() {
            self.actions.push(Action::Resize {
                active: true,
                presented: false,
            });
        }
        if kind != Change::Resize
            && let Some(stream) = self.active
        {
            self.actions.push(Action::SilenceFeedback {
                generation: stream.generation,
            });
        }
        self.change = Some(kind);
        self.picture_wait = None;
        self.idr_at = None;
        self.reset_watchdogs();
        self.offer();
    }

    fn end_change(&mut self, presented: bool) {
        if self.change.take().is_some() {
            self.actions.push(Action::Resize {
                active: false,
                presented,
            });
        }
    }
}
