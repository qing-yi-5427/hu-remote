//! Optional download sink. The transport validates every record and enqueues
//! only data-fork bytes. A dedicated worker owns one caller-provided staging
//! object. It cannot open a destination, release another job, or publish data
//! by itself. Only the session writer may return a flushed stage to its owner.
use super::{MALFORMED, MAX_CHUNK};
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

// The peer sends up to 4 MiB expanded per record, without a pause handshake.
// Keep four such records, split into pages even for tiny irregular fragments.
// Never wait for storage while parsing pointer, screen or audio control data.
const PAGE: usize = 64 * 1024;
const BACKLOG: usize = 4 * MAX_CHUNK;
const WRITE_FAILED: &str = "无法写入临时文件，已取消接收。";
const STALLED: &str = "临时存储未能及时写入，已取消接收。";
const ABORTED: &str = "传输已取消。";

/// Local staging identity, unique across sessions. Independent of the
/// peer-visible 32-bit transfer id. This is never a file name or a path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DownloadToken(u64);

/// The sole way to recover the caller's private staging object from a
/// successful [`crate::SessionControl::download_writer`] request.
#[must_use = "retain until the matching DownloadReady event, or cancel the transfer"]
pub struct DownloadReceipt<W> {
    token: DownloadToken,
    saved: Receiver<W>,
}

impl<W> DownloadReceipt<W> {
    pub fn token(&self) -> DownloadToken {
        self.token
    }

    /// Nonblocking and one-shot. Call only after matching the token from
    /// [`crate::StudioEvent::DownloadReady`]. The writer is at the end of
    /// the data fork. Seek to zero before copying a file to its destination.
    pub fn take(self, token: DownloadToken) -> Option<W> {
        (token == self.token)
            .then(|| self.saved.try_recv().ok())
            .flatten()
    }
}

#[derive(Default)]
struct Pages {
    data: VecDeque<Vec<u8>>,
    finished: bool,
}

#[derive(Default)]
struct Queue {
    pages: Mutex<Pages>,
    available: Condvar,
    cancelled: AtomicBool,
}

impl Queue {
    fn push(&self, mut bytes: &[u8]) -> Result<(), &'static str> {
        let mut pages = self.pages.lock().unwrap();
        if pages.finished || self.cancelled.load(Ordering::Acquire) {
            return Err(MALFORMED);
        }
        let spare = pages.data.back().map_or(0, |p| PAGE - p.len());
        if bytes.len() > BACKLOG - pages.data.len() * PAGE + spare {
            return Err(STALLED);
        }
        while !bytes.is_empty() {
            if pages.data.back().is_none_or(|tail| tail.len() == PAGE) {
                let mut page = Vec::new();
                page.try_reserve_exact(PAGE).map_err(|_| WRITE_FAILED)?;
                pages.data.push_back(page);
            }
            let tail = pages.data.back_mut().unwrap();
            let n = bytes.len().min(PAGE - tail.len());
            tail.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
        }
        drop(pages);
        self.available.notify_one();
        Ok(())
    }

    fn finish(&self) {
        self.pages.lock().unwrap().finished = true;
        self.available.notify_one();
    }

    fn stop(&self) {
        let _pages = self.pages.lock().unwrap();
        self.cancelled.store(true, Ordering::Release);
        self.available.notify_one();
    }

    fn next(&self) -> io::Result<Option<Vec<u8>>> {
        let mut pages = self.pages.lock().unwrap();
        loop {
            self.live()?;
            if let Some(bytes) = pages.data.pop_front() {
                return Ok(Some(bytes));
            }
            if pages.finished {
                return Ok(None);
            }
            pages = self.available.wait(pages).unwrap();
        }
    }

    fn live(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }

    fn write_to(&self, stage: &mut impl Write) -> io::Result<()> {
        while let Some(page) = self.next()? {
            let mut bytes = &page[..];
            while !bytes.is_empty() {
                self.live()?;
                match stage.write(bytes) {
                    Ok(n) if n > 0 && n <= bytes.len() => bytes = &bytes[n..],
                    Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        self.live()?;
        stage.flush()?;
        self.live()
    }
}

type Publish = Box<dyn FnOnce() -> bool + Send>;
type Spool = Box<dyn FnOnce(&Queue) -> io::Result<Publish> + Send>;

struct Worker {
    result: Receiver<io::Result<Publish>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    handle: thread::JoinHandle<()>,
}

pub(super) struct Staging {
    token: DownloadToken,
    spool: Option<Spool>,
    queue: Arc<Queue>,
    worker: Option<Worker>,
    ready: Option<Publish>,
}

impl Staging {
    pub fn new<W: Write + Send + 'static>(mut writer: W) -> (Self, DownloadReceipt<W>) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = DownloadToken(NEXT.fetch_add(1, Ordering::Relaxed));
        let (tx, saved) = mpsc::sync_channel(1);
        let spool: Spool = Box::new(move |queue| {
            queue.write_to(&mut writer)?;
            Ok(Box::new(move || tx.try_send(writer).is_ok()))
        });
        (
            Self {
                token,
                spool: Some(spool),
                queue: Arc::default(),
                worker: None,
                ready: None,
            },
            DownloadReceipt { token, saved },
        )
    }

    pub fn activate(&mut self, wake: impl Fn() + Send + 'static) -> io::Result<()> {
        let spool = self
            .spool
            .take()
            .ok_or_else(|| io::Error::other(WRITE_FAILED))?;
        let queue = Arc::clone(&self.queue);
        let (tx, result) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("ard-download".into())
            .spawn(move || {
                let outcome = spool(&queue);
                if !queue.cancelled.load(Ordering::Acquire) && tx.try_send(outcome).is_ok() {
                    wake();
                }
            })?;
        self.worker = Some(Worker { result, handle });
        Ok(())
    }

    pub fn token(&self) -> DownloadToken {
        self.token
    }

    pub fn push(&self, bytes: &[u8]) -> Result<(), &'static str> {
        self.queue.push(bytes)
    }

    pub fn finish(&self) {
        self.queue.finish();
    }

    pub fn poll(&mut self) -> Result<Option<DownloadToken>, &'static str> {
        if self.queue.cancelled.load(Ordering::Acquire) {
            return Err(ABORTED);
        }
        if self.ready.is_none() {
            match self.worker.as_ref().ok_or(WRITE_FAILED)?.result.try_recv() {
                Ok(Ok(publish)) => self.ready = Some(publish),
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => return Err(WRITE_FAILED),
                Err(TryRecvError::Empty) => return Ok(None),
            }
        }
        Ok(Some(self.token))
    }

    pub fn publish(&mut self, token: DownloadToken) -> Result<(), &'static str> {
        if self.token != token
            || self.queue.cancelled.load(Ordering::Acquire)
            || !self.ready.take().is_some_and(|commit| commit())
        {
            return Err(ABORTED);
        }
        Ok(())
    }

    pub fn cancel(&self) {
        self.queue.stop();
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        self.cancel();
        // Never join a slow disk operation under a protocol lock. On Windows
        // also interrupt the worker's own synchronous write, if outstanding.
        #[cfg(windows)]
        if let Some(worker) = &self.worker
            && !worker.handle.is_finished()
        {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the live JoinHandle owns the specific OS thread handle.
            // No other transfer or file shares this worker.
            unsafe {
                windows_sys::Win32::System::IO::CancelSynchronousIo(worker.handle.as_raw_handle());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[derive(Default)]
    struct Partial {
        data: Vec<u8>,
        interrupt: bool,
        fail_flush: bool,
        zero: bool,
    }
    impl Write for Partial {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.zero {
                return Ok(0);
            }
            self.interrupt = !self.interrupt;
            if self.interrupt {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = bytes.len().min(137);
            self.data.extend_from_slice(&bytes[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.fail_flush {
                Err(io::Error::other("synthetic"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn staged_writes_retry_partial_io_but_never_release_failed_stages() {
        let bytes = (0..3 * PAGE + 5)
            .map(|i| (i * 27) as u8)
            .collect::<Vec<_>>();
        for (zero, fail_flush, discard) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let (mut stage, receipt) = Staging::new(Partial {
                zero,
                fail_flush,
                ..Default::default()
            });
            let (wake, woken) = mpsc::channel();
            stage.activate(move || wake.send(()).unwrap()).unwrap();
            stage.push(&bytes).unwrap();
            stage.finish();
            woken.recv_timeout(Duration::from_secs(3)).unwrap();
            let token = receipt.token();
            if zero || fail_flush {
                assert_eq!(stage.poll(), Err(WRITE_FAILED));
                assert!(receipt.take(token).is_none());
            } else if discard {
                drop(receipt);
                assert_eq!(stage.poll(), Ok(Some(token)));
                assert!(stage.publish(token).is_err());
            } else {
                assert_eq!(stage.poll(), Ok(Some(token)));
                assert!(receipt.saved.try_recv().is_err());
                stage.publish(token).unwrap();
                assert_eq!(receipt.take(token).unwrap().data, bytes);
            }
        }
    }

    #[test]
    fn blocked_writer_never_holds_the_receive_queue_and_aborts_at_the_byte_cap() {
        struct Slow(mpsc::SyncSender<()>, Receiver<()>, mpsc::Sender<()>);
        impl Write for Slow {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.send(()).unwrap();
                self.1.recv_timeout(Duration::from_secs(3)).unwrap();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                panic!("cancelled stage must not flush")
            }
        }
        impl Drop for Slow {
            fn drop(&mut self) {
                let _ = self.2.send(());
            }
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let (open, gate) = mpsc::channel();
        let (done, dropped) = mpsc::channel();
        let (mut stage, receipt) = Staging::new(Slow(tx, gate, done));
        stage.activate(|| {}).unwrap();
        stage.push(b"wait").unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let buffer = vec![0; MAX_CHUNK];
        for _ in 0..BACKLOG / MAX_CHUNK {
            stage.push(&buffer).unwrap();
        }
        assert_eq!(stage.push(&[1]), Err(STALLED));
        assert_eq!(stage.queue.pages.lock().unwrap().data.len(), BACKLOG / PAGE);
        drop(stage);
        open.send(()).unwrap();
        dropped.recv_timeout(Duration::from_secs(3)).unwrap();
        let token = receipt.token();
        assert!(receipt.take(token).is_none());
    }
}
