mod access;
mod first_picture;
pub(crate) use access::{AccessFlag, TypingGrant, WriteGrant};
pub use access::{ExchangePermit, TypingPermit};
use socket2::{SockRef, TcpKeepalive};
use std::collections::VecDeque;
use std::io::{self, BufReader, Read};
use std::net::{IpAddr, Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

use crate::advanced::{AdvancedOptions, AdvancedState};
use crate::auth::handshake;
use crate::events::{Admission, EventQueue, EventReceiver, RecvError};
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
    pub events: EventReceiver,
    pub control: SessionControl,
}

impl Session {
    pub fn recv_event(&self, time: Duration) -> Result<Event, RecvError> {
        self.events.recv_timeout(time).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => RecvError::Timeout,
            mpsc::RecvTimeoutError::Disconnected => RecvError::Closed,
        })
    }
}

#[derive(Clone)]
pub struct SessionControl {
    pub(crate) shared: Arc<Shared>,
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
    /// The connected TCP peer, not a host identity. With an SSH tunnel
    /// this is the local forwarding endpoint, not the remote Mac.
    pub fn peer_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.shared.socket.peer_addr()
    }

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
        if !self.rfb_active() {
            return None;
        }
        self.shared.take_frame()
    }

    /// Check again when consuming FrameReady. Messages can remain in a
    /// platform queue after a transport or window has changed ownership.
    pub fn rfb_active(&self) -> bool {
        self.shared.advanced.rfb_allowed()
    }

    /// Return the unmodified frame to the same session after uploading its damaged regions.
    pub fn recycle_frame(&self, frame: Frame) {
        let mut mailbox = self.shared.frame.lock().unwrap();
        if mailbox.size == (frame.width, frame.height)
            && mailbox
                .recycled
                .as_ref()
                .is_none_or(|other| other.generation < frame.generation)
        {
            mailbox.recycled = Some(frame);
        }
    }

    /// A confirmed, writable screen may still accept ordinary keystrokes
    /// while a resize is waiting for the new coordinate system.
    pub fn accepts_keyboard_input(&self) -> bool {
        !self.shared.closed.load(Ordering::Acquire) && self.shared.advanced.writable().is_ok()
    }

    /// Snapshot for actions requiring stable geometry, including pointer
    /// sampling and capture. The writer rechecks the appropriate gate.
    pub fn accepts_input(&self) -> bool {
        self.accepts_keyboard_input()
            && self
                .shared
                .advanced
                .route
                .as_ref()
                .is_none_or(|r| r.input())
    }

    pub fn pointer(&self, x: u16, y: u16, buttons: u8) -> Result<(), Error> {
        // Apple pointer input here is six bytes. The high bit announces
        // a seventh byte in the separate extended-pointer protocol. ARD
        // never negotiates that extension. Preserve plain VNC button 8.
        let buttons = if self.shared.native {
            buttons & 0x7f
        } else {
            buttons
        };
        self.shared.queue(Input::Pointer {
            x,
            y,
            buttons,
            geometry: Some(self.shared.input_geometry.load(Ordering::Acquire)),
        })
    }

    pub fn key(&self, keysym: u32, pressed: bool) -> Result<(), Error> {
        self.shared.queue(Input::Key { keysym, pressed })
    }

    /// One keyboard action in wire order. Positive keysyms go down, negative
    /// keysyms go up. A chord cannot be split by a concurrent mode change.
    pub fn key_batch(&self, edges: &[i32]) -> Result<(), Error> {
        if !(1..=1024).contains(&edges.len())
            || edges
                .iter()
                .any(|k| !(1..=0x0110_ffff).contains(&k.unsigned_abs()))
        {
            return Err(Error::Input("按键序列无效。"));
        }
        if let [key] = edges {
            return self.key(key.unsigned_abs(), *key > 0);
        }
        self.shared
            .queue(Input::KeyBatch(Zeroizing::new(edges.to_vec())))
    }

    pub fn type_text(&self, text: &str) -> Result<(), Error> {
        self.enqueue_text(text, TypingGrant::ordinary(&self.shared))
    }

    /// For text authorized by an earlier confirmation, retain that exact
    /// authority through the writer, including while another send is blocked.
    pub fn type_text_with_permit(&self, text: &str, permit: &TypingPermit) -> Result<(), Error> {
        if !permit.valid_for(self) {
            return Err(Error::Input("控制权限已改变，请重新确认。"));
        }
        self.enqueue_text(text, permit.grant)
    }

    fn enqueue_text(&self, text: &str, grant: TypingGrant) -> Result<(), Error> {
        if text.chars().take(4097).count() > 4096 {
            return Err(Error::Input("一次最多可键入 4096 个字符。"));
        }
        self.shared
            .queue(Input::TypeText(Zeroizing::new(text.to_owned()), grant))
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
        self.enqueue_clipboard(text, false)
    }

    /// Consecutive automatic updates may replace one another until a key,
    /// explicit paste, or other input establishes an ordering boundary.
    pub fn sync_clipboard_text(&self, text: &str) -> Result<(), Error> {
        self.enqueue_clipboard(text, true)
    }

    fn enqueue_clipboard(&self, text: &str, automatic: bool) -> Result<(), Error> {
        let grant = WriteGrant::capture(&self.shared);
        if text.len() > MAX_TEXT {
            return Err(Error::Input("剪贴板文本超过 1 MiB。"));
        }
        if !self.shared.native && !text.chars().all(|ch| ch <= '\u{ff}') {
            return Err(Error::Input(
                "VNC 专用密码模式下，剪贴板仅支持 Latin-1 字符。",
            ));
        }
        self.shared.enqueue(
            Input::Clipboard(Zeroizing::new(text.to_owned()), grant),
            automatic,
        )
    }

    pub fn supports_magnify(&self) -> bool {
        self.shared.native && self.shared.advanced.supports(23)
    }

    pub fn magnify(&self, x: u16, y: u16, phase: u8, ratio: f64) -> Result<(), Error> {
        if !self.supports_magnify()
            || !matches!(phase, 1 | 2 | 4 | 8)
            || !ratio.is_finite()
            || ratio <= 0.0
        {
            return Err(Error::Input("无效或不支持的捏合手势。"));
        }
        self.shared.queue(Input::Magnify {
            x,
            y,
            phase,
            ratio,
            geometry: self.shared.input_geometry.load(Ordering::Acquire),
        })
    }

    /// Deltas in Mac scroll pixels after applying the platform direction preference.
    pub fn scroll_pixels(&self, x: u16, y: u16, dx: f32, dy: f32) -> Result<(), Error> {
        if !self.shared.native
            || !dx.is_finite()
            || !dy.is_finite()
            || dx.abs() > 1_474_515.0
            || dy.abs() > 1_474_515.0
        {
            return Err(Error::Input("无效或不支持的滚动手势。"));
        }
        self.shared.queue(Input::Wheel {
            x,
            y,
            dx,
            dy,
            geometry: self.shared.input_geometry.load(Ordering::Acquire),
        })
    }

    /// The current display reported by the Mac, or None for the combined view.
    pub fn reported_display(&self) -> Option<u32> {
        let id = self.shared.advanced.current.id();
        (id != u32::MAX).then_some(id)
    }

    /// Local intent for a retry, including an explicit combined view.
    /// Automatic defaults and a Mac's reported display are not preferences.
    pub fn monitor_choice(&self) -> Option<crate::MonitorChoice> {
        self.shared
            .advanced
            .selection
            .lock()
            .unwrap()
            .monitor_choice()
    }

    /// The desktop encoding the client last requested. A high-performance
    /// stream and a still-gated virtual framebuffer are not standard desktops.
    pub fn standard_quality(&self) -> Option<FrameQuality> {
        self.shared.standard_quality()
    }

    /// None restores the recommendation for this connection, including
    /// tunneled or fallback routes whose local socket looks like loopback.
    pub fn set_standard_quality(
        &self,
        choice: Option<FrameQuality>,
    ) -> Result<FrameQuality, Error> {
        if self.standard_quality().is_none() {
            return Err(Error::Input("当前会话不支持切换标准画质。"));
        }
        let quality = choice.unwrap_or(self.shared.advanced.automatic_quality);
        self.shared.queue(Input::Quality(quality))?;
        Ok(quality)
    }

    pub fn select_display(&self, id: Option<u32>) -> Result<(), Error> {
        let ext = &self.shared.advanced;
        if !ext.enabled || !self.shared.native || ext.display == DisplayMode::Virtual {
            return Err(Error::Input("该会话不支持切换显示器。"));
        }
        let selection = ext.selection.lock().unwrap();
        if id.is_some_and(|id| !selection.displays.iter().any(|d| d.id == id)) {
            return Err(Error::Input("此显示器已断开。"));
        }
        drop(selection);
        self.shared.queue(Input::SelectDisplay(id))
    }

    /// True only if the original login allows the user to resume control.
    /// Live input and transfer checks still apply when the mode is changed.
    pub fn can_toggle_view_only(&self) -> bool {
        let ext = &self.shared.advanced;
        self.shared.native && ext.enabled && !ext.observe_only
    }

    pub fn set_view_only(&self, enabled: bool) -> Result<(), Error> {
        let ext = &self.shared.advanced;
        if !self.shared.native || !ext.enabled || (!enabled && ext.observe_only) {
            return Err(Error::Input("此会话不允许切换控制权限。"));
        }
        self.shared.queue(Input::ViewOnly(enabled))
    }

    pub fn clipboard_image(&self, data: Vec<u8>) -> Result<(), Error> {
        let grant = WriteGrant::capture(&self.shared);
        self.shared.require_exchange()?;
        let data = Zeroizing::new(data);
        let image = crate::PreparedClipboardImage::prepare(&data)?;
        self.shared.queue(Input::ClipboardImage(image.0, grant))
    }

    /// Defer this call until focus, clipboard generation and the intended
    /// session have all been rechecked by the native client.
    pub fn clipboard_image_prepared(
        &self,
        image: crate::PreparedClipboardImage,
    ) -> Result<(), Error> {
        self.shared.require_exchange()?;
        self.shared.queue(Input::ClipboardImage(
            image.0,
            WriteGrant::capture(&self.shared),
        ))
    }

    pub fn request_image(&self) -> Result<(), Error> {
        self.shared.require_exchange()?;
        self.shared.queue(Input::RequestClipboard {
            image: true,
            grant: WriteGrant::capture(&self.shared),
        })
    }

    pub fn upload_file(
        &self,
        name: String,
        folder: String,
        data: Vec<u8>,
        modified_seconds: u64,
    ) -> Result<(), Error> {
        self.shared.require_exchange()?;
        self.shared.start_transfer(
            WriteGrant::capture(&self.shared),
            30,
            crate::exchange::Job::upload(name, folder, data, modified_seconds)?,
        )
    }

    /// Upload one bounded, privately owned reader. Only an admitted job
    /// starts reading, on an independent worker with 4 x 32 KiB prefetch.
    /// A short source, an extra byte or a read error cancels the file
    /// before the completion record. Use finite readers that can reach EOF.
    pub fn upload_reader(
        &self,
        name: String,
        folder: String,
        size: u64,
        modified_seconds: u64,
        reader: impl Read + Send + 'static,
    ) -> Result<(), Error> {
        self.shared.require_exchange()?;
        self.shared.start_transfer(
            WriteGrant::capture(&self.shared),
            30,
            crate::exchange::Job::upload_reader(name, folder, size, modified_seconds, reader)?,
        )
    }

    pub fn download_file(&self, path: String) -> Result<(), Error> {
        self.shared.require_exchange()?;
        self.shared.start_transfer(
            WriteGrant::capture(&self.shared),
            14,
            crate::exchange::Job::download(path)?,
        )
    }

    /// Download a single regular file to a caller-owned, private staging
    /// object. It must discard partial bytes when dropped (for instance an
    /// anonymous temporary file), accept finite writes and never publish
    /// data from Drop. Never pass the user's final destination directly.
    ///
    /// The bounded worker writes only the regular file's data fork. A
    /// verified end record and successful flush yield a matching
    /// [`crate::StudioEvent::DownloadReady`] instead of Downloaded. A
    /// storage stall, cancellation, incomplete data or disconnect cannot
    /// release an unfinished stage. The caller still owns the final save.
    pub fn download_writer<W: io::Write + Send + 'static>(
        &self,
        path: String,
        stage: W,
    ) -> Result<crate::DownloadReceipt<W>, Error> {
        self.shared.require_exchange()?;
        let grant = WriteGrant::capture(&self.shared);
        let (request, receipt) = crate::exchange::Job::download_writer(path, stage)?;
        self.shared.start_transfer(grant, 14, request)?;
        Ok(receipt)
    }

    pub fn cancel_transfer(&self) -> Result<(), Error> {
        let job = self
            .shared
            .advanced
            .transfer
            .lock()
            .unwrap()
            .as_ref()
            .map(|job| {
                // A prepared success may already be in the writer's hands.
                job.cancel_staging();
                job.id
            });
        if let Some(id) = job {
            self.shared.queue(Input::CancelTransfer(id))?;
        }
        Ok(())
    }

    pub fn request_clipboard(&self) -> Result<(), Error> {
        if !self.shared.native {
            return Err(Error::Input("VNC 模式会在远端发送文本时自动接收。"));
        }
        self.shared.queue(Input::RequestClipboard {
            image: false,
            grant: WriteGrant::capture(&self.shared),
        })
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
        if !enabled {
            // Only retract trailing automatic copies. A following key or
            // explicit paste may already depend on the preceding text.
            let mut pending = self.shared.pending.lock().unwrap();
            if pending.queue.back().is_some_and(|item| item.automatic) {
                pending.queue.pop_back();
            }
        }
        if self.shared.native {
            self.shared.queue(Input::ClipboardSync {
                enabled,
                caller_requests,
            })?;
        }
        Ok(())
    }

    /// Refresh the active transport, including a negotiated return to RFB.
    pub fn refresh(&self) -> Result<(), Error> {
        if self
            .shared
            .advanced
            .route
            .as_ref()
            .is_some_and(|route| route.hp())
        {
            return self.request_intra();
        }
        self.shared.queue(Input::Refresh)
    }

    pub fn disconnect(&self) {
        self.shared.stop(None);
    }
}

pub(crate) struct Shared {
    pub(crate) native: bool,
    pub(crate) advanced: AdvancedState,
    pub(crate) clipboard_id: AtomicU32,
    pub(crate) clipboard_sync: AtomicBool,
    pub(crate) clipboard_caller_requests: AtomicBool,
    socket: TcpStream,
    closed: AtomicBool,
    viewport: AtomicU64,
    input_geometry: AtomicU32,
    pending: Mutex<PendingInputs>,
    ready: Condvar,
    frame: Mutex<Mailbox>,
    received_bytes: Arc<AtomicU64>,
    decoded_updates: AtomicU64,
    coalesced_frames: AtomicU64,
    snapshot_micros: AtomicU64,
    framebuffer: Mutex<FrameDecodeStats>,
    events: Arc<EventQueue>,
}

const INPUT_LIMIT: usize = 512;

#[derive(Default)]
struct PendingInputs {
    queue: VecDeque<QueuedInput>,
    last_pointer: Option<(Option<u32>, u8)>,
    video_tick: Option<Instant>,
    first_picture: Option<first_picture::FirstPicture>,
}

struct QueuedInput {
    automatic: bool,
    input: Input,
    motion: bool,
}

fn merge_scroll(previous: &mut Input, next: &Input) -> bool {
    let (
        Input::Scroll {
            x,
            y,
            delta_x: dx,
            delta_y: dy,
            geometry,
        },
        Input::Scroll {
            x: nx,
            y: ny,
            delta_x: ndx,
            delta_y: ndy,
            geometry: ng,
        },
    ) = (previous, next)
    else {
        return false;
    };
    let same_horizontal = *dy == 0 && *ndy == 0 && dx.signum() == ndx.signum();
    let same_vertical = *dx == 0 && *ndx == 0 && dy.signum() == ndy.signum();
    let (sum_x, sum_y) = (*dx + *ndx, *dy + *ndy);
    if x == nx
        && y == ny
        && geometry == ng
        && (same_horizontal || same_vertical)
        && (-32..=32).contains(&sum_x)
        && (-32..=32).contains(&sum_y)
    {
        *dx = sum_x;
        *dy = sum_y;
        true
    } else {
        false
    }
}

#[derive(Default)]
struct Mailbox {
    latest: Option<Frame>,
    recycled: Option<Frame>,
    journal: VecDeque<(u64, Vec<Rect>)>,
    generation: u64,
    size: (u16, u16),
    geometry: u32,
}

impl Mailbox {
    fn update(&mut self, pixels: &Pixels, mut damage: Vec<Rect>) -> bool {
        self.generation += 1;
        let generation = self.generation;
        let size = (pixels.width, pixels.height);
        if self.size != size {
            self.journal.clear();
            self.size = size;
            self.recycled = None;
            damage.clear();
            damage.push(pixels.full());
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
                latest.bgra = pixels.data.clone();
                latest.damage = vec![pixels.full()];
            }
            latest.generation = generation;
            return true;
        }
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
        false
    }
}

impl Shared {
    pub(crate) fn standard_quality(&self) -> Option<FrameQuality> {
        let ext = &self.advanced;
        if !self.native || !ext.enabled || !ext.rfb_allowed() || !ext.exchange_allowed() {
            return None;
        }
        ext.info.lock().unwrap().quality
    }

    pub(crate) fn send_event(&self, event: Event) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.finish_event(self.events.push(event));
    }

    fn finish_event(&self, admission: Admission) {
        match admission {
            Admission::Accepted => (),
            Admission::Full => self.stop(Some(Error::EventQueueFull)),
            Admission::Closed => self.stop(None),
        }
    }

    /// The UI's clipboard queue and the ARD wire queue must retire in the
    /// same order. Serialize admission with the FIFO, never network I/O.
    /// stop() acquires pending so it must run after dropping the reads lock.
    pub(crate) fn retire_reads(&self, retire: impl FnOnce(&mut crate::exchange::Reads) -> usize) {
        let mut reads = self.advanced.reads.lock().unwrap();
        for _ in 0..retire(&mut reads) {
            let admission = self.events.push(Event::ClipboardUnavailable);
            if admission != Admission::Accepted {
                drop(reads);
                self.finish_event(admission);
                break;
            }
        }
    }

    /// True only if the original grant and reply survived through admission.
    pub(crate) fn complete_read(
        &self,
        tracked: bool,
        result: Option<(u32, Event, WriteGrant)>,
    ) -> bool {
        let mut reads = self.advanced.reads.lock().unwrap();
        if tracked && reads.reply().is_none() {
            // Timeout or revocation already emitted its terminal event.
            // A discarded body with another read outstanding may be that
            // read's answer. Do not infer consent to send another request.
            // A body already decoding before revocation belongs to the old
            // read and is unambiguous.
            if result.is_none()
                && self.advanced.writable().is_ok()
                && reads.has_live(Instant::now())
            {
                let admission = self
                    .events
                    .push(Event::Studio(crate::StudioEvent::ClipboardAmbiguous));
                drop(reads);
                self.finish_event(admission);
            }
            return false;
        }
        let (event, valid) = match result {
            Some((id, event, grant)) if grant.valid(self) => {
                self.clipboard_id.store(id, Ordering::Release);
                (event, true)
            }
            _ if tracked => (Event::ClipboardUnavailable, false),
            _ => return false,
        };
        let admission = self.events.push(event);
        drop(reads);
        let accepted = valid && admission == Admission::Accepted;
        self.finish_event(admission);
        accepted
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

    pub(crate) fn media_addresses(
        &self,
    ) -> io::Result<(std::net::SocketAddr, std::net::SocketAddr)> {
        Ok((self.socket.local_addr()?, self.socket.peer_addr()?))
    }
    pub(crate) fn accept_video_size(&self, w: u16, h: u16) {
        self.set_dimensions(w, h);
        let mut mailbox = self.frame.lock().unwrap();
        mailbox.latest = None;
        mailbox.recycled = None;
        self.input_geometry
            .store(self.geometry().2, Ordering::Release);
    }
    fn take_frame(&self) -> Option<Frame> {
        let mut mailbox = self.frame.lock().unwrap();
        let frame = mailbox.latest.take()?;
        if let Some(route) = &self.advanced.route {
            if !route.pixels() {
                return None;
            }
            route.rfb_presented();
        }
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
        let started = Instant::now();
        let result = {
            let mut mailbox = self.frame.lock().unwrap();
            if self.closed.load(Ordering::Acquire)
                || (mailbox.latest.is_none()
                    && self.events.push(Event::FrameReady) == Admission::Closed)
            {
                None
            } else {
                mailbox.geometry = self.geometry().2;
                Some(mailbox.update(pixels, damage))
            }
        };
        self.snapshot_micros
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        match result {
            Some(true) => {
                self.coalesced_frames.fetch_add(1, Ordering::Relaxed);
            }
            Some(false) => (),
            None => self.stop(None),
        }
    }

    fn require_exchange(&self) -> Result<(), Error> {
        if !self.native || !self.advanced.enabled {
            return Err(Error::Input("该会话不支持图片或文件传输。"));
        }
        self.advanced.writable()
    }

    fn start_transfer(
        self: &Arc<Self>,
        grant: WriteGrant,
        command: u8,
        mut request: crate::exchange::Job,
    ) -> Result<(), Error> {
        if ![command, 32, 34].iter().all(|&n| self.advanced.supports(n)) {
            return Err(Error::Input("这台 Mac 未提供所选的原生文件传输能力。"));
        }
        // Lock in the same order as receive_input, so no notification can
        // slip between checking for work and sleeping on the condition.
        let _pending = self.pending.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        self.require_exchange()?;
        let mut active = self.advanced.transfer.lock().unwrap();
        if active.is_some() {
            return Err(Error::Input("请等当前文件传输完成。"));
        }
        if !grant.valid(self) {
            return Err(Error::Input("控制权限已改变，请重新发起传输。"));
        }
        request.bind(grant);
        let session = Arc::downgrade(self);
        request.activate(move || {
            if let Some(shared) = session.upgrade() {
                // Pair with the condition check in receive_input. The worker
                // never holds the transfer lock while acquiring pending.
                let _pending = shared.pending.lock().unwrap();
                shared.ready.notify_one();
            }
        })?;
        *active = Some(request);
        self.ready.notify_one();
        Ok(())
    }

    pub(crate) fn publish_staging(&self, token: crate::DownloadToken) {
        let event = {
            // Pair with stop and start_transfer. No file I/O or waiting
            // for the worker occurs under either of these locks.
            let _pending = self.pending.lock().unwrap();
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            let mut active = self.advanced.transfer.lock().unwrap();
            let Some(job) = active.as_mut() else { return };
            let Some(event) = job.publish_staging(token, job.authorized(self)) else {
                return;
            };
            *active = None;
            event
        };
        self.send_event(Event::Studio(event));
    }

    pub(crate) fn queue(&self, input: Input) -> Result<(), Error> {
        self.enqueue(input, false)
    }
    fn enqueue(&self, mut input: Input, automatic: bool) -> Result<(), Error> {
        let mut pending = self.pending.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        match &input {
            Input::Video(_) => (),
            Input::ViewOnly(enabled) => {
                if !self.advanced.exchange_allowed() {
                    return Err(Error::Input("正在等待确认虚拟屏画面。"));
                }
                if self.advanced.transfer.lock().unwrap().is_some() {
                    return Err(Error::Input("请先完成或取消文件传输。"));
                }
                self.advanced.view_only.set(*enabled)
            }
            // An active transfer can always be stopped. The writer only
            // cancels the matching job id, even across a route transition.
            Input::Refresh
            | Input::Quality(_)
            | Input::SelectDisplay(_)
            | Input::ReconcileDisplay
            | Input::ClipboardSync { .. }
            | Input::CancelTransfer(_) => (),
            _ => self.advanced.writable()?,
        }
        // A same-size re-offer can finish between enqueue and dispatch.
        // The writer checks the live gate too, but it cannot reconstruct
        // the input state at admission. Keep button edges for the all-up
        // barrier. Scroll and pinch have no valid coordinates to send.
        if self.advanced.route.as_ref().is_some_and(|r| !r.input()) {
            match &mut input {
                Input::Pointer { geometry, .. } => *geometry = None,
                Input::Scroll { .. } | Input::Wheel { .. } | Input::Magnify { .. } => return Ok(()),
                _ => (),
            }
        }
        let motion = if let Input::Pointer {
            buttons, geometry, ..
        } = &input
        {
            let buttons = *buttons;
            let geometry = *geometry;
            let previous_buttons = pending.last_pointer.map_or(0, |(_, buttons)| buttons);
            let motion = buttons == previous_buttons
                && (buttons == 0 || pending.last_pointer == Some((geometry, buttons)));
            pending.last_pointer = Some((geometry, buttons));
            motion
        } else {
            false
        };
        if let Some(last) = pending.queue.back_mut() {
            if automatic && last.automatic {
                last.input = input;
                return Ok(());
            }
            if motion
                && last.motion
                && matches!((&input, &last.input), (
                    Input::Pointer{geometry, ..}, Input::Pointer{geometry: previous, ..}
                ) if geometry == previous)
            {
                last.input = input;
                return Ok(());
            }
            if merge_scroll(&mut last.input, &input) {
                return Ok(());
            }
        }
        let new_clipboard = matches!(&input, Input::Clipboard(..) | Input::ClipboardImage(..));
        let clipboard_full = new_clipboard
            && pending
                .queue
                .iter()
                .filter(|item| {
                    matches!(item.input, Input::Clipboard(..) | Input::ClipboardImage(..))
                })
                .count()
                >= 4;
        if pending.queue.len() == INPUT_LIMIT
            && !motion
            && let Some(index) = pending.queue.iter().position(|item| {
                item.motion || matches!(item.input, Input::Scroll { .. } | Input::Wheel { .. })
            })
        {
            pending.queue.remove(index);
        }
        if new_clipboard && (clipboard_full || pending.queue.len() == INPUT_LIMIT) {
            return Err(Error::QueueFull);
        }
        if pending.queue.len() == INPUT_LIMIT
            && !motion
            && !matches!(input, Input::Scroll { .. } | Input::Wheel { .. })
        {
            drop(pending);
            self.stop(Some(Error::QueueFull));
            return Err(Error::QueueFull);
        }
        if pending.queue.len() == INPUT_LIMIT {
            // A motion or wheel report must not evict a button edge or end a drag.
            return Ok(());
        }
        pending.queue.push_back(QueuedInput {
            input,
            motion,
            automatic,
        });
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
            let now = Instant::now();
            let mut wait = None;
            if let Some(route) = &self.advanced.route {
                if pending.video_tick.is_none_or(|t| now >= t) {
                    pending.video_tick =
                        Some(now + Duration::from_millis(if route.hp() { 25 } else { 100 }));
                    return Some(Input::Video(crate::video::Signal::Tick));
                }
                wait = pending.video_tick.map(|t| t.saturating_duration_since(now));
            }
            if self.decoded_updates.load(Ordering::Acquire) == 0 {
                if self.advanced.rfb_allowed() {
                    use first_picture::{FirstPicture, Step};
                    let bytes = self.received_bytes.load(Ordering::Relaxed);
                    let picture = pending
                        .first_picture
                        .get_or_insert_with(|| FirstPicture::new(now, bytes));
                    match picture.poll(now, bytes) {
                        Step::Wait(delay) => wait = Some(wait.map_or(delay, |w| w.min(delay))),
                        Step::Refresh => return Some(Input::Refresh),
                        Step::Timeout => {
                            drop(pending);
                            self.close(Event::FirstPictureTimeout);
                            return None;
                        }
                    }
                } else {
                    // HP, privacy holds and pending virtual grants have
                    // their own deadlines. Begin afresh on an RFB handoff.
                    pending.first_picture = None;
                }
            }
            if let Some(input) = pending.queue.pop_front() {
                return Some(input.input);
            }
            if self.advanced.enabled {
                let mut active = self.advanced.transfer.lock().unwrap();
                if let Some(job) = active.as_mut() {
                    if !job.authorized(self) {
                        return Some(Input::CancelTransfer(job.id));
                    }
                    match job.staging_ready(now) {
                        Ok(Some(token)) => return Some(Input::FinishDownload(token)),
                        Ok(None) => (),
                        Err(reason) => return Some(Input::TimeoutTransfer(job.id, reason)),
                    }
                    use crate::exchange::Step;
                    match job.next(now) {
                        Step::Send(data, progress) => {
                            return Some(Input::FileChunk(job.id, data, progress.map(Box::new)));
                        }
                        Step::Wait(delay) => wait = Some(wait.map_or(delay, |w| w.min(delay))),
                        Step::Fail(reason) => return Some(Input::TimeoutTransfer(job.id, reason)),
                    }
                }
                drop(active);
                if let Some(delay) = self.advanced.reads.lock().unwrap().next_expiry(now) {
                    if delay.is_zero() {
                        return Some(Input::TimeoutImage);
                    }
                    wait = Some(wait.map_or(delay, |w| w.min(delay)));
                }
            }
            pending = if let Some(delay) = wait {
                self.ready.wait_timeout(pending, delay).unwrap().0
            } else {
                self.ready.wait(pending).unwrap()
            };
        }
    }

    fn stop(&self, reason: Option<Error>) {
        self.close(match reason {
            Some(Error::RemoteEnded) => Event::RemoteEnded,
            other => Event::Disconnected(other.unwrap_or(Error::Closed).to_string()),
        });
    }

    fn close(&self, terminal: Event) {
        let discarded = {
            let mut pending = self.pending.lock().unwrap();
            if self.closed.swap(true, Ordering::AcqRel) {
                return;
            }
            self.ready.notify_all();
            std::mem::take(&mut pending.queue)
        };
        if let Some(route) = &self.advanced.route {
            route.close();
        }
        let _ = self.socket.shutdown(Shutdown::Both);
        // Drop the receiver even while SessionControl handles are alive.
        // A producer blocked on back pressure must not outlive disconnect.
        drop(self.advanced.transfer.lock().unwrap().take());
        self.events.close(terminal);
        drop(discarded);
    }
}

struct ReadDeadline {
    #[cfg(windows)]
    control_timing: Option<crate::hp_media::ControlTiming>,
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
                    #[cfg(windows)]
                    if self.end.is_some()
                        && count != 0
                        && let Some(timing) = &self.control_timing
                    {
                        timing.observe(&self.socket);
                    }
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

fn open(
    host: &str,
    port: u16,
    deadline: Instant,
    cancel: &ConnectCancellation,
) -> Result<TcpStream, Error> {
    let addrs = ard_resolve::resolve(host, port, deadline, || cancel.is_cancelled())
        .map_err(Error::Address)?;
    let socket = ard_resolve::connect(
        ard_resolve::candidates(&addrs),
        deadline,
        Duration::from_secs(4),
        || cancel.is_cancelled(),
    );
    cancel.check()?;
    socket.map_err(Error::Address)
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
    let result = open_session(options, cancellation, display, quality, dial, None);
    cancellation.check()?;
    result
}

/// The built-in resolver and fallback rules for a direct link.
pub fn connect_advanced_direct(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
    quality: impl FnOnce(IpAddr) -> FrameQuality,
    advanced: AdvancedOptions,
) -> Result<Session, Error> {
    connect_advanced(options, cancellation, display, quality, open, advanced)
}

/// As with connect_with_dialer_by_peer, the dialer only supplies a connected
/// socket. Selection, authentication and encrypted traffic stay in this core.
pub fn connect_advanced(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
    quality: impl FnOnce(IpAddr) -> FrameQuality,
    dial: impl FnOnce(&str, u16, Instant, &ConnectCancellation) -> Result<TcpStream, Error>,
    advanced: AdvancedOptions,
) -> Result<Session, Error> {
    validate(&options, display)?;
    if advanced.choose_display.is_some()
        && !matches!(options.auth, Authentication::MacAccount { .. })
    {
        return Err(Error::Input("显示选择需要 Mac 账户。"));
    }
    if advanced.video.is_some() && display != DisplayMode::Virtual {
        return Err(Error::Input("高性能会话需要虚拟屏。"));
    }
    if let Some((w, h, s)) = advanced.virtual_size
        && (display != DisplayMode::Virtual || w == 0 || h == 0 || !matches!(s, 1 | 2))
    {
        return Err(Error::Input("虚拟屏幕尺寸无效。"));
    }
    cancellation.check()?;
    let result = open_session(
        options,
        cancellation,
        display,
        quality,
        dial,
        Some(advanced),
    );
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
        Authentication::Consent { name, .. } => {
            if display != DisplayMode::Shared
                || name.trim().is_empty()
                || name.trim().len() > 63
                || name.chars().any(|c| c.is_ascii_control())
            {
                return Err(Error::Input("共享请求需要原屏和有效的请求者名称。"));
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

// A quiet desktop can legitimately send no updates. Let TCP check the
// connection, without waking a healthy mobile client more often or asking
// for redundant full frames. Limit retries only after probes go unanswered.
fn configure_liveness(stream: &TcpStream) {
    let socket = SockRef::from(stream);
    let keepalive = TcpKeepalive::new().with_time(Duration::from_secs(30));
    #[cfg(any(windows, target_os = "android"))]
    let keepalive = keepalive
        .with_interval(Duration::from_secs(3))
        .with_retries(4);
    let _ = socket.set_tcp_keepalive(&keepalive);

    // Outstanding input suppresses idle probes. Keep a shorter OS policy
    // if one is already set, and leave non-Android transports alone.
    #[cfg(target_os = "android")]
    {
        let limit = Duration::from_secs(42);
        if let Ok(timeout) = socket.tcp_user_timeout()
            && timeout.is_none_or(|value| value > limit)
        {
            let _ = socket.set_tcp_user_timeout(Some(limit));
        }
    }
}

fn open_session(
    options: ConnectionOptions,
    cancellation: &ConnectCancellation,
    display: DisplayMode,
    quality: impl FnOnce(IpAddr) -> FrameQuality,
    dial: impl FnOnce(&str, u16, Instant, &ConnectCancellation) -> Result<TcpStream, Error>,
    advanced: Option<AdvancedOptions>,
) -> Result<Session, Error> {
    let consent = matches!(options.auth, Authentication::Consent { .. });
    let observe = matches!(options.auth, Authentication::Consent { observe: true, .. });
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let socket = dial(options.host.trim(), options.port, deadline, cancellation)?;
    let registration = cancellation.attach(socket.try_clone()?)?;
    let quality = quality(socket.peer_addr()?.ip());
    socket.set_nodelay(true)?;
    configure_liveness(&socket);
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    socket.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    let received_bytes = Arc::new(AtomicU64::new(0));
    let mut reader = Inbound {
        inner: BufReader::with_capacity(
            64 * 1024,
            ReadDeadline {
                #[cfg(windows)]
                control_timing: advanced
                    .as_ref()
                    .and_then(|options| options.video.as_ref())
                    .and_then(|video| video.control_timing.clone()),
                socket: socket.try_clone()?,
                end: Some(if consent {
                    Instant::now() + Duration::from_secs(90)
                } else {
                    deadline
                }),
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
        options.identity.as_ref(),
        advanced
            .as_ref()
            .and_then(|options| options.on_login_submitted.as_deref()),
    )?;
    let mut advanced = advanced;
    let mut display = display;
    if let Some(options) = &mut advanced
        && let Some(choose) = options.choose_display.take()
    {
        let before = Instant::now();
        let selected = choose(init.offer())?;
        cancellation.check()?;
        // Charge only time waiting for an explicit local answer to the UI
        // budget. Network reads still have their original, finite timeout.
        if !matches!(selected, crate::DisplayChoice::Configured) {
            let delay = before.elapsed();
            if delay > Duration::from_secs(90) {
                return Err(Error::Cancelled);
            }
            if let Some(end) = &mut reader.inner.get_mut().end {
                *end += delay;
            }
        }
        match selected {
            crate::DisplayChoice::Configured => {}
            crate::DisplayChoice::Shared => {
                display = DisplayMode::Shared;
                options.virtual_size = None;
                options.video = None;
            }
            crate::DisplayChoice::Virtual { size, video } => {
                size.mode()
                    .map_err(|_| Error::Input("虚拟屏幕尺寸无效。"))?;
                display = DisplayMode::Virtual;
                options.virtual_size = Some((size.width, size.height, size.scale));
                options.video = video;
            }
        }
    }
    let video = advanced.as_mut().and_then(|opts| opts.video.take());
    let virtual_granted = init.select(&mut reader, &mut writer.inner, display, video.is_some())?;
    let mut ext = AdvancedState::new(advanced, display, init.bitmap, observe);
    if display == DisplayMode::Virtual && ext.enabled {
        let request = ext
            .virtual_size
            .map(|(w, h, s)| crate::hp_control::DisplayRequest::new(w, h, s));
        let video = video.filter(|_| crate::hp_control::offers_high_performance(&init.bitmap));
        ext.route = Some(crate::video::Route::new(virtual_granted, video, request)?);
    }
    // HP always starts with adaptive as its standard fallback. A fresh
    // standard dial evaluates the real peer again.
    ext.automatic_quality = if ext.route.as_ref().is_some_and(|r| r.hp()) {
        FrameQuality::Adaptive
    } else {
        quality
    };
    drop(options);
    let native = init.native;
    let (events, receiver) = EventQueue::channel();
    let shared = Arc::new(Shared {
        advanced: ext,
        native,
        clipboard_id: AtomicU32::new(0),
        clipboard_sync: AtomicBool::new(false),
        clipboard_caller_requests: AtomicBool::new(false),
        socket,
        closed: AtomicBool::new(false),
        viewport: AtomicU64::new(0),
        input_geometry: AtomicU32::new(0),
        pending: Mutex::new(PendingInputs::default()),
        ready: Condvar::new(),
        frame: Mutex::new(Mailbox::default()),
        received_bytes,
        decoded_updates: AtomicU64::new(0),
        coalesced_frames: AtomicU64::new(0),
        snapshot_micros: AtomicU64::new(0),
        framebuffer: Mutex::new(FrameDecodeStats::default()),
        events,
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
            use crate::video::driver::Driver;
            let mut driver = match shared
                .advanced
                .route
                .as_ref()
                .map(|r| Driver::start(&shared, &writer, r))
                .transpose()
            {
                Ok(driver) => driver,
                Err(e) => {
                    shared.stop(Some(e));
                    return;
                }
            };
            let mut pointer = PointerState::default();
            let mut geometry = 0;
            while let Some(input) = shared.receive_input(&mut geometry) {
                let result = match input {
                    Input::Video(signal) => match &mut driver {
                        Some(driver) => driver.handle(signal, &mut pointer),
                        None => Err(Error::Protocol("未建立虚拟屏。")),
                    },
                    input => {
                        if input.active()
                            && let Some(driver) = &driver
                        {
                            driver.note_input();
                        }
                        input.send(&writer, &shared, &mut pointer)
                    }
                };
                if let Err(error) = result {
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
    })
}

#[cfg(test)]
mod tests {
    mod displays;
    mod resize;

    use super::*;
    use crate::wire::Tunnel;

    #[cfg(any(windows, target_os = "android"))]
    #[test]
    fn quiet_desktop_uses_transport_probes_without_a_read_deadline() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _peer = listener.accept().unwrap();
        configure_liveness(&stream);
        let socket = SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), 4);
        assert_eq!(stream.read_timeout().unwrap(), None);
        #[cfg(target_os = "android")]
        {
            assert_eq!(
                socket.tcp_keepalive_time().unwrap(),
                Duration::from_secs(30)
            );
            assert_eq!(
                socket.tcp_keepalive_interval().unwrap(),
                Duration::from_secs(3)
            );
            let limit = socket.tcp_user_timeout().unwrap().unwrap();
            assert!(limit <= Duration::from_secs(42));
        }
    }

    struct MemoryRfb {
        protocol: Protocol,
        shared: Arc<Shared>,
        events: EventReceiver,
        outbound: Mutex<Outbound<Vec<u8>>>,
    }

    impl MemoryRfb {
        fn new() -> Self {
            let (sender, events) = EventQueue::channel();
            let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
                .unwrap()
                .into();
            let shared = Arc::new(Shared {
                native: true,
                advanced: AdvancedState::default(),
                clipboard_id: AtomicU32::new(0),
                clipboard_sync: AtomicBool::new(false),
                clipboard_caller_requests: AtomicBool::new(false),
                socket,
                closed: AtomicBool::new(false),
                viewport: AtomicU64::new(0),
                input_geometry: AtomicU32::new(0),
                pending: Mutex::new(PendingInputs::default()),
                ready: Condvar::new(),
                frame: Mutex::new(Mailbox::default()),
                received_bytes: Arc::new(AtomicU64::new(0)),
                decoded_updates: AtomicU64::new(0),
                coalesced_frames: AtomicU64::new(0),
                snapshot_micros: AtomicU64::new(0),
                framebuffer: Mutex::new(FrameDecodeStats::default()),
                events: sender,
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
            self.receive_encrypted(&message)
        }

        fn receive_encrypted(&mut self, message: &[u8]) -> Result<(), Error> {
            let mut encrypted = Vec::new();
            Tunnel::new(&[17; 16], [4; 16])
                .write(&mut encrypted, message)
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

    fn advanced_rfb(view_only: bool) -> (MemoryRfb, SessionControl) {
        resume_rfb(view_only, false)
    }

    fn resume_rfb(view_only: bool, resume_as_viewer: bool) -> (MemoryRfb, SessionControl) {
        let mut rfb = MemoryRfb::new();
        let mut bitmap = [0u8; 16];
        bitmap[2] = 1;
        Arc::get_mut(&mut rfb.shared).unwrap().advanced = AdvancedState::new(
            Some(AdvancedOptions {
                view_only,
                resume_as_viewer,
                ..Default::default()
            }),
            DisplayMode::Shared,
            bitmap,
            false,
        );
        rfb.shared
            .input_geometry
            .store(rfb.shared.geometry().2, Ordering::Release);
        let control = SessionControl {
            shared: rfb.shared.clone(),
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&rfb.shared))),
        };
        (rfb, control)
    }

    #[test]
    fn first_visible_virtual_frame_releases_only_its_latest_authenticated_cursor() {
        use crate::{
            hp_control::{StreamConfig, VideoCodec},
            video::{Route, VideoOptions},
        };
        fn display(flags: u32) -> Vec<u8> {
            let mut v = vec![0, 20, 0, 5, 0, 2, 0, 1, 0, 2, 0, 1, 0, 0, 0, 1];
            v.extend_from_slice(&flags.to_be_bytes());
            v.extend_from_slice(&[0, 0]);
            v
        }

        let mut rfb = MemoryRfb::new();
        let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
        Arc::get_mut(&mut rfb.shared).unwrap().advanced.route =
            Some(Route::new(false, Some(video), None).unwrap());
        let shared = rfb.shared.clone();
        let route = shared.advanced.route.as_ref().unwrap();
        let control = SessionControl {
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&shared))),
            shared: shared.clone(),
        };
        let rect = [0; 4];
        route.encrypted();
        let shape = |id: u8| [0, 0, 0, id, 0, 0, 0, 0];
        rfb.receive(&[(1105, rect, &display(6)), (1104, rect, &shape(3))])
            .unwrap();
        rfb.receive(&[(1105, rect, &display(5)), (1104, rect, &shape(4))])
            .unwrap();
        rfb.no_frame();
        assert!(!control.accepts_input());
        // A contradictory authenticated report invalidates the old cursor,
        // even when the console and new virtual desktop have the same size.
        rfb.receive(&[(1105, rect, &display(6)), (1105, rect, &display(5))])
            .unwrap();
        let mut stream = StreamConfig {
            generation: 1,
            ..Default::default()
        };
        stream.answer.video.width = 2;
        stream.answer.video.height = 1;
        route.offered(stream.generation);
        assert!(route.activated(stream, Default::default()));
        assert!(control.before_present(1));
        assert!(control.presented(1));
        rfb.no_frame();
        assert!(control.accepts_input());
        rfb.receive(&[(1104, rect, &shape(7))]).unwrap();
        assert!(matches!(rfb.events.try_recv(), Ok(Event::SystemCursor(7))));
        route.cursor_event(&shared, None);
        rfb.no_frame();
    }

    #[test]
    fn standard_quality_is_only_applied_after_authorized_hp_fallback() {
        use crate::{
            hp_control::{Failure, VideoCodec},
            video::{Route, VideoOptions},
        };
        use FrameQuality::*;
        let mut rfb = MemoryRfb::new();
        let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
        let ext = &mut Arc::get_mut(&mut rfb.shared).unwrap().advanced;
        ext.enabled = true;
        ext.standard_quality = Some(Gray16);
        ext.route = Some(Route::new(true, Some(video), None).unwrap());
        let shared = &rfb.shared;
        let route = shared.advanced.route.as_ref().unwrap();
        setup(shared, &rfb.outbound, 2, 1, ReducedColor).unwrap();
        let login = std::mem::take(&mut rfb.outbound.lock().unwrap().inner);
        let hp = crate::protocol::apple_encodings(Adaptive, true, true);
        assert!(login.windows(hp.len()).any(|v| v == hp));
        route.encrypted();
        assert_eq!(shared.standard_quality(), None);
        Input::Quality(Halftone)
            .send(&rfb.outbound, shared, &mut PointerState::default())
            .unwrap();
        assert!(rfb.outbound.lock().unwrap().inner.is_empty());
        assert_eq!(
            route.finish_hp(Failure::NoMessage1, false),
            crate::VideoOutcome::Standard
        );
        crate::protocol::resume_rfb(&rfb.outbound, shared).unwrap();
        let wire = &rfb.outbound.lock().unwrap().inner;
        assert!(wire.starts_with(&crate::protocol::apple_encodings(Gray16, true, false)));
        assert_eq!(shared.advanced.info.lock().unwrap().quality, Some(Gray16));
    }

    #[test]
    fn pending_hp_resize_suppresses_pointer_but_keeps_keyboard_wire_order() {
        use crate::{
            hp_control::{DisplayRequest, StreamConfig, VideoCodec},
            video::{Route, VideoOptions},
        };
        let mut rfb = MemoryRfb::new();
        let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
        Arc::get_mut(&mut rfb.shared).unwrap().advanced.route =
            Some(Route::new(true, Some(video), None).unwrap());
        let shared = rfb.shared.clone();
        let route = shared.advanced.route.as_ref().unwrap();
        let control = SessionControl {
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&shared))),
            shared: shared.clone(),
        };
        assert!(!control.accepts_keyboard_input());
        route.encrypted();
        let mut stream = StreamConfig {
            generation: 1,
            ..Default::default()
        };
        stream.answer.video.width = 2;
        stream.answer.video.height = 1;
        route.offered(stream.generation);
        assert!(route.activated(stream, Default::default()));
        assert!(control.before_present(1) && control.presented(1));
        assert!(control.accepts_input());
        assert!(
            route
                .begin_resize(DisplayRequest::new(1440, 900, 1), false)
                .unwrap()
        );
        assert!(control.accepts_keyboard_input());
        assert!(!control.accepts_input());
        let mut state = PointerState::default();
        for input in [
            Input::Key {
                keysym: 97,
                pressed: true,
            },
            Input::Pointer {
                x: 1,
                y: 0,
                buttons: 1,
                geometry: Some(shared.geometry().2),
            },
            Input::Key {
                keysym: 97,
                pressed: false,
            },
        ] {
            input.send(&rfb.outbound, &shared, &mut state).unwrap();
        }
        assert_eq!(
            rfb.outbound.lock().unwrap().inner,
            [4, 1, 0, 0, 0, 0, 0, 97, 4, 0, 0, 0, 0, 0, 0, 97]
        );
        route.resize_done(true);
        assert!(control.accepts_input());
        control.disconnect();
        assert!(!control.accepts_keyboard_input());
    }

    #[test]
    fn negotiated_cursor_is_coalesced_without_becoming_available_before_first_frame() {
        use crate::{
            hp_control::{StreamConfig, VideoCodec},
            video::{Route, VideoOptions},
        };
        let mut rfb = MemoryRfb::new();
        Arc::get_mut(&mut rfb.shared).unwrap().advanced.route = Some(
            Route::new(
                false,
                Some(VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}))),
                None,
            )
            .unwrap(),
        );
        let shared = rfb.shared.clone();
        let route = shared.advanced.route.as_ref().unwrap();
        let control = SessionControl {
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&shared))),
            shared: shared.clone(),
        };
        route.encrypted();
        let report = crate::display::DisplayInfo {
            version: 5,
            width: 2,
            height: 1,
            current: 1,
            flags: 5,
            displays: vec![],
        };
        route.display_info(&report, (2, 1));
        for id in [2, 4, 9] {
            rfb.receive(&[(1104, [0; 4], &[0, 0, 0, id, 0, 0, 0, 0])])
                .unwrap();
        }
        rfb.no_frame();
        let mut stream = StreamConfig {
            generation: 3,
            ..Default::default()
        };
        stream.answer.video.width = 2;
        stream.answer.video.height = 1;
        route.offered(stream.generation);
        assert!(route.activated(stream, Default::default()));
        assert!(control.before_present(3));
        assert!(!control.presented(2));
        rfb.no_frame();
        assert!(control.presented(3));
        assert!(matches!(rfb.events.try_recv(), Ok(Event::SystemCursor(9))));
        rfb.no_frame();
    }

    fn setup_rectangle(login: [u8; 16], key: [u8; 16], iv: [u8; 16]) -> Vec<u8> {
        use aes::cipher::{BlockEncrypt, KeyInit};
        let mut rect = vec![0; 8];
        rect.extend_from_slice(&1103i32.to_be_bytes());
        rect.extend_from_slice(&1u32.to_be_bytes());
        for block in [key, iv] {
            let mut block = block.into();
            aes::Aes128::new(&login.into()).encrypt_block(&mut block);
            rect.extend_from_slice(&block);
        }
        rect
    }

    #[test]
    fn first_encrypted_raster_requires_its_own_complete_coverage() {
        for virtual_login in [true, false] {
            for stage in ["earlier", "before", "after", "partial", "empty"] {
                let mut rfb = MemoryRfb::new();
                if virtual_login {
                    Arc::get_mut(&mut rfb.shared).unwrap().advanced.route =
                        Some(crate::video::Route::new(true, None, None).unwrap());
                }
                let (login, key, iv) = ([3; 16], [5; 16], [7; 16]);
                rfb.protocol = Protocol::new(2, 1, Some(login.into())).unwrap();
                let setup = setup_rectangle(login, key, iv);
                let mut pixels = vec![0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0];
                if stage == "partial" {
                    pixels[5] = 1;
                    pixels.extend_from_slice(&OLD_PIXELS[..4]);
                } else {
                    pixels.extend_from_slice(&OLD_PIXELS);
                }
                let mut plain = |rects: &[&[u8]]| {
                    let mut message = vec![0, 0, 0, rects.len() as u8];
                    for rect in rects {
                        message.extend_from_slice(rect);
                    }
                    let mut reader = Inbound {
                        inner: message.as_slice(),
                        tunnel: None,
                    };
                    rfb.protocol
                        .read_message(&mut reader, &rfb.outbound, &rfb.shared)
                        .unwrap();
                    assert!(reader.inner.is_empty());
                    rfb.no_frame();
                };
                match stage {
                    "earlier" | "partial" => {
                        plain(&[&pixels]);
                        plain(&[&setup]);
                    }
                    "before" => plain(&[&pixels, &setup]),
                    "after" => plain(&[&setup, &pixels]),
                    _ => plain(&[&setup]),
                }
                let response = std::mem::take(&mut rfb.outbound.lock().unwrap().inner);
                assert_eq!(&response[..8], &[18, 0, 0, 2, 0, 1, 0, 0]);
                let mut encrypted = Inbound {
                    inner: &response[8..],
                    tunnel: Some(Tunnel::new(&key, iv)),
                };
                if stage != "empty" {
                    let mut request = [0; 26];
                    encrypted.read_exact(&mut request).unwrap();
                    assert_eq!(&request[..10], &[3, 0, 0, 0, 0, 0, 0, 2, 0, 1]);
                    assert_eq!(&request[10..14], &[9, 0, 0, 1]);
                }
                assert!(encrypted.inner.is_empty());
                rfb.receive(&[(0, [1, 0, 1, 1], &[20, 0, 0, 0])]).unwrap();
                rfb.no_frame();
                // The old left tile must not become a valid CopyRect source.
                rfb.receive(&[(1, [1, 0, 1, 1], &[0, 0, 0, 0])]).unwrap();
                rfb.no_frame();
                rfb.receive(&[(0, [0, 0, 1, 1], &[21, 0, 0, 0])]).unwrap();
                rfb.no_frame();
                rfb.receive(&[(0, [1, 0, 1, 1], &[22, 0, 0, 0])]).unwrap();
                assert_eq!(rfb.frame().bgra, [21, 0, 0, 255, 22, 0, 0, 255]);
            }
        }
    }

    #[test]
    fn virtual_request_is_sent_once_after_tunnel_ack_when_login_was_not_granted() {
        use crate::hp_control::{DisplayRequest, VideoCodec, virtual_display_message};
        use crate::video::{Route, VideoOptions};
        use std::io::Read;

        let size = Some(DisplayRequest::new(1920, 1080, 2));
        let request = virtual_display_message(size).unwrap();
        for granted in [false, true] {
            let mut rfb = MemoryRfb::new();
            let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
            Arc::get_mut(&mut rfb.shared).unwrap().advanced.route =
                Some(Route::new(granted, Some(video), size).unwrap());
            setup(&rfb.shared, &rfb.outbound, 2, 1, FrameQuality::FullColor).unwrap();
            let setup = std::mem::take(&mut rfb.outbound.lock().unwrap().inner);
            assert_eq!(&setup[66..70], &[10, 0, 0, u8::from(granted)]);
            let mut messages = &setup[70..];
            if granted {
                messages = messages.strip_prefix(&request[..]).unwrap();
            }
            assert!(messages.starts_with(&crate::display::select_message(None)));
            assert!(!messages.windows(request.len()).any(|w| w == request));

            // A successful 1103 consumes the login material once. The ACK
            // ends the plaintext stream and the next record is encrypted.
            let login = [3; 16];
            let key = [5; 16];
            let iv = [7; 16];
            rfb.protocol = Protocol::new(2, 1, Some(login.into())).unwrap();
            let mut message = vec![0, 0, 0, 1];
            message.extend(setup_rectangle(login, key, iv));
            let mut reader = Inbound {
                inner: message.as_slice(),
                tunnel: None,
            };
            rfb.protocol
                .read_message(&mut reader, &rfb.outbound, &rfb.shared)
                .unwrap();
            let response = std::mem::take(&mut rfb.outbound.lock().unwrap().inner);
            assert_eq!(&response[..8], &[18, 0, 0, 2, 0, 1, 0, 0]);
            let mut encrypted = Inbound {
                inner: &response[8..],
                tunnel: Some(Tunnel::new(&key, iv)),
            };
            if !granted {
                let mut actual = vec![0; request.len()];
                encrypted.read_exact(&mut actual).unwrap();
                assert_eq!(actual, request);
            }
            assert!(encrypted.inner.is_empty());
            assert!(rfb.receive(&[(1103, [0; 4], &message[16..])]).is_err());
            assert!(rfb.outbound.lock().unwrap().inner.is_empty());
        }
    }

    #[test]
    fn reconnect_as_viewer_never_requests_a_transient_control_grant() {
        for (locked, paused) in [(true, true), (false, true), (true, false), (false, false)] {
            let (rfb, control) = resume_rfb(locked, paused);
            setup(&rfb.shared, &rfb.outbound, 2, 1, FrameQuality::FullColor).unwrap();
            let may_send = !(locked || paused);
            assert_eq!(
                &rfb.outbound.lock().unwrap().inner[66..70],
                &[10, 0, 0, u8::from(may_send)]
            );
            assert_eq!(control.accepts_input(), may_send);
            assert_eq!(control.accepts_keyboard_input(), may_send);
            assert_eq!(control.request_clipboard().is_ok(), may_send);
            assert_eq!(control.can_toggle_view_only(), !locked);
            assert_eq!(control.set_view_only(false).is_ok(), !locked);
            assert_eq!(control.accepts_input(), !locked);
        }
    }

    #[test]
    fn one_chord_is_one_queue_entry_and_releases_only_its_own_keys() {
        let (rfb, control) = advanced_rfb(false);
        for bad in [
            &[][..],
            &[0xffeb, 0, -0xffeb],
            &[i32::MIN],
            &[0x0111_0000],
            &[42; 1025],
        ] {
            assert!(control.key_batch(bad).is_err());
        }
        control
            .key_batch(&[0xffe1, 0xffeb, 99, -99, -0xffeb])
            .unwrap();
        control.set_view_only(true).unwrap();
        assert!(control.key_batch(&[99, -99]).is_err());
        let pending = std::mem::take(&mut rfb.shared.pending.lock().unwrap().queue);
        assert_eq!(pending.len(), 2);
        let mut state = PointerState::default();
        for item in pending {
            item.input
                .send(&rfb.outbound, &rfb.shared, &mut state)
                .unwrap();
        }
        let out = rfb.outbound.lock().unwrap();
        let edges = out.inner[..48]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|key| {
                assert_eq!(key[0], 4);
                i32::from_be_bytes(key[4..].try_into().unwrap()) * if key[1] == 1 { 1 } else { -1 }
            })
            .collect::<Vec<_>>();
        assert_eq!(edges, [0xffe1, 0xffeb, 99, -99, -0xffeb, -0xffe1]);
    }

    #[test]
    fn view_only_is_a_session_boundary_and_cannot_be_promoted() {
        let (rfb, control) = advanced_rfb(true);
        assert!(!control.accepts_input());
        assert!(control.set_view_only(false).is_err());
        assert!(control.clipboard("ignored").is_err());
        assert!(control.key(120, true).is_err());
        assert!(control.pointer(1, 0, 1).is_err());
        assert!(control.scroll_pixels(0, 0, 0.1, -1.0).is_err());
        assert!(control.magnify(0, 0, 1, 1.2).is_err());
        assert!(control.request_clipboard().is_err());
        assert!(rfb.shared.pending.lock().unwrap().queue.is_empty());
    }

    fn file_rfb(view_only: bool) -> (MemoryRfb, SessionControl) {
        let mut rfb = MemoryRfb::new();
        let mut bitmap = [0u8; 16];
        for tag in [14, 30, 32, 34] {
            bitmap[tag / 8] |= 0x80 >> (tag % 8);
        }
        Arc::get_mut(&mut rfb.shared).unwrap().advanced = AdvancedState::new(
            Some(AdvancedOptions {
                view_only,
                ..Default::default()
            }),
            DisplayMode::Shared,
            bitmap,
            false,
        );
        let control = SessionControl {
            shared: rfb.shared.clone(),
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&rfb.shared))),
        };
        (rfb, control)
    }

    impl MemoryRfb {
        fn next_transfer(&self) -> Input {
            self.shared
                .receive_input(&mut self.shared.geometry().2)
                .unwrap()
        }
        fn write_input(&self, input: Input) {
            input
                .send(&self.outbound, &self.shared, &mut PointerState::default())
                .unwrap();
        }
        fn file_packet(&mut self, command: u16, body: &[u8]) {
            let id = self
                .shared
                .advanced
                .transfer
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .id;
            let mut bytes = vec![34, 0];
            bytes.extend(((body.len() + 8) as u32).to_be_bytes());
            bytes.extend(1u16.to_be_bytes());
            bytes.extend(command.to_be_bytes());
            bytes.extend(id.to_be_bytes());
            bytes.extend(body);
            let mut encrypted = Vec::new();
            Tunnel::new(&[17; 16], [4; 16])
                .write(&mut encrypted, &bytes)
                .unwrap();
            self.protocol
                .read_message(
                    &mut Inbound {
                        inner: encrypted.as_slice(),
                        tunnel: Some(Tunnel::new(&[17; 16], [4; 16])),
                    },
                    &self.outbound,
                    &self.shared,
                )
                .unwrap();
        }
        fn feed_download(&mut self, data: &[u8], resource: &[u8]) {
            self.write_input(self.next_transfer());
            let mut body = vec![0; 106];
            body[0] = 1;
            body[34..42].copy_from_slice(&(resource.len() as u64).to_be_bytes());
            body[42..50].copy_from_slice(&(data.len() as u64).to_be_bytes());
            body[101] = 1;
            body[104] = b'x';
            self.file_packet(101, &body);
            if !data.is_empty() || !resource.is_empty() {
                let mut chunk = ((data.len() + resource.len()) as u32)
                    .to_be_bytes()
                    .to_vec();
                chunk.extend(data);
                chunk.extend(resource);
                self.file_packet(102, &chunk);
                assert!(
                    matches!(self.events.try_recv(), Ok(Event::Studio(crate::StudioEvent::TransferProgress { done, total })) if done == total && done == (data.len()+resource.len()) as u64)
                );
            }
            self.file_packet(104, &[]);
        }
    }

    #[test]
    fn download_writer_distinguishes_empty_files_and_never_exposes_resource_forks() {
        use crate::StudioEvent;
        let (_readonly, viewer) = file_rfb(true);
        assert!(viewer.download_writer("/x".into(), Vec::new()).is_err());
        let (_ordinary, unsupported) = advanced_rfb(false);
        assert!(
            unsupported
                .download_writer("/x".into(), Vec::new())
                .is_err()
        );
        let (mut rfb, control) = file_rfb(false);
        assert!(control.download_writer("/../x".into(), Vec::new()).is_err());
        for (data, resource) in [
            (&b""[..], &b""[..]),
            (&b""[..], &b"fork"[..]),
            (&b"payload"[..], &b"fork"[..]),
        ] {
            let receipt = control.download_writer("/x".into(), Vec::new()).unwrap();
            assert!(control.download_file("/another".into()).is_err());
            assert!(control.set_view_only(true).is_err());
            rfb.feed_download(data, resource);
            let ready = rfb.next_transfer();
            assert!(matches!(ready, Input::FinishDownload(token) if token == receipt.token()));
            assert!(rfb.events.try_recv().is_err());
            rfb.write_input(ready);
            let Ok(Event::Studio(StudioEvent::DownloadReady { name, size, token })) =
                rfb.events.try_recv()
            else {
                panic!("missing DownloadReady")
            };
            assert_eq!(name, "x");
            assert_eq!(size, data.len() as u64);
            assert_eq!(receipt.take(token).unwrap(), data);
            control.download_file("/x".into()).unwrap();
            rfb.feed_download(data, resource);
            assert!(
                matches!(rfb.events.try_recv(), Ok(Event::Studio(StudioEvent::Downloaded { name, data: content })) if name == "x" && content == data)
            );
        }
    }

    #[test]
    fn cancelled_staging_cannot_publish_or_replace_a_new_request() {
        let (mut rfb, control) = file_rfb(false);
        let receipt = control.download_writer("/x".into(), Vec::new()).unwrap();
        rfb.feed_download(b"cancel", b"");
        let old = receipt.token();
        let pending = rfb.next_transfer();
        control.cancel_transfer().unwrap();
        rfb.write_input(pending);
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::Studio(crate::StudioEvent::TransferError(_)))
        ));
        assert!(receipt.take(old).is_none());
        let receipt = control.download_writer("/x".into(), Vec::new()).unwrap();
        rfb.write_input(rfb.next_transfer()); // stale CancelTransfer
        rfb.feed_download(b"current", b"");
        let current = rfb.next_transfer();
        rfb.write_input(Input::FinishDownload(old));
        assert!(rfb.events.try_recv().is_err());
        let token = receipt.token();
        assert_ne!(token, old);
        control.disconnect();
        rfb.write_input(current);
        assert!(receipt.take(token).is_none());
    }

    #[test]
    fn upload_reader_respects_admission_backpressure_and_drops_on_disconnect() {
        struct Reads(mpsc::Sender<usize>);
        impl Read for Reads {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.send(buf.len()).unwrap();
                buf.fill(43);
                Ok(buf.len())
            }
        }
        let launch = |control: &SessionControl, size: u64| {
            let (tx, rx) = mpsc::channel();
            let result = control.upload_reader(
                "private.bin".into(),
                "/Users/fixture".into(),
                size,
                0,
                Reads(tx),
            );
            (result, rx)
        };
        let max = crate::exchange::MAX_FILE as u64;
        let (_observer, readonly) = file_rfb(true);
        let (_ordinary, unsupported) = advanced_rfb(false);
        let (rfb, control) = file_rfb(false);
        for (c, n) in [(&readonly, max), (&unsupported, max), (&control, max + 1)] {
            let (result, rx) = launch(c, n);
            assert!(result.is_err());
            assert!(matches!(
                rx.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            ));
        }
        let (result, rx) = launch(&control, max);
        result.unwrap();
        let (other, unused) = launch(&control, max);
        assert!(other.is_err());
        assert!(matches!(
            unused.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(control.set_view_only(true).is_err());
        // Four queued chunks and exactly one in the producer. No wire
        // packet is consumed in this test, so the producer now sleeps.
        for _ in 0..5 {
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 32768);
        }
        control.disconnect();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(3)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert!(rfb.shared.advanced.transfer.lock().unwrap().is_none());
        assert!(launch(&control, 42).0.is_err());
    }

    #[test]
    fn upload_cancellation_before_write_is_local_and_never_affects_the_next_job() {
        let (rfb, control) = file_rfb(false);
        let mut geometry = rfb.shared.geometry().2;
        let mut pointer = PointerState::default();
        let next = || {
            rfb.shared
                .advanced
                .transfer
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .id
        };
        control
            .upload_reader("x".into(), "/".into(), 1, 42, io::Cursor::new([42]))
            .unwrap();
        let old = next();
        control.cancel_transfer().unwrap();
        rfb.shared
            .receive_input(&mut geometry)
            .unwrap()
            .send(&rfb.outbound, &rfb.shared, &mut pointer)
            .unwrap();
        assert!(rfb.shared.advanced.transfer.lock().unwrap().is_none());
        assert!(rfb.outbound.lock().unwrap().inner.is_empty());
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::Studio(crate::StudioEvent::TransferError(_)))
        ));
        control.download_file("/next.bin".into()).unwrap();
        // A stale packet or cancel carrying an unrelated id cannot transmit.
        let current = next();
        let stale = if old == current { old ^ 1 } else { old };
        for input in [
            Input::CancelTransfer(stale),
            Input::FileChunk(stale, vec![1], None),
        ] {
            input
                .send(&rfb.outbound, &rfb.shared, &mut pointer)
                .unwrap();
        }
        assert_eq!(next(), current);
        assert!(rfb.outbound.lock().unwrap().inner.is_empty());
        rfb.shared
            .receive_input(&mut geometry)
            .unwrap()
            .send(&rfb.outbound, &rfb.shared, &mut pointer)
            .unwrap();
        let before = rfb.outbound.lock().unwrap().inner.len();
        // Simulate a permission transition before cancellation.
        rfb.shared.advanced.view_only.set(true);
        control.cancel_transfer().unwrap();
        rfb.shared
            .receive_input(&mut geometry)
            .unwrap()
            .send(&rfb.outbound, &rfb.shared, &mut pointer)
            .unwrap();
        let output = rfb.outbound.lock().unwrap();
        assert_eq!(
            &output.inner[before..before + 10],
            &[34, 0, 0, 0, 0, 8, 0, 1, 0, 5]
        );
        assert_eq!(&output.inner[before + 10..], &current.to_be_bytes());
        assert!(rfb.shared.advanced.transfer.lock().unwrap().is_none());
    }

    #[test]
    fn upload_chunk_dequeued_before_hp_gate_closes_sends_only_job_scoped_cancel() {
        use crate::{
            hp_control::VideoCodec,
            video::{Route, VideoOptions},
        };
        let mut rfb = MemoryRfb::new();
        let mut pointer = PointerState::default();
        let mut job =
            crate::exchange::Job::upload("file.bin".into(), "/".into(), vec![43; 65536], 0)
                .unwrap();
        let id = job.id;
        let first = job.next(Instant::now());
        let chunk = job.next(Instant::now());
        let cancel = job.cancel();
        job.bind(WriteGrant::capture(&rfb.shared));
        *rfb.shared.advanced.transfer.lock().unwrap() = Some(job);
        let send = |rfb: &MemoryRfb, step, p: &mut PointerState| {
            let crate::exchange::Step::Send(bytes, _) = step else {
                panic!("missing packet")
            };
            Input::FileChunk(id, bytes, None)
                .send(&rfb.outbound, &rfb.shared, p)
                .unwrap();
        };
        send(&rfb, first, &mut pointer);
        assert!(!rfb.outbound.lock().unwrap().inner.is_empty());
        rfb.outbound.lock().unwrap().inner.clear();
        Arc::get_mut(&mut rfb.shared).unwrap().advanced.route = Some(
            Route::new(
                false,
                Some(VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}))),
                None,
            )
            .unwrap(),
        );
        assert!(!rfb.shared.advanced.exchange_allowed());
        send(&rfb, chunk, &mut pointer);
        assert_eq!(rfb.outbound.lock().unwrap().inner, cancel);
        assert!(rfb.shared.advanced.transfer.lock().unwrap().is_none());
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::Studio(crate::StudioEvent::TransferError(_)))
        ));
    }

    #[test]
    fn clipboard_promise_only_hints_after_an_authorized_text_fetch() {
        let (mut rfb, c) = advanced_rfb(false);
        c.set_clipboard_notifications(true).unwrap();
        rfb.write_input(rfb.next_transfer());
        let promise = [31, 0, 0, 0, 0, 0, 0, 19, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1];
        for case in ["unsolicited", "image", "empty", "text", "revoked"] {
            match case {
                "unsolicited" => (),
                "image" => c.request_image().unwrap(),
                _ => c.request_clipboard().unwrap(),
            }
            if case != "unsolicited" {
                rfb.write_input(rfb.next_transfer());
            }
            if case == "revoked" {
                c.set_view_only(true).unwrap();
            }
            let queued = rfb.outbound.lock().unwrap().inner.len();
            if case == "empty" {
                let mut empty = promise;
                empty[15] = 0;
                rfb.receive_encrypted(&empty[..16]).unwrap();
            } else {
                rfb.receive_encrypted(&promise).unwrap();
            }
            assert!(matches!(
                rfb.events.try_recv(),
                Ok(Event::ClipboardUnavailable)
            ));
            if case == "text" {
                assert!(matches!(
                    rfb.events.try_recv(),
                    Ok(Event::ClipboardDataNeeded)
                ));
            }
            assert!(rfb.events.try_recv().is_err(), "{case}");
            // A hint never sends cached text from the protocol thread.
            assert_eq!(rfb.outbound.lock().unwrap().inner.len(), queued);
        }
    }

    #[test]
    fn clipboard_text_flavors_respect_encoding_and_prefer_explicit_utf8() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let (mut rfb, c) = advanced_rfb(false);
        let mut read = |formats: &[(&str, &[u8])]| {
            let mut board = (formats.len() as u32).to_be_bytes().to_vec();
            for (name, data) in formats {
                board.extend_from_slice(&(name.len() as u32).to_be_bytes());
                board.extend_from_slice(name.as_bytes());
                board.extend_from_slice(&[0; 8]);
                board.extend_from_slice(&(data.len() as u32).to_be_bytes());
                board.extend_from_slice(data);
            }
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&board).unwrap();
            let packed = encoder.finish().unwrap();
            let mut packet = vec![0x1f, 0, 0, 0, 0, 0, 0, 17];
            packet.extend_from_slice(&(board.len() as u32).to_be_bytes());
            packet.extend_from_slice(&(packed.len() as u32).to_be_bytes());
            packet.extend_from_slice(&packed);
            c.request_clipboard().unwrap();
            rfb.write_input(rfb.next_transfer());
            rfb.receive_encrypted(&packet).unwrap();
            match rfb.events.try_recv().unwrap() {
                Event::Clipboard(text) => Some(text),
                Event::ClipboardUnavailable => None,
                _ => panic!("unexpected pasteboard reply"),
            }
        };
        let text = "中文🌙";
        let le: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<_> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let native = "public.utf16-plain-text";
        let external = "public.utf16-external-plain-text";
        let plain = "public.plain-text";
        for (name, data) in [
            (native, le.as_slice()),
            (external, be.as_slice()),
            (native, &[&[0xfe, 0xff][..], &be].concat()[..]),
            (external, &[&[0xff, 0xfe][..], &le].concat()[..]),
            (plain, text.as_bytes()),
            ("NSStringPboardType", text.as_bytes()),
        ] {
            assert_eq!(read(&[(name, data)]).as_deref(), Some(text), "{name}");
        }
        let best = ("public.utf8-plain-text", text.as_bytes());
        assert_eq!(read(&[(plain, b"other"), best]).as_deref(), Some(text));
        assert_eq!(read(&[(native, &[1])]), None);
        assert_eq!(read(&[(external, &[0xd8, 0])]), None);
        assert_eq!(read(&[(plain, b"\xff")]), None);
    }

    #[test]
    fn clipboard_gate_denial_retires_only_the_slots_already_armed_by_the_caller() {
        let (mut rfb, c) = advanced_rfb(false);
        for image in [false, true] {
            if image {
                c.request_image().unwrap();
            } else {
                c.request_clipboard().unwrap();
            }
            let staged = rfb.next_transfer();
            c.set_view_only(true).unwrap();
            let before = rfb.outbound.lock().unwrap().inner.len();
            rfb.write_input(staged);
            assert_eq!(rfb.outbound.lock().unwrap().inner.len(), before);
            assert!(matches!(
                rfb.events.try_recv(),
                Ok(Event::ClipboardUnavailable)
            ));
            assert!(!rfb.shared.advanced.reads.lock().unwrap().front().0);
            rfb.write_input(rfb.next_transfer());
            c.set_view_only(false).unwrap();
            rfb.write_input(rfb.next_transfer());
            assert!(rfb.events.try_recv().is_err());
        }
        c.request_clipboard().unwrap();
        rfb.write_input(rfb.next_transfer());
        c.set_view_only(true).unwrap();
        // Body arrives after the permission change but before the mode packet.
        rfb.receive_encrypted(&crate::exchange::text_message(17, "old").unwrap())
            .unwrap();
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::ClipboardUnavailable)
        ));
        assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 0);
        rfb.write_input(rfb.next_transfer());
        assert!(rfb.events.try_recv().is_err());
        c.set_view_only(false).unwrap();
        rfb.write_input(rfb.next_transfer());
        c.request_clipboard().unwrap();
        rfb.write_input(rfb.next_transfer());
        rfb.receive_encrypted(&crate::exchange::text_message(18, "now").unwrap())
            .unwrap();
        assert!(matches!(rfb.events.try_recv(), Ok(Event::Clipboard(text)) if text == "now"));
        assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 18);
    }

    #[test]
    fn clipboard_retired_slot_without_a_writable_successor_has_no_followup() {
        for blocked in [false, true] {
            let (mut rfb, c) = advanced_rfb(false);
            c.request_clipboard().unwrap();
            rfb.write_input(rfb.next_transfer());
            c.set_view_only(true).unwrap();
            rfb.write_input(rfb.next_transfer());
            assert!(matches!(
                rfb.events.try_recv(),
                Ok(Event::ClipboardUnavailable)
            ));
            c.set_view_only(false).unwrap();
            rfb.write_input(rfb.next_transfer());
            if blocked {
                c.request_image().unwrap();
                rfb.write_input(rfb.next_transfer());
                c.set_view_only(true).unwrap(); // before the mode packet arrives
            }
            rfb.receive_encrypted(&crate::exchange::text_message(8, "old").unwrap())
                .unwrap();
            assert!(rfb.events.try_recv().is_err());
            assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 0);
            if blocked {
                rfb.write_input(rfb.next_transfer());
                assert!(matches!(
                    rfb.events.try_recv(),
                    Ok(Event::ClipboardUnavailable)
                ));
                assert!(rfb.events.try_recv().is_err());
            }
        }
    }

    #[test]
    fn clipboard_missing_revoked_reply_cannot_relabel_an_ambiguous_body_as_current() {
        let (mut rfb, c) = advanced_rfb(false);
        c.request_image().unwrap();
        rfb.write_input(rfb.next_transfer());
        c.set_view_only(true).unwrap();
        rfb.write_input(rfb.next_transfer());
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::ClipboardUnavailable)
        ));
        c.set_view_only(false).unwrap();
        rfb.write_input(rfb.next_transfer());
        c.request_clipboard().unwrap();
        rfb.write_input(rfb.next_transfer());
        // The image request never replied. On the wire a response to our
        // new request cannot be distinguished from a late image response.
        let before = rfb.outbound.lock().unwrap().inner.len();
        rfb.receive_encrypted(&crate::exchange::text_message(23, "ambiguous").unwrap())
            .unwrap();
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::Studio(crate::StudioEvent::ClipboardAmbiguous))
        ));
        assert!(rfb.events.try_recv().is_err());
        assert_eq!(rfb.outbound.lock().unwrap().inner.len(), before);
        assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 0);
        assert_eq!(
            rfb.shared.advanced.reads.lock().unwrap().front(),
            (true, Some(false))
        );
        // Only a subsequent body can complete the current request.
        rfb.receive_encrypted(&crate::exchange::text_message(24, "checked").unwrap())
            .unwrap();
        assert!(matches!(rfb.events.try_recv(), Ok(Event::Clipboard(t)) if t == "checked"));
        assert!(rfb.events.try_recv().is_err());
    }

    #[test]
    fn clipboard_revocation_during_decode_preserves_reply_order_after_resume() {
        let (mut rfb, c) = advanced_rfb(false);
        c.request_image().unwrap();
        c.request_clipboard().unwrap();
        for _ in 0..2 {
            rfb.write_input(rfb.next_transfer());
        }
        let (tracked, kind) = rfb.shared.advanced.reads.lock().unwrap().front();
        let grant = WriteGrant::capture(&rfb.shared);
        assert!(tracked && kind == Some(true));
        c.set_view_only(true).unwrap();
        rfb.write_input(rfb.next_transfer());
        for _ in 0..2 {
            assert!(matches!(
                rfb.events.try_recv(),
                Ok(Event::ClipboardUnavailable)
            ));
        }
        c.set_view_only(false).unwrap();
        rfb.write_input(rfb.next_transfer());
        c.request_image().unwrap();
        rfb.write_input(rfb.next_transfer());
        rfb.shared
            .complete_read(tracked, Some((4, Event::Clipboard("stale".into()), grant)));
        assert!(rfb.events.try_recv().is_err()); // decoding began before revocation
        rfb.receive_encrypted(&crate::exchange::text_message(5, "old").unwrap())
            .unwrap();
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::Studio(crate::StudioEvent::ClipboardAmbiguous))
        ));
        assert!(rfb.events.try_recv().is_err());
        assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 0);
        let img = b"\x89PNG\r\n\x1a\nfixture";
        let packet = crate::exchange::image_message(img).unwrap();
        rfb.receive_encrypted(&packet).unwrap();
        assert!(
            matches!(rfb.events.try_recv(), Ok(Event::Studio(crate::StudioEvent::ClipboardImage {data,..})) if data == img)
        );
        assert!(rfb.events.try_recv().is_err());
    }

    #[test]
    fn image_preparation_keeps_wire_order_and_rechecks_the_live_session() {
        let payload = b"\x89PNG\r\n\x1a\nsynthetic";
        let prepare = || crate::PreparedClipboardImage::prepare(payload).unwrap();
        assert!(crate::PreparedClipboardImage::prepare(b"bad").is_err());
        let (_readonly, observer) = advanced_rfb(true);
        assert!(observer.clipboard_image_prepared(prepare()).is_err());
        let (rfb, control) = advanced_rfb(false);
        let old = prepare();
        control.set_view_only(true).unwrap();
        assert!(control.clipboard_image_prepared(old).is_err());
        let (ready, sender) = advanced_rfb(false);
        sender.clipboard_image_prepared(prepare()).unwrap();
        sender.key(118, true).unwrap();
        sender.key(118, false).unwrap();
        ready.shared.clipboard_id.store(42, Ordering::Release);
        let mut pointer = PointerState::default();
        let mut geometry = ready.shared.geometry().2;
        for _ in 0..3 {
            ready
                .shared
                .receive_input(&mut geometry)
                .unwrap()
                .send(&ready.outbound, &ready.shared, &mut pointer)
                .unwrap();
        }
        let mut expected = crate::exchange::image_message(payload).unwrap();
        expected[4..8].copy_from_slice(&42u32.to_be_bytes());
        expected.extend([4, 1, 0, 0, 0, 0, 0, 118, 4, 0, 0, 0, 0, 0, 0, 118]);
        assert_eq!(ready.outbound.lock().unwrap().inner, *expected);
        assert_eq!(rfb.shared.pending.lock().unwrap().queue.len(), 1);
    }

    #[test]
    fn unnegotiated_ard_side_button_does_not_consume_the_next_message() {
        let (rfb, control) = advanced_rfb(false);
        let mut state = PointerState::default();
        let mut viewport = rfb.shared.geometry().2;
        for (buttons, actual) in [(128, 0), (129, 1), (130, 4), (132, 2), (128, 0)] {
            control.pointer(1, 0, buttons).unwrap();
            control.key(65, true).unwrap();
            for _ in 0..2 {
                rfb.shared
                    .receive_input(&mut viewport)
                    .unwrap()
                    .send(&rfb.outbound, &rfb.shared, &mut state)
                    .unwrap();
            }
            assert_eq!(
                std::mem::take(&mut rfb.outbound.lock().unwrap().inner),
                [5, actual, 0, 1, 0, 0, 4, 1, 0, 0, 0, 0, 0, 65]
            );
        }
    }

    #[test]
    fn view_only_transition_finishes_keyboard_and_magnification_in_wire_order() {
        let (rfb, control) = advanced_rfb(false);
        assert!(control.supports_magnify());
        assert!(control.magnify(1, 0, 0, 1.0).is_err());
        assert!(control.scroll_pixels(1, 0, f32::INFINITY, 1.0).is_err());
        control.key(120, true).unwrap();
        control.magnify(1, 0, 1, 1.25).unwrap();
        control.set_view_only(true).unwrap();
        assert!(!control.accepts_input());
        assert!(control.key(122, true).is_err());
        control.set_view_only(false).unwrap();
        assert!(control.accepts_input());
        control.key(121, true).unwrap();
        let mut pointer = PointerState::default();
        let mut geometry = rfb.shared.geometry().2;
        for _ in 0..5 {
            let input = rfb.shared.receive_input(&mut geometry).unwrap();
            input
                .send(&rfb.outbound, &rfb.shared, &mut pointer)
                .unwrap();
        }
        let mut expected = vec![4, 1, 0, 0, 0, 0, 0, 120];
        expected.extend(crate::gestures::magnify(1, 0, 1, 1.25));
        expected.extend(crate::gestures::magnify(1, 0, 8, 1.));
        expected.extend([
            4, 0, 0, 0, 0, 0, 0, 120, 21, 0, 0, 0, 0, 0, 0, 0, 10, 0, 0, 0, 10, 0, 0, 1, 4, 1, 0,
            0, 0, 0, 0, 121,
        ]);
        assert_eq!(rfb.outbound.lock().unwrap().inner, expected);
    }

    #[test]
    fn display_selection_rejects_missing_ids_and_uses_the_combined_pseudo_id() {
        let (mut rfb, control) = advanced_rfb(false);
        assert!(control.select_display(Some(5)).is_err());
        let mut report = vec![
            0, 76, 0, 5, 0, 2, 0, 1, 0, 2, 0, 1, 0, 0, 0, 5, 0, 0, 0, 4, 0, 1,
        ];
        report.resize(78, 0);
        report[41] = 5;
        rfb.receive(&[(1105, [0, 0, 2, 1], &report)]).unwrap();
        assert!(
            matches!(rfb.events.try_recv(), Ok(Event::Studio(crate::StudioEvent::Displays{ref displays,..})) if displays[0].id==5)
        );
        control.select_display(Some(5)).unwrap();
        control.select_display(None).unwrap();
        let mut pointer = PointerState::default();
        let mut geometry = rfb.shared.geometry().2;
        for _ in 0..2 {
            let input = rfb.shared.receive_input(&mut geometry).unwrap();
            input
                .send(&rfb.outbound, &rfb.shared, &mut pointer)
                .unwrap();
        }
        assert!(
            rfb.outbound
                .lock()
                .unwrap()
                .inner
                .ends_with(&[13, 0, 0, 0, 0, 0, 0, 5, 13, 1, 0, 0, 0, 0, 0, 0])
        );
    }

    #[test]
    fn consent_rejects_invalid_labels_and_virtual_login_before_dial() {
        for (name, display) in [
            (" ", DisplayMode::Shared),
            ("bad\nname", DisplayMode::Shared),
            ("Guest", DisplayMode::Virtual),
        ] {
            let opts = ConnectionOptions {
                host: "127.0.0.1".into(),
                port: 5900,
                identity: None,
                auth: Authentication::Consent {
                    name: name.into(),
                    observe: true,
                },
            };
            assert!(matches!(
                connect_advanced(
                    opts,
                    &ConnectCancellation::default(),
                    display,
                    |_| FrameQuality::FullColor,
                    |_, _, _, _| panic!("invalid request dialed"),
                    AdvancedOptions::default()
                ),
                Err(Error::Input(_))
            ));
        }
    }

    const OLD_PIXELS: [u8; 8] = [9, 0, 0, 0, 7, 0, 0, 0];

    #[test]
    fn bad_clipboards_preserve_framing_but_a_truncated_record_is_fatal() {
        let mut rfb = MemoryRfb::new();
        rfb.shared
            .clipboard_caller_requests
            .store(true, Ordering::Release);
        let mut stream = Vec::new();
        let mut tx = Tunnel::new(&[17; 16], [4; 16]);
        let mut clipboard = |id: u32, plain: u32, packed: u32, bytes: &[u8]| {
            let mut data = vec![0x1f, 0, 0, 0];
            data.extend_from_slice(&id.to_be_bytes());
            data.extend_from_slice(&plain.to_be_bytes());
            data.extend_from_slice(&packed.to_be_bytes());
            data.extend_from_slice(bytes);
            tx.write(&mut stream, &data).unwrap();
        };
        clipboard(1, u32::MAX, 0, &[]);
        clipboard(2, 4, 3, &[1, 2, 3]); // Invalid zlib, valid message boundary
        clipboard(3, 0, u32::MAX, &[0xff]); // A truncated payload, not a 4 GiB allocation
        let mut reader = Inbound {
            inner: stream.as_slice(),
            tunnel: Some(Tunnel::new(&[17; 16], [4; 16])),
        };
        let mut read = || {
            rfb.protocol
                .read_message(&mut reader, &rfb.outbound, &rfb.shared)
        };
        read().unwrap();
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::ClipboardTooLarge)
        ));
        read().unwrap();
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::ClipboardUnavailable)
        ));
        assert!(matches!(read(), Err(Error::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof));
        assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 2);
        assert!(rfb.events.try_recv().is_err());
    }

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
        let mut mailbox = Mailbox::default();
        let mut pixels = Pixels::new(3, 1).unwrap();
        let left = Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        let right = Rect { x: 2, ..left };

        assert!(!mailbox.update(&pixels, vec![pixels.full()]));
        let first = mailbox.latest.take().unwrap();

        pixels.data[0] = 34;
        assert!(!mailbox.update(&pixels, vec![left]));
        mailbox.latest.take();
        mailbox.recycled = Some(first);

        pixels.data[8] = 12;
        assert!(!mailbox.update(&pixels, vec![right]));
        let final_frame = mailbox.latest.take().unwrap();
        assert_eq!(final_frame.bgra, pixels.data);
        assert_eq!(final_frame.damage, vec![right]);
    }

    #[test]
    fn full_event_queue_keeps_latest_pixels_and_delivers_terminal_after_clipboard() {
        let mut rfb = MemoryRfb::new();
        for index in 0..32 {
            rfb.shared.send_event(Event::Clipboard(index.to_string()));
        }
        rfb.shared.send_event(Event::SystemCursor(1));
        rfb.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
        rfb.receive(&[(0, [1, 0, 1, 1], &[42, 0, 0, 0])]).unwrap();
        rfb.shared.send_event(Event::SystemCursor(2));
        rfb.shared.send_event(Event::ClipboardUnavailable);
        for index in 0..32 {
            assert!(
                matches!(rfb.events.try_recv(), Ok(Event::Clipboard(text)) if text == index.to_string())
            );
        }
        assert_eq!(rfb.frame().bgra, [9, 0, 0, 255, 42, 0, 0, 255]);
        assert!(matches!(rfb.events.try_recv(), Ok(Event::SystemCursor(2))));
        assert!(
            matches!(rfb.events.try_recv(), Ok(Event::Disconnected(reason)) if reason == Error::EventQueueFull.to_string())
        );
        assert!(matches!(
            rfb.events.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn reconnect_isolates_old_input_and_requires_fresh_complete_pixels() {
        for n in 1..=30 {
            let mut old = MemoryRfb::new();
            old.receive(&[(0, [0, 0, 2, 1], &OLD_PIXELS)]).unwrap();
            old.frame();
            old.shared
                .queue(Input::Key {
                    keysym: 42,
                    pressed: true,
                })
                .unwrap();
            old.shared
                .enqueue(
                    Input::Clipboard(
                        Zeroizing::new("old".into()),
                        WriteGrant::capture(&old.shared),
                    ),
                    true,
                )
                .unwrap();
            old.shared
                .stop(Some(Error::Io(io::ErrorKind::ConnectionReset.into())));
            assert!(old.shared.pending.lock().unwrap().queue.is_empty());
            assert!(
                old.shared
                    .queue(Input::Key {
                        keysym: 42,
                        pressed: false
                    })
                    .is_err()
            );

            let mut fresh = MemoryRfb::new();
            fresh.receive(&[(0, [0, 0, 1, 1], &[n, 0, 0, 0])]).unwrap();
            fresh.no_frame();
            fresh.receive(&[(0, [1, 0, 1, 1], &[0, n, 0, 0])]).unwrap();
            assert_eq!(fresh.frame().bgra, [n, 0, 0, 255, 0, n, 0, 255]);
            let mut geometry = fresh.shared.geometry().2;
            fresh
                .shared
                .queue(Input::Key {
                    keysym: 97,
                    pressed: true,
                })
                .unwrap();
            fresh
                .shared
                .receive_input(&mut geometry)
                .unwrap()
                .send(&fresh.outbound, &fresh.shared, &mut PointerState::default())
                .unwrap();
            assert!(!fresh.outbound.lock().unwrap().inner.is_empty());
            assert!(fresh.shared.pending.lock().unwrap().queue.is_empty());
        }
    }

    #[test]
    fn mac_user_end_is_distinct_from_transport_loss() {
        let mut rfb = MemoryRfb::new();
        let mut inbound = Inbound {
            inner: &[0x14, 0, 0, 4, 0, 0, 0, 1][..],
            tunnel: None,
        };
        let err = rfb
            .protocol
            .read_message(&mut inbound, &rfb.outbound, &rfb.shared)
            .unwrap_err();
        rfb.shared.stop(Some(err));
        assert!(matches!(rfb.events.try_recv(), Ok(Event::RemoteEnded)));
        let another = MemoryRfb::new();
        another
            .shared
            .stop(Some(Error::Io(io::ErrorKind::ConnectionReset.into())));
        assert!(matches!(
            another.events.try_recv(),
            Ok(Event::Disconnected(_))
        ));
    }

    #[test]
    fn automatic_text_merges_without_displacing_manual_text_or_key_release() {
        let rfb = MemoryRfb::new();
        let text = |s: &str| {
            Input::Clipboard(
                Zeroizing::new(s.to_owned()),
                WriteGrant::capture(&rfb.shared),
            )
        };
        for i in 0..20 {
            rfb.shared.enqueue(text(&i.to_string()), true).unwrap();
        }
        for s in ["manual", "two", "three"] {
            rfb.shared.queue(text(s)).unwrap();
        }
        assert!(rfb.shared.queue(text("full")).is_err());
        rfb.shared
            .queue(Input::Key {
                keysym: 42,
                pressed: false,
            })
            .unwrap();
        let mut geometry = rfb.shared.geometry().2;
        for expected in ["19", "manual", "two", "three"] {
            assert!(
                matches!(rfb.shared.receive_input(&mut geometry),Some(Input::Clipboard(s, _)) if s.as_str()==expected)
            );
        }
        assert!(matches!(
            rfb.shared.receive_input(&mut geometry),
            Some(Input::Key {
                keysym: 42,
                pressed: false
            })
        ));
    }

    #[test]
    fn pausing_with_an_unsent_automatic_copy_keeps_ordered_input() {
        let rfb = MemoryRfb::new();
        let control = SessionControl {
            shared: rfb.shared.clone(),
            _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&rfb.shared))),
        };
        control.sync_clipboard_text("before paste").unwrap();
        control.key(42, false).unwrap();
        control.sync_clipboard_text("uncommitted").unwrap();
        control.set_clipboard_notifications(false).unwrap();
        let mut geometry = rfb.shared.geometry().2;
        assert!(
            matches!(rfb.shared.receive_input(&mut geometry), Some(Input::Clipboard(s, _)) if s.as_str()=="before paste")
        );
        assert!(matches!(
            rfb.shared.receive_input(&mut geometry),
            Some(Input::Key { pressed: false, .. })
        ));
        assert!(matches!(
            rfb.shared.receive_input(&mut geometry),
            Some(Input::ClipboardSync { enabled: false, .. })
        ));
    }

    #[test]
    fn releasing_button_evicts_only_motion_when_queue_is_full() {
        let rfb = MemoryRfb::new();
        let mut geometry = rfb.shared.geometry().2;
        let pointer = |x, buttons| Input::Pointer {
            x,
            y: 0,
            buttons,
            geometry: Some(rfb.shared.geometry().2),
        };
        rfb.shared.queue(pointer(1, 1)).unwrap();
        rfb.shared.queue(pointer(2, 1)).unwrap();
        rfb.shared.queue(pointer(3, 1)).unwrap();
        for code in 0..INPUT_LIMIT as u32 - 2 {
            rfb.shared
                .queue(Input::Key {
                    keysym: code,
                    pressed: true,
                })
                .unwrap();
        }
        rfb.shared.queue(pointer(4, 1)).unwrap();
        rfb.shared.queue(pointer(5, 0)).unwrap();
        assert!(matches!(
            rfb.shared.receive_input(&mut geometry),
            Some(Input::Pointer {
                x: 1,
                buttons: 1,
                ..
            })
        ));
        for expected in 0..INPUT_LIMIT as u32 - 2 {
            assert!(
                matches!(rfb.shared.receive_input(&mut geometry), Some(Input::Key { keysym, .. }) if keysym == expected)
            );
        }
        assert!(matches!(
            rfb.shared.receive_input(&mut geometry),
            Some(Input::Pointer {
                x: 5,
                buttons: 0,
                ..
            })
        ));
    }

    #[test]
    fn a_wheel_cannot_discard_the_only_pending_release_or_disconnect() {
        let rfb = MemoryRfb::new();
        let mut geometry = rfb.shared.geometry().2;
        for buttons in [1, 0] {
            rfb.shared
                .queue(Input::Pointer {
                    x: 0,
                    y: 0,
                    buttons,
                    geometry: Some(geometry),
                })
                .unwrap();
            if buttons == 1 {
                rfb.shared.receive_input(&mut geometry).unwrap();
            }
        }
        for keysym in 1..INPUT_LIMIT as u32 {
            rfb.shared
                .queue(Input::Key {
                    keysym,
                    pressed: true,
                })
                .unwrap();
        }
        rfb.shared
            .queue(Input::Scroll {
                x: 0,
                y: 0,
                delta_x: 0,
                delta_y: 1,
                geometry,
            })
            .unwrap();
        assert!(matches!(
            rfb.shared.receive_input(&mut geometry),
            Some(Input::Pointer { buttons: 0, .. })
        ));
    }

    #[test]
    fn scroll_coalesces_only_compatible_deltas_and_keeps_every_unit() {
        let rfb = MemoryRfb::new();
        let mut geometry = rfb.shared.geometry().2;
        for (x, dy) in [(0, 12), (0, 12), (0, 16), (1, 4), (1, -4)] {
            rfb.shared
                .queue(Input::Scroll {
                    x,
                    y: 0,
                    delta_x: 0,
                    delta_y: dy,
                    geometry,
                })
                .unwrap();
        }
        for (x, dy) in [(0, 24), (0, 16), (1, 4), (1, -4)] {
            assert!(
                matches!(rfb.shared.receive_input(&mut geometry), Some(Input::Scroll { x: actual_x, delta_y: actual_y, .. }) if (actual_x, actual_y) == (x, dy))
            );
        }
        assert!(rfb.shared.pending.lock().unwrap().queue.is_empty());
    }
}
