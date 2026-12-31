use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use aes::Aes128;
use aes::cipher::{Block, BlockDecrypt, KeyInit};
use zeroize::Zeroizing;

use crate::StudioEvent;
use crate::display::{DisplayInfo, select_message};
use crate::exchange::{PASTEBOARD_TEXT, text_message};
use crate::frame::{Codecs, Inflate, Pixels};
use crate::gestures;
use crate::session::{Shared, TypingGrant, WriteGrant};
use crate::video::Signal;
use crate::wire::{Inbound, MAX_TEXT, Outbound, ReadWire, Tunnel, invalid};
use crate::{Cursor, Error, Event, FrameQuality, Rect};

const PIXEL_FORMAT: [u8; 20] = [
    0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
];
const STANDARD_ENCODINGS: &[i32] = &[1, 16, 6, 5, 2, 0, -223, -224, -239];
const APPLE_ENCODINGS: &[i32] = &[
    16, 6, 0, 1, 5, 2, 1100, 1101, 1103, 1104, 1105, -223, -224, -239,
];
const ARD_ENCRYPTION_REQUEST: [u8; 12] = [0x12, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0, 1];
const ARD_ENCRYPTION_ACK: [u8; 8] = [0x12, 0, 0, 2, 0, 1, 0, 0];
const MAX_PASTEBOARD: usize = 8 * MAX_TEXT;

type TunnelMaterial = (Zeroizing<[u8; 16]>, Zeroizing<[u8; 16]>);

fn send(writer: &Mutex<Outbound<impl Write>>, data: &[u8]) -> io::Result<()> {
    writer.lock().unwrap().send(data)
}

/// Encoding and waiting for a busy writer can both outlive the grant.
fn send_authorized(
    writer: &Mutex<Outbound<impl Write>>,
    shared: &Shared,
    grant: WriteGrant,
    data: &[u8],
) -> io::Result<()> {
    let mut out = writer.lock().unwrap();
    if grant.valid(shared) {
        out.send(data)?;
    }
    Ok(())
}

fn request_clipboard(
    writer: &Mutex<Outbound<impl Write>>,
    shared: &Shared,
    grant: WriteGrant,
    image: bool,
    explicit: bool,
) -> Result<(), Error> {
    let mut out = writer.lock().unwrap();
    if !grant.valid(shared) {
        drop(out);
        // The explicit caller has already armed a slot. Retire all earlier
        // reads before reporting this unsent request, preserving FIFO order.
        if shared.advanced.enabled && explicit {
            shared.retire_reads(|reads| reads.cancel() + 1);
        }
        return Ok(());
    }
    if shared.advanced.enabled {
        shared.advanced.reads.lock().unwrap().push(image, grant)?;
    }
    out.send(&clipboard_request(
        shared.clipboard_id.load(Ordering::Acquire),
    ))?;
    Ok(())
}

const CANCELLED: &str = "传输已取消。";

fn cancel_transfer(
    writer: &Mutex<Outbound<impl Write>>,
    shared: &Shared,
    id: u32,
    reason: &'static str,
) -> io::Result<()> {
    let mut active = shared.advanced.transfer.lock().unwrap();
    if let Some(job) = active.as_ref().filter(|j| j.id == id) {
        let message = job.remote_cancel();
        *active = None;
        drop(active);
        if let Some(message) = message {
            send(writer, &message)?;
        }
        shared.send_event(Event::Studio(StudioEvent::TransferError(reason.to_owned())));
    }
    Ok(())
}

fn full_request(width: u16, height: u16, incremental: bool) -> [u8; 10] {
    let mut data = [3, u8::from(incremental), 0, 0, 0, 0, 0, 0, 0, 0];
    data[6..8].copy_from_slice(&width.to_be_bytes());
    data[8..10].copy_from_slice(&height.to_be_bytes());
    data
}

fn auto_update(width: u16, height: u16) -> [u8; 16] {
    let mut data = [9, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    data[12..14].copy_from_slice(&width.to_be_bytes());
    data[14..16].copy_from_slice(&height.to_be_bytes());
    data
}

fn request_update(
    out: &mut Outbound<impl Write>,
    shared: &Shared,
    width: u16,
    height: u16,
    initial: bool,
) -> io::Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    let quiet = !initial
        && shared
            .advanced
            .route
            .as_ref()
            .is_some_and(|r| r.quiet.load(Ordering::Acquire));
    if !quiet {
        out.send(&full_request(width, height, false))?;
    }
    if shared.native {
        out.send(&auto_update(width, height))?;
    }
    Ok(())
}

fn refresh_rfb(
    writer: &Mutex<Outbound<impl Write>>,
    shared: &Shared,
    width: u16,
    height: u16,
) -> io::Result<()> {
    request_update(&mut writer.lock().unwrap(), shared, width, height, false)
}

pub(crate) fn resume_rfb(writer: &Mutex<Outbound<impl Write>>, shared: &Shared) -> io::Result<()> {
    let quality = shared
        .advanced
        .standard_quality
        .unwrap_or(FrameQuality::Adaptive);
    let (w, h) = shared.dimensions();
    let mut out = writer.lock().unwrap();
    out.send(&apple_encodings(quality, true, false))?;
    request_update(&mut out, shared, w, h, false)?;
    drop(out);
    shared.advanced.info.lock().unwrap().quality = Some(quality);
    Ok(())
}

/// Apple selects the first supported data encoding. High performance has
/// its own marker pair around the same adaptive fallback as the reference
/// viewer. Classic API users keep their old, minimal pseudo-encoding list.
pub(crate) fn apple_encodings(quality: FrameQuality, advanced: bool, hp: bool) -> Vec<u8> {
    let mut list = Vec::with_capacity(24);
    if hp {
        list.push(1010);
    }
    match if hp { FrameQuality::Adaptive } else { quality } {
        FrameQuality::FullColor => (),
        FrameQuality::ReducedColor => list.push(1002),
        FrameQuality::Adaptive => list.extend([1011, 1002]),
        FrameQuality::Gray16 => list.push(1001),
        FrameQuality::Halftone => list.push(1000),
    }
    if advanced || hp {
        list.extend([
            16, 6, 0, 1, 5, 2, 1100, 1101, 1102, 1103, 1104, 1105, 1107, 1109, -223, -224, -239,
        ]);
    } else {
        list.extend_from_slice(APPLE_ENCODINGS);
    }
    if hp {
        list.push(1110);
    }
    set_encodings(&list)
}

fn set_encodings(encodings: &[i32]) -> Vec<u8> {
    let mut data = vec![2, 0];
    data.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for encoding in encodings {
        data.extend_from_slice(&encoding.to_be_bytes());
    }
    data
}

pub(crate) fn setup(
    shared: &Shared,
    writer: &Mutex<Outbound<impl Write>>,
    width: u16,
    height: u16,
    quality: FrameQuality,
) -> io::Result<()> {
    if shared.native {
        let mut viewer = [0; 66];
        viewer[..10].copy_from_slice(&[0x21, 0, 0, 62, 0, 1, 0, 0, 0, 2]);
        viewer[13] = 6;
        viewer[17] = 1;
        viewer[25] = 15;
        viewer[34..45].copy_from_slice(&[0xb0, 0, 0x0c, 0x03, 0x90, 0, 0, 0, 0, 0, 0x40]);
        let route = shared.advanced.route.as_ref();
        let hp = route.is_some_and(|r| r.hp());
        let quality = shared.advanced.standard_quality.unwrap_or(quality);
        let encodings = apple_encodings(quality, shared.advanced.enabled, hp);
        if shared.advanced.enabled {
            shared.advanced.info.lock().unwrap().quality =
                Some(if hp { FrameQuality::Adaptive } else { quality });
        }
        send(writer, &viewer)?;
        let control = !shared.advanced.view_only.get() && !route.is_some_and(|r| r.needs_observe());
        send(writer, &[0x0a, 0, 0, u8::from(control)])?;
        if let Some(route) = route
            && (hp || route.request.is_some())
            && !route.media_only
        {
            let message = crate::hp_control::virtual_display_message(route.request)
                .map_err(|_| invalid("虚拟屏幕尺寸无效。"))?;
            send(writer, &message)?;
        }
        send(writer, &select_message(None))?;
        send(writer, &clipboard_sync(false))?;
        send(writer, &encodings)?;
        send(writer, &PIXEL_FORMAT)?;
        send(writer, &encodings)?;
        send(writer, &ARD_ENCRYPTION_REQUEST)?;
    } else {
        send(writer, &PIXEL_FORMAT)?;
        send(writer, &set_encodings(STANDARD_ENCODINGS))?;
    }
    request_update(&mut writer.lock().unwrap(), shared, width, height, true)
}

pub(crate) enum Input {
    Video(Signal),
    ViewportChanged,
    SelectDisplay(Option<u32>),
    Quality(FrameQuality),
    /// Apply the latest automatic choice without committing a user choice.
    ReconcileDisplay,
    ViewOnly(bool),
    Wheel {
        x: u16,
        y: u16,
        dx: f32,
        dy: f32,
        geometry: u32,
    },
    Magnify {
        x: u16,
        y: u16,
        phase: u8,
        ratio: f64,
        geometry: u32,
    },
    Pointer {
        x: u16,
        y: u16,
        buttons: u8,
        // None means the pointer was sampled while the new picture was
        // unconfirmed. Preserve its edges in order, never replay its position.
        geometry: Option<u32>,
    },
    Key {
        keysym: u32,
        pressed: bool,
    },
    KeyBatch(Zeroizing<Vec<i32>>),
    Scroll {
        x: u16,
        y: u16,
        delta_x: i16,
        delta_y: i16,
        geometry: u32,
    },
    TypeText(Zeroizing<String>, TypingGrant),
    Clipboard(Zeroizing<String>, WriteGrant),
    ClipboardSync {
        enabled: bool,
        caller_requests: bool,
    },
    RequestClipboard {
        image: bool,
        grant: WriteGrant,
    },
    TimeoutImage,
    ClipboardImage(Zeroizing<Vec<u8>>, WriteGrant),
    FileChunk(u32, Vec<u8>, Option<Box<StudioEvent>>),
    FinishDownload(crate::DownloadToken),
    CancelTransfer(u32),
    TimeoutTransfer(u32, &'static str),
    Refresh,
}

#[derive(Default)]
pub(crate) struct PointerState {
    position: (u16, u16),
    buttons: u8,
    released_on_resize: u8,
    skip_held_click: bool,
    magnify: Option<(u16, u16)>,
    pressed: Vec<u32>,
    /// None is the combined view requested in the initial session setup.
    sent_display: Option<u32>,
}

impl PointerState {
    fn track_key(&mut self, keysym: u32, pressed: bool) -> Result<(), Error> {
        if pressed {
            if !self.pressed.contains(&keysym) {
                if self.pressed.len() >= 512 {
                    return Err(Error::Input("按下的按键过多。"));
                }
                self.pressed.push(keysym);
            }
        } else {
            self.pressed.retain(|key| *key != keysym);
        }
        Ok(())
    }

    pub(crate) fn buttons_down(&self) -> bool {
        self.buttons != 0
    }
}

impl Input {
    pub(crate) fn active(&self) -> bool {
        match self {
            Self::KeyBatch(edges) => edges.iter().any(|&edge| edge > 0),
            Self::Key { pressed: true, .. }
            | Self::Pointer {
                buttons: 1..,
                geometry: Some(_),
                ..
            }
            | Self::Wheel { .. }
            | Self::Scroll { .. } => true,
            _ => false,
        }
    }

    pub(crate) fn send(
        self,
        writer: &Mutex<Outbound<impl Write>>,
        shared: &Shared,
        state: &mut PointerState,
    ) -> Result<(), Error> {
        let (width, height, viewport) = shared.geometry();
        if let Some(route) = &shared.advanced.route {
            let locked = !route.input();
            // ard-patch.js _sendMouse consumes the entire chord through the
            // first all-up event. Filtering individual buttons can turn an
            // added right button into a click on the replacement desktop.
            if let Self::Pointer {
                buttons, geometry, ..
            } = self
                && (locked || geometry.is_none() || state.skip_held_click)
            {
                state.skip_held_click = buttons != 0;
                if buttons == 0 {
                    state.released_on_resize = 0;
                }
                return Ok(());
            }
            if locked
                && matches!(
                    self,
                    Self::Wheel { .. } | Self::Scroll { .. } | Self::Magnify { .. }
                )
            {
                return Ok(());
            }
            if !route.exchange()
                && !matches!(
                    self,
                    Self::ViewOnly(true)
                        | Self::ClipboardSync { .. }
                        | Self::Refresh
                        | Self::ViewportChanged
                        | Self::FileChunk(..)
                        | Self::FinishDownload(_)
                        | Self::CancelTransfer(_)
                        | Self::TimeoutTransfer(..)
                        | Self::TimeoutImage
                        | Self::RequestClipboard { .. }
                )
            {
                return Ok(());
            }
        }
        if matches!(self, Self::ViewportChanged | Self::ViewOnly(true))
            && let Some((x, y)) = state.magnify.take()
        {
            send(writer, &gestures::magnify(x, y, 8, 1.0))?;
        }
        match self {
            Self::Video(_) => return Err(Error::Protocol("未分派视频控制消息。")),
            Self::Wheel {
                x,
                y,
                dx,
                dy,
                geometry,
            } => {
                if geometry == viewport && width != 0 && height != 0 {
                    send(
                        writer,
                        &gestures::wheel(x.min(width - 1), y.min(height - 1), dx, dy),
                    )?;
                }
            }
            Self::Magnify {
                x,
                y,
                phase,
                ratio,
                geometry,
            } => {
                if geometry == viewport && width != 0 && height != 0 && state.buttons == 0 {
                    if phase == 1 {
                        if let Some((x, y)) = state.magnify.take() {
                            send(writer, &gestures::magnify(x, y, 8, 1.0))?;
                        }
                        state.magnify = Some((x.min(width - 1), y.min(height - 1)));
                    }
                    if let Some((x, y)) = state.magnify {
                        let bytes = gestures::magnify(x, y, phase, ratio);
                        if !bytes.is_empty() {
                            send(writer, &bytes)?;
                        }
                        if matches!(phase, 4 | 8) {
                            state.magnify = None;
                        }
                    }
                }
            }
            Self::SelectDisplay(_) | Self::ReconcileDisplay => {
                // Display IDs can change again before the writer wakes.
                // Never put a stale automatic choice back into the list.
                let mut selection = shared.advanced.selection.lock().unwrap();
                if let Self::SelectDisplay(id) = self {
                    if !selection.select(id) {
                        return Ok(());
                    }
                    shared.send_event(selection.event());
                }
                let selected = selection.selected;
                drop(selection);
                if selected == state.sent_display {
                    return Ok(());
                }
                if let Some((x, y)) = state.magnify.take() {
                    send(writer, &gestures::magnify(x, y, 8, 1.0))?;
                }
                if state.buttons != 0 {
                    send(writer, &pointer(state.position.0, state.position.1, 0))?;
                    state.released_on_resize |= std::mem::take(&mut state.buttons);
                }
                shared.advanced.current.switching();
                send(writer, &select_message(selected))?;
                state.sent_display = selected;
            }
            Self::ViewOnly(enabled) => {
                if enabled {
                    shared.retire_reads(crate::exchange::Reads::cancel);
                    for key in state.pressed.drain(..).rev() {
                        send(writer, &key_event(key, false))?;
                    }
                    if state.buttons != 0 {
                        send(writer, &pointer(state.position.0, state.position.1, 0))?;
                        state.released_on_resize |= std::mem::take(&mut state.buttons);
                    }
                    shared.clipboard_sync.store(false, Ordering::Release);
                    send(writer, &clipboard_sync(false))?;
                }
                send(writer, &[0x0a, 0, 0, u8::from(!enabled)])?;
            }
            Self::ViewportChanged if state.buttons != 0 && width > 0 && height > 0 => {
                let (x, y) = state.position;
                send(writer, &pointer(x.min(width - 1), y.min(height - 1), 0))?;
                state.released_on_resize |= std::mem::take(&mut state.buttons);
            }
            Self::ViewportChanged => (),
            Self::Pointer {
                x,
                y,
                buttons: mask,
                geometry,
            } => {
                let mask = if shared.native {
                    (mask & !6) | (mask & 2) << 1 | (mask & 4) >> 1
                } else {
                    mask
                };
                if geometry != Some(viewport) || width == 0 || height == 0 {
                    state.released_on_resize = mask;
                    return Ok(());
                }
                // A button held across a resize cannot press again until its
                // local release. The new raster may show a different target.
                state.released_on_resize &= mask;
                state.buttons = mask & !state.released_on_resize;
                state.position = (x.min(width - 1), y.min(height - 1));
                send(
                    writer,
                    &pointer(state.position.0, state.position.1, state.buttons),
                )?;
            }
            Self::Key { keysym, pressed } => {
                if shared.advanced.enabled {
                    state.track_key(keysym, pressed)?;
                }
                send(writer, &key_event(keysym, pressed))?;
            }
            Self::KeyBatch(edges) => {
                let mut data = Zeroizing::new(Vec::with_capacity(edges.len() * 8));
                for &edge in edges.iter() {
                    let (keysym, pressed) = (edge.unsigned_abs(), edge > 0);
                    if shared.advanced.enabled {
                        state.track_key(keysym, pressed)?;
                    }
                    data.extend_from_slice(&key_event(keysym, pressed));
                }
                // At most 8 KiB, so even the largest batch fits one tunnel record.
                send(writer, &data)?;
            }
            Self::TypeText(text, grant) => {
                let mut data = Zeroizing::new(Vec::with_capacity(text.len() * 16));
                let mut chars = text.chars().peekable();
                while let Some(ch) = chars.next() {
                    if ch == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    let symbol = match ch {
                        '\r' | '\n' => 0xff0d,
                        '\t' => 0xff09,
                        ch if ch.is_control() => continue,
                        ch if ch <= '\u{ff}' => ch as u32,
                        ch => 0x01000000 | ch as u32,
                    };
                    data.extend_from_slice(&key_event(symbol, true));
                    data.extend_from_slice(&key_event(symbol, false));
                }
                let mut out = writer.lock().unwrap();
                if grant.valid(shared) {
                    out.send(&data)?;
                }
            }
            Self::Scroll {
                x,
                y,
                delta_x,
                delta_y,
                geometry,
            } if width > 0 && height > 0 && geometry == viewport => {
                let (x, y) = (x.min(width - 1), y.min(height - 1));
                if shared.native {
                    send(writer, &scroll(x, y, delta_x, -delta_y))?;
                } else {
                    let mut writer = writer.lock().unwrap();
                    for (amount, negative, positive) in [(delta_y, 16, 8), (delta_x, 32, 64)] {
                        let wheel = if amount >= 0 { positive } else { negative };
                        for _ in 0..amount.unsigned_abs() {
                            writer.send(&pointer(x, y, state.buttons | wheel))?;
                            writer.send(&pointer(x, y, state.buttons))?;
                        }
                    }
                }
            }
            Self::Scroll { .. } => (),
            Self::Clipboard(text, grant) => {
                if shared.native {
                    send_authorized(
                        writer,
                        shared,
                        grant,
                        &text_message(shared.clipboard_id.load(Ordering::Acquire), &text)?,
                    )?;
                } else {
                    let mut data = Zeroizing::new(vec![6, 0, 0, 0]);
                    data.extend_from_slice(&(text.chars().count() as u32).to_be_bytes());
                    data.extend(text.chars().map(|ch| ch as u8));
                    send_authorized(writer, shared, grant, &data)?;
                }
            }
            Self::RequestClipboard { image, grant } => {
                request_clipboard(writer, shared, grant, image, true)?;
            }
            Self::TimeoutImage => shared.retire_reads(crate::exchange::Reads::expire),
            Self::ClipboardImage(mut data, grant) => {
                data[4..8]
                    .copy_from_slice(&shared.clipboard_id.load(Ordering::Acquire).to_be_bytes());
                send_authorized(writer, shared, grant, &data)?;
            }
            Self::FileChunk(id, bytes, progress) => {
                // The HP gate can close between dequeue and write. Silently
                // dropping a queued slice would leave an incomplete transfer.
                let mut active = shared.advanced.transfer.lock().unwrap();
                if let Some(job) = active.as_mut().filter(|job| job.id == id) {
                    let mut out = writer.lock().unwrap();
                    if !job.authorized(shared) {
                        drop(out);
                        drop(active);
                        cancel_transfer(writer, shared, id, CANCELLED)?;
                        return Ok(());
                    }
                    out.send(&bytes)?;
                    drop(out);
                    job.did_send();
                    drop(active);
                    if let Some(progress) = progress {
                        shared.send_event(Event::Studio(*progress));
                    }
                }
            }
            Self::FinishDownload(token) => shared.publish_staging(token),
            Self::CancelTransfer(id) => cancel_transfer(writer, shared, id, CANCELLED)?,
            Self::TimeoutTransfer(id, reason) => cancel_transfer(writer, shared, id, reason)?,
            Self::ClipboardSync {
                enabled,
                caller_requests,
            } => {
                shared
                    .clipboard_caller_requests
                    .store(caller_requests, Ordering::Release);
                shared
                    .advanced
                    .sync_requested
                    .store(enabled, Ordering::Release);
                let enabled = enabled && shared.advanced.writable().is_ok();
                shared.clipboard_sync.store(enabled, Ordering::Release);
                send(writer, &clipboard_sync(enabled))?;
            }
            Self::Quality(quality) => {
                let ext = &shared.advanced;
                if shared
                    .standard_quality()
                    .is_none_or(|current| current == quality)
                {
                    return Ok(());
                }
                // Repeat the choice already sent by this writer, never a stale
                // menu snapshot. A quality change does not switch monitors.
                let mut out = writer.lock().unwrap();
                out.send(&apple_encodings(quality, true, false))?;
                if ext.display == crate::DisplayMode::Shared {
                    out.send(&select_message(state.sent_display))?;
                }
                request_update(&mut out, shared, width, height, false)?;
                drop(out);
                ext.info.lock().unwrap().quality = Some(quality);
            }
            Self::Refresh => refresh_rfb(writer, shared, width, height)?,
        }
        Ok(())
    }
}

fn pointer(x: u16, y: u16, mask: u8) -> [u8; 6] {
    let [x1, x2] = x.to_be_bytes();
    let [y1, y2] = y.to_be_bytes();
    [5, mask, x1, x2, y1, y2]
}

fn key_event(keysym: u32, pressed: bool) -> [u8; 8] {
    let [a, b, c, d] = keysym.to_be_bytes();
    [4, u8::from(pressed), 0, 0, a, b, c, d]
}

fn scroll(x: u16, y: u16, dx: i16, dy: i16) -> [u8; 94] {
    let mut data = [0; 94];
    data[..8].copy_from_slice(&[0x17, 0, 0, 32, 0, 2, 0, 8]);
    data[8..12].copy_from_slice(&f32::from(dx).to_be_bytes());
    data[12..16].copy_from_slice(&f32::from(dy).to_be_bytes());
    data[23] = 1;
    data[32..34].copy_from_slice(&x.to_be_bytes());
    data[34..36].copy_from_slice(&y.to_be_bytes());
    data[36..44].copy_from_slice(&[0x17, 0, 0, 54, 0, 1, 0, 11]);
    data[44..46].copy_from_slice(&dx.to_be_bytes());
    data[46..48].copy_from_slice(&dy.to_be_bytes());
    data[50..54].copy_from_slice(&(i32::from(dx) << 16).to_be_bytes());
    data[54..58].copy_from_slice(&(i32::from(dy) << 16).to_be_bytes());
    data[62..66].copy_from_slice(&(i32::from(dx) * 45).to_be_bytes());
    data[66..70].copy_from_slice(&(i32::from(dy) * 45).to_be_bytes());
    data[90..92].copy_from_slice(&x.to_be_bytes());
    data[92..94].copy_from_slice(&y.to_be_bytes());
    data
}

fn clipboard_request(id: u32) -> [u8; 8] {
    let [a, b, c, d] = id.to_be_bytes();
    [0x0b, 0, 0, 0, a, b, c, d]
}

fn clipboard_sync(enabled: bool) -> [u8; 8] {
    [0x15, 0, 0, u8::from(enabled), 0, 0, 0, 0]
}

fn parse_pasteboard(mut value: &[u8]) -> io::Result<Option<String>> {
    let types = value.u32()?;
    for _ in 0..types {
        let name_len = value.u32()? as usize;
        let name = value
            .get(..name_len)
            .ok_or_else(|| invalid("Mac 剪贴板格式无效。"))?;
        value = &value[name_len..];
        value.skip(4)?;
        let properties = value.u32()?;
        for _ in 0..properties {
            let key = value.u32()? as usize;
            value.skip(key)?;
            let data = value.u32()? as usize;
            value.skip(data)?;
        }
        let length = value.u32()? as usize;
        if name == PASTEBOARD_TEXT {
            let text = value
                .get(..length)
                .ok_or_else(|| invalid("Mac 剪贴板格式无效。"))?;
            return Ok(Some(String::from_utf8_lossy(text).into_owned()));
        }
        value.skip(length)?;
    }
    Ok(None)
}

pub(crate) struct Protocol {
    pixels: Pixels,
    codecs: Codecs,
    auth_key: Option<Zeroizing<[u8; 16]>>,
    cursor_cache: VecDeque<(u32, Cursor)>,
    cursor: Option<Cursor>,
    system_cursor: Option<u8>,
    cursor_visible: bool,
    damage: Vec<Rect>,
}

impl Protocol {
    pub(crate) fn new(
        width: u16,
        height: u16,
        auth_key: Option<Zeroizing<[u8; 16]>>,
    ) -> io::Result<Self> {
        Ok(Self {
            pixels: Pixels::new(width, height)?,
            codecs: Codecs::new(),
            auth_key,
            cursor_cache: VecDeque::new(),
            cursor: None,
            system_cursor: None,
            cursor_visible: true,
            damage: Vec::new(),
        })
    }

    pub(crate) fn read_message(
        &mut self,
        reader: &mut Inbound<impl Read>,
        writer: &Mutex<Outbound<impl Write>>,
        shared: &Shared,
    ) -> Result<(), Error> {
        let kind = reader.u8()?;
        match kind {
            0 => self.update(reader, writer, shared)?,
            1 => {
                reader.skip(3)?;
                let count = reader.u16()? as usize;
                reader.skip(count * 6)?;
            }
            2 => shared.send_event(Event::Bell),
            3 => {
                reader.skip(3)?;
                let length = reader.u32()? as i32;
                let size = length.unsigned_abs() as usize;
                // Negative lengths are extended clipboard messages, which
                // this client does not negotiate as plain Latin-1 text.
                if length < 0 || (shared.native && reader.tunnel.is_none()) {
                    reader.skip(size)?;
                } else if size > MAX_TEXT {
                    reader.skip(size)?;
                    shared.send_event(Event::ClipboardTooLarge);
                } else {
                    let data = reader.read_bytes(size, MAX_TEXT)?;
                    shared.send_event(Event::Clipboard(data.into_iter().map(char::from).collect()));
                }
            }
            4 | 7 if shared.native => (),
            0x14 if shared.native => self.state_change(reader, writer, shared)?,
            0x1f if shared.native => self.receive_clipboard(reader, shared)?,
            0x22 if shared.native && shared.advanced.enabled && reader.tunnel.is_some() => {
                reader.skip(1)?;
                let len = reader.u32()? as usize;
                if !(8..=MAX_TEXT).contains(&len) {
                    return Err(invalid("Mac 文件传输消息超过允许的大小。").into());
                }
                let snapshot = shared
                    .advanced
                    .transfer
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|job| (job.id, job.authorized(shared)));
                let Some((id, authorized)) = snapshot else {
                    reader.skip(len)?;
                    return Ok(());
                };
                if !authorized {
                    reader.skip(len)?;
                    cancel_transfer(writer, shared, id, CANCELLED)?;
                    return Ok(());
                }
                // Never hold the job mutex while waiting for the peer. Both
                // the operation and its authority can change during that read.
                let data = Zeroizing::new(reader.read_bytes(len, MAX_TEXT)?);
                let mut active = shared.advanced.transfer.lock().unwrap();
                if let Some(job) = active.as_mut().filter(|j| j.id == id) {
                    if !job.authorized(shared) {
                        drop(active);
                        cancel_transfer(writer, shared, id, CANCELLED)?;
                        return Ok(());
                    }
                    let result = job.receive(&data);
                    if !job.authorized(shared) {
                        drop(active);
                        cancel_transfer(writer, shared, id, CANCELLED)?;
                        return Ok(());
                    }
                    let (event, cancel) = match result {
                        Ok(None) => return Ok(()),
                        Ok(Some(progress @ StudioEvent::TransferProgress { .. })) => {
                            drop(active);
                            shared.send_event(Event::Studio(progress));
                            return Ok(());
                        }
                        Ok(Some(done)) => (done, None),
                        Err(reason) => (
                            StudioEvent::TransferError(reason.to_owned()),
                            Some(job.cancel()),
                        ),
                    };
                    *active = None;
                    drop(active);
                    if let Some(cancel) = cancel {
                        send(writer, &cancel)?;
                    }
                    shared.send_event(Event::Studio(event));
                }
            }
            0x1e | 0x20 | 0x22 if shared.native => skip_transfer(reader, kind)?,
            0x51 if shared.native => {
                self.display_info2(reader, 0, 0, shared)?;
                refresh_rfb(writer, shared, self.pixels.width, self.pixels.height)?;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("不支持的远端消息（{kind}）。"),
                )
                .into());
            }
        }
        Ok(())
    }

    fn update(
        &mut self,
        reader: &mut Inbound<impl Read>,
        writer: &Mutex<Outbound<impl Write>>,
        shared: &Shared,
    ) -> io::Result<()> {
        reader.skip(1)?;
        let count = reader.u16()? as usize;
        let mut area = 0usize;
        let mut refresh = false;
        let mut encryption = None;
        for i in 0..count {
            if i >= 16_384 {
                return Err(invalid("单帧包含过多更新区域。"));
            }
            let rect = Rect::read(reader)?;
            let encoding = reader.u32()? as i32;
            match encoding {
                -224 => break,
                -223 => refresh |= self.resize(rect.width, rect.height, shared)?,
                -239 => self.rich_cursor(reader, rect, shared)?,
                1100 if shared.native => {
                    if shared.advanced.enabled
                        && shared.advanced.rfb_allowed()
                        && reader.tunnel.is_some()
                    {
                        shared.advanced.info.lock().unwrap().cursor = Some((rect.x, rect.y));
                    }
                }
                1101 if shared.native => {
                    let (width, height, count, _) =
                        (reader.u16()?, reader.u16()?, reader.u16()?, reader.u16()?);
                    let ext = &shared.advanced;
                    if reader.tunnel.is_some()
                        && ext.enabled
                        && ext.exchange_allowed()
                        && ext.selection.lock().unwrap().accepts_legacy()
                    {
                        let displays = DisplayInfo::legacy(reader, count)?;
                        let mut selection = ext.selection.lock().unwrap();
                        selection.displays = displays;
                        shared.send_event(selection.event());
                    } else {
                        reader.skip(usize::from(count) * 28)?;
                    }
                    refresh |= self.resize(width, height, shared)?;
                }
                1102 if shared.native => {
                    let (username, avatar) = crate::metadata::user(reader)?;
                    if shared.advanced.enabled
                        && reader.tunnel.is_some()
                        && shared.advanced.exchange_allowed()
                    {
                        let mut info = shared.advanced.info.lock().unwrap();
                        info.set_user(username, avatar);
                    }
                }
                1103 if shared.native => {
                    if encryption.is_some() || reader.tunnel.is_some() {
                        return Err(invalid("Mac 重复协商会话加密。"));
                    }
                    encryption = Some(self.decrypt_transport(receiver_material(reader)?)?);
                }
                1104 if shared.native => self.alpha_cursor(reader, rect, shared)?,
                1105 if shared.native => {
                    self.display_info2(reader, rect.width, rect.height, shared)?;
                    refresh = true;
                }
                1010 | 1110 if shared.native => {
                    let len = reader.u16()? as usize;
                    if let Some(route) = shared.advanced.route.as_ref().filter(|r| r.hp()) {
                        let mut bytes = vec![0; len + 2];
                        bytes[..2].copy_from_slice(&(len as u16).to_be_bytes());
                        reader.read_exact(&mut bytes[2..])?;
                        shared
                            .signal(route.negotiation(encoding == 1110, bytes))
                            .map_err(io::Error::other)?;
                    } else {
                        reader.skip(len)?;
                    }
                }
                1107 | 1109 if shared.native => {
                    let size = reader.u16()? as usize;
                    let data = reader.read_bytes(size, u16::MAX as usize)?;
                    if shared.advanced.enabled
                        && reader.tunnel.is_some()
                        && shared.advanced.exchange_allowed()
                    {
                        let mut info = shared.advanced.info.lock().unwrap();
                        if encoding == 1107 {
                            info.device_version =
                                data.first_chunk::<2>().copied().map(u16::from_be_bytes);
                        } else {
                            info.input = crate::metadata::keyboard(&data).ok();
                        }
                    }
                }
                _ => {
                    area += rect.width as usize * rect.height as usize;
                    if area > 180_000_000 {
                        return Err(invalid("单帧更新过大。"));
                    }
                    self.pixels
                        .decode(reader, rect, encoding, &mut self.codecs)?
                        .add_damage(&mut self.damage, rect);
                }
            }
        }
        if let Some((key, iv)) = encryption {
            let mut outbound = writer.lock().unwrap();
            outbound.send(&ARD_ENCRYPTION_ACK)?;
            outbound.tunnel = Some(Tunnel::new(&key, *iv));
            reader.tunnel = Some(Tunnel::new(&key, *iv));
            drop(outbound);
            if shared.advanced.enabled {
                shared.advanced.info.lock().unwrap().encrypted = true;
            }
            if let Some(route) = &shared.advanced.route {
                route.encrypted();
                // A request during setup can cause both virtual reports to
                // arrive before 1103. An untrusted report cannot authorize
                // HP. A duplicate 1103 is rejected before reaching this code.
                if route.media_only {
                    let message = crate::hp_control::virtual_display_message(route.request)
                        .map_err(|_| invalid("虚拟屏幕尺寸无效。"))?;
                    send(writer, &message)?;
                }
                #[cfg(feature = "qa")]
                if std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some() {
                    eprintln!("HU:ROUTE:{} encrypted", route.now());
                }
            }
            if self.pixels.discard_setup_raster() {
                // Preserve the compression streams, reset screen-dependent
                // references, and request one complete in-tunnel image.
                self.codecs.resized();
                self.damage.clear();
                refresh |= shared.advanced.rfb_allowed();
            }
            self.publish_cursor(shared);
        }
        if self.codecs.stats.pixels != 0 {
            shared.record_framebuffer(std::mem::take(&mut self.codecs.stats));
        }
        if self.pixels.complete()
            && (!shared.native || reader.tunnel.is_some())
            && shared.advanced.rfb_allowed()
        {
            shared.publish(&self.pixels, std::mem::take(&mut self.damage));
        }
        if refresh || self.pixels.request_copy_refresh() {
            refresh_rfb(writer, shared, self.pixels.width, self.pixels.height)?;
        } else if !shared.native {
            send(
                writer,
                &full_request(self.pixels.width, self.pixels.height, true),
            )?;
        }
        Ok(())
    }

    fn resize(&mut self, width: u16, height: u16, shared: &Shared) -> io::Result<bool> {
        if width == 0 && height == 0 {
            return Ok(false);
        }
        let old_area = self.pixels.full().area();
        if self.pixels.resize(width, height)? {
            self.codecs.resized();
            if self.pixels.full().area() < old_area {
                self.codecs.release_peak();
            }
            if shared.advanced.rfb_allowed() {
                shared.set_dimensions(width, height);
            }
            self.damage.clear();
            self.damage.push(self.pixels.full());
            return Ok(true);
        }
        Ok(false)
    }

    fn display_info2(
        &mut self,
        reader: &mut Inbound<impl Read>,
        width: u16,
        height: u16,
        shared: &Shared,
    ) -> io::Result<bool> {
        let size = reader.u16()? as usize;
        let content = reader.read_bytes(size, u16::MAX as usize)?;
        let info = DisplayInfo::parse(&content)?;
        let (raw_width, raw_height) = (info.width, info.height);
        if reader.tunnel.is_some() {
            shared.advanced.current.report(info.current);
        }
        if let Some(route) = &shared.advanced.route {
            let prior = route.reported_virtual();
            let action = route.display_info(&info, (width, height));
            if route.media_only && prior != route.reported_virtual() {
                // Cursor IDs are meaningful only on the confirmed display.
                // Never resolve an empty shape reference from the console.
                self.cursor_cache.clear();
                self.cursor = None;
                self.system_cursor = None;
                self.cursor_visible = true;
                route.cursor_event(shared, None);
            }
            #[cfg(feature = "qa")]
            if std::env::var_os("HU_QA_NATIVE_OUTPUT").is_some() {
                eprintln!(
                    "HU:ROUTE:{} display v{} flags={} {}x{} rect={}x{} action={action:?}",
                    route.now(),
                    info.version,
                    info.flags,
                    info.width,
                    info.height,
                    width,
                    height
                );
            }
            if action != crate::hp_control::GateAction::None {
                shared
                    .signal(Signal::Gate(action))
                    .map_err(io::Error::other)?;
            }
        }
        if reader.tunnel.is_some()
            && shared.advanced.enabled
            && !info.displays.is_empty()
            && shared.advanced.exchange_allowed()
        {
            let mut selection = shared.advanced.selection.lock().unwrap();
            let changed = selection.update(info.displays);
            shared.send_event(selection.event());
            drop(selection);
            if changed && shared.advanced.display == crate::DisplayMode::Shared {
                shared
                    .queue(Input::ReconcileDisplay)
                    .map_err(io::Error::other)?;
            }
        }
        let (width, height) = if width > 0 && height > 0 {
            (width, height)
        } else {
            (raw_width, raw_height)
        };
        self.resize(width, height, shared)
    }

    fn decrypt_transport(&mut self, mut data: Zeroizing<[u8; 32]>) -> io::Result<TunnelMaterial> {
        let key = self
            .auth_key
            .take()
            .ok_or_else(|| invalid("Mac 会话加密缺少登录密钥。"))?;
        let cipher = Aes128::new((&*key).into());
        for block in data.as_chunks_mut::<16>().0 {
            cipher.decrypt_block(Block::<Aes128>::from_mut_slice(block));
        }
        Ok((
            Zeroizing::new(data[..16].try_into().unwrap()),
            Zeroizing::new(data[16..].try_into().unwrap()),
        ))
    }

    fn state_change(
        &mut self,
        reader: &mut Inbound<impl Read>,
        writer: &Mutex<Outbound<impl Write>>,
        shared: &Shared,
    ) -> Result<(), Error> {
        let grant = WriteGrant::capture(shared);
        reader.skip(1)?;
        let len = reader.u16()? as usize;
        let data = reader.read_bytes(len, u16::MAX as usize)?;
        if data.len() < 4 {
            return Ok(());
        }
        let status = u16::from_be_bytes([data[2], data[3]]);
        match status {
            1 => return Err(Error::RemoteEnded),
            2 if reader.tunnel.is_some()
                && shared.clipboard_sync.load(Ordering::Acquire)
                && grant.valid(shared) =>
            {
                if shared.clipboard_caller_requests.load(Ordering::Acquire) {
                    shared.send_event(Event::ClipboardChanged);
                } else {
                    request_clipboard(writer, shared, grant, false, false)?;
                }
            }
            3 if reader.tunnel.is_some()
                && shared.clipboard_caller_requests.load(Ordering::Acquire)
                && grant.valid(shared) =>
            {
                // The publishing application owns consent, focus and the
                // current local copy. Never cache or replay text here.
                shared.send_event(Event::ClipboardDataNeeded);
            }
            4 if self.pixels.width > 0 && self.pixels.height > 0 => {
                send(writer, &auto_update(self.pixels.width, self.pixels.height))?
            }
            5 if reader.tunnel.is_some() => {
                if let Some(route) = &shared.advanced.route {
                    route.sleep(true);
                }
            }
            6 if reader.tunnel.is_some() => {
                if let Some(route) = &shared.advanced.route {
                    route.sleep(false);
                }
                refresh_rfb(writer, shared, self.pixels.width, self.pixels.height)?
            }
            11 | 12 => {
                self.cursor_visible = status == 12;
                if reader.tunnel.is_some() {
                    self.publish_cursor(shared);
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn receive_clipboard(
        &mut self,
        reader: &mut Inbound<impl Read>,
        shared: &Shared,
    ) -> io::Result<()> {
        let mut grant = WriteGrant::capture(shared);
        reader.skip(3)?;
        let id = reader.u32()?;
        let plain = reader.u32()? as usize;
        let size = reader.u32()? as usize;
        if reader.tunnel.is_none() {
            return reader.skip(size);
        }
        let advanced = shared.advanced.enabled;
        let (tracked, image) = if advanced {
            let reads = shared.advanced.reads.lock().unwrap();
            grant = reads.grant().unwrap_or(grant);
            reads.front()
        } else {
            (false, Some(false))
        };
        let Some(image) = image.filter(|_| !advanced || grant.valid(shared)) else {
            reader.skip(size)?;
            shared.complete_read(tracked, None);
            return Ok(());
        };
        let (plain_limit, packed_limit) = if advanced {
            (crate::exchange::MAX_PLAIN, crate::exchange::MAX_PACKED)
        } else {
            (MAX_PASTEBOARD, MAX_PASTEBOARD)
        };
        // Screen updates follow the compressed bytes on the same stream.
        // Drain only that payload, through the authenticated reader, without
        // allocating or inflating an oversized pasteboard. Read errors are
        // still fatal because we cannot find the next message after one.
        let reply = if plain > plain_limit || size > packed_limit {
            reader.skip(size)?;
            Event::ClipboardTooLarge
        } else if size == 0 {
            Event::ClipboardUnavailable
        } else {
            let payload = Zeroizing::new(reader.read_bytes(size, packed_limit)?);
            let mut inflater = Inflate::new();
            let decoded = inflater.expand(&payload, plain).is_ok();
            let output = Zeroizing::new(inflater.into_output());
            // The payload is fully consumed. A bad pasteboard cannot affect
            // the independent framebuffer decoder or the next message.
            if !decoded || output.len() != plain {
                Event::ClipboardUnavailable
            } else if !image && let Ok(Some(text)) = parse_pasteboard(&output) {
                if text.len() > MAX_TEXT && advanced {
                    Event::ClipboardTooLarge
                } else {
                    Event::Clipboard(text)
                }
            } else if advanced && let Ok(Some(image)) = crate::exchange::find_image(&output) {
                Event::Studio(image)
            } else {
                Event::ClipboardUnavailable
            }
        };
        if advanced {
            shared.complete_read(tracked, Some((id, reply, grant)));
        } else {
            shared.clipboard_id.store(id, Ordering::Release);
            if matches!(reply, Event::Clipboard(_))
                || shared.clipboard_caller_requests.load(Ordering::Acquire)
            {
                shared.send_event(reply);
            }
        }
        Ok(())
    }

    fn publish_cursor(&self, shared: &Shared) {
        let event = if !self.cursor_visible {
            Event::Cursor(Cursor::hidden())
        } else if let Some(cursor) = &self.cursor {
            Event::Cursor(cursor.clone())
        } else if let Some(id) = self.system_cursor {
            Event::SystemCursor(id)
        } else {
            return;
        };
        if let Some(route) = &shared.advanced.route {
            route.cursor_event(shared, Some(event));
        } else {
            shared.send_event(event);
        }
    }

    fn rich_cursor(
        &mut self,
        reader: &mut Inbound<impl Read>,
        rect: Rect,
        shared: &Shared,
    ) -> io::Result<()> {
        let count = cursor_area(rect)?;
        let mut bgra = reader.read_bytes(count * 4, 256 * 256 * 4)?;
        let stride = (rect.width as usize).div_ceil(8);
        let mask = reader.read_bytes(stride * rect.height as usize, 256 * 32)?;
        for y in 0..rect.height as usize {
            for x in 0..rect.width as usize {
                bgra[(y * rect.width as usize + x) * 4 + 3] =
                    if mask[y * stride + x / 8] & (128 >> (x % 8)) == 0 {
                        0
                    } else {
                        255
                    };
            }
        }
        self.cursor = Some(cursor(rect, bgra));
        self.system_cursor = None;
        if !shared.native || reader.tunnel.is_some() {
            self.publish_cursor(shared);
        }
        Ok(())
    }

    fn alpha_cursor(
        &mut self,
        reader: &mut Inbound<impl Read>,
        rect: Rect,
        shared: &Shared,
    ) -> io::Result<()> {
        let id = reader.u32()?;
        let size = reader.u32()? as usize;
        let data = reader.read_bytes(size, MAX_TEXT)?;
        if id < 1000 {
            self.cursor = None;
            self.system_cursor = Some(
                u8::try_from(id)
                    .ok()
                    .filter(|&id| id <= 11)
                    .unwrap_or_default(),
            );
            if reader.tunnel.is_some() {
                self.publish_cursor(shared);
            }
            return Ok(());
        }
        self.system_cursor = Some(0);
        if size != 0 {
            let count = cursor_area(rect)?;
            let mut inflater = Inflate::new();
            inflater.expand(&data, count * 5)?;
            if inflater.output().len() != count * 5 {
                return Err(invalid("Mac 光标解压长度不匹配。"));
            }
            let source = inflater.output();
            let mut bgra = source[..count * 4].to_vec();
            for (pixel, alpha) in bgra
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&source[count * 4..])
            {
                pixel[3] = *alpha;
            }
            self.cursor = Some(cursor(rect, bgra));
            self.cursor_cache.retain(|(previous, _)| *previous != id);
            if self.cursor_cache.len() == 16 {
                self.cursor_cache.pop_front();
            }
            self.cursor_cache
                .push_back((id, self.cursor.as_ref().unwrap().clone()));
        } else {
            self.cursor = self
                .cursor_cache
                .iter()
                .find(|(prev, _)| *prev == id)
                .map(|(_, cursor)| cursor.clone());
        }
        if reader.tunnel.is_some() {
            self.publish_cursor(shared);
        }
        Ok(())
    }
}

fn receiver_material(reader: &mut impl Read) -> io::Result<Zeroizing<[u8; 32]>> {
    if reader.u32()? != 1 {
        return Err(invalid("Mac 请求的会话加密方式不受支持。"));
    }
    Ok(Zeroizing::new(reader.array()?))
}

fn cursor_area(rect: Rect) -> io::Result<usize> {
    if rect.width > 256 || rect.height > 256 {
        return Err(invalid("远端光标尺寸不受支持。"));
    }
    Ok(rect.width as usize * rect.height as usize)
}

fn cursor(rect: Rect, bgra: Vec<u8>) -> Cursor {
    Cursor {
        hotspot_x: rect.x.min(rect.width.saturating_sub(1)),
        hotspot_y: rect.y.min(rect.height.saturating_sub(1)),
        width: rect.width,
        height: rect.height,
        bgra,
    }
}

fn skip_transfer(reader: &mut impl Read, kind: u8) -> io::Result<()> {
    let prefix = match kind {
        0x1e => 7,
        0x20 => 4,
        _ => 1,
    };
    reader.skip(prefix)?;
    let size = reader.u32()? as usize;
    if size > 16 * MAX_TEXT {
        return Err(invalid("Mac 传输消息超过允许的大小。"));
    }
    reader.skip(size)
}
