// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! A single in-flight file/clipboard operation per viewer. Windows image
//! decoding, PNG generation, zlib preparation and file I/O never run in
//! the egui event loop. Only the UI thread admits a prepared network write.
use super::{
    files::{self, Destination, Source},
    sync::ImageSync,
};
use ard_core::{ExchangePermit, PreparedClipboardImage};
use eframe::egui;
use macdesk_studio::Images;
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use zeroize::Zeroizing;

pub(super) fn focused(hwnd: isize) -> bool {
    // SAFETY: read-only foreground check. Does not activate a window.
    hwnd != 0 && unsafe { GetForegroundWindow() as isize == hwnd }
}

pub(super) fn should_write(
    hash: [u8; 32],
    local: Option<[u8; 32]>,
    remote: Option<[u8; 32]>,
    manual: bool,
    baseline: bool,
) -> bool {
    manual || (!baseline && local != Some(hash) && remote != Some(hash))
}

pub(super) enum Op {
    Load(PathBuf),
    Prepare(String),
    ImagePath(PathBuf),
    Save(Destination, files::Content),
    LocalImage(u32),
    Publish {
        seq: u32,
        bytes: Arc<Vec<u8>>,
        manual: bool,
        baseline: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Load,
    Prepare,
    ImagePath,
    Save,
    LocalImage(u32),
    Publish(bool),
}

pub(super) enum Done {
    Loaded(Source),
    Stage(String, Option<files::Stage>),
    Saved,
    Prepared(PreparedClipboardImage, [u8; 32]),
    Published(u32, [u8; 32]),
    Ignored([u8; 32]),
    // The owner was revoked before we could publish or report failure.
    Superseded,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Cancelled,
    Busy,
    Invalid(&'static str),
    Fault(String),
}

type Result<T> = std::result::Result<T, Failure>;

impl Failure {
    fn image(status: u16) -> Self {
        match status {
            409 => Self::Cancelled,
            503 => Self::Busy,
            413 => Self::Invalid("图片太大，不能复制；可另存原图。"),
            _ => Self::Invalid("Windows 图片剪贴板不可用"),
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Self::Busy => "Windows 剪贴板暂不可用。",
            Self::Cancelled => "剪贴板已更新或会话不再处于前台，已取消操作。",
            Self::Invalid(s) => s,
            Self::Fault(s) => s,
        }
    }
}

struct Permission {
    live: Arc<AtomicBool>,
    revision: Arc<AtomicU64>,
    version: u64,
    hwnd: isize,
}
impl Permission {
    fn valid(&self, automatic: Option<u32>) -> bool {
        self.live.load(Ordering::Acquire)
            && self.revision.load(Ordering::Acquire) == self.version
            && automatic.map_or_else(
                || focused(self.hwnd),
                |seq| crate::clipboard::route::automatic(self.hwnd, seq),
            )
    }
}

pub(super) struct Worker {
    pub kind: Kind,
    result: Receiver<Result<Done>>,
    live: Arc<AtomicBool>,
    revision: Arc<AtomicU64>,
    version: u64,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

impl Worker {
    pub fn start(
        ctx: &egui::Context,
        permission: ExchangePermit,
        hwnd: isize,
        sync: &ImageSync,
        op: Op,
    ) -> Result<Self> {
        let kind = match &op {
            Op::Load(_) => Kind::Load,
            Op::Prepare(_) => Kind::Prepare,
            Op::Save(..) => Kind::Save,
            Op::ImagePath(_) => Kind::ImagePath,
            Op::LocalImage(s) => Kind::LocalImage(*s),
            Op::Publish { manual, .. } => Kind::Publish(*manual),
        };
        let (tx, result) = mpsc::sync_channel(1);
        let live = Arc::new(AtomicBool::new(true));
        let (revision, local, remote, automatic) = {
            let f = sync.0.borrow();
            let automatic = f
                .publishing
                .filter(|p| p.kind == super::Purpose::Auto && kind == Kind::LocalImage(p.sequence))
                .map(|p| p.sequence);
            (f.revision.clone(), f.local_hash, f.remote_hash, automatic)
        };
        let version = revision.load(Ordering::Acquire);
        let gate = Permission {
            live: live.clone(),
            revision: revision.clone(),
            version,
            hwnd,
        };
        let ctx = ctx.clone();
        thread::Builder::new()
            .name("hu-exchange".into())
            .spawn(move || {
                let live = || gate.live.load(Ordering::Acquire) && permission.valid();
                let allowed = || gate.valid(automatic) && permission.valid();
                let perform = || -> Result<Done> {
                    if !live() {
                        return Err(Failure::Cancelled);
                    }
                    match op {
                        Op::Save(dest, data) => {
                            dest.save_content(&data, live)
                                .map_err(|_| Failure::Invalid("保存失败，请重新选择位置。"))?;
                            Ok(Done::Saved)
                        }
                        Op::Prepare(path) => Ok(Done::Stage(path, files::Stage::create().ok())),
                        Op::Load(path) => files::open(&path, files::FILE_LIMIT)
                            .map(Done::Loaded)
                            .map_err(Failure::Invalid),
                        Op::ImagePath(path) => {
                            let data = files::open(&path, files::IMAGE_LIMIT)
                                .and_then(Source::into_bytes)
                                .map_err(Failure::Invalid)?;
                            prepare(data)
                        }
                        Op::LocalImage(seq) => {
                            if !allowed() {
                                return Err(Failure::Cancelled);
                            }
                            // Selection, initial-sequence and echo checks live in the UI
                            // broker. Explicit pastes may intentionally use the baseline.
                            let data = Images::new(hwnd)
                                .read(seq, true)
                                .map_err(|e| Failure::image(e.as_u16()))?
                                .ok_or(Failure::Cancelled)?;
                            if !allowed() {
                                return Err(Failure::Cancelled);
                            }
                            prepare(data)
                        }
                        Op::Publish {
                            seq,
                            bytes,
                            manual,
                            baseline,
                        } => {
                            let hash: [u8; 32] = Sha256::digest(&*bytes).into();
                            if !should_write(hash, local, remote, manual, baseline) {
                                return Ok(Done::Ignored(hash));
                            }
                            if !allowed() {
                                return Err(Failure::Cancelled);
                            }
                            let sequence = Images::new(hwnd)
                                .write_if(&bytes, seq, allowed)
                                .map_err(|e| Failure::image(e.as_u16()))?;
                            Ok(Done::Published(sequence, hash))
                        }
                    }
                };
                let outcome = perform();
                // A cancellation that races the final rename cannot undo it.
                // Let the owner report the save if the file is already there.
                let _ = tx.send(if live() || matches!(outcome, Ok(Done::Saved)) {
                    outcome
                } else {
                    Err(Failure::Cancelled)
                });
                ctx.request_repaint();
            })
            .map_err(|_| Failure::Invalid("无法启动文件传输任务。"))?;
        Ok(Self {
            kind,
            result,
            live,
            revision,
            version,
        })
    }

    pub fn cancel_save(&self) {
        if self.kind == Kind::Save {
            self.live.store(false, Ordering::Release);
        }
    }

    pub fn poll(&self) -> Option<Result<Done>> {
        let outcome = match self.result.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Failure::Invalid("操作失败。")),
        };
        // The user can cancel and retry without changing the OS sequence.
        // A stale read must *not* clear or exhaust the new paste's retry.
        let stale = self.revision.load(Ordering::Acquire) != self.version;
        Some(match self.kind {
            Kind::LocalImage(_) if stale => Ok(Done::Superseded),
            Kind::Publish(_) if stale && !matches!(outcome, Ok(Done::Published(..))) => {
                Err(Failure::Cancelled)
            }
            _ => outcome,
        })
    }
}

fn prepare(data: Vec<u8>) -> Result<Done> {
    let bytes = Zeroizing::new(data);
    let payload =
        PreparedClipboardImage::prepare(&bytes).map_err(|e| Failure::Fault(e.to_string()))?;
    Ok(Done::Prepared(payload, Sha256::digest(&*bytes).into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_image_worker_cannot_fail_same_sequence_retry() {
        for disconnected in [false, true] {
            let images = ImageSync::default();
            assert!(!images.paste(11));
            let (tx, result) = mpsc::sync_channel(1);
            let work = Worker {
                kind: Kind::LocalImage(11),
                result,
                live: Arc::new(AtomicBool::new(true)),
                revision: images.0.borrow().revision.clone(),
                version: images.0.borrow().generation(),
            };
            images.cancel_paste();
            assert!(!images.paste(11));
            if !disconnected {
                tx.send(Err(Failure::Busy)).unwrap();
            }
            drop(tx);
            assert!(matches!(work.poll(), Some(Ok(Done::Superseded))));
            assert_eq!(images.pending_paste(), Some(11));
        }
    }
}
