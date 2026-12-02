use socket2::{SockRef, TcpKeepalive};
use std::collections::VecDeque;
use std::io::{self, BufReader, Read};
use std::net::{IpAddr, SocketAddr, Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

use crate::auth::handshake;
use crate::frame::{Pixels, add_damage};
use crate::protocol::{Input, PointerState, Protocol, setup};
use crate::wire::{Inbound, MAX_TEXT, Outbound};
use crate::{
    Authentication, ConnectionOptions, DesktopInfo, DisplayMode, Error, Event, Frame,
    FrameDecodeStats, FrameQuality, Rect, SessionStats,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(25);
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub struct ConnectCancellation(Arc<CancellationState>);

#[derive(Default)]
struct CancellationState {
    cancelled: AtomicBool,
    socket: Mutex<Option<TcpStream>>,
}

impl ConnectCancellation {
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release);
        if let Some(socket) = self.0.socket.lock().unwrap().as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    fn check(&self) -> Result<(), Error> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    fn attach(&self, socket: TcpStream) -> Result<HandshakeRegistration<'_>, Error> {
        let mut active = self.0.socket.lock().unwrap();
        self.check()?;
        if active.is_some() {
            return Err(Error::Input("此连接取消令牌正在使用。"));
        }
        *active = Some(socket);
        Ok(HandshakeRegistration(self))
    }
}

struct HandshakeRegistration<'a>(&'a ConnectCancellation);

impl Drop for HandshakeRegistration<'_> {
    fn drop(&mut self) {
        self.0.0.socket.lock().unwrap().take();
    }
}

pub struct Session {
    pub info: DesktopInfo,
    pub events: mpsc::Receiver<Event>,
    pub control: SessionControl,
    /// SHA-256 of the RSA login key this Mac presented, when it used RSA1.
    pub server_key: Option<[u8; 32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvError {
    /// No event arrived within the timeout.
    Timeout,
    /// The session ended without a recorded reason.
    Closed,
}

impl Session {
    /// Receive the next event, draining events that did not fit in the bounded
    /// channel first. A closed channel reports the reason recorded by `stop`
    /// instead of a generic text.
    pub fn recv_event(&self, timeout: Duration) -> Result<Event, RecvError> {
        if let Some(event) = self.control.take_overflow() {
            return Ok(event);
        }
        match self.events.recv_timeout(timeout) {
            Ok(event) => Ok(event),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(RecvError::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => match self.control.close_reason() {
                Some(reason) => Ok(Event::Disconnected(reason)),
                None => Err(RecvError::Closed),
            },
        }
    }
}

#[derive(Clone)]
pub struct SessionControl {
    shared: Arc<Shared>,
    _lifetime: Arc<ControlLifetime>,
}

struct ControlLifetime(Weak<Shared>);

impl Drop for ControlLifetime {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            shared.stop(None);
        }
    }
}

impl SessionControl {
    /// Transport counters since the TCP connection opened.
    pub fn stats(&self) -> SessionStats {
        SessionStats {
            received_bytes: self.shared.received_bytes.load(Ordering::Relaxed),
            decoded_updates: self.shared.decoded_updates.load(Ordering::Relaxed),
            coalesced_frames: self.shared.coalesced_frames.load(Ordering::Relaxed),
            snapshot_micros: self.shared.snapshot_micros.load(Ordering::Relaxed),
            framebuffer: *self.shared.framebuffer.lock().unwrap(),
        }
    }

    pub fn take_frame(&self) -> Option<Frame> {
        self.shared.take_frame()
    }

    /// True while an undelivered frame waits in the mailbox. Callers that repaint
    /// on this signal never miss a frame whose notification was dropped.
    pub fn has_pending_frame(&self) -> bool {
        self.shared.frame.lock().unwrap().latest.is_some()
    }

    fn take_overflow(&self) -> Option<Event> {
        self.shared.take_overflow()
    }

    fn close_reason(&self) -> Option<String> {
        self.shared.close_reason.lock().unwrap().clone()
    }

    /// Return the unmodified frame to the same session after uploading its damaged regions.
    pub fn recycle_frame(&self, frame: Frame) {
        let mut mailbox = self.shared.frame.lock().unwrap();
        if mailbox
            .recycled
            .as_ref()
            .is_none_or(|other| other.generation < frame.generation)
        {
            mailbox.recycled = Some(frame);
        }
    }

    pub fn pointer(&self, x: u16, y: u16, buttons: u8) -> Result<(), Error> {
        self.shared.queue(Input::Pointer {
            x,
            y,
            buttons,
            geometry: self.shared.input_geometry.load(Ordering::Acquire),
        })
    }

    pub fn key(&self, keysym: u32, pressed: bool) -> Result<(), Error> {
        self.shared.queue(Input::Key { keysym, pressed })
    }

    pub fn type_text(&self, text: &str) -> Result<(), Error> {
        if text.chars().take(4097).count() > 4096 {
            return Err(Error::Input("一次最多可键入 4096 个字符。"));
        }
        self.shared
            .queue(Input::TypeText(Zeroizing::new(text.to_owned())))
    }

    pub fn scroll(&self, x: u16, y: u16, delta_x: i16, delta_y: i16) -> Result<(), Error> {
        self.shared.queue(Input::Scroll {
            x,
            y,
            delta_x: delta_x.clamp(-32, 32),
            delta_y: delta_y.clamp(-32, 32),
            geometry: self.shared.input_geometry.load(Ordering::Acquire),
        })
    }

    pub fn clipboard(&self, text: &str) -> Result<(), Error> {
        if text.len() > MAX_TEXT {
            return Err(Error::Input("剪贴板文本超过 1 MiB。"));
        }
        if !self.shared.native && !text.chars().all(|ch| ch <= '\u{ff}') {
            return Err(Error::Input(
                "VNC 专用密码模式下，剪贴板仅支持 Latin-1 字符。",
            ));
        }
        self.shared
            .queue(Input::Clipboard(Zeroizing::new(text.to_owned())))
    }

    pub fn request_clipboard(&self) -> Result<(), Error> {
        if !self.shared.native {
            return Err(Error::Input("VNC 模式会在远端发送文本时自动接收。"));
        }
        self.shared.queue(Input::RequestClipboard)
    }

    pub fn set_clipboard_sync(&self, enabled: bool) -> Result<(), Error> {
        self.configure_clipboard(enabled, false)
    }

    /// Deliver change notifications so the caller can order its own requests
    /// relative to local clipboard changes and keyboard events.
    pub fn set_clipboard_notifications(&self, enabled: bool) -> Result<(), Error> {
        self.configure_clipboard(enabled, true)
    }

    pub fn supports_clipboard_requests(&self) -> bool {
        self.shared.native
    }

    fn configure_clipboard(&self, enabled: bool, caller_requests: bool) -> Result<(), Error> {
        if self.shared.native {
            self.shared.queue(Input::ClipboardSync {
                enabled,
                caller_requests,
            })?;
        }
        Ok(())
    }

    pub fn refresh(&self) -> Result<(), Error> {
        self.shared.queue(Input::Refresh)
    }

    pub fn disconnect(&self) {
        self.shared.stop(None);
    }
}

pub(crate) struct Shared {
    pub(crate) native: bool,
    pub(crate) clipboard_id: AtomicU32,
    pub(crate) clipboard_sync: AtomicBool,
    pub(crate) clipboard_caller_requests: AtomicBool,
    socket: TcpStream,
    closed: AtomicBool,
    viewport: AtomicU64,
    input_geometry: AtomicU32,
    pending: Mutex<VecDeque<Input>>,
    ready: Condvar,
    frame: Mutex<Mailbox>,
    received_bytes: Arc<AtomicU64>,
    decoded_updates: AtomicU64,
    coalesced_frames: AtomicU64,
    snapshot_micros: AtomicU64,
    framebuffer: Mutex<FrameDecodeStats>,
    events: Mutex<Option<mpsc::SyncSender<Event>>>,
    overflow: Mutex<VecDeque<Event>>,
    close_reason: Mutex<Option<String>>,
}

/// Events a user can notice are parked here when the bounded channel is full.
const EVENT_OVERFLOW_LIMIT: usize = 32;
/// Pending inputs before the session treats the queue as stuck.
const PENDING_LIMIT: usize = 512;
/// Pending clipboard updates before the session treats the queue as stuck.
const CLIPBOARD_LIMIT: usize = 4;
/// Per-axis cap for one coalesced scroll report.
const COALESCED_SCROLL: i16 = 48;

/// Pointers and scrolls supersede themselves, so the newest one carries the intent.
fn is_supersedable(input: &Input) -> bool {
    matches!(input, Input::Pointer { .. } | Input::Scroll { .. })
}
#[derive(Default)]
struct Mailbox {
    latest: Option<Frame>,
    recycled: Option<Frame>,
    journal: VecDeque<(u64, Vec<Rect>)>,
    generation: u64,
    needs_full_frame: bool,
    size: (u16, u16),
    geometry: u32,
}

impl Mailbox {
    fn update(
        &mut self,
        pixels: &Pixels,
        mut damage: Vec<Rect>,
        events: &mpsc::SyncSender<Event>,
    ) -> Result<bool, ()> {
        self.generation += 1;
        let generation = self.generation;
        let size = (pixels.width, pixels.height);
        if self.size != size {
            self.journal.clear();
            self.size = size;
            self.needs_full_frame = true;
        }
        if self.needs_full_frame {
            damage.clear();
            damage.push(pixels.full());
            self.needs_full_frame = false;
        }
        if self.journal.len() == 12 {
            self.journal.pop_front();
        }
        self.journal.push_back((generation, damage.clone()));
        if let Some(latest) = self.latest.as_mut() {
            if (latest.width, latest.height) == size {
                for rect in damage {
                    pixels.copy_damage_to(&mut latest.bgra, rect);
                    add_damage(&mut latest.damage, rect);
                }
            } else {
                latest.width = pixels.width;
                latest.height = pixels.height;
                latest.bgra.clone_from(&pixels.data);
                latest.damage = vec![pixels.full()];
            }
            latest.generation = generation;
            return Ok(true);
        }
        // Store the frame even when the bounded channel rejects the notification:
        // a dropped `FrameReady` may delay the upload but must never lose a frame.
        let notified = events.try_send(Event::FrameReady);
        let frame = if let Some(mut frame) = self.recycled.take() {
            let same_size = (frame.width, frame.height) == size;
            let history = self
                .journal
                .front()
                .is_some_and(|(first, _)| frame.generation + 1 >= *first);
            if same_size && history && frame.bgra.len() == pixels.data.len() {
                let mut buffer_damage = Vec::new();
                for (_, changes) in self.journal.iter().filter(|(id, _)| *id > frame.generation) {
                    for rect in changes {
                        add_damage(&mut buffer_damage, *rect);
                    }
                }
                for rect in buffer_damage {
                    pixels.copy_damage_to(&mut frame.bgra, rect);
                }
            } else {
                frame.bgra.clone_from(&pixels.data);
            }
            frame.width = pixels.width;
            frame.height = pixels.height;
            frame.damage = damage;
            frame.generation = generation;
            frame
        } else {
            Frame {
                width: pixels.width,
                height: pixels.height,
                bgra: pixels.data.clone(),
                damage,
                generation,
            }
        };
        self.latest = Some(frame);
        match notified {
            Ok(()) => Ok(false),
            Err(mpsc::TrySendError::Full(_)) => Ok(true),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(()),
        }
    }
}

impl Shared {
    fn event_sender(&self) -> Option<mpsc::SyncSender<Event>> {
        self.events.lock().unwrap().clone()
    }

    pub(crate) fn send_event(&self, event: Event) {
        let Some(sender) = self.event_sender() else {
            return;
        };
        match sender.try_send(event) {
            Ok(()) => (),
            Err(mpsc::TrySendError::Full(event)) => self.keep_event(event),
            Err(mpsc::TrySendError::Disconnected(_)) => self.stop(None),
        }
    }

    /// Park an event whose loss a user would notice. Cursor, bell and clipboard
    /// change events supersede themselves, so a full queue may drop those.
    fn keep_event(&self, event: Event) {
        if !matches!(
            event,
            Event::Clipboard(_) | Event::ClipboardUnavailable | Event::Disconnected(_)
        ) {
            return;
        }
        let mut overflow = self.overflow.lock().unwrap();
        if overflow.len() == EVENT_OVERFLOW_LIMIT {
            overflow.pop_front();
        }
        overflow.push_back(event);
    }

    fn take_overflow(&self) -> Option<Event> {
        self.overflow.lock().unwrap().pop_front()
    }

    pub(crate) fn dimensions(&self) -> (u16, u16) {
        let (width, height, _) = self.geometry();
        (width, height)
    }

    pub(crate) fn geometry(&self) -> (u16, u16, u32) {
        let value = self.viewport.load(Ordering::Acquire);
        (value as u16, (value >> 16) as u16, (value >> 32) as u32)
    }

    pub(crate) fn set_dimensions(&self, width: u16, height: u16) {
        let current = self.viewport.load(Ordering::Acquire);
        let dimensions = u32::from(width) | u32::from(height) << 16;
        if current as u32 != dimensions {
            let generation = ((current >> 32) as u32).wrapping_add(1);
            let _pending = self.pending.lock().unwrap();
            self.viewport.store(
                u64::from(generation) << 32 | u64::from(dimensions),
                Ordering::Release,
            );
            self.ready.notify_one();
        }
    }

    fn take_frame(&self) -> Option<Frame> {
        let mut mailbox = self.frame.lock().unwrap();
        let frame = mailbox.latest.take()?;
        self.input_geometry
            .store(mailbox.geometry, Ordering::Release);
        Some(frame)
    }

    pub(crate) fn record_framebuffer(&self, updates: FrameDecodeStats) {
        let mut totals = self.framebuffer.lock().unwrap();
        totals.raw_rectangles += updates.raw_rectangles;
        totals.zlib_rectangles += updates.zlib_rectangles;
        totals.zrle_rectangles += updates.zrle_rectangles;
        totals.reduced_color_rectangles += updates.reduced_color_rectangles;
        totals.other_rectangles += updates.other_rectangles;
        totals.pixels += updates.pixels;
        totals.compressed_bytes += updates.compressed_bytes;
        totals.decode_micros += updates.decode_micros;
    }

    pub(crate) fn publish(&self, pixels: &Pixels, damage: Vec<Rect>) {
        if damage.is_empty() {
            return;
        }
        self.decoded_updates.fetch_add(1, Ordering::Relaxed);
        let Some(sender) = self.event_sender() else {
            return;
        };
        let started = Instant::now();
        let result = {
            let mut mailbox = self.frame.lock().unwrap();
            mailbox.geometry = self.geometry().2;
            mailbox.update(pixels, damage, &sender)
        };
        self.snapshot_micros
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        match result {
            Ok(true) => {
                self.coalesced_frames.fetch_add(1, Ordering::Relaxed);
            }
            Ok(false) => (),
            Err(()) => self.stop(None),
        }
    }

    fn queue(&self, input: Input) -> Result<(), Error> {
        let mut pending = self.pending.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        if let Some(last) = pending.back() {
            if matches!(
                (last, &input),
                (
                    Input::Pointer {
                        buttons: last_buttons,
                        geometry: last_geometry,
                        ..
                    },
                    Input::Pointer {
                        buttons,
                        geometry,
                        ..
                    },
                ) if last_buttons == buttons && last_geometry == geometry
            ) {
                *pending.back_mut().unwrap() = input;
                return Ok(());
            }
            let merged = match (last, &input) {
                (
                    Input::Scroll {
                        delta_x: last_x,
                        delta_y: last_y,
                        geometry: last_geometry,
                        ..
                    },
                    Input::Scroll {
                        delta_x,
                        delta_y,
                        geometry,
                        ..
                    },
                ) if last_geometry == geometry => Some((
                    last_x.saturating_add(*delta_x),
                    last_y.saturating_add(*delta_y),
                )),
                _ => None,
            };
            if let Some((delta_x, delta_y)) = merged
                && let Input::Scroll {
                    x, y, delta_x: _, ..
                } = input
            {
                // A wheel burst collapses into one report so a slow link cannot
                // fill the queue with individual scroll events.
                if let Some(Input::Scroll {
                    x: current_x,
                    y: current_y,
                    delta_x: current_delta_x,
                    delta_y: current_delta_y,
                    ..
                }) = pending.back_mut()
                {
                    *current_x = x;
                    *current_y = y;
                    *current_delta_x = delta_x.clamp(-COALESCED_SCROLL, COALESCED_SCROLL);
                    *current_delta_y = delta_y.clamp(-COALESCED_SCROLL, COALESCED_SCROLL);
                }
                return Ok(());
            }
        }
        let new_clipboard = matches!(&input, Input::Clipboard(_));
        if pending.len() >= PENDING_LIMIT
            || (new_clipboard
                && pending
                    .iter()
                    .filter(|item| matches!(item, Input::Clipboard(_)))
                    .count()
                    >= CLIPBOARD_LIMIT)
        {
            // Supersedable input is dropped oldest-first: the newest pointer
            // position still arrives, and a slow link cannot tear the session down.
            let victim = if is_supersedable(&input) {
                pending.iter().position(is_supersedable)
            } else {
                None
            };
            match victim {
                Some(index) => {
                    pending.remove(index);
                }
                None => {
                    drop(pending);
                    self.stop(Some(Error::QueueFull));
                    return Err(Error::QueueFull);
                }
            }
        }
        pending.push_back(input);
        self.ready.notify_one();
        Ok(())
    }

    fn receive_input(&self, input_geometry: &mut u32) -> Option<Input> {
        let mut pending = self.pending.lock().unwrap();
        loop {
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            let geometry = self.geometry().2;
            if *input_geometry != geometry {
                *input_geometry = geometry;
                return Some(Input::ViewportChanged);
            }
            if let Some(input) = pending.pop_front() {
                return Some(input);
            }
            pending = self.ready.wait(pending).unwrap();
        }
    }

    fn stop(&self, reason: Option<Error>) {
        let mut pending = self.pending.lock().unwrap();
        if !self.closed.swap(true, Ordering::AcqRel) {
            pending.clear();
            let _ = self.socket.shutdown(Shutdown::Both);
            let message = reason.unwrap_or(Error::Closed).to_string();
            // Record the reason beside the channel: a full queue must not replace
            // it with a generic text, and the receiver reads it when it closes.
            *self.close_reason.lock().unwrap() = Some(message.clone());
            self.overflow.lock().unwrap().clear();
            if let Some(sender) = self.events.lock().unwrap().take() {
                let _ = sender.try_send(Event::Disconnected(message));
            }
            self.ready.notify_all();
        }
    }
}

struct ReadDeadline {
    socket: TcpStream,
    end: Option<Instant>,
    received_bytes: Arc<AtomicU64>,
}

impl Read for ReadDeadline {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.end.is_some_and(|end| Instant::now() >= end) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.socket.read(out) {
                Ok(count) => {
                    self.received_bytes
                        .fetch_add(count as u64, Ordering::Relaxed);
                    return Ok(count);
                }
                Err(error)
                    if self.end.is_some()
                        && matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

/// Resolve `host` without letting a stuck name server outlive the deadline or the
/// cancellation flag: `to_socket_addrs` honours neither.
fn resolve(
    host: &str,
    port: u16,
    deadline: Instant,
    cancel: &ConnectCancellation,
) -> Result<Vec<SocketAddr>, Error> {
    if let Ok(address) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(address, port)]);
    }
    let (sender, receiver) = mpsc::channel();
    let target = host.to_owned();
    thread::Builder::new()
        .name("ard resolve".to_owned())
        .spawn(move || {
            let resolved = (target.as_str(), port)
                .to_socket_addrs()
                .map(|addresses| addresses.collect::<Vec<_>>());
            let _ = sender.send(resolved);
        })?;
    loop {
        cancel.check()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Address(io::ErrorKind::TimedOut.into()));
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(Ok(addresses)) => return Ok(addresses),
            Ok(Err(error)) => return Err(Error::Address(error)),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Error::Address(io::ErrorKind::Other.into()));
            }
        }
    }
}

fn open(
    host: &str,
    port: u16,
    deadline: Instant,
    cancel: &ConnectCancellation,
) -> Result<TcpStream, Error> {
    let addrs = resolve(host, port, deadline, cancel)?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "找不到 Mac 地址");
    for addr in addrs {
        cancel.check()?;
        let time_left = deadline.saturating_duration_since(Instant::now());
        if time_left.is_zero() {
            return Err(Error::Address(io::ErrorKind::TimedOut.into()));
        }
        match TcpStream::connect_timeout(&addr, time_left.min(Duration::from_secs(4))) {
            Ok(socket) => return Ok(socket),
            Err(error) => last = error,
        }
    }
    cancel.check()?;
    Err(Error::Address(last))
}
pub fn connect(options: ConnectionOptions) -> Result<Session, Error> {
    connect_with_cancel(options, &ConnectCancellation::default())
}

pub fn connect_with_cancel(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
) -> Result<Session, Error> {
    connect_to_display(options, cancellation, DisplayMode::Shared)
}

pub fn connect_to_display(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
) -> Result<Session, Error> {
    connect_with_quality(options, cancellation, display, FrameQuality::FullColor)
}

pub fn connect_with_quality(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
    quality: FrameQuality,
) -> Result<Session, Error> {
    connect_with_quality_by_peer(options, cancellation, display, |_| quality)
}

/// Select the advertised encodings once, using the successful TCP connection's peer.
pub fn connect_with_quality_by_peer(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
    quality: impl FnOnce(IpAddr) -> FrameQuality,
) -> Result<Session, Error> {
    connect_with_dialer_by_peer(options, cancellation, display, quality, open)
}

/// Supply the TCP dialer while preserving validation, cancellation and one
/// authenticated session bound to the successfully connected peer.
pub fn connect_with_dialer_by_peer(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
    quality: impl FnOnce(IpAddr) -> FrameQuality,
    dial: impl FnOnce(&str, u16, Instant, &ConnectCancellation) -> Result<TcpStream, Error>,
) -> Result<Session, Error> {
    validate(&options, display)?;
    cancellation.check()?;
    let result = open_session(options, cancellation, display, quality, dial);
    cancellation.check()?;
    result
}

fn validate(options: &ConnectionOptions, display: DisplayMode) -> Result<(), Error> {
    if options.host.trim().is_empty() || options.port == 0 {
        return Err(Error::Input("请输入有效的 Mac 地址和端口。"));
    }
    match &options.auth {
        Authentication::MacAccount { username, password } => {
            if username.is_empty()
                || password.is_empty()
                || username.len() > 63
                || password.len() > 63
                || username.contains('\0')
                || password.contains('\0')
            {
                return Err(Error::Input(
                    "Mac 用户名和密码各需 1 到 63 个 UTF-8 字节，且不能包含空字符。",
                ));
            }
        }
        Authentication::VncPassword(password) => {
            if display == DisplayMode::Virtual {
                return Err(Error::Input("虚拟显示需要使用 Mac 账户登录。"));
            }
            if !(1..=8).contains(&password.chars().count())
                || !password
                    .chars()
                    .all(|ch| ('\u{1}'..='\u{ff}').contains(&ch))
            {
                return Err(Error::Input(
                    "请输入 1 到 8 个 Latin-1 字符的 VNC 专用密码。",
                ));
            }
        }
    }
    Ok(())
}

fn open_session(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
    quality: impl FnOnce(IpAddr) -> FrameQuality,
    dial: impl FnOnce(&str, u16, Instant, &ConnectCancellation) -> Result<TcpStream, Error>,
) -> Result<Session, Error> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let socket = dial(options.host.trim(), options.port, deadline, cancellation)?;
    let registration = cancellation.attach(socket.try_clone()?)?;
    let quality = quality(socket.peer_addr()?.ip());
    socket.set_nodelay(true)?;
    let _ = SockRef::from(&socket)
        .set_tcp_keepalive(&TcpKeepalive::new().with_time(Duration::from_secs(30)));
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    socket.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    let received_bytes = Arc::new(AtomicU64::new(0));
    let mut reader = Inbound {
        inner: BufReader::with_capacity(
            64 * 1024,
            ReadDeadline {
                socket: socket.try_clone()?,
                end: Some(deadline),
                received_bytes: Arc::clone(&received_bytes),
            },
        ),
        tunnel: None,
    };
    let mut writer = Outbound {
        inner: socket.try_clone()?,
        tunnel: None,
    };
    let init = handshake(
        &mut reader,
        &mut writer.inner,
        &options.auth,
        display,
        options.pinned_server_key,
    )?;
    drop(options);
    let native = init.native;
    let (events, receiver) = mpsc::sync_channel(32);
    let shared = Arc::new(Shared {
        native,
        clipboard_id: AtomicU32::new(0),
        clipboard_sync: AtomicBool::new(false),
        clipboard_caller_requests: AtomicBool::new(false),
        socket,
        closed: AtomicBool::new(false),
        viewport: AtomicU64::new(0),
        input_geometry: AtomicU32::new(0),
        pending: Mutex::new(VecDeque::new()),
        ready: Condvar::new(),
        frame: Mutex::new(Mailbox::default()),
        received_bytes,
        decoded_updates: AtomicU64::new(0),
        coalesced_frames: AtomicU64::new(0),
        snapshot_micros: AtomicU64::new(0),
        framebuffer: Mutex::new(FrameDecodeStats::default()),
        events: Mutex::new(Some(events)),
        overflow: Mutex::new(VecDeque::new()),
        close_reason: Mutex::new(None),
    });
    let mut protocol = Protocol::new(init.width, init.height, init.key)?;
    shared.set_dimensions(init.width, init.height);
    let writer = Arc::new(Mutex::new(writer));
    setup(&shared, &writer, init.width, init.height, quality)?;
    if native {
        while reader.tunnel.is_none() {
            protocol.read_message(&mut reader, &writer, &shared)?;
        }
    }
    reader.inner.get_mut().end = None;
    reader.inner.get_mut().socket.set_read_timeout(None)?;
    cancellation.check()?;
    drop(registration);
    let (width, height) = shared.dimensions();
    let read_shared = Arc::clone(&shared);
    let read_writer = Arc::clone(&writer);
    let control = SessionControl {
        _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&shared))),
        shared: Arc::clone(&shared),
    };
    thread::Builder::new()
        .name("ard receive".to_owned())
        .spawn(move || {
            while !read_shared.closed.load(Ordering::Acquire) {
                if let Err(error) = protocol.read_message(&mut reader, &read_writer, &read_shared) {
                    read_shared.stop(Some(error));
                    break;
                }
            }
        })?;
    thread::Builder::new()
        .name("ard send".to_owned())
        .spawn(move || {
            let mut pointer = PointerState::default();
            let mut geometry = 0;
            while let Some(input) = shared.receive_input(&mut geometry) {
                if let Err(error) = input.send(&writer, &shared, &mut pointer) {
                    shared.stop(Some(error));
                    break;
                }
            }
        })?;
    Ok(Session {
        info: DesktopInfo {
            name: init.name,
            width,
            height,
        },
        events: receiver,
        control,
        server_key: init.server_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Tunnel;

    struct MemoryRfb {
        protocol: Protocol,
        shared: Arc<Shared>,
        events: mpsc::Receiver<Event>,
        outbound: Mutex<Outbound<Vec<u8>>>,
    }

    impl MemoryRfb {
        fn new() -> Self {
            let (sender, events) = mpsc::sync_channel(8);
            let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
                .unwrap()
                .into();
            let shared = Arc::new(Shared {
                native: true,
                clipboard_id: AtomicU32::new(0),
                clipboard_sync: AtomicBool::new(false),
                clipboard_caller_requests: AtomicBool::new(false),
                socket,
                closed: AtomicBool::new(false),
                viewport: AtomicU64::new(0),
                input_geometry: AtomicU32::new(0),
                pending: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
                frame: Mutex::new(Mailbox::default()),
                received_bytes: Arc::new(AtomicU64::new(0)),
                decoded_updates: AtomicU64::new(0),
                coalesced_frames: AtomicU64::new(0),
                snapshot_micros: AtomicU64::new(0),
                framebuffer: Mutex::new(FrameDecodeStats::default()),
                events: Mutex::new(Some(sender)),
                overflow: Mutex::new(VecDeque::new()),
                close_reason: Mutex::new(None),
            });
            shared.set_dimensions(2, 1);
            Self {
                protocol: Protocol::new(2, 1, None).unwrap(),
                shared,
                events,
                outbound: Mutex::new(Outbound {
                    inner: Vec::new(),
                    tunnel: None,
                }),
            }
        }

        fn receive(&mut self, rects: &[(i32, [u16; 4], &[u8])]) -> Result<(), Error> {
            let mut message = vec![0, 0];
            message.extend_from_slice(&(rects.len() as u16).to_be_bytes());
            for (encoding, rect, payload) in rects {
                message.extend(rect.iter().flat_map(|part| part.to_be_bytes()));
                message.extend_from_slice(&encoding.to_be_bytes());
                message.extend_from_slice(payload);
            }
            let mut encrypted = Vec::new();
            Tunnel::new(&[17; 16], [4; 16])
                .write(&mut encrypted, &message)
                .unwrap();
            let mut inbound = Inbound {
                inner: encrypted.as_slice(),
                tunnel: Some(Tunnel::new(&[17; 16], [4; 16])),
            };
            self.protocol
                .read_message(&mut inbound, &self.outbound, &self.shared)
        }

        fn frame(&self) -> Frame {
            assert!(matches!(self.events.try_recv(), Ok(Event::FrameReady)));
            self.shared.take_frame().unwrap()
        }

        fn no_frame(&self) {
            assert!(matches!(
                self.events.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            assert!(self.shared.frame.lock().unwrap().latest.is_none());
        }
    }

    fn control(shared: &Arc<Shared>) -> SessionControl {
        SessionControl {
            shared: Arc::clone(shared),
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(shared))),
        }
    }

    #[test]
    fn a_rejected_frame_notification_still_leaves_the_frame_to_upload() {
        let mut rfb = MemoryRfb::new();
        for _ in 0..8 {
            rfb.shared.send_event(Event::Bell);
        }
        rfb.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        // The channel stayed full, so no FrameReady arrived, yet the frame is kept.
        assert!(matches!(rfb.events.try_recv(), Ok(Event::Bell)));
        let frame = rfb.shared.take_frame().unwrap();
        assert_eq!(frame.bgra, [9, 0, 0, 255, 7, 0, 0, 255]);
    }

    #[test]
    fn clipboard_events_survive_a_full_event_queue() {
        let rfb = MemoryRfb::new();
        for _ in 0..8 {
            rfb.shared.send_event(Event::Bell);
        }
        rfb.shared.send_event(Event::Clipboard("mac".into()));
        assert!(matches!(
            rfb.shared.take_overflow(),
            Some(Event::Clipboard(text)) if text == "mac"
        ));
    }

    #[test]
    fn a_wheel_burst_collapses_into_one_scroll() {
        let rfb = MemoryRfb::new();
        let control = control(&rfb.shared);
        for _ in 0..40 {
            control.scroll(1, 1, 4, 6).unwrap();
        }
        let pending = rfb.shared.pending.lock().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            pending.front(),
            Some(Input::Scroll {
                delta_x: COALESCED_SCROLL,
                delta_y: COALESCED_SCROLL,
                ..
            })
        ));
    }

    #[test]
    fn a_stalled_queue_drops_stale_pointers_instead_of_ending_the_session() {
        let rfb = MemoryRfb::new();
        let control = control(&rfb.shared);
        control.pointer(1, 1, 0).unwrap();
        for _ in 0..PENDING_LIMIT - 1 {
            control.key(0x61, true).unwrap();
        }
        assert_eq!(rfb.shared.pending.lock().unwrap().len(), PENDING_LIMIT);
        control.pointer(7, 9, 0).unwrap();
        assert!(!rfb.shared.closed.load(Ordering::Acquire));
        let pending = rfb.shared.pending.lock().unwrap();
        assert_eq!(pending.len(), PENDING_LIMIT);
        assert!(matches!(pending.front(), Some(Input::Key { .. })));
        assert!(matches!(
            pending.back(),
            Some(Input::Pointer { x: 7, y: 9, .. })
        ));
    }

    #[test]
    fn a_stalled_queue_still_ends_a_session_that_cannot_take_input() {
        let rfb = MemoryRfb::new();
        let control = control(&rfb.shared);
        for _ in 0..PENDING_LIMIT {
            control.key(0x61, true).unwrap();
        }
        assert!(matches!(
            control.key(0x62, true),
            Err(Error::QueueFull)
        ));
        assert!(rfb.shared.closed.load(Ordering::Acquire));
    }

    #[test]
    fn a_closed_channel_reports_the_recorded_reason() {
        let rfb = MemoryRfb::new();
        for _ in 0..8 {
            rfb.shared.send_event(Event::Bell);
        }
        rfb.shared.stop(Some(Error::QueueFull));
        let MemoryRfb {
            shared, events, ..
        } = rfb;
        let session = Session {
            info: DesktopInfo {
                name: String::new(),
                width: 2,
                height: 1,
            },
            events,
            control: control(&shared),
            server_key: None,
        };
        let mut reason = None;
        while reason.is_none() {
            match session.recv_event(Duration::from_millis(50)) {
                Ok(Event::Disconnected(text)) => reason = Some(text),
                Ok(_) => (),
                Err(_) => break,
            }
        }
        assert_eq!(
            reason.as_deref(),
            Some("Mac 未及时接收操作，屏幕共享已断开。")
        );
    }

    #[test]
    fn name_resolution_honours_cancellation() {
        let cancel = ConnectCancellation::default();
        cancel.cancel();
        assert!(matches!(
            resolve(
                "mac-mini.invalid.test",
                5900,
                Instant::now() + Duration::from_secs(5),
                &cancel,
            ),
            Err(Error::Cancelled)
        ));
    }

    const OLD_PIXELS: [u8; 8] = [9, 0, 0, 0, 7, 0, 0, 0];

    #[test]
    fn native_rfb_resize_metadata_alone_does_not_publish_black_pixels() {
        let mut rfb = MemoryRfb::new();
        rfb.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        assert_eq!(rfb.frame().bgra, [9, 0, 0, 255, 7, 0, 0, 255]);
        rfb.receive(&[(-223, [0, 0, 2, 2], &[])]).unwrap();
        rfb.no_frame();
        assert_eq!(rfb.shared.dimensions(), (2, 2));
        assert_eq!(
            &rfb.outbound.lock().unwrap().inner[..10],
            &[3, 0, 0, 0, 0, 0, 0, 2, 0, 2],
        );
    }

    #[test]
    fn native_rfb_waits_for_all_pixels_of_split_first_frame_after_resize() {
        let mut rfb = MemoryRfb::new();
        rfb.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        let _ = rfb.frame();
        rfb.receive(&[(-223, [0, 0, 2, 2], &[]), (0, [0, 0, 2, 1], &OLD_PIXELS)])
            .unwrap();
        rfb.no_frame();
        rfb.receive(&[(0, [0, 1, 2, 1], &[5, 0, 0, 0, 3, 0, 0, 0])])
            .unwrap();
        let frame = rfb.frame();
        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(
            frame.bgra,
            [9, 0, 0, 255, 7, 0, 0, 255, 5, 0, 0, 255, 3, 0, 0, 255],
        );
        assert_eq!(
            frame.damage,
            [Rect {
                x: 0,
                y: 0,
                width: 2,
                height: 2
            }]
        );
        assert_eq!(rfb.outbound.lock().unwrap().inner.len(), 26);
    }

    #[test]
    fn native_rfb_copies_only_initialized_pixels_and_repairs_missing_copy_source_once() {
        let mut rfb = MemoryRfb::new();
        rfb.receive(&[(-223, [0, 0, 4, 1], &[])]).unwrap();
        rfb.receive(&[(0, [0, 0, 1, 1], &OLD_PIXELS[..4])]).unwrap();
        rfb.no_frame();
        // Overlap: x=1 gets initialized x=0. x=2 must see the old,
        // uninitialized x=1, not the value the same CopyRect just wrote.
        rfb.receive(&[(1, [1, 0, 2, 1], &[0, 0, 0, 0])]).unwrap();
        rfb.no_frame();
        assert_eq!(rfb.outbound.lock().unwrap().inner.len(), 52);
        // Copying an uninitialized source can also invalidate an earlier tile.
        rfb.receive(&[(1, [0, 0, 1, 1], &[0, 2, 0, 0])]).unwrap();
        rfb.receive(&[(0, [2, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        rfb.no_frame();
        assert_eq!(rfb.outbound.lock().unwrap().inner.len(), 52);
        rfb.receive(&[(0, [0, 0, 1, 1], &[3, 0, 0, 0])]).unwrap();
        assert_eq!(
            rfb.frame().bgra,
            [3, 0, 0, 255, 9, 0, 0, 255, 9, 0, 0, 255, 7, 0, 0, 255],
        );
    }

    #[test]
    fn native_rfb_discards_intermediate_size_epochs_even_when_returning_to_same_dimensions() {
        let mut rfb = MemoryRfb::new();
        // The mailbox keeps the complete old frame until the consumer takes it.
        rfb.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        rfb.receive(&[(-223, [0, 0, 2, 2], &[]), (0, [0, 0, 2, 1], &OLD_PIXELS)])
            .unwrap();
        rfb.receive(&[(-223, [0, 0, 2, 1], &[]), (0, [0, 0, 1, 1], &[5, 0, 0, 0])])
            .unwrap();
        assert_eq!(rfb.frame().bgra, [9, 0, 0, 255, 7, 0, 0, 255]);
        rfb.no_frame();
        rfb.receive(&[(0, [1, 0, 1, 1], &[3, 0, 0, 0])]).unwrap();
        let frame = rfb.frame();
        assert_eq!(frame.bgra, [5, 0, 0, 255, 3, 0, 0, 255]);
        assert_eq!(
            frame.damage,
            [Rect {
                x: 0,
                y: 0,
                width: 2,
                height: 1
            }]
        );
    }

    #[test]
    fn native_rfb_malformed_resize_and_copy_source_do_not_publish_or_change_geometry() {
        let mut rfb = MemoryRfb::new();
        rfb.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        let _ = rfb.frame();
        assert!(rfb.receive(&[(-223, [0, 0, 0, 2], &[])]).is_err());
        assert_eq!(rfb.shared.dimensions(), (2, 1));
        rfb.no_frame();
        rfb.receive(&[(-223, [0, 0, 2, 2], &[])]).unwrap();
        assert!(rfb.receive(&[(1, [0, 0, 2, 1], &[0, 1, 0, 0])]).is_err());
        rfb.no_frame();
    }

    #[test]
    fn native_rfb_startup_has_no_frame_until_damage_really_covers_its_bounds() {
        let mut rfb = MemoryRfb::new();
        rfb.receive(&[(0, [0, 0, 1, 1], &OLD_PIXELS[..4])]).unwrap();
        rfb.no_frame();
        rfb.receive(&[(1, [1, 0, 1, 1], &[0, 0, 0, 0])]).unwrap();
        assert_eq!(rfb.frame().bgra, [9, 0, 0, 255, 9, 0, 0, 255]);
        assert!(rfb.outbound.lock().unwrap().inner.is_empty());
    }

    #[test]
    fn native_rfb_resize_releases_drag_and_constrains_input_to_the_seen_geometry() {
        let mut rfb = MemoryRfb::new();
        let control = SessionControl {
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&rfb.shared))),
            shared: Arc::clone(&rfb.shared),
        };
        let mut geometry = 0;
        let mut mouse = PointerState::default();
        let send_input = |rfb: &MemoryRfb, geometry: &mut u32, mouse: &mut PointerState| {
            rfb.shared
                .receive_input(geometry)
                .unwrap()
                .send(&rfb.outbound, &rfb.shared, mouse)
                .unwrap();
            std::mem::take(&mut rfb.outbound.lock().unwrap().inner)
        };
        assert!(send_input(&rfb, &mut geometry, &mut mouse).is_empty()); // initial viewport
        control.pointer(0, 0, 1).unwrap();
        assert!(send_input(&rfb, &mut geometry, &mut mouse).is_empty()); // no startup frame

        rfb.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        let _ = rfb.frame();
        // Start with a fresh press so it reaches the old complete raster.
        control.pointer(0, 0, 0).unwrap();
        assert_eq!(
            send_input(&rfb, &mut geometry, &mut mouse),
            [5, 0, 0, 0, 0, 0]
        );
        control.pointer(1, 0, 1).unwrap();
        assert_eq!(
            send_input(&rfb, &mut geometry, &mut mouse),
            [5, 1, 0, 1, 0, 0]
        );

        control.pointer(0, 0, 1).unwrap(); // queued in the previous geometry
        rfb.receive(&[(-223, [0, 0, 2, 2], &[])]).unwrap();
        assert_eq!(rfb.outbound.lock().unwrap().inner.len(), 26);
        rfb.outbound.lock().unwrap().inner.clear();
        assert_eq!(
            send_input(&rfb, &mut geometry, &mut mouse),
            [5, 0, 0, 1, 0, 0]
        );
        assert!(send_input(&rfb, &mut geometry, &mut mouse).is_empty());
        control.scroll(1, 1, 0, 2).unwrap();
        assert!(send_input(&rfb, &mut geometry, &mut mouse).is_empty());

        rfb.receive(&[
            (0, [0, 0, 2, 1], &OLD_PIXELS),
            (1, [0, 1, 2, 1], &[0, 0, 0, 0]),
        ])
        .unwrap();
        control.pointer(1, 1, 1).unwrap();
        assert!(send_input(&rfb, &mut geometry, &mut mouse).is_empty()); // not yet consumed
        let frame = rfb.frame();
        assert_eq!(frame.bgra, [9, 0, 0, 255, 7, 0, 0, 255].repeat(2));
        control.pointer(1, 1, 1).unwrap();
        assert_eq!(
            send_input(&rfb, &mut geometry, &mut mouse),
            [5, 0, 0, 1, 0, 1]
        );
        control.pointer(1, 1, 0).unwrap();
        assert_eq!(
            send_input(&rfb, &mut geometry, &mut mouse),
            [5, 0, 0, 1, 0, 1]
        );
        control.pointer(1, 1, 1).unwrap();
        assert_eq!(
            send_input(&rfb, &mut geometry, &mut mouse),
            [5, 1, 0, 1, 0, 1]
        );
    }

    #[test]
    fn recycled_frame_keeps_patches_decoded_while_consumer_owned_it() {
        let (events, receiver) = mpsc::sync_channel(8);
        let mut mailbox = Mailbox::default();
        let mut pixels = Pixels::new(3, 1).unwrap();
        let left = Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        let right = Rect { x: 2, ..left };

        mailbox
            .update(&pixels, vec![pixels.full()], &events)
            .unwrap();
        assert!(matches!(receiver.try_recv(), Ok(Event::FrameReady)));
        let first = mailbox.latest.take().unwrap();

        pixels.data[0] = 34;
        mailbox.update(&pixels, vec![left], &events).unwrap();
        assert!(matches!(receiver.try_recv(), Ok(Event::FrameReady)));
        mailbox.latest.take();
        mailbox.recycled = Some(first);

        pixels.data[8] = 12;
        mailbox.update(&pixels, vec![right], &events).unwrap();
        let final_frame = mailbox.latest.take().unwrap();
        assert_eq!(final_frame.bgra, pixels.data);
        assert_eq!(final_frame.damage, vec![right]);
    }
}
