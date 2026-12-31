// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Studio clipboard and native Apple file exchange. UI and transfer flow
//! follow vendor/viewer/ard/{mirra-win-ui,studio-images,studio-text}.js.
//! The original Windows PNG / DIBV5 adapter stays in macdesk-studio.
mod files;
pub(super) use files::{Destination, Owner};
#[cfg(test)]
mod isolated;
mod panel;
mod sync;
#[cfg(test)]
mod tests;
mod worker;
pub(crate) use sync::{COPY_DELAY, COPY_WINDOW, ImageSync, PASTE_TIMEOUT, PasteGuard, Read};

use crate::{i18n::t, profiles::Profile};
use ard_core::{ExchangePermit, SessionControl, StudioEvent};
use clipboard_win::raw;
use eframe::egui;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use sync::{Reply, Send as Purpose, Ticket};
use worker::{Done, Failure, Kind, Op, Worker};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Upload,
    Download,
    Clipboard,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Type {
    File,
    Image,
    Text,
}
#[derive(Clone, Copy)]
enum Discard {
    Clear,
    Close,
    Window,
}
struct Receipt {
    name: String,
    bytes: files::Content,
    kind: Type,
}
struct Progress {
    upload: bool,
    name: String,
    done: u64,
    total: u64,
    started: Instant,
}
impl Progress {
    fn new(upload: bool, name: String, total: u64) -> Self {
        Self {
            upload,
            name,
            done: 0,
            total,
            started: Instant::now(),
        }
    }
}

pub(crate) struct Exchange {
    hwnd: isize,
    images: ImageSync,
    page: Option<Page>,
    worker: Option<Worker>,
    progress: Option<Progress>,
    staging: Option<ard_core::DownloadReceipt<files::Stage>>,
    cancelling: bool,
    to_mac: bool,
    to_windows: bool,
    permit: Option<ExchangePermit>,
    focused: bool,
    home: Option<String>,
    folder: String,
    selected: VecDeque<PathBuf>,
    uploaded: Vec<String>,
    path: String,
    finder: Vec<String>,
    finder_due: Option<Instant>,
    read_until: Option<Instant>,
    receipt: Option<Receipt>,
    discard: Option<Discard>,
    draft: Zeroizing<String>,
    message: String,
    reveal_feedback: bool,
    retry: Option<(u64, Instant)>,
}

impl Exchange {
    pub fn new(hwnd: isize) -> Self {
        Self {
            hwnd,
            images: ImageSync::default(),
            page: None,
            worker: None,
            progress: None,
            staging: None,
            cancelling: false,
            to_mac: false,
            to_windows: false,
            permit: None,
            focused: false,
            home: None,
            folder: String::new(),
            selected: VecDeque::new(),
            uploaded: vec![],
            path: String::new(),
            finder: vec![],
            finder_due: None,
            read_until: None,
            receipt: None,
            discard: None,
            draft: Zeroizing::default(),
            message: String::new(),
            reveal_feedback: false,
            retry: None,
        }
    }
    pub fn images(&self) -> ImageSync {
        self.images.clone()
    }
    pub fn blocking(&self) -> bool {
        self.page.is_some()
    }
    fn writable_for(&self, c: &SessionControl) -> bool {
        self.permit
            .as_ref()
            .is_some_and(|permit| permit.valid_for(c))
    }
    fn busy(&self) -> bool {
        self.worker.is_some()
            || self.progress.is_some()
            || self.read_until.is_some()
            || self.finder_due.is_some()
            || self.cancelling
    }
    fn status(&mut self, text: &str) {
        self.message = t(text).to_owned();
        self.reveal_feedback = true;
    }
    fn open(&mut self, page: Page, profile: &Profile) {
        self.images.0.borrow_mut().invalidate(true);
        self.images.0.borrow_mut().blocked = true;
        self.retry = None;
        self.page = Some(page);
        self.reveal_feedback = true;
        self.home = files::user_home(&profile.username);
        self.folder = self
            .home
            .as_ref()
            .map(|h| format!("{h}/Downloads"))
            .unwrap_or_default();
        self.message.clear();
        self.uploaded.clear();
        self.selected.clear();
        self.receipt = None;
        self.discard = None;
        self.path.clear();
        self.finder.clear();
        self.draft = Zeroizing::default();
    }
    fn revoke(&mut self, c: &SessionControl) {
        self.permit = None;
        self.message.clear();
        self.home = None;
        self.folder.clear();
        // Drop the worker and all local data even if the connection is
        // already gone. A final transfer event must still drain in order.
        if self.progress.is_some() {
            self.cancelling = c.cancel_transfer().is_ok();
        }
        self.images.revoke();
        self.reset();
    }

    fn close(&mut self, c: &SessionControl) {
        if self.progress.is_some() {
            if let Err(e) = c.cancel_transfer() {
                self.status(&e.to_string());
                return;
            }
            self.cancelling = true;
        }
        self.images.0.borrow_mut().invalidate(true);
        self.reset();
    }

    fn reset(&mut self) {
        self.progress = None;
        self.staging = None;
        self.worker = None;
        self.images.0.borrow_mut().applying = false;
        self.page = None;
        self.read_until = None;
        self.finder_due = None;
        self.retry = None;
        self.receipt = None;
        self.discard = None;
        self.path.clear();
        self.finder.clear();
        self.draft = Zeroizing::default();
        self.selected.clear();
        self.uploaded.clear();
    }

    pub fn event(&mut self, ctx: &egui::Context, c: &SessionControl, event: StudioEvent) {
        let ended = matches!(
            event,
            StudioEvent::Uploaded(_)
                | StudioEvent::Downloaded { .. }
                | StudioEvent::DownloadReady { .. }
                | StudioEvent::TransferError(_)
        );
        // Completion may be delivered before the next UI tick. Never use
        // a later grant to start the next file in an old upload batch.
        if !self.writable_for(c) {
            if ended {
                self.progress = None;
                self.cancelling = false;
            }
            if self.permit.is_some() {
                self.revoke(c);
            }
            if matches!(event, StudioEvent::ClipboardImage { .. }) {
                self.images.discard_image_reply();
            }
            return;
        }
        if self.cancelling && ended {
            self.cancelling = false;
            return;
        }
        match event {
            StudioEvent::ClipboardAmbiguous => {
                self.images.0.borrow_mut().ambiguous(Instant::now());
            }
            StudioEvent::ClipboardImage { mime, data } => {
                self.images.0.borrow_mut().image(mime, data, Instant::now());
            }
            StudioEvent::TransferProgress { done, total } => {
                if let Some(p) = self.progress.as_mut() {
                    p.done = done.min(total);
                    p.total = total;
                }
            }
            StudioEvent::Uploaded(name) if self.progress.as_ref().is_some_and(|p| p.upload) => {
                self.progress = None;
                self.selected.pop_front();
                self.uploaded.push(name);
                if self.selected.is_empty() {
                    self.reveal_feedback = true;
                    self.message = format!("{}{}", t("已保存到 Mac："), self.uploaded.join("、"));
                } else {
                    self.next_upload(ctx, c);
                }
            }
            StudioEvent::Downloaded { name, data }
                if self.staging.is_none() && self.progress.as_ref().is_some_and(|p| !p.upload) =>
            {
                self.downloaded(name, Some(files::Content::Memory(Arc::new(data))));
            }
            StudioEvent::DownloadReady { name, token, size }
                if self
                    .staging
                    .as_ref()
                    .is_some_and(|receipt| receipt.token() == token)
                    && self.progress.as_ref().is_some_and(|p| !p.upload) =>
            {
                let content = self
                    .staging
                    .take()
                    .and_then(|receipt| receipt.take(token))
                    .and_then(|stage| stage.complete(size));
                self.downloaded(name, content);
            }
            StudioEvent::TransferError(reason) if self.progress.take().is_some() => {
                self.staging = None;
                self.transfer_error(&reason);
            }
            _ => {}
        }
        ctx.request_repaint();
    }

    fn transfer_error(&mut self, error: &str) {
        self.reveal_feedback = true;
        self.message = if self.uploaded.is_empty() {
            t(error).to_owned()
        } else {
            format!(
                "{}{} · {}",
                t("已保存到 Mac："),
                self.uploaded.join("、"),
                t(error)
            )
        };
    }

    fn setup(&mut self, ctx: &egui::Context, c: &SessionControl, profile: &Profile) {
        // The panel must respect the same master switch as the viewer.
        // File transfers have their own permit and do not need sync.
        let enabled = profile.clipboard && !profile.read_only;
        self.to_mac = enabled && profile.clipboard_to_mac;
        self.to_windows = enabled && profile.clipboard_to_windows;
        let focused = ctx.input(|i| i.focused) && worker::focused(self.hwnd);
        if self.focused && !focused {
            if self.blocking() {
                self.images.0.borrow_mut().invalidate(true);
            } else {
                self.images.pause();
            }
        }
        self.focused = focused;
        if self.permit.is_some() && (profile.read_only || !self.writable_for(c)) {
            self.revoke(c);
        }
        if self.permit.is_none() && !profile.read_only {
            self.permit = c.exchange_permit();
        }
    }

    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        c: &SessionControl,
        profile: &Profile,
        blocked: bool,
    ) {
        let now = Instant::now();
        // Explorer can keep focus during a drop. Only stage names for review
        // against the grant that owned the target before this tick. setup()
        // revokes a stale selection, and the panel requires focus to send.
        if !blocked
            && !profile.read_only
            && !self.blocking()
            && !self.busy()
            && self.writable_for(c)
        {
            let dropped: VecDeque<_> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            });
            if !dropped.is_empty() {
                self.open(Page::Upload, profile);
                self.selected = dropped;
            }
        }
        self.setup(ctx, c, profile);
        let auto_allowed = (self.to_mac || self.focused && self.to_windows)
            && self.writable_for(c)
            && !blocked
            && !self.blocking();
        {
            let mut f = self.images.0.borrow_mut();
            if f.blocked == auto_allowed {
                f.blocked = !auto_allowed;
                if !auto_allowed {
                    f.invalidate(false);
                }
            }
            if (!self.focused || !self.writable_for(c))
                && (f.waiting.is_some()
                    || f.publishing.is_some_and(|job| job.kind != Purpose::Auto)
                    || f.ready_paste.is_some())
            {
                f.invalidate(true);
            }
        }
        if !self.writable_for(c) && self.blocking() {
            self.close(c);
            return;
        }
        if !self.focused && (self.read_until.is_some() || self.finder_due.is_some()) {
            self.read_until = None;
            self.finder_due = None;
            self.status("请先激活查看窗口。");
        }
        if let Some(worker) = &self.worker
            && let Some(result) = worker.poll()
        {
            let kind = worker.kind;
            self.worker = None;
            self.images.0.borrow_mut().applying = false;
            self.finish_work(c, kind, result);
        }
        if !self.writable_for(c) {
            return;
        }
        if !self.focused {
            self.publish_local(ctx, c, now, auto_allowed);
            return;
        }
        let received = self.images.0.borrow_mut().reply.take();
        if let Some((ticket, reply)) = received {
            self.receive(ctx, c, ticket, reply);
        }
        if let Some(due) = self.finder_due {
            if now >= due {
                self.finder_due = None;
                self.request(c, Read::Finder);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if let Some(until) = self.read_until {
            if now >= until {
                let kind = self.images.0.borrow().waiting;
                self.images.0.borrow_mut().retire(true);
                self.read_until = None;
                self.status(if kind == Some(Read::Finder) {
                    "没有收到 Finder 的文件路径。请先在 Mac 的 Finder 中选中文件。"
                } else {
                    "Mac 未返回剪贴板内容。"
                });
            } else {
                ctx.request_repaint_after(until - now);
                let delay = self.images.0.borrow_mut().recheck(now, true, |ticket| {
                    worker::focused(self.hwnd)
                        && self.writable_for(c)
                        && (ticket.kind == Read::Finder || self.to_windows)
                        && (ticket.kind != Read::Receive
                            || raw::seq_num().map_or(0, |n| n.get()) == ticket.sequence)
                        && if ticket.kind == Read::Image {
                            c.request_image().is_ok()
                        } else {
                            c.request_clipboard().is_ok()
                        }
                });
                if let Some(delay) = delay {
                    ctx.request_repaint_after(delay);
                }
            }
        }

        self.publish_local(ctx, c, now, auto_allowed);
    }

    fn publish_local(
        &mut self,
        ctx: &egui::Context,
        c: &SessionControl,
        now: Instant,
        auto_allowed: bool,
    ) {
        let job = self.images.0.borrow().publishing;
        if let Some(job) = job
            && !self.busy()
        {
            let manual = job.kind == Purpose::Manual;
            if !self.to_mac
                || (!manual && !auto_allowed)
                || raw::seq_num().map(|n| n.get()) != Some(job.sequence)
                || !self.can_publish(Some(job))
            {
                self.images.0.borrow_mut().invalidate(true);
                if manual {
                    self.status("Windows 剪贴板已更新，保留了新内容。");
                }
            } else if let Some((revision, when)) = self.retry
                && revision == self.images.0.borrow().generation()
                && now < when
            {
                ctx.request_repaint_after(when - now);
            } else {
                self.start_work(ctx, c, Op::LocalImage(job.sequence));
            }
        }
    }

    fn can_publish(&self, job: Option<sync::Publish>) -> bool {
        match job {
            Some(sync::Publish {
                sequence,
                kind: Purpose::Auto,
                ..
            }) => crate::clipboard::route::automatic(self.hwnd, sequence),
            _ => self.focused && worker::focused(self.hwnd),
        }
    }

    fn start_work(&mut self, ctx: &egui::Context, c: &SessionControl, op: Op) {
        if self.worker.is_some() {
            return;
        }
        let Some(permit) = self.permit.as_ref().filter(|p| p.valid_for(c)) else {
            self.revoke(c);
            return;
        };
        match Worker::start(ctx, permit.clone(), self.hwnd, &self.images, op) {
            Ok(worker) => {
                self.images.0.borrow_mut().applying = matches!(worker.kind, Kind::Publish(_));
                self.worker = Some(worker);
            }
            Err(e) => {
                self.images.0.borrow_mut().publishing = None;
                self.status(e.message());
            }
        }
        ctx.request_repaint();
    }
    fn finder_chord(c: &SessionControl) -> bool {
        c.key_batch(&[0xffe9, 0xffeb, 99, -99, -0xffeb, -0xffe9])
            .is_ok()
    }

    fn downloaded(&mut self, name: String, content: Option<files::Content>) {
        self.progress = None;
        let Some(bytes) =
            content.filter(|data| files::safe_name(&name) && data.len() <= files::FILE_LIMIT)
        else {
            self.status("Mac 文件传输消息格式无效。");
            return;
        };
        self.receipt = Some(Receipt {
            name,
            bytes,
            kind: Type::File,
        });
        self.status("已接收。请选择保存位置。");
    }

    fn download(&mut self, ctx: &egui::Context, c: &SessionControl) {
        self.start_work(ctx, c, Op::Prepare(self.path.trim().to_owned()));
    }

    fn begin_download(&mut self, c: &SessionControl, path: String, stage: Option<files::Stage>) {
        if self.progress.is_some()
            || self.cancelling
            || self.staging.is_some()
            || self.receipt.is_some()
        {
            return;
        }
        let name = path.rsplit('/').next().unwrap_or_default().to_owned();
        let result = if let Some(file) = stage {
            c.download_writer(path, file).map(Some)
        } else {
            c.download_file(path).map(|()| None)
        };
        match result {
            Ok(receipt) => {
                self.staging = receipt;
                self.reveal_feedback = true;
                self.progress = Some(Progress::new(false, name, 0));
            }
            Err(e) => self.status(&e.to_string()),
        }
    }
    fn next_upload(&mut self, ctx: &egui::Context, c: &SessionControl) {
        let Some(path) = self.selected.front().cloned() else {
            self.status("请先选择一个文件。");
            return;
        };
        if !self.folder.trim().starts_with('/') {
            self.status("请输入有效的 Mac 绝对路径。");
            return;
        }
        self.status("正在读取 Windows 文件…");
        self.start_work(ctx, c, Op::Load(path));
    }

    fn finish_work(&mut self, c: &SessionControl, kind: Kind, result: Result<Done, Failure>) {
        if !self.writable_for(c) {
            self.revoke(c);
            return;
        }
        match result {
            Ok(Done::Stage(path, stage)) if self.page == Some(Page::Download) => {
                self.begin_download(c, path, stage);
            }
            Ok(Done::Loaded(file)) if self.page == Some(Page::Upload) => {
                let progress = Progress::new(true, file.name.clone(), file.size);
                match c.upload_reader(
                    file.name,
                    self.folder.trim().to_owned(),
                    file.size,
                    file.modified,
                    file.reader,
                ) {
                    Ok(()) => {
                        self.progress = Some(progress);
                        self.reveal_feedback = true;
                    }
                    Err(e) => self.transfer_error(&e.to_string()),
                }
            }
            Ok(Done::Saved) => {
                if self.receipt.as_ref().is_some_and(|r| r.kind == Type::File) {
                    self.receipt = None;
                    // Only retire the exact Finder entry after a successful save.
                    // A failed picker or write must leave this selection retryable.
                    if let Some(i) = self.finder.iter().position(|p| p == self.path.trim()) {
                        self.finder.remove(i);
                        self.path.clear();
                    }
                }
                self.status("已保存到 Windows。");
            }
            Ok(Done::Prepared(payload, hash)) => {
                let request = self.images.0.borrow().publishing;
                let valid = match kind {
                    Kind::ImagePath => self.page == Some(Page::Clipboard),
                    Kind::LocalImage(seq) => {
                        request.is_some_and(|p| p.current(seq, Instant::now()))
                            && raw::seq_num().map(|n| n.get()) == Some(seq)
                    }
                    _ => false,
                };
                if !valid || !self.writable_for(c) || !self.to_mac || !self.can_publish(request) {
                    self.failure(kind, Failure::Cancelled);
                    return;
                }
                let manual =
                    kind == Kind::ImagePath || request.is_some_and(|q| q.kind == Purpose::Manual);
                if let Err(e) = c.clipboard_image_prepared(payload) {
                    self.failure(kind, Failure::Fault(e.to_string()));
                    return;
                }
                let mut f = self.images.0.borrow_mut();
                if let Kind::LocalImage(seq) = kind {
                    f.complete(seq, hash);
                } else {
                    f.local_hash = Some(hash);
                    f.remote_hash = None;
                    f.delivered = None;
                }
                drop(f);
                self.retry = None;
                if manual {
                    self.status("已发送到 Mac 剪贴板。");
                }
            }
            Ok(Done::Published(seq, hash)) => {
                let mut f = self.images.0.borrow_mut();
                f.published = Some(seq);
                f.remote_hash = Some(hash);
                f.local_hash = None;
                f.delivered = None;
                drop(f);
                if kind == Kind::Publish(true) {
                    self.status("已复制到 Windows 剪贴板。");
                }
            }
            Ok(Done::Ignored(hash)) => {
                let mut f = self.images.0.borrow_mut();
                f.remote_hash = Some(hash);
                f.local_hash = None;
            }
            Err(Failure::Cancelled) if kind == Kind::Save => {
                self.status("已取消保存，仍可重新选择位置。");
            }
            Err(e) => self.failure(kind, e),
            _ => {}
        }
    }
    fn failure(&mut self, kind: Kind, err: Failure) {
        if let Kind::LocalImage(seq) = kind {
            let mut f = self.images.0.borrow_mut();
            let Some(job) = f.publishing.filter(|j| j.sequence == seq) else {
                return;
            };
            let revision = f.generation();
            if err == Failure::Busy && self.retry.is_none_or(|r| r.0 != revision) {
                self.retry = Some((revision, Instant::now() + Duration::from_millis(750)));
                return;
            }
            f.publishing = None;
            self.retry = None;
            if job.kind != Purpose::Manual {
                if err != Failure::Cancelled {
                    f.notice = Some(if job.kind == Purpose::Paste {
                        "未能同步本地图片，已取消粘贴。"
                    } else {
                        "Windows 图片剪贴板不可用"
                    });
                }
                return;
            }
        }
        if self.page.is_some() {
            self.transfer_error(err.message());
        }
    }
}

impl Exchange {
    fn request(&mut self, c: &SessionControl, kind: Read) {
        if !self.writable_for(c)
            || !self.focused
            || !worker::focused(self.hwnd)
            || kind != Read::Finder && !self.to_windows
        {
            return;
        }
        let now = Instant::now();
        let seq = raw::seq_num().map_or(0, |s| s.get());
        if !self.images.begin_manual(kind, seq, now) {
            self.status("请等当前操作完成。");
            return;
        }
        let result = if kind == Read::Image {
            c.request_image()
        } else {
            c.request_clipboard()
        };
        if let Err(e) = result {
            self.images.0.borrow_mut().reject_last();
            self.status(&e.to_string());
            return;
        }
        self.read_until = Some(now + kind.timeout());
        self.status("正在等待 Mac…");
    }

    fn receive(&mut self, ctx: &egui::Context, c: &SessionControl, ticket: Ticket, reply: Reply) {
        let kind = ticket.kind;
        if kind.panel() {
            self.read_until = None;
            self.images.0.borrow_mut().waiting = None;
        }
        if !self.focused
            || !self.writable_for(c)
            || !worker::focused(self.hwnd)
            || Instant::now() >= ticket.deadline
        {
            return;
        }
        if kind == Read::Finder {
            self.finder.clear();
            if let Reply::Text(text) = reply
                && let Some(paths) = files::finder_paths(&text)
            {
                if paths.len() == 1 {
                    self.path = paths.into_iter().next().unwrap();
                    self.status("已填入所选路径，请点击接收。");
                } else {
                    self.path.clear();
                    self.finder = paths;
                    self.status("选择要接收的路径，再点击接收。");
                }
            } else {
                self.status("没有收到 Finder 的文件路径。请先在 Mac 的 Finder 中选中文件。");
            }
            return;
        }
        if !self.to_windows {
            return;
        }
        if !kind.panel() {
            if let Reply::Image(_, bytes) = reply
                && kind != Read::Text
                && !self.busy()
                && bytes.len() <= files::IMAGE_LIMIT
                && self.images.allows_automatic()
                && raw::seq_num().map(|n| n.get()) == Some(ticket.sequence)
            {
                self.start_work(
                    ctx,
                    c,
                    Op::Publish {
                        seq: ticket.sequence,
                        bytes,
                        manual: false,
                        baseline: kind == Read::Baseline,
                    },
                );
            }
            return;
        }
        if self.page != Some(Page::Clipboard) {
            return;
        }
        match reply {
            Reply::Image(mime, bytes) if kind == Read::Image => {
                let ext = match mime {
                    "image/png" => "png",
                    "image/jpeg" => "jpg",
                    "image/tiff" => "tiff",
                    _ => return,
                };
                self.receipt = Some(Receipt {
                    kind: Type::Image,
                    name: format!("Mac-Clipboard.{ext}"),
                    bytes: files::Content::Memory(bytes),
                });
                self.status("已接收图片。");
            }
            Reply::Text(text) if matches!(kind, Read::Preview | Read::Receive) => {
                if kind == Read::Receive {
                    match crate::clipboard::write_received_text(
                        self.hwnd,
                        self.permit.as_ref(),
                        ticket.sequence,
                        &text,
                    ) {
                        Ok(Some(seq)) => {
                            let mut f = self.images.0.borrow_mut();
                            f.published = Some(seq);
                            f.local_hash = None;
                            f.remote_hash = None;
                            f.delivered = None;
                            drop(f);
                            self.status("已接收至 Windows。");
                        }
                        Ok(None) => self.status("Windows 剪贴板已更新，保留了新内容。"),
                        Err(()) => self.status("无法写入 Windows 剪贴板。"),
                    }
                } else {
                    self.status("已读取到面板。");
                }
                self.receipt = Some(Receipt {
                    kind: Type::Text,
                    name: "Mac-Clipboard.txt".to_owned(),
                    bytes: files::Content::Memory(Arc::new(text.as_bytes().to_vec())),
                });
            }
            Reply::TooLarge => self.status("Mac 剪贴板内容过大，已跳过本次同步。"),
            _ if kind == Read::Image => self.status("Mac 剪贴板中没有支持的图片。"),
            _ => self.status("Mac 剪贴板中没有可接收的文本。"),
        }
    }
}
