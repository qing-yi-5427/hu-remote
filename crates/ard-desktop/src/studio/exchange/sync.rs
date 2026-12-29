// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Ordered pasteboard routing shared by the existing text clipboard and
//! the Studio image/file panel. ARD replies carry no request nonce. A
//! timed-out read leaves a slot so a late reply cannot satisfy a later
//! Finder request or overwrite a newer Windows clipboard.
use crate::clipboard::ClipboardReply;
use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Read {
    Baseline,
    Automatic,
    Copy,
    Text,
    Preview,
    Receive,
    Image,
    Finder,
}
impl Read {
    pub fn panel(self) -> bool {
        matches!(
            self,
            Self::Preview | Self::Receive | Self::Image | Self::Finder
        )
    }
    pub fn timeout(self) -> Duration {
        match self {
            Self::Copy => COPY_WINDOW,
            Self::Image => Duration::from_secs(10),
            Self::Finder => Duration::from_secs(3),
            _ => Duration::from_millis(1300),
        }
    }
}

const MAX_READS: usize = 48;
pub(crate) const COPY_DELAY: Duration = Duration::from_millis(160);
pub(crate) const COPY_WINDOW: Duration = Duration::from_millis(1800);

#[derive(Clone, Copy)]
pub(super) struct Ticket {
    id: u64,
    pub kind: Read,
    pub sequence: u32,
    pub deadline: Instant,
    stale: bool,
}

pub(super) enum Reply {
    Image(&'static str, Arc<Vec<u8>>),
    Text(Zeroizing<String>),
    Missing,
    TooLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Send {
    Auto,
    Paste,
    Manual,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Publish {
    pub sequence: u32,
    pub kind: Send,
    started: Instant,
}

impl Publish {
    pub fn current(self, sequence: u32, now: Instant) -> bool {
        self.sequence == sequence
            && (self.kind != Send::Paste
                || now.saturating_duration_since(self.started) < PASTE_TIMEOUT)
    }
}

pub(crate) const PASTE_TIMEOUT: Duration = Duration::from_secs(2);

/// The input owner can be released by a menu or capture change before
/// another clipboard poll. Revoke only its original image operation.
pub(crate) struct PasteGuard {
    owner: ImageSync,
    sequence: u32,
    revision: u64,
}

impl PasteGuard {
    pub(crate) fn current(&self) -> bool {
        self.owner.0.borrow().generation() == self.revision
    }
}

impl Drop for PasteGuard {
    fn drop(&mut self) {
        let mut f = self.owner.0.borrow_mut();
        if f.generation() == self.revision
            && (f.ready_paste == Some(self.sequence)
                || f.publishing
                    .is_some_and(|p| p.kind == Send::Paste && p.sequence == self.sequence))
        {
            f.invalidate(false);
        }
    }
}

#[derive(Default)]
pub(super) struct Flow {
    reads: VecDeque<Ticket>,
    issued: u64,
    recheck: Option<Instant>,
    pub reply: Option<(Ticket, Reply)>,
    pub automatic_completed: bool,
    manual_images_only: bool,
    pub publishing: Option<Publish>,
    pub delivered: Option<u32>,
    initial: Option<u32>,
    pub local_hash: Option<[u8; 32]>,
    pub remote_hash: Option<[u8; 32]>,
    pub published: Option<u32>,
    pub ready_paste: Option<u32>,
    pub notice: Option<&'static str>,
    pub blocked: bool,
    pub applying: bool,
    pub revision: Arc<AtomicU64>,
    pub waiting: Option<Read>,
}

impl Flow {
    pub fn generation(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    fn arm(&mut self, kind: Read, sequence: u32, now: Instant) {
        if !kind.panel() {
            for ticket in self.reads.iter_mut().filter(|t| !t.kind.panel()) {
                ticket.stale = true;
            }
        }
        self.recheck = None;
        self.issued = self.issued.wrapping_add(1);
        self.reads.push_back(Ticket {
            id: self.issued,
            kind,
            sequence,
            deadline: now + kind.timeout(),
            stale: false,
        });
    }
    pub fn reject_last(&mut self) {
        self.reads.pop_back();
        self.waiting = None;
    }
    pub fn retire(&mut self, panel: bool) {
        for ticket in self.reads.iter_mut().filter(|t| t.kind.panel() == panel) {
            ticket.stale = true;
        }
        if self
            .reply
            .as_ref()
            .is_some_and(|(t, _)| t.kind.panel() == panel)
        {
            self.reply = None;
        }
        if panel {
            self.waiting = None;
        }
    }
    pub fn invalidate(&mut self, manual: bool) {
        self.revision.fetch_add(1, Ordering::Release);
        // A text-only Copy that was requested while foreground may finish
        // after Alt+Tab. Its original deadline/sequence remain authoritative
        // in Clipboard. Image writes still require active focus.
        if manual {
            self.retire(false);
        } else {
            for item in self
                .reads
                .iter_mut()
                .filter(|t| !t.kind.panel() && t.kind != Read::Copy)
            {
                item.stale = true;
            }
            if self.reply.as_ref().is_some_and(|(t, _)| !t.kind.panel()) {
                self.reply = None;
            }
        }
        self.ready_paste = None;
        if manual
            || !matches!(
                self.publishing,
                Some(Publish {
                    kind: Send::Manual,
                    ..
                })
            )
        {
            self.publishing = None;
        }
        if manual {
            self.retire(true);
        }
    }

    /// ARD does not echo our request id. An earlier request may never
    /// have answered, making a response ambiguous. Like studio-text.js
    /// allow one recheck after a consumed slot, never on silence alone.
    /// A slot previously retired by the core has already left this FIFO.
    pub fn ambiguous(&mut self, now: Instant) {
        if self.recheck.is_none()
            && let Some(latest) = self.reads.back()
            && !latest.stale
            && now + COPY_DELAY < latest.deadline
        {
            self.recheck = Some(now + COPY_DELAY);
        }
    }

    fn next(&mut self, now: Instant) -> Option<Ticket> {
        let ticket = self.reads.pop_front()?;
        if ticket.stale || now >= ticket.deadline {
            self.ambiguous(now);
            return None;
        }
        self.recheck = None;
        // Rechecks share an id and deadline but have distinct wire slots.
        // A later duplicate may never become the next user's response.
        for other in self.reads.iter_mut().filter(|t| t.id == ticket.id) {
            other.stale = true;
        }
        Some(ticket)
    }

    pub fn recheck(
        &mut self,
        now: Instant,
        panel: bool,
        mut request: impl FnMut(Ticket) -> bool,
    ) -> Option<Duration> {
        let due = self.recheck?;
        let latest = *self.reads.back()?;
        if latest.kind.panel() != panel {
            return None;
        }
        if !latest.stale && now < latest.deadline && now < due {
            return Some(due - now);
        }
        self.recheck = None;
        if !latest.stale && now < latest.deadline && self.reads.len() < MAX_READS && request(latest)
        {
            self.reads.push_back(latest);
        }
        None
    }

    fn text(&mut self, reply: ClipboardReply, now: Instant) -> Option<ClipboardReply> {
        let ticket = self.next(now)?;
        if !ticket.kind.panel() {
            if matches!(reply, ClipboardReply::Text(_)) && ticket.kind != Read::Baseline {
                self.remote_hash = None;
                self.local_hash = None;
                self.delivered = None;
                self.ready_paste = None;
            }
            return Some(reply);
        }
        if self.waiting == Some(ticket.kind) {
            self.reply = Some((
                ticket,
                match reply {
                    ClipboardReply::Text(text) => Reply::Text(text),
                    ClipboardReply::Missing => Reply::Missing,
                    ClipboardReply::TooLarge => Reply::TooLarge,
                },
            ));
        }
        None
    }
    pub fn image(&mut self, mime: &'static str, data: Vec<u8>, now: Instant) {
        let Some(ticket) = self.next(now) else {
            return;
        };
        if ticket.kind.panel() {
            if self.waiting != Some(ticket.kind) {
                return;
            }
        } else {
            self.automatic_completed = true;
            if self.manual_images_only
                || self.blocked
                || ticket.sequence == 0
                || self.publishing.is_some()
                || self.ready_paste.is_some()
            {
                return;
            }
        }
        self.reply = Some((ticket, Reply::Image(mime, Arc::new(data))));
    }

    pub fn queue(&mut self, sequence: u32, kind: Send) {
        if sequence == 0 || kind != Send::Manual && (self.blocked || self.manual_images_only) {
            return;
        }
        let same = self.publishing.is_some_and(|p| p.sequence == sequence);
        if same && kind == Send::Auto {
            return;
        }
        if !same {
            self.revision.fetch_add(1, Ordering::Release);
            self.ready_paste = None;
            self.retire(false);
        }
        self.publishing = Some(Publish {
            sequence,
            kind,
            started: Instant::now(),
        });
    }
    pub fn complete(&mut self, sequence: u32, hash: [u8; 32]) {
        let Some(p) = self.publishing.take_if(|job| job.sequence == sequence) else {
            return;
        };
        self.local_hash = Some(hash);
        self.remote_hash = None;
        self.delivered = Some(sequence);
        if p.kind == Send::Paste {
            self.ready_paste = Some(sequence);
        }
    }
}

/// UI-thread state only. Worker jobs receive an immutable request and a
/// revocable permission flag, never a reference to the live text clipboard.
#[derive(Clone, Default)]
pub(crate) struct ImageSync(pub(super) Rc<RefCell<Flow>>);

impl ImageSync {
    pub(crate) fn manual_images_only(&self) {
        self.0.borrow_mut().manual_images_only = true;
    }
    pub(crate) fn syncs_images(&self) -> bool {
        !self.0.borrow().manual_images_only
    }
    pub(crate) fn blocked(&self) -> bool {
        let f = self.0.borrow();
        f.blocked || f.applying
    }
    pub(crate) fn allows_automatic(&self) -> bool {
        !self.blocked() && self.accepts_read()
    }
    pub(crate) fn accepts_read(&self) -> bool {
        let f = self.0.borrow();
        !f.applying
            && f.waiting.is_none()
            && f.reply.is_none()
            && f.reads.len() < MAX_READS
            && f.publishing.is_none()
            && f.ready_paste.is_none()
    }

    pub(crate) fn request(&self, kind: Read, seq: u32, now: Instant) {
        self.0.borrow_mut().arm(kind, seq, now);
    }

    pub(crate) fn text(&self, reply: ClipboardReply) -> Option<ClipboardReply> {
        self.text_at(reply, Instant::now())
    }
    pub(super) fn text_at(&self, reply: ClipboardReply, now: Instant) -> Option<ClipboardReply> {
        self.0.borrow_mut().text(reply, now)
    }

    pub(crate) fn completed(&self) -> bool {
        std::mem::take(&mut self.0.borrow_mut().automatic_completed)
    }
    pub(crate) fn published(&self) -> Option<u32> {
        self.0.borrow_mut().published.take()
    }
    pub(crate) fn notice(&self) -> Option<&'static str> {
        self.0.borrow_mut().notice.take()
    }

    pub(crate) fn reserve_copy(&self) {
        let mut f = self.0.borrow_mut();
        f.invalidate(false);
        f.retire(false);
        f.automatic_completed = false;
    }

    pub(crate) fn retry_text(
        &self,
        now: Instant,
        mut request: impl FnMut(Read, u32) -> bool,
    ) -> Option<Duration> {
        self.0
            .borrow_mut()
            .recheck(now, false, |t| request(t.kind, t.sequence))
    }

    /// The core has already removed one request on delivery. Keep the
    /// other slots, including stale ones still awaiting a terminal event.
    pub(super) fn discard_image_reply(&self) {
        self.0.borrow_mut().reads.pop_front();
    }

    pub(crate) fn revoke(&self) {
        let mut f = self.0.borrow_mut();
        f.invalidate(true);
        // A delivery only means the write was admitted. The writer can
        // drop it on revocation. Mac contents can also change while sync
        // is disabled, so the same sequence must be sent again on paste.
        f.initial = None;
        f.delivered = None;
        f.published = None;
        f.local_hash = None;
        f.remote_hash = None;
        f.recheck = None;
        f.automatic_completed = false;
        f.notice = None;
    }
    pub(crate) fn pause(&self) {
        self.0.borrow_mut().invalidate(false);
    }
    pub(crate) fn new_text(&self) {
        let mut f = self.0.borrow_mut();
        f.invalidate(false);
        f.local_hash = None;
        f.remote_hash = None;
        f.delivered = None;
    }
    pub(crate) fn start(&self, seq: Option<u32>) {
        let mut f = self.0.borrow_mut();
        if f.initial.is_none() {
            f.initial = seq;
        }
    }
    pub(crate) fn local_image(&self, seq: u32) {
        let mut f = self.0.borrow_mut();
        if f.initial != Some(seq) && f.published != Some(seq) && f.delivered != Some(seq) {
            f.queue(seq, Send::Auto);
        }
    }
    /// True only when the current sequence is already on the Mac.
    pub(crate) fn paste(&self, seq: u32) -> bool {
        let mut f = self.0.borrow_mut();
        if f.delivered == Some(seq) {
            return true;
        }
        f.queue(seq, Send::Paste);
        false
    }
    pub(crate) fn guard(&self, sequence: u32) -> PasteGuard {
        PasteGuard {
            owner: self.clone(),
            sequence,
            revision: self.0.borrow().generation(),
        }
    }

    pub(crate) fn pending_paste(&self) -> Option<u32> {
        self.0
            .borrow()
            .publishing
            .filter(|p| p.kind == Send::Paste)
            .map(|p| p.sequence)
    }
    pub(crate) fn paste_timeout(&self) {
        self.0.borrow_mut().notice = Some("未能同步本地图片，已取消粘贴。");
    }
    pub(crate) fn take_paste(&self) -> Option<u32> {
        self.0.borrow_mut().ready_paste.take()
    }
    pub(crate) fn cancel_paste(&self) {
        let mut f = self.0.borrow_mut();
        f.ready_paste = None;
        if matches!(
            f.publishing,
            Some(Publish {
                kind: Send::Paste,
                ..
            })
        ) {
            f.invalidate(false);
        }
    }
    pub(super) fn begin_manual(&self, kind: Read, seq: u32, now: Instant) -> bool {
        let mut f = self.0.borrow_mut();
        if f.reads.len() >= MAX_READS || f.waiting.is_some() {
            return false;
        }
        f.retire(false);
        f.waiting = Some(kind);
        f.arm(kind, seq, now);
        true
    }
}
