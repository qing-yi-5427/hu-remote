//! Each opted-in WebSocket has its own read-only WebView2 buffer.
//! Decoded planes and authenticated media batches use distinct generations
//! and layouts. The page must copy a slot before acknowledging its lease.

use std::{
    mem::MaybeUninit,
    ptr::NonNull,
    slice,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

use tao::event_loop::EventLoopProxy;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY, ICoreWebView2_17, ICoreWebView2Environment12,
};
use windows_core::{Interface, PCWSTR};
use windows_sys::Win32::System::Memory::{
    FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
};
use wry::{WebView, WebViewExtWindows};

use crate::StudioEvent;

const MAX_RING_BYTES: usize = 64 * 1024 * 1024;
const MAX_SLOTS: usize = 8;
// A typical compressed batch is far smaller than the 64 KiB wire limit.
// Reserve consecutive pages for one lease, instead of a full packet per slot.
pub(crate) const MEDIA_SLOT_BYTES: usize = 4096;
const MEDIA_SLOTS: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Contents {
    Planes,
    Media,
}
const REGISTER_WAIT: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub(crate) struct Broker {
    proxy: EventLoopProxy<StudioEvent>,
    navigation: Arc<AtomicU64>,
}

impl Broker {
    pub(crate) fn new(proxy: EventLoopProxy<StudioEvent>) -> Self {
        Self {
            proxy,
            navigation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn navigating(&self) {
        self.navigation.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn open(&self) -> Arc<Peer> {
        self.peer(Contents::Planes)
    }

    pub(crate) fn open_media(&self) -> Arc<Peer> {
        self.peer(Contents::Media)
    }

    fn peer(&self, contents: Contents) -> Arc<Peer> {
        Arc::new(Peer {
            contents,
            broker: self.clone(),
            page: self.navigation.load(Ordering::Acquire),
            generation: uuid::Uuid::new_v4().simple().to_string(),
            closed: AtomicBool::new(false),
            slots: Mutex::new(None),
        })
    }
}

pub(crate) struct Peer {
    contents: Contents,
    broker: Broker,
    page: u64,
    generation: String,
    closed: AtomicBool,
    slots: Mutex<Option<Slots>>,
}

impl Peer {
    fn is_current(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self.page == self.broker.navigation.load(Ordering::Acquire)
    }

    pub(crate) fn register(self: &Arc<Self>, slot_bytes: usize) -> Option<Mapping> {
        let slots = match self.contents {
            Contents::Planes => slot_count(slot_bytes)?,
            Contents::Media if slot_bytes == MEDIA_SLOT_BYTES => MEDIA_SLOTS,
            Contents::Media => return None,
        };
        if !self.is_current() {
            return None;
        }
        let (reply, answer) = sync_channel(1);
        let deadline = Instant::now() + REGISTER_WAIT;
        let request = Request {
            peer: self.clone(),
            slots,
            slot_bytes,
            deadline,
            reply,
        };
        self.broker
            .proxy
            .send_event(StudioEvent::HevcShared(request))
            .ok()?;
        let mapping = answer.recv_timeout(REGISTER_WAIT).ok()??;
        if !self.is_current() {
            return None;
        }
        *self.slots.lock().ok()? = Some(Slots::new(slots));
        Some(mapping)
    }

    pub(crate) fn generation(&self) -> &str {
        &self.generation
    }

    pub(crate) fn ready(&self, generation: &str) {
        if self.generation == generation
            && self.is_current()
            && let Ok(mut slots) = self.slots.lock()
            && let Some(slots) = slots.as_mut()
        {
            slots.ready = true;
        }
    }

    pub(crate) fn acquire(&self) -> Option<Lease> {
        self.acquire_slots(1)
    }

    pub(crate) fn acquire_slots(&self, count: usize) -> Option<Lease> {
        if !self.is_current() {
            return None;
        }
        self.slots.lock().ok()?.as_mut()?.acquire(count)
    }

    pub(crate) fn publish(&self, lease: Lease) -> bool {
        self.is_current()
            && self
                .slots
                .lock()
                .ok()
                .is_some_and(|mut slots| slots.as_mut().is_some_and(|slots| slots.publish(lease)))
    }

    pub(crate) fn acknowledge(&self, index: u32, number: u32) -> bool {
        self.slots.lock().ok().is_some_and(|mut slots| {
            slots
                .as_mut()
                .is_some_and(|slots| slots.acknowledge(index, number))
        })
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

fn slot_count(slot_bytes: usize) -> Option<usize> {
    if slot_bytes == 0 || slot_bytes > MAX_RING_BYTES / 2 {
        return None;
    }
    Some((MAX_RING_BYTES / slot_bytes).min(MAX_SLOTS))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Lease {
    pub(crate) index: u32,
    pub(crate) number: u32,
    span: usize,
}

struct Slots {
    busy: Vec<Slot>,
    next: u32,
    ready: bool,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    lease: u32,
    published: bool,
    span: usize,
}

impl Slots {
    fn new(count: usize) -> Self {
        Self {
            busy: vec![Slot::default(); count],
            ready: false,
            next: 1,
        }
    }

    fn acquire(&mut self, span: usize) -> Option<Lease> {
        if !self.ready || span == 0 || span > self.busy.len() {
            return None;
        }
        let index = self
            .busy
            .windows(span)
            .position(|range| range.iter().all(|slot| slot.lease == 0))?;
        let number = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        // Only the start of the reservation can be published or released.
        // A descriptor never straddles the end of the mapping.
        self.busy[index..index + span].fill(Slot {
            lease: number,
            ..Slot::default()
        });
        self.busy[index].span = span;
        Some(Lease {
            index: index as u32,
            number,
            span,
        })
    }

    fn publish(&mut self, lease: Lease) -> bool {
        let Some(slot) = self.busy.get_mut(lease.index as usize) else {
            return false;
        };
        if slot.lease == 0
            || slot.lease != lease.number
            || slot.published
            || slot.span == 0
            || slot.span != lease.span
        {
            return false;
        }
        slot.published = true;
        true
    }

    fn acknowledge(&mut self, index: u32, number: u32) -> bool {
        let start = index as usize;
        let Some(slot) = self.busy.get(start) else {
            return false;
        };
        if !slot.published || slot.lease != number {
            return false;
        }
        // Never take the range from the WebView. It was recorded by acquire().
        let end = start + slot.span;
        self.busy[start..end].fill(Slot::default());
        true
    }
}

pub(crate) struct Request {
    peer: Arc<Peer>,
    slots: usize,
    slot_bytes: usize,
    deadline: Instant,
    reply: SyncSender<Option<Mapping>>,
}

impl Request {
    pub(crate) fn complete(self, webview: &WebView, prefix: &str) {
        let mapping = self.post(webview, prefix);
        let _ = self.reply.send(mapping);
    }

    fn post(&self, webview: &WebView, prefix: &str) -> Option<Mapping> {
        let url = webview.url().ok()?;
        if !self.peer.is_current()
            || Instant::now() >= self.deadline
            || !trusted_page(&url, prefix)
            || (self.peer.contents == Contents::Media && !media_page(&url, prefix))
        {
            return None;
        }
        let env = webview
            .environment()
            .cast::<ICoreWebView2Environment12>()
            .ok()?;
        let target = webview.webview().cast::<ICoreWebView2_17>().ok()?;
        let length = self.slots * self.slot_bytes;
        let kind = match self.peer.contents {
            Contents::Planes => "hevc-ring",
            Contents::Media => "media-ring",
        };
        let metadata = serde_json::json!({
            "kind": kind,
            "generation": self.peer.generation,
            "slots": self.slots,
            "slotBytes": self.slot_bytes,
        })
        .to_string();
        let metadata: Vec<u16> = metadata.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: All WebView2 calls happen on the owning STA. The Windows
        // mapping is opened independently, so closing the COM object's view
        // does not invalidate either the worker's view or the page's view.
        unsafe {
            let buffer = env.CreateSharedBuffer(length as u64).ok()?;
            let posted = (|| {
                let mut handle = Default::default();
                buffer.FileMappingHandle(&mut handle).ok()?;
                let address = MapViewOfFile(handle.0, FILE_MAP_WRITE, 0, 0, length);
                let base = NonNull::new(address.Value.cast::<MaybeUninit<u8>>())?;
                let mapping = Mapping {
                    base,
                    slots: self.slots,
                    slot_bytes: self.slot_bytes,
                };
                if !self.peer.is_current() || Instant::now() >= self.deadline {
                    return None;
                }
                target
                    .PostSharedBufferToScript(
                        &buffer,
                        COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
                        PCWSTR(metadata.as_ptr()),
                    )
                    .ok()?;
                Some(mapping)
            })();
            let _ = buffer.Close();
            posted
        }
    }
}

fn media_page(url: &str, prefix: &str) -> bool {
    url.strip_prefix(prefix)
        .is_some_and(|path| path.split(['?', '#']).next() == Some("ard.html"))
}

fn trusted_page(url: &str, prefix: &str) -> bool {
    let Some(path) = url.strip_prefix(prefix) else {
        return false;
    };
    matches!(
        path.split(['?', '#']).next(),
        Some("ard.html" | "start.html")
    )
}

pub(crate) struct Mapping {
    base: NonNull<MaybeUninit<u8>>,
    slots: usize,
    slot_bytes: usize,
}

// SAFETY: This separately mapped Win32 view has no COM apartment affinity.
// It moves from the STA to one decoder or relay task and is never shared
// by Rust references. The renderer only reads a slot until its ACK.
unsafe impl Send for Mapping {}

impl Mapping {
    pub(crate) fn slot(&mut self, lease: Lease) -> Option<&mut [MaybeUninit<u8>]> {
        let index = lease.index as usize;
        if lease.span == 0 || index.checked_add(lease.span)? > self.slots {
            return None;
        }
        // SAFETY: The view length was slots*slot_bytes. The reservation is
        // entirely in bounds and acquire() grants exclusive access to these
        // consecutive slots until publishing the descriptor.
        Some(unsafe {
            slice::from_raw_parts_mut(
                self.base.as_ptr().add(index * self.slot_bytes),
                lease.span * self.slot_bytes,
            )
        })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: The writable view is owned by this object, independently of
        // the read-only WebView2 mapping.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.base.as_ptr().cast(),
            })
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_ring_never_posts_to_the_launcher_or_another_viewer() {
        let prefix = "http://127.0.0.1:10000/abc/";
        assert!(media_page(&format!("{prefix}ard.html?session=1"), prefix));
        assert!(!media_page(&format!("{prefix}start.html"), prefix));
        assert!(!media_page(&format!("{prefix}ard.html/other"), prefix));
        assert!(!media_page("http://127.0.0.1:10000/def/ard.html", prefix));
        assert_eq!(MEDIA_SLOTS * MEDIA_SLOT_BYTES, 8 * 1024 * 1024);
    }

    #[test]
    fn variable_leases_reject_partial_early_or_stale_returns() {
        let mut slots = Slots::new(8);
        slots.ready = true;
        let a = slots.acquire(3).unwrap();
        let b = slots.acquire(5).unwrap();
        assert_eq!((a.index, b.index), (0, 3));
        assert!(!slots.acknowledge(a.index, a.number));
        assert!(!slots.publish(Lease { span: 1, ..a }));
        assert!(!slots.publish(Lease { index: 1, ..a }));
        assert!(slots.publish(a) && slots.publish(b));
        assert!(!slots.acknowledge(1, a.number));
        assert!(!slots.acknowledge(0, b.number));
        assert!(slots.acquire(1).is_none());
        assert!(slots.acknowledge(b.index, b.number));
        assert!(slots.acquire(6).is_none());
        let c = slots.acquire(5).unwrap();
        assert_eq!(c.index, b.index);
        assert!(slots.publish(c));
        assert!(!slots.acknowledge(b.index, b.number));
        assert!(slots.acquire(1).is_none());
        assert!(slots.acknowledge(a.index, a.number));
        assert!(slots.acknowledge(c.index, c.number));
        assert!(slots.acquire(8).is_some());
    }

    #[test]
    fn mixed_sizes_keep_the_8_mib_ring_bounded_and_reusable() {
        let mut slots = Slots::new(MEDIA_SLOTS);
        slots.ready = true;
        slots.next = u32::MAX - 1;
        let mut active = Vec::<Lease>::new();
        let mut owner = vec![0; MEDIA_SLOTS];
        for i in 0..2500 {
            let span = 1 + i * 7 % 16;
            if let Some(lease) = slots.acquire(span) {
                let start = lease.index as usize;
                let range = &mut owner[start..start + span];
                assert!(range.iter().all(|&id| id == 0));
                assert_ne!(lease.number, 0);
                range.fill(lease.number);
                assert!(slots.publish(lease));
                active.push(lease);
            }
            if !active.is_empty() && i % 3 != 0 {
                let released = active.swap_remove((i * 23) % active.len());
                let start = released.index as usize;
                let range = &mut owner[start..start + released.span];
                assert!(range.iter().all(|&id| id == released.number));
                assert!(slots.acknowledge(released.index, released.number));
                range.fill(0);
            }
        }
        for lease in active {
            assert!(slots.acknowledge(lease.index, lease.number));
        }
        assert!(slots.acquire(MEDIA_SLOTS).is_some());
    }

    #[test]
    fn fragmented_free_space_never_overlaps_a_live_lease() {
        let mut slots = Slots::new(16);
        slots.ready = true;
        assert!(slots.acquire(0).is_none());
        assert!(slots.acquire(usize::MAX).is_none());
        let leases = std::array::from_fn::<_, 4, _>(|_| {
            let lease = slots.acquire(4).unwrap();
            assert!(slots.publish(lease));
            lease
        });
        for i in [0, 2] {
            assert!(slots.acknowledge(leases[i].index, leases[i].number));
        }
        assert!(slots.acquire(5).is_none());
        assert_eq!(slots.acquire(4).unwrap().index, 0);
        assert_eq!(slots.acquire(4).unwrap().index, 8);
        assert!(slots.acquire(1).is_none());
    }

    #[test]
    fn slots_are_not_reused_until_the_matching_ack() {
        let mut slots = Slots::new(2);
        assert_eq!(slots.acquire(1), None);
        slots.ready = true;
        let first = slots.acquire(1).unwrap();
        let second = slots.acquire(1).unwrap();
        assert_eq!(slots.acquire(1), None);
        slots.acknowledge(first.index, first.number);
        assert_eq!(
            slots.acquire(1),
            None,
            "an early ACK cannot free a slot being copied"
        );
        assert!(slots.publish(first));
        assert!(slots.publish(second));
        slots.acknowledge(first.index, second.number);
        assert_eq!(slots.acquire(1), None);
        slots.acknowledge(first.index, first.number);
        let newer = slots.acquire(1).unwrap();
        assert_eq!(newer.index, first.index);
        assert_ne!(newer.number, first.number);
        assert!(slots.publish(newer));
        slots.acknowledge(first.index, first.number);
        assert_eq!(slots.acquire(1), None);
    }

    #[test]
    fn only_the_private_viewer_documents_can_receive_shared_pixels() {
        let prefix = "http://127.0.0.1:10000/19a42/";
        assert!(trusted_page(
            &format!("{prefix}ard.html?mode=highperf"),
            prefix
        ));
        assert!(trusted_page(&format!("{prefix}start.html"), prefix));
        assert!(!trusted_page(&format!("{prefix}ard.html/x"), prefix));
        assert!(!trusted_page(
            "http://127.0.0.1:10000/other/ard.html",
            prefix
        ));
        assert!(!trusted_page(
            "https://127.0.0.1:10000/19a42/ard.html",
            prefix
        ));
        assert_eq!(slot_count(3 * 3840 * 544), Some(8));
        assert_eq!(slot_count(3 * 3840 * 2160), Some(2));
        assert_eq!(slot_count(MAX_RING_BYTES / 2 + 1), None);
    }
}
