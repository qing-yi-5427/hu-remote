use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::{NonZeroIsize, NonZeroU32};
use std::time::{Duration, Instant};

use crate::studio::exchange::{COPY_DELAY, COPY_WINDOW, ImageSync, Read as ImageRead};
use ard_core::{Error, ExchangePermit, SessionControl};
use clipboard_win::{Clipboard as WindowsClipboard, formats::Unicode, raw};
use eframe::egui;
use zeroize::Zeroizing;

pub(crate) mod route;

const LOCAL_POLL: Duration = Duration::from_millis(200);
const REMOTE_POLL: Duration = Duration::from_millis(1500);
const NON_TEXT_POLL: Duration = Duration::from_secs(5);
const REMOTE_ACTIVE_WINDOW: Duration = Duration::from_secs(20);
const REMOTE_IDLE_POLL: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1300);
const RETRY_WINDOW: Duration = Duration::from_secs(2);
const MAX_TEXT_BYTES: usize = 1024 * 1024;

type Sequence = Option<NonZeroU32>;

pub(crate) enum PasteState {
    Waiting,
    Ready,
    Failed,
    Inactive,
}

pub enum ClipboardReply {
    Text(Zeroizing<String>),
    Missing,
    TooLarge,
}

impl ClipboardReply {
    pub fn from_text(text: String) -> Self {
        let mut text = Zeroizing::new(text);
        if text.len() > MAX_TEXT_BYTES {
            return Self::TooLarge;
        }
        if text.capacity() > MAX_TEXT_BYTES {
            text.shrink_to_fit();
        }
        Self::Text(text)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Baseline,
    Automatic,
    Notification,
    Copy,
    Manual,
}

struct Request {
    kind: RequestKind,
    sequence: Sequence,
    deadline: Instant,
    stale: bool,
}

struct Incoming {
    text: Zeroizing<String>,
    sequence: Sequence,
    deadline: Instant,
    kind: RequestKind,
    previous: Option<Option<u64>>,
}

struct State {
    enabled: bool,
    active: bool,
    seen_windows: Sequence,
    prefer_mac: Sequence,
    copy_started: Option<Instant>,
    seen_mac: Option<Option<u64>>,
    sent_windows: Option<(Sequence, u64)>,
    supply_until: Option<Instant>,
    requested: Option<Request>,
    deliberate: Option<(RequestKind, Instant)>,
    incoming: Option<Incoming>,
}

impl State {
    fn new() -> Self {
        Self {
            enabled: false,
            active: false,
            seen_windows: None,
            prefer_mac: None,
            copy_started: None,
            seen_mac: None,
            sent_windows: None,
            supply_until: None,
            requested: None,
            deliberate: None,
            incoming: None,
        }
    }

    fn invalidate_receive(&mut self) {
        self.incoming = None;
        if let Some(request) = &mut self.requested {
            request.stale = true;
        }
    }

    fn update(&mut self, enabled: bool, focused: bool, sequence: Sequence) -> bool {
        let changed = self.enabled != enabled;
        self.enabled = enabled;
        if !enabled {
            self.seen_windows = None;
            self.prefer_mac = None;
            self.copy_started = None;
            self.seen_mac = None;
            self.sent_windows = None;
            self.supply_until = None;
            self.deliberate = None;
            self.invalidate_receive();
        } else if self.seen_windows.is_none() {
            // Enabling a background session is not a copy operation.
            self.seen_windows = sequence;
        }
        let active = enabled && focused;
        if self.active == active {
            return changed;
        }
        self.active = active;
        if !active {
            self.seen_mac = None;
            self.copy_started = None;
            self.deliberate = None;
            self.invalidate_receive();
        }
        true
    }

    fn local_changed(&self, sequence: Sequence) -> bool {
        sequence.is_some() && self.seen_windows.is_some() && sequence != self.seen_windows
    }

    fn deadline(&self, kind: RequestKind, fallback: Instant) -> Instant {
        if kind == RequestKind::Copy
            && let Some(start) = self.copy_started
        {
            start + COPY_WINDOW
        } else {
            fallback
        }
    }

    fn begin_request(&mut self, kind: RequestKind, sequence: Sequence, now: Instant) {
        self.requested = Some(Request {
            kind,
            sequence,
            deadline: self.deadline(kind, now + REQUEST_TIMEOUT),
            stale: false,
        });
    }

    fn local_handled(&mut self, sequence: Sequence, sent: Option<u64>) {
        self.seen_windows = sequence;
        self.prefer_mac = None;
        self.copy_started = None;
        self.sent_windows = sent.map(|value| (sequence, value));
        self.supply_until = sent.map(|_| Instant::now() + RETRY_WINDOW);
        self.deliberate = None;
        self.invalidate_receive();
    }

    // At most one short-lived re-supply of a copy we already sent. A
    // server request cannot turn a new or pre-existing copy into a send.
    fn claim_supply(&mut self, current: Sequence, now: Instant) -> Option<u64> {
        let expires = self.supply_until.take()?;
        let (expected, hash) = self.sent_windows?;
        (now < expires
            && self.enabled
            && self.prefer_mac.is_none()
            && current.is_some()
            && expected == current)
            .then_some(hash)
    }

    fn mac_copy(&mut self, sequence: Sequence, due: Instant) {
        if !self.active {
            return;
        }
        self.prefer_mac = sequence;
        self.copy_started = None;
        self.seen_windows = sequence;
        self.sent_windows = None;
        self.invalidate_receive();
        self.deliberate = Some((RequestKind::Copy, due));
    }

    fn studio_copy(&mut self, sequence: Sequence, started: Instant, now: Instant) -> bool {
        if !self.active || now >= started + COPY_WINDOW {
            return false;
        }
        self.mac_copy(sequence, now + COPY_DELAY);
        self.copy_started = Some(started);
        // The Studio broker owns the old wire slot even when the sender
        // is superseded. Do not hold a fresh Copy behind an older poll.
        self.requested = None;
        true
    }

    fn accept(
        &mut self,
        reply: ClipboardReply,
        native: bool,
        sequence: Sequence,
        now: Instant,
    ) -> Option<&'static str> {
        let (kind, expected) = if native {
            let request = self.requested.take()?;
            if request.stale
                || request.sequence != sequence
                || (request.kind == RequestKind::Copy && now >= request.deadline)
            {
                return (request.kind == RequestKind::Manual && !request.stale)
                    .then_some("Windows 剪贴板已更新，保留了新内容。");
            }
            (request.kind, request.sequence)
        } else {
            let copied = sequence.is_some()
                && self.prefer_mac == sequence
                && matches!(self.deliberate, Some((RequestKind::Copy, until)) if now <= until);
            let kind = if copied {
                self.deliberate = None;
                RequestKind::Copy
            } else if self.seen_mac.is_none() {
                RequestKind::Baseline
            } else {
                RequestKind::Automatic
            };
            (kind, sequence)
        };
        if !self.active || self.local_changed(sequence) {
            return None;
        }
        let fingerprint = match &reply {
            ClipboardReply::Text(text) => Some(signature(text)),
            ClipboardReply::Missing | ClipboardReply::TooLarge => None,
        };
        let previous = self.seen_mac.replace(fingerprint);
        if kind == RequestKind::Baseline {
            return None;
        }
        let text = match reply {
            ClipboardReply::Text(text) if !text.contains('\0') => text,
            reply => {
                self.incoming = None;
                return (kind == RequestKind::Manual).then_some(match reply {
                    ClipboardReply::Missing => "Mac 剪贴板中没有可接收的文本。",
                    _ => "Mac 剪贴板内容过大，已跳过本次同步。",
                });
            }
        };
        // A notification signals a new copy even if the previous poll
        // had identical text. Still suppress our own Windows write.
        if (kind == RequestKind::Automatic && previous == Some(fingerprint))
            || (matches!(kind, RequestKind::Automatic | RequestKind::Notification)
                && self
                    .sent_windows
                    .is_some_and(|(_, sent)| Some(sent) == fingerprint))
        {
            return None;
        }
        if expected.is_none() {
            return (kind == RequestKind::Manual).then_some("无法读取 Windows 剪贴板状态。");
        }
        self.prefer_mac = expected;
        self.incoming = Some(Incoming {
            text,
            sequence: expected,
            deadline: self.deadline(kind, now + RETRY_WINDOW),
            kind,
            previous,
        });
        None
    }
}

// Plain RFB has a text-only path. Studio requests attach the original
// exchange grant so a brief revocation cannot revive an in-flight copy.
fn allowed(control: &SessionControl, grant: Option<&ExchangePermit>) -> bool {
    grant.map_or_else(
        || control.accepts_keyboard_input(),
        |permit| permit.valid_for(control),
    )
}

pub struct Clipboard {
    grant: Option<ExchangePermit>,
    owner: Option<NonZeroIsize>,
    route: Option<route::Route>,
    state: State,
    next_work: Instant,
    next_remote: Instant,
    last_activity: Instant,
    paste_error: bool,
    to_mac: bool,
    to_windows: bool,
    images: Option<ImageSync>,
}

impl Clipboard {
    pub fn new(hwnd: isize) -> Self {
        let now = Instant::now();
        Self {
            owner: NonZeroIsize::new(hwnd),
            route: route::Route::register(hwnd),
            state: State::new(),
            grant: None,
            next_work: now,
            next_remote: now,
            last_activity: now,
            paste_error: false,
            to_mac: true,
            to_windows: true,
            images: None,
        }
    }

    pub(crate) fn bind_images(&mut self, images: ImageSync) {
        self.images = Some(images);
    }

    pub(crate) fn cancel_image_paste(&self) {
        if let Some(images) = &self.images {
            images.cancel_paste();
        }
    }

    pub(crate) fn accepts_local_keys(&self, control: &SessionControl) -> bool {
        self.state.active && allowed(control, self.grant.as_ref()) && foreground(self.owner)
    }

    pub(crate) fn image_grant(&self, control: &SessionControl) -> Option<ExchangePermit> {
        self.grant
            .as_ref()
            .filter(|p| p.valid_for(control))
            .cloned()
    }

    pub(crate) fn image_guard(&self, sequence: u32) -> Option<crate::studio::exchange::PasteGuard> {
        self.images.as_ref().map(|images| images.guard(sequence))
    }

    pub(crate) fn image_authorized(&self, control: &SessionControl, sequence: u32) -> bool {
        self.send_allowed(control) && raw::seq_num().map(NonZeroU32::get) == Some(sequence)
    }

    pub(crate) fn image_pending(&self, control: &SessionControl) -> Option<u32> {
        let sequence = self.images.as_ref()?.pending_paste()?;
        self.image_authorized(control, sequence).then_some(sequence)
    }

    pub(crate) fn image_paste_state(&self, control: &SessionControl, sequence: u32) -> PasteState {
        let Some(images) = &self.images else {
            return PasteState::Inactive;
        };
        if !self.send_allowed(control) {
            return PasteState::Inactive;
        }
        if raw::seq_num().map(NonZeroU32::get) != Some(sequence) {
            return PasteState::Failed;
        }
        if images.take_paste() == Some(sequence) {
            PasteState::Ready
        } else if images.pending_paste() == Some(sequence) {
            PasteState::Waiting
        } else {
            PasteState::Failed
        }
    }

    pub(crate) fn image_paste_timeout(&self) {
        if let Some(images) = &self.images {
            images.paste_timeout();
        }
    }

    pub fn directions(mut self, to_mac: bool, to_windows: bool) -> Self {
        self.to_mac = to_mac;
        self.to_windows = to_windows;
        self
    }

    pub fn update_focus(&mut self, ctx: &egui::Context, control: &SessionControl, enabled: bool) {
        let studio = self.images.is_some() && control.supports_clipboard_requests();
        if self.grant.as_ref().is_some_and(|p| !p.valid_for(control)) {
            self.grant = None;
            if let Some(route) = &self.route {
                route.watch(ctx, false);
            }
            // Reset pending requests even if control was restored between polls.
            if self.state.update(false, false, None) {
                let _ = control.set_clipboard_notifications(false);
            }
            if let Some(images) = &self.images {
                // ImageSync keeps the stale wire slot for both text and
                // images, so this old request needn't delay a fresh poll.
                self.state.requested = None;
                images.revoke();
            }
        }
        if studio && enabled && self.grant.is_none() {
            self.grant = control.exchange_permit();
        }
        let enabled = enabled
            && (self.to_mac || self.to_windows)
            && (!studio || self.grant.is_some())
            && allowed(control, self.grant.as_ref());
        let focused = ctx.input(|input| input.focused) && foreground(self.owner);
        if self.state.enabled == enabled && self.state.active == (enabled && focused) {
            return;
        }
        let subscription_changed = self.state.enabled != enabled;
        let sequence = if enabled { raw::seq_num() } else { None };
        if !enabled
            && self.state.enabled
            && let Some(images) = &self.images
        {
            // Turning sync off must also reset a blurred viewer.
            self.state.requested = None;
            images.revoke();
        }
        if self.state.update(enabled, focused, sequence) {
            if let Some(route) = &self.route {
                route.watch(ctx, enabled && self.to_mac);
            }
            if enabled && let Some(images) = &self.images {
                images.start(sequence.map(NonZeroU32::get));
            }
            if enabled
                && !self.state.active
                && let Some(images) = &self.images
            {
                images.pause();
            }
            // A focus change alone must not retract a queued Windows copy.
            // Changes are only fetched and applied by a foreground viewer.
            if subscription_changed {
                let _ = control.set_clipboard_notifications(enabled && self.to_windows);
            }
            self.next_work = Instant::now();
            self.next_remote = self.next_work;
            self.last_activity = self.next_work;
            if self.state.active {
                // A static desktop may not produce another frame if the
                // OS foreground check lags the first focus event.
                ctx.request_repaint_after(LOCAL_POLL);
            }
        }
    }

    pub fn changed(&mut self) {
        if self.to_windows && self.state.active {
            self.next_remote = Instant::now();
            if matches!(self.state.deliberate, Some((RequestKind::Copy, _))) {
                // A real change notice can beat the fallback pull.
                self.state.deliberate = Some((RequestKind::Copy, self.next_remote));
            } else if self.state.seen_mac.is_some() && self.state.deliberate.is_none() {
                self.state.deliberate = Some((RequestKind::Notification, self.next_remote));
            }
            self.note_activity(self.next_remote);
        }
    }

    pub fn incoming(
        &mut self,
        control: &SessionControl,
        reply: ClipboardReply,
    ) -> Option<&'static str> {
        let reply = if let Some(images) = &self.images {
            images.text(reply)?
        } else {
            reply
        };
        let sequence = if self.state.active {
            raw::seq_num()
        } else {
            None
        };
        self.incoming_at(
            reply,
            control.supports_clipboard_requests(),
            sequence,
            Instant::now(),
        )
    }

    fn incoming_at(
        &mut self,
        reply: ClipboardReply,
        native: bool,
        sequence: Sequence,
        now: Instant,
    ) -> Option<&'static str> {
        if !self.to_windows {
            return None;
        }
        let non_text_reply = matches!(reply, ClipboardReply::Missing | ClipboardReply::TooLarge)
            && native
            && self.state.active
            && !self.state.local_changed(sequence)
            && self
                .state
                .requested
                .as_ref()
                .is_some_and(|request| !request.stale && request.sequence == sequence);
        let previous = self.state.seen_mac;
        let notice = self.state.accept(reply, native, sequence, now);
        if self
            .state
            .incoming
            .as_ref()
            .is_some_and(|candidate| candidate.kind == RequestKind::Copy)
        {
            self.next_work = now;
        }
        // A response to a poll is not new activity when the pasteboard is unchanged.
        if previous != self.state.seen_mac {
            self.note_activity(now);
        }
        if non_text_reply && self.next_remote > now {
            // Do not delay a prompt recheck already requested by a change notification.
            self.next_remote = now + self.remote_interval(now).max(NON_TEXT_POLL);
        }
        notice
    }

    pub fn copied_on_mac(&mut self, ctx: &egui::Context, control: &SessionControl) {
        if self.to_windows && self.accepts_local_keys(control) {
            self.record_copy(ctx, control, raw::seq_num(), Instant::now());
        }
    }

    /// A Copy queued behind a Paste may be forwarded only into its original
    /// session. Do not let a delayed reply claim a newer Windows copy.
    pub(crate) fn copied_if_current(
        &mut self,
        ctx: &egui::Context,
        control: &SessionControl,
        sequence: u32,
        started: Instant,
    ) {
        let expected = NonZeroU32::new(sequence);
        if self.to_windows
            && self.accepts_local_keys(control)
            && expected.is_some()
            && raw::seq_num() == expected
        {
            self.record_copy(ctx, control, expected, started);
        }
    }

    fn record_copy(
        &mut self,
        ctx: &egui::Context,
        control: &SessionControl,
        sequence: Sequence,
        started: Instant,
    ) {
        let now = Instant::now();
        if let Some(images) = &self.images {
            if !self.state.studio_copy(sequence, started, now) {
                return;
            }
            images.reserve_copy();
        } else {
            self.state.mac_copy(sequence, now + COPY_DELAY);
        }
        self.note_activity(now);
        if control.supports_clipboard_requests() {
            ctx.request_repaint_after(COPY_DELAY);
        } else {
            self.state.deliberate = Some((RequestKind::Copy, now + RETRY_WINDOW));
        }
    }

    pub fn request(
        &mut self,
        ctx: &egui::Context,
        control: &SessionControl,
    ) -> Result<(), &'static str> {
        if !self.to_windows || !self.state.active {
            return Err("请先激活查看窗口。");
        }
        if !control.supports_clipboard_requests() {
            return Err("VNC 模式会接收远端主动发送的文本。");
        }
        self.state.invalidate_receive();
        let now = Instant::now();
        self.note_activity(now);
        self.state.deliberate = Some((RequestKind::Manual, now));
        ctx.request_repaint();
        Ok(())
    }

    fn send_allowed(&self, control: &SessionControl) -> bool {
        self.to_mac
            && self.state.active
            && allowed(control, self.grant.as_ref())
            && foreground(self.owner)
    }

    fn publication_allowed(&self, control: &SessionControl, sequence: Sequence) -> bool {
        self.to_mac
            && self.state.enabled
            && allowed(control, self.grant.as_ref())
            && self.route.is_some()
            && selected(self.owner, sequence)
    }

    pub fn paste(&mut self, control: &SessionControl) -> bool {
        if !self.to_mac {
            return true; // Forward Command-V using the Mac pasteboard.
        }
        if !self.send_allowed(control) {
            return false;
        }
        let sequence = raw::seq_num();
        if self.state.prefer_mac == sequence && sequence.is_some() {
            return true;
        }
        match self.send_text(control, false, false, sequence) {
            Ok(ready) => {
                self.paste_error = false;
                ready
            }
            Err(_) => {
                self.paste_error = true;
                false
            }
        }
    }

    pub fn supply_previous(&mut self, control: &SessionControl) {
        let sequence = raw::seq_num();
        let Some(sent) = self.state.claim_supply(sequence, Instant::now()) else {
            return;
        };
        // An explicit foreground paste may legitimately use the handoff
        // baseline. A background reply must always match the routed copy.
        let permitted =
            || self.send_allowed(control) || self.publication_allowed(control, sequence);
        if !permitted() || self.images.as_ref().is_some_and(ImageSync::blocked) {
            return;
        }
        if let Ok(LocalText::Text(value)) = windows_text(sequence, permitted)
            && signature(&value) == sent
            && same_copy(sequence, raw::seq_num(), permitted())
        {
            let _ = control.clipboard(&value);
        }
    }

    pub fn send(&mut self, control: &SessionControl, explicit: bool) -> Result<(), String> {
        if !self.send_allowed(control) {
            return Err("剪贴板发送已暂停。".into());
        }
        self.send_text(control, explicit, false, raw::seq_num())
            .map(|_| ())
    }

    /// A false success means an explicit image paste is queued. Text wins
    /// when valid. As in Studio, an oversized text flavor does not hide a
    /// valid image from the same Windows copy.
    fn send_text(
        &mut self,
        control: &SessionControl,
        explicit: bool,
        automatic: bool,
        sequence: Sequence,
    ) -> Result<bool, String> {
        let can_send = |clip: &Self| {
            if automatic {
                clip.publication_allowed(control, sequence)
            } else {
                clip.send_allowed(control)
            }
        };
        let text = windows_text(sequence, || can_send(self)).map_err(str::to_owned)?;
        if let Some(images) = &self.images
            && images.syncs_images()
        {
            if let Some(seq) = text.image(explicit, sequence, macdesk_studio::image_sequence) {
                if !same_copy(sequence, raw::seq_num(), can_send(self)) {
                    return Err(LOCAL_CHANGED.to_owned());
                }
                self.state.local_handled(sequence, None);
                if automatic {
                    images.local_image(seq.get());
                    return Ok(true);
                }
                return Ok(images.paste(seq.get()));
            }
            if matches!(text, LocalText::Text(_)) {
                images.new_text();
            }
        }
        let text = match text {
            LocalText::Text(value) => Some(value),
            // In the text-only viewer an image-only Windows clipboard
            // still allows a deliberate paste of the Mac's own content.
            LocalText::Missing
                if !automatic
                    && !explicit
                    && self.images.as_ref().is_none_or(|i| !i.syncs_images()) =>
            {
                return Ok(true);
            }
            LocalText::Missing => None,
            LocalText::TooLarge => {
                self.state.local_handled(sequence, None);
                return Err("剪贴板文本超过 1 MiB。".into());
            }
        };
        let owner = self.owner;
        let grant = self.grant.clone();
        // A foreground paste must order text before Command-V even when
        // an earlier automatic update was retracted on focus loss.
        self.send_observed(sequence, text, !automatic, |text| {
            // Hashing or delayed text rendering may have taken time.
            if !same_copy(
                sequence,
                raw::seq_num(),
                allowed(control, grant.as_ref())
                    && if automatic {
                        selected(owner, sequence)
                    } else {
                        foreground(owner)
                    },
            ) {
                return Err(Error::Input(LOCAL_CHANGED));
            }
            if automatic {
                control.sync_clipboard_text(text)
            } else {
                control.clipboard(text)
            }
        })?;
        if !same_copy(sequence, raw::seq_num(), can_send(self)) {
            return Err(LOCAL_CHANGED.into());
        }
        Ok(true)
    }

    fn send_observed(
        &mut self,
        sequence: Sequence,
        text: Option<Zeroizing<String>>,
        explicit: bool,
        send: impl FnOnce(&str) -> Result<(), Error>,
    ) -> Result<(), String> {
        let Some(text) = text else {
            self.state.local_handled(sequence, None);
            return Err("Windows 剪贴板中没有可发送的文本。".into());
        };
        if text.contains('\0') {
            self.state.local_handled(sequence, None);
            return Err("剪贴板文本包含不支持的字符。".into());
        }
        let fingerprint = signature(&text);
        if !explicit && self.state.sent_windows == Some((sequence, fingerprint)) {
            return Ok(());
        }
        // Only the same Windows copy can be an echo. A fresh sequence
        // can legitimately repeat the last observed Mac text.
        match send(&text) {
            Ok(()) => {
                self.state.local_handled(sequence, Some(fingerprint));
                let now = Instant::now();
                self.note_activity(now);
                // A refocus also schedules an immediate pull. Let the Mac
                // apply the local publication before polling its old text.
                self.next_remote = now + REMOTE_POLL;
                Ok(())
            }
            Err(error) => {
                if matches!(error, Error::Input(_)) {
                    self.state.local_handled(sequence, None);
                }
                Err(error.to_string())
            }
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context, control: &SessionControl) -> Option<&'static str> {
        let now = Instant::now();
        if !self.state.enabled || !allowed(control, self.grant.as_ref()) {
            self.state.deliberate = None;
            self.state.invalidate_receive();
            return None;
        }
        let focused = self.state.active && foreground(self.owner);
        if !focused {
            self.state.deliberate = None;
            self.state.invalidate_receive();
            if !self.to_mac {
                return None;
            }
        }
        let mut image_notice = None;
        if let Some(images) = &self.images {
            if images.completed() {
                self.state.requested = None;
                self.state.seen_mac = Some(None);
            }
            if let Some(published) = images.published().and_then(NonZeroU32::new)
                && raw::seq_num() == Some(published)
            {
                self.state.local_handled(Some(published), None);
                self.state.prefer_mac = Some(published);
            }
            image_notice = images.notice();
        }
        let mut notice = std::mem::take(&mut self.paste_error)
            .then_some("未能同步本地文本，已取消粘贴。请重试或暂停同步后粘贴 Mac 内容。")
            .or(image_notice);
        if self.images.as_ref().is_some_and(ImageSync::blocked) {
            self.state.invalidate_receive();
            self.next_work = now;
            return notice;
        }
        if now >= self.next_work || !focused {
            self.next_work = now + LOCAL_POLL;
            let sequence = raw::seq_num();
            if self.state.local_changed(sequence) {
                if self
                    .state
                    .incoming
                    .as_ref()
                    .is_some_and(|candidate| candidate.kind == RequestKind::Manual)
                {
                    notice = Some("Windows 剪贴板已更新，保留了新内容。");
                }
                self.state.invalidate_receive();
                if self.publication_allowed(control, sequence) {
                    let _ = self.send_text(control, false, true, sequence);
                    if self
                        .images
                        .as_ref()
                        .is_some_and(|images| !images.allows_automatic())
                    {
                        ctx.request_repaint();
                    }
                } else {
                    self.state.local_handled(sequence, None);
                }
            } else if self.state.seen_windows.is_none() {
                self.state.seen_windows = sequence;
            }
            if focused {
                notice = self.apply_incoming(now, control).or(notice);
            }
        }
        if !focused {
            // An idle minimized viewer sleeps until WM_CLIPBOARDUPDATE.
            // Retry a busy clipboard or fall back if registration failed.
            if self.state.local_changed(raw::seq_num())
                || self.route.as_ref().is_some_and(|r| !r.listening)
            {
                ctx.request_repaint_after(LOCAL_POLL);
            }
            return notice;
        }
        if self
            .state
            .requested
            .as_ref()
            .is_some_and(|request| now >= request.deadline)
        {
            let request = self.state.requested.take().unwrap();
            if !request.stale && request.kind == RequestKind::Manual {
                notice = Some("Mac 未返回剪贴板文本。");
            }
        }
        if matches!(self.state.deliberate, Some((RequestKind::Copy, _)))
            && self
                .state
                .copy_started
                .is_some_and(|start| now >= start + COPY_WINDOW)
        {
            self.state.deliberate = None;
        }
        if self.to_windows
            && control.supports_clipboard_requests()
            && self.state.requested.is_none()
            && self.images.as_ref().is_none_or(ImageSync::allows_automatic)
        {
            let kind = if let Some((kind, due)) = self.state.deliberate {
                (now >= due).then_some(kind)
            } else if self.state.active && now >= self.next_remote {
                Some(if self.state.seen_mac.is_none() {
                    RequestKind::Baseline
                } else {
                    RequestKind::Automatic
                })
            } else {
                None
            };
            if let Some(kind) = kind {
                self.state.deliberate = None;
                self.next_remote = now + self.remote_interval(now);
                let expected = if kind == RequestKind::Copy {
                    self.state.prefer_mac
                } else {
                    raw::seq_num()
                };
                if control.request_clipboard().is_ok() {
                    self.state.begin_request(kind, expected, now);
                    if let Some(images) = &self.images {
                        let request = match kind {
                            RequestKind::Baseline => ImageRead::Baseline,
                            RequestKind::Automatic | RequestKind::Notification => {
                                ImageRead::Automatic
                            }
                            RequestKind::Copy => ImageRead::Copy,
                            RequestKind::Manual => ImageRead::Text,
                        };
                        let started = if kind == RequestKind::Copy {
                            self.state.copy_started.unwrap_or(now)
                        } else {
                            now
                        };
                        images.request(request, expected.map_or(0, NonZeroU32::get), started);
                    }
                }
            }
        } else if !control.supports_clipboard_requests()
            && self
                .state
                .deliberate
                .is_some_and(|(_, expires)| now >= expires)
        {
            self.state.deliberate = None;
        }
        let mut next = self.next_work;
        if let Some(request) = &self.state.requested {
            next = next.min(request.deadline);
            if let Some(images) = &self.images
                && !request.stale
                && self.to_windows
                && let Some(delay) = images.retry_text(now, |_, seq| {
                    seq != 0
                        && request.sequence == NonZeroU32::new(seq)
                        && raw::seq_num() == request.sequence
                        && self.state.active
                        && foreground(self.owner)
                        && allowed(control, self.grant.as_ref())
                        && control.request_clipboard().is_ok()
                })
            {
                next = next.min(now + delay);
            }
        } else if let Some((_, due)) = self.state.deliberate
            && self.images.as_ref().is_none_or(ImageSync::allows_automatic)
        {
            next = next.min(due);
        }
        ctx.request_repaint_after(next.saturating_duration_since(now));
        notice
    }

    fn note_activity(&mut self, now: Instant) {
        self.last_activity = now;
        self.next_remote = self.next_remote.min(now + REMOTE_POLL);
    }

    fn remote_interval(&self, now: Instant) -> Duration {
        if now.saturating_duration_since(self.last_activity) < REMOTE_ACTIVE_WINDOW {
            REMOTE_POLL
        } else {
            REMOTE_IDLE_POLL
        }
    }

    fn apply_incoming(&mut self, now: Instant, control: &SessionControl) -> Option<&'static str> {
        let owner = self.owner;
        let grant = self.grant.clone();
        self.apply_candidate(now, raw::seq_num(), |candidate| {
            write_windows(owner.ok_or(())?, candidate, || {
                allowed(control, grant.as_ref())
            })
        })
    }

    fn apply_candidate(
        &mut self,
        now: Instant,
        sequence: Sequence,
        write: impl FnOnce(&Incoming) -> Result<Option<Sequence>, ()>,
    ) -> Option<&'static str> {
        let candidate = self.state.incoming.take()?;
        if sequence != candidate.sequence {
            return (candidate.kind == RequestKind::Manual)
                .then_some("Windows 剪贴板已更新，保留了新内容。");
        }
        match write(&candidate) {
            Ok(Some(sequence)) => {
                self.state.seen_windows = sequence;
                self.state.prefer_mac = sequence;
                self.state.sent_windows = None;
                (candidate.kind == RequestKind::Manual).then_some("已接收 Mac 剪贴板文本。")
            }
            Ok(None) => (candidate.kind == RequestKind::Manual)
                .then_some("Windows 剪贴板已更新，保留了新内容。"),
            Err(()) if now < candidate.deadline => {
                self.state.incoming = Some(candidate);
                None
            }
            Err(()) => {
                self.state.seen_mac = candidate.previous.or(Some(None));
                (candidate.kind == RequestKind::Manual)
                    .then_some("Windows 剪贴板暂不可用，请重试。")
            }
        }
    }
}

const LOCAL_CHANGED: &str = "Windows 剪贴板已更新，保留了新内容。";

fn selected(owner: Option<NonZeroIsize>, sequence: Sequence) -> bool {
    owner
        .zip(sequence)
        .is_some_and(|(h, s)| route::automatic(h.get(), s.get()))
}

fn foreground(owner: Option<NonZeroIsize>) -> bool {
    owner.is_some_and(|hwnd| {
        // SAFETY: read the current foreground identity only. Never focus a window.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize
                == hwnd.get()
        }
    })
}

enum LocalText {
    Missing,
    TooLarge,
    Text(Zeroizing<String>),
}

impl LocalText {
    fn image(
        &self,
        explicit_text: bool,
        sequence: Sequence,
        available: impl FnOnce() -> Option<u32>,
    ) -> Sequence {
        if explicit_text || matches!(self, Self::Text(_)) {
            return None;
        }
        sequence.filter(|seq| available() == Some(seq.get()))
    }
}

fn decode_local_text(raw: &[u8]) -> LocalText {
    let units = raw
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|&unit| unit != 0);
    let mut value = Zeroizing::new(String::with_capacity((raw.len() / 2).min(MAX_TEXT_BYTES)));
    for ch in char::decode_utf16(units) {
        let ch = ch.unwrap_or(char::REPLACEMENT_CHARACTER);
        if value.len() + ch.len_utf8() > MAX_TEXT_BYTES {
            return LocalText::TooLarge;
        }
        value.push(ch);
    }
    LocalText::Text(value)
}

/// Must be called with the clipboard open. Even an allocation with a vast
/// unused tail cannot require more than MAX_TEXT_BYTES UTF-16 units plus
/// one terminator for a valid local text payload.
fn read_locked() -> Result<LocalText, &'static str> {
    let format = (&Unicode).into();
    if !raw::is_format_avail(format) {
        return Ok(LocalText::Missing);
    }
    let err = "无法读取 Windows 剪贴板文本。";
    let size = raw::size(format).ok_or(err)?.get();
    let mut bytes = Zeroizing::new(vec![0; size.min(2 * (MAX_TEXT_BYTES + 1))]);
    let copied = raw::get(format, &mut bytes).map_err(|_| err)?;
    if copied < 2 || copied != bytes.len() {
        return Err(err);
    }
    Ok(decode_local_text(&bytes))
}

fn same_copy(expected: Sequence, current: Sequence, allowed: bool) -> bool {
    allowed && expected.is_some() && current == expected
}

fn windows_text(expected: Sequence, allowed: impl Fn() -> bool) -> Result<LocalText, &'static str> {
    if !allowed() {
        return Err("请先激活查看窗口。");
    }
    let _clipboard = WindowsClipboard::new().map_err(|_| "Windows 剪贴板暂不可用。")?;
    let live = || same_copy(expected, raw::seq_num(), allowed());
    if !live() {
        return Err(LOCAL_CHANGED);
    }
    let text = read_locked()?;
    if !live() {
        return Err(LOCAL_CHANGED);
    }
    Ok(text)
}

fn may_apply(
    candidate: &Incoming,
    current: Sequence,
    active: bool,
    writable: bool,
    now: Instant,
) -> bool {
    same_copy(candidate.sequence, current, writable) && now < candidate.deadline && active
}

fn write_windows(
    owner: NonZeroIsize,
    candidate: &Incoming,
    writable: impl Fn() -> bool,
) -> Result<Option<Sequence>, ()> {
    // Delayed rendering may block while this lock is held. Revalidate the
    // session, foreground and copy sequence again immediately before replacing.
    let _clipboard = WindowsClipboard::new_for(owner.get() as _).map_err(|_| ())?;
    let live = || {
        may_apply(
            candidate,
            raw::seq_num(),
            foreground(Some(owner)),
            writable(),
            Instant::now(),
        )
    };
    if !live() {
        return Ok(None);
    }
    let equal = matches!(read_locked().map_err(|_| ())?, LocalText::Text(current)
        if signature(&current) == signature(&candidate.text));
    if !live() {
        return Ok(None);
    }
    if !equal {
        raw::set_string(&candidate.text).map_err(|_| ())?;
    }
    Ok(Some(raw::seq_num()))
}

pub(crate) fn read_selected_text(
    hwnd: isize,
    permit: Option<&ExchangePermit>,
) -> Result<Zeroizing<String>, &'static str> {
    let active = || foreground(NonZeroIsize::new(hwnd)) && permit.is_some_and(|p| p.valid());
    if !active() {
        return Err("请先激活查看窗口。");
    }
    let expected = raw::seq_num();
    let value = windows_text(expected, active)?;
    if !same_copy(expected, raw::seq_num(), active()) {
        return Err(LOCAL_CHANGED);
    }
    match value {
        LocalText::Text(text) => Ok(text),
        LocalText::TooLarge => Err("剪贴板文本超过 1 MiB。"),
        LocalText::Missing => Err("Windows 剪贴板暂无可发送的文本。"),
    }
}

/// A manual read may only replace the foreground viewer's pinned copy.
pub(crate) fn write_received_text(
    hwnd: isize,
    permit: Option<&ExchangePermit>,
    expected: u32,
    text: &str,
) -> Result<Option<u32>, ()> {
    let owner = NonZeroIsize::new(hwnd).ok_or(())?;
    let permit = permit.ok_or(())?;
    if !foreground(Some(owner))
        || !permit.valid()
        || expected == 0
        || text.len() > MAX_TEXT_BYTES
        || text.contains('\0')
    {
        return Err(());
    }
    let candidate = Incoming {
        text: Zeroizing::new(text.to_owned()),
        sequence: NonZeroU32::new(expected),
        deadline: Instant::now() + RETRY_WINDOW,
        kind: RequestKind::Manual,
        previous: None,
    };
    Ok(write_windows(owner, &candidate, || permit.valid())?
        .flatten()
        .map(NonZeroU32::get))
}

fn signature(text: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    if text.contains("\r\n") {
        let normalized = Zeroizing::new(text.replace("\r\n", "\n"));
        normalized.hash(&mut hash);
    } else {
        text.hash(&mut hash);
    }
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> ClipboardReply {
        ClipboardReply::from_text(value.to_owned())
    }

    #[test]
    fn delayed_rendering_must_not_override_a_new_copy_focus_or_permission() {
        let now = Instant::now();
        let seq = NonZeroU32::new(331);
        for kind in [
            RequestKind::Automatic,
            RequestKind::Manual,
            RequestKind::Notification,
            RequestKind::Copy,
        ] {
            let candidate = Incoming {
                text: Zeroizing::new("fixture".into()),
                sequence: seq,
                deadline: now + Duration::from_secs(2),
                kind,
                previous: None,
            };
            assert!(may_apply(&candidate, seq, true, true, now));
            assert!(!may_apply(
                &candidate,
                NonZeroU32::new(332),
                true,
                true,
                now
            ));
            assert!(!may_apply(&candidate, None, true, true, now));
            assert!(!may_apply(&candidate, seq, true, false, now));
            assert!(!may_apply(&candidate, seq, false, false, now));
            assert!(!may_apply(&candidate, seq, false, true, now));
            assert!(!may_apply(&candidate, seq, true, true, candidate.deadline));
        }
        assert!(!same_copy(None, None, true));
    }

    #[test]
    fn mixed_format_copy_prioritizes_valid_text_and_never_follows_an_image_change() {
        let seq = NonZeroU32::new(44);
        for value in ["", "text and image", "123\r\n"] {
            let text = LocalText::Text(Zeroizing::new(value.into()));
            assert!(
                text.image(false, seq, || panic!("unneeded image read"))
                    .is_none()
            );
        }
        for other in [LocalText::Missing, LocalText::TooLarge] {
            assert_eq!(other.image(false, seq, || Some(44)), seq);
            assert!(other.image(false, seq, || Some(45)).is_none());
            assert!(
                other
                    .image(true, seq, || panic!("manual text only"))
                    .is_none()
            );
            assert!(
                other
                    .image(false, None, || panic!("missing generation"))
                    .is_none()
            );
        }
        assert!(matches!(decode_local_text(&[b'x', 0, 3]), LocalText::Text(t) if *t == "x"));
    }

    #[test]
    fn local_utf16_is_bounded_by_utf8_bytes_and_ignores_the_allocation_tail() {
        let wide = |text: &str| {
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        for sample in ["", "Hello\r\n", "互 🧪", "e\u{301}"] {
            let bytes = wide(&format!("{sample}\0unrelated allocation padding"));
            assert!(
                matches!(decode_local_text(&bytes), LocalText::Text(value) if *value == sample)
            );
        }
        let full = "🧪".repeat(MAX_TEXT_BYTES / 4);
        assert!(
            matches!(decode_local_text(&wide(&full)), LocalText::Text(value) if value.len()==MAX_TEXT_BYTES)
        );
        assert!(matches!(
            decode_local_text(&wide(&(full + "!"))),
            LocalText::TooLarge
        ));
        let mut one_extra = vec![0; (MAX_TEXT_BYTES + 1) * 2];
        one_extra.iter_mut().step_by(2).for_each(|b| *b = b'x');
        assert!(matches!(decode_local_text(&one_extra), LocalText::TooLarge));
        one_extra[2] = 0;
        assert!(matches!(decode_local_text(&one_extra), LocalText::Text(value) if *value == "x"));
    }

    #[test]
    fn remote_recopy_after_local_copy_is_not_a_repeated_poll() {
        let mut clip = Clipboard::new(0);
        let seq = NonZeroU32::new(1);
        let now = Instant::now();
        clip.state.update(true, true, seq);
        clip.state.seen_mac = Some(Some(signature("A")));
        clip.state.local_handled(seq, Some(signature("B")));
        clip.changed();
        let (kind, _) = clip.state.deliberate.take().unwrap();
        clip.state.begin_request(kind, seq, now);
        clip.incoming_at(text("A"), true, seq, now);
        assert_eq!(&**clip.state.incoming.take().unwrap().text, "A");
        clip.changed();
        let (kind, _) = clip.state.deliberate.take().unwrap();
        clip.state.begin_request(kind, seq, now);
        clip.incoming_at(text("B"), true, seq, now);
        assert!(clip.state.incoming.is_none());
    }

    #[test]
    fn repeated_copy_sequence_and_bidirectional_text_matrix() {
        let now = Instant::now();
        let mut clip = Clipboard::new(0);
        let mut seq = NonZeroU32::new(1);
        clip.state.update(true, true, seq);
        assert_eq!(signature("a\r\nb"), signature("a\nb"));
        for i in 0..100 {
            let sample = format!(
                "中文 🪺\r\n\r\n\tlet a = {}; {}",
                i / 2,
                "x".repeat(if i == 99 { 500000 } else { 10 })
            );
            clip.state.seen_mac = Some(Some(signature(&sample)));
            seq = NonZeroU32::new(2 * i + 2);
            assert!(clip.state.local_changed(seq));
            let mut calls = 0;
            for _ in 0..2 {
                clip.send_observed(seq, Some(Zeroizing::new(sample.clone())), false, |value| {
                    calls += 1;
                    assert!(value == sample);
                    Ok(())
                })
                .unwrap();
            }
            assert_eq!(calls, 1);
            clip.state.begin_request(RequestKind::Automatic, seq, now);
            clip.incoming_at(text(&sample), true, seq, now);
            assert!(clip.state.incoming.is_none());
            clip.state.mac_copy(seq, now);
            clip.state.begin_request(RequestKind::Copy, seq, now);
            let remote = format!("{sample} B");
            clip.incoming_at(text(&remote), true, seq, now);
            let next = NonZeroU32::new(2 * i + 3);
            let mut wrote = false;
            clip.apply_candidate(now, seq, |candidate| {
                assert!(*candidate.text == remote);
                wrote = true;
                Ok(Some(next))
            });
            assert!(wrote && !clip.state.local_changed(next));
            assert_eq!(clip.state.prefer_mac, next);
        }
    }

    #[test]
    fn oversized_native_reply_is_bounded_and_reports_the_manual_limit() {
        let mut clipboard = Clipboard::new(0);
        let now = clipboard.last_activity;
        let sequence = NonZeroU32::new(7);
        clipboard.state.update(true, true, sequence);
        clipboard
            .state
            .begin_request(RequestKind::Manual, sequence, now);
        let reply = ClipboardReply::from_text("x".repeat(MAX_TEXT_BYTES + 1));
        assert!(matches!(reply, ClipboardReply::TooLarge));
        assert_eq!(
            clipboard.incoming_at(reply, true, sequence, now),
            Some("Mac 剪贴板内容过大，已跳过本次同步。")
        );
        assert!(clipboard.state.requested.is_none() && clipboard.state.incoming.is_none());

        let mut candidate = String::with_capacity(MAX_TEXT_BYTES * 2);
        candidate.push_str("within limit");
        let ClipboardReply::Text(candidate) = ClipboardReply::from_text(candidate) else {
            panic!("small payload must survive clipping its unused capacity");
        };
        assert!(&*candidate == "within limit" && candidate.capacity() <= MAX_TEXT_BYTES);
    }

    #[test]
    fn oversized_initial_clipboard_is_silent_and_next_copy_is_immediate() {
        let mut clipboard = Clipboard::new(0);
        let now = clipboard.last_activity;
        let sequence = NonZeroU32::new(7);
        clipboard.state.update(true, true, sequence);
        clipboard.next_remote = now + REMOTE_POLL;
        clipboard
            .state
            .begin_request(RequestKind::Baseline, sequence, now);
        assert_eq!(
            clipboard.incoming_at(ClipboardReply::TooLarge, true, sequence, now),
            None
        );
        assert!(clipboard.state.requested.is_none() && clipboard.state.incoming.is_none());
        assert_eq!(clipboard.next_remote, now + NON_TEXT_POLL);
        clipboard.changed();
        let changed = clipboard.next_remote;
        assert!(changed < now + NON_TEXT_POLL);
        clipboard
            .state
            .begin_request(RequestKind::Automatic, sequence, changed);
        clipboard.incoming_at(text("new copy"), true, sequence, changed);
        assert_eq!(&**clipboard.state.incoming.unwrap().text, "new copy");
    }

    #[test]
    fn duplicate_mac_replies_do_not_keep_remote_polling_active() {
        let mut clipboard = Clipboard::new(0);
        let start = clipboard.last_activity;
        let sequence = NonZeroU32::new(7);
        clipboard.state.update(true, true, sequence);
        clipboard
            .state
            .begin_request(RequestKind::Baseline, sequence, start);
        clipboard.incoming_at(text("unchanged"), true, sequence, start);

        for step in 1..=14 {
            let now = start + REMOTE_POLL * step;
            clipboard
                .state
                .begin_request(RequestKind::Automatic, sequence, now);
            clipboard.incoming_at(text("unchanged"), true, sequence, now);
            assert_eq!(clipboard.last_activity, start);
        }
        let idle = start + REMOTE_ACTIVE_WINDOW;
        assert_eq!(clipboard.remote_interval(idle), REMOTE_IDLE_POLL);

        let now = start + REMOTE_POLL * 15;
        clipboard.next_remote = now + REMOTE_IDLE_POLL;
        clipboard
            .state
            .begin_request(RequestKind::Automatic, sequence, now);
        clipboard.incoming_at(text("fresh copy"), true, sequence, now);
        assert_eq!(clipboard.next_remote, now + REMOTE_POLL);
        assert_eq!(clipboard.remote_interval(now), REMOTE_POLL);
    }

    #[test]
    fn unchanged_non_text_replies_back_off_without_delaying_a_notification() {
        let mut clipboard = Clipboard::new(0);
        let start = clipboard.last_activity;
        let sequence = NonZeroU32::new(7);
        clipboard.state.update(true, true, sequence);
        clipboard.next_remote = start + REMOTE_POLL;
        clipboard
            .state
            .begin_request(RequestKind::Baseline, sequence, start);
        clipboard.incoming_at(ClipboardReply::Missing, true, sequence, start);
        assert_eq!(clipboard.next_remote, start + NON_TEXT_POLL);

        let now = start + REMOTE_ACTIVE_WINDOW;
        clipboard.next_remote = now + REMOTE_IDLE_POLL;
        clipboard
            .state
            .begin_request(RequestKind::Automatic, sequence, now);
        clipboard.incoming_at(ClipboardReply::Missing, true, sequence, now);
        assert_eq!(clipboard.next_remote, now + REMOTE_IDLE_POLL);

        // A clipboard change notification arrives while an older request is still in flight.
        clipboard
            .state
            .begin_request(RequestKind::Automatic, sequence, now);
        clipboard.changed();
        let prompt = clipboard.next_remote;
        clipboard.incoming_at(ClipboardReply::Missing, true, sequence, prompt);
        assert_eq!(clipboard.next_remote, prompt);
    }

    #[test]
    fn mac_can_request_only_the_same_enabled_windows_publication_once() {
        let mut s = State::new();
        let old = NonZeroU32::new(4);
        let seq = NonZeroU32::new(5);
        let hash = signature("Windows → 原屏 🦀");
        s.update(true, true, old);
        assert!(s.claim_supply(old, Instant::now()).is_none());
        for case in 0..7 {
            s.local_handled(seq, Some(hash));
            let mut now = Instant::now();
            let mut current = seq;
            match case {
                0 => now += RETRY_WINDOW,
                1 => current = NonZeroU32::new(6),
                2 => {
                    s.update(true, false, None);
                    s.update(true, true, seq);
                }
                3 => {
                    s.update(false, true, seq);
                    s.update(true, true, seq);
                }
                4 => s.mac_copy(seq, now),
                5 => s.local_handled(seq, None),
                _ => {}
            }
            assert_eq!(
                s.claim_supply(current, now),
                matches!(case, 2 | 6).then_some(hash)
            );
            assert!(s.claim_supply(seq, now).is_none());
        }
    }

    #[test]
    fn startup_and_focus_loss_leave_both_existing_clipboards_alone() {
        let mut state = State::new();
        let now = Instant::now();
        let clipboard = NonZeroU32::new(9);
        let changed = NonZeroU32::new(10);
        assert!(!state.update(false, true, clipboard));
        assert!(!state.active);
        assert!(state.update(true, true, clipboard));
        assert!(!state.local_changed(clipboard));
        state.begin_request(RequestKind::Baseline, clipboard, now);
        state.accept(text("original Mac value"), true, clipboard, now);
        assert!(state.incoming.is_none());
        state.begin_request(RequestKind::Automatic, clipboard, now);
        assert!(state.update(true, false, None));
        state.accept(text("arrives in background"), true, clipboard, now);
        assert!(state.incoming.is_none());
        assert!(state.update(true, true, changed));
        assert!(state.local_changed(changed));
        assert!(state.update(false, true, changed));
        assert!(state.update(true, true, changed));
        assert!(!state.local_changed(changed));
    }

    #[test]
    fn mac_copy_rejects_an_older_pull_and_preserves_an_immediate_mac_paste() {
        let mut state = State::new();
        let now = Instant::now();
        let clipboard = NonZeroU32::new(9);
        state.update(true, true, clipboard);
        state.begin_request(RequestKind::Baseline, clipboard, now);
        state.mac_copy(clipboard, now + Duration::from_millis(220));
        assert_eq!(state.prefer_mac, clipboard);
        assert!(!state.local_changed(clipboard));
        state.accept(text("old Mac value"), true, clipboard, now);
        assert!(state.incoming.is_none());
        assert!(matches!(state.deliberate, Some((RequestKind::Copy, _))));
        state.begin_request(RequestKind::Copy, clipboard, now);
        state.accept(text("new Mac copy"), true, clipboard, now);
        assert_eq!(&**state.incoming.unwrap().text, "new Mac copy");
    }

    #[test]
    fn studio_copy_keeps_the_original_deadline_across_delayed_paste() {
        let start = Instant::now();
        let seq = NonZeroU32::new(41);
        let until = start + COPY_WINDOW;
        let one = Duration::from_millis(1);
        for delay in [Duration::ZERO, Duration::from_millis(1100)] {
            let mut state = State::new();
            state.update(true, true, seq);
            state.begin_request(RequestKind::Automatic, seq, start);
            assert!(state.studio_copy(seq, start, start + delay));
            assert!(state.requested.is_none());
            state.deliberate = None;
            state.begin_request(RequestKind::Copy, seq, start + delay + COPY_DELAY);
            assert_eq!(state.requested.as_ref().unwrap().deadline, until);
            state.accept(text("current"), true, seq, until - one);
            let candidate = state.incoming.as_ref().unwrap();
            assert_eq!(candidate.deadline, until);
            assert!(may_apply(candidate, seq, true, true, until - one));
            assert!(!may_apply(candidate, seq, false, true, until - one));
            assert!(!may_apply(candidate, seq, true, true, until));
            assert!(!may_apply(candidate, seq, false, false, until - one));
            assert!(!may_apply(
                candidate,
                NonZeroU32::new(42),
                false,
                true,
                until - one
            ));
        }
        let mut state = State::new();
        state.update(true, true, seq);
        assert!(!state.studio_copy(seq, start, until));
        assert!(state.deliberate.is_none());
        assert!(state.studio_copy(seq, start, start));
        state.deliberate = None;
        state.begin_request(RequestKind::Copy, seq, start + COPY_DELAY);
        state.accept(text("late"), true, seq, until);
        assert!(state.incoming.is_none());
    }

    #[test]
    fn blur_cancels_mac_copy_before_pull_during_reply_or_before_write() {
        for blur in 0..3 {
            let now = Instant::now();
            let seq = NonZeroU32::new(8);
            let mut clip = Clipboard::new(0);
            clip.state.update(true, true, seq);
            clip.state.mac_copy(seq, now + Duration::from_millis(160));
            if blur == 0 {
                clip.state.update(true, false, None);
                assert!(clip.state.deliberate.is_none());
                continue;
            }
            assert!(matches!(
                clip.state.deliberate.take(),
                Some((RequestKind::Copy, _))
            ));
            clip.state.begin_request(RequestKind::Copy, seq, now);
            if blur == 1 {
                clip.state.update(true, false, None);
                clip.state.update(true, true, seq);
            }
            clip.incoming_at(text("new Mac copy"), true, seq, now);
            if blur == 2 {
                assert!(clip.state.incoming.is_some());
                clip.state.update(true, false, None);
            }
            clip.apply_candidate(now + LOCAL_POLL, seq, |_| panic!("stale copy"));
            assert_eq!(clip.state.seen_windows, seq);
            assert!(clip.state.incoming.is_none());
        }
    }

    #[test]
    fn copy_while_switching_preserves_local_edits_and_respects_pause_and_timeout() {
        let now = Instant::now();
        let seq = NonZeroU32::new(18);
        for (enabled, current, elapsed) in [
            (false, seq, Duration::ZERO),
            (true, NonZeroU32::new(19), Duration::ZERO),
            (true, seq, REQUEST_TIMEOUT),
        ] {
            let mut state = State::new();
            state.update(true, true, seq);
            state.mac_copy(seq, now);
            state.deliberate = None;
            state.begin_request(RequestKind::Copy, seq, now);
            state.update(true, false, None);
            state.update(enabled, false, None);
            state.accept(text("late"), true, current, now + elapsed);
            assert!(state.incoming.is_none() && state.deliberate.is_none());
        }
    }

    #[test]
    fn vnc_shortcut_never_applies_a_broadcast_after_blur() {
        let now = Instant::now();
        let seq = NonZeroU32::new(8);
        let mut state = State::new();
        state.update(true, true, seq);
        state.mac_copy(seq, now + RETRY_WINDOW);
        state.update(true, false, None);
        state.accept(text("shortcut"), false, seq, now);
        assert!(state.incoming.is_none());
        state.accept(text("background"), false, seq, now);
        assert!(state.incoming.is_none());
    }

    #[test]
    fn busy_write_retries_only_while_the_windows_clipboard_is_unchanged() {
        let now = Instant::now();
        let seen = NonZeroU32::new(7);
        let newer = NonZeroU32::new(8);
        let mut clipboard = Clipboard::new(0);
        clipboard.state.update(true, true, seen);
        clipboard
            .state
            .begin_request(RequestKind::Manual, seen, now);
        clipboard.state.accept(text("Mac copy"), true, seen, now);
        assert!(clipboard.apply_candidate(now, seen, |_| Err(())).is_none());
        assert!(clipboard.state.incoming.is_some());
        assert!(
            clipboard
                .apply_candidate(now, newer, |_| panic!("stale write"))
                .is_some()
        );
        assert!(clipboard.state.incoming.is_none());

        clipboard.state.local_handled(newer, None);
        clipboard
            .state
            .begin_request(RequestKind::Manual, newer, now);
        clipboard.state.accept(text("Mac copy"), true, newer, now);
        assert!(clipboard.apply_candidate(now, newer, |_| Err(())).is_none());
        let result = clipboard.apply_candidate(now + LOCAL_POLL, newer, |candidate| {
            assert_eq!(&**candidate.text, "Mac copy");
            Ok(Some(seen))
        });
        assert!(result.is_some());
        assert_eq!(clipboard.state.prefer_mac, seen);
        assert!(!clipboard.state.local_changed(seen));
    }

    #[test]
    fn rfb_broadcast_cannot_overwrite_an_unsent_windows_copy() {
        let now = Instant::now();
        let seen = NonZeroU32::new(11);
        let newer = NonZeroU32::new(12);
        let mut state = State::new();
        state.update(true, true, seen);
        state.accept(text("stale broadcast"), false, newer, now);
        assert!(state.incoming.is_none());
        state.local_handled(newer, Some(signature("Windows copy\n")));
        state.accept(text("Windows copy\r\n"), false, newer, now);
        assert!(state.incoming.is_none());
        state.accept(text("new RFB text"), false, newer, now);
        assert_eq!(&**state.incoming.unwrap().text, "new RFB text");
    }

    #[test]
    fn rfb_startup_snapshot_is_ignored_but_first_copy_in_the_viewer_is_accepted() {
        let now = Instant::now();
        let sequence = NonZeroU32::new(12);
        let mut state = State::new();
        state.update(true, true, sequence);
        state.accept(text("server startup text"), false, sequence, now);
        assert!(state.incoming.is_none());

        let mut fresh = State::new();
        fresh.update(true, true, sequence);
        fresh.mac_copy(sequence, now + RETRY_WINDOW);
        fresh.accept(text("new copy"), false, sequence, now);
        assert_eq!(&**fresh.incoming.unwrap().text, "new copy");
    }
}
