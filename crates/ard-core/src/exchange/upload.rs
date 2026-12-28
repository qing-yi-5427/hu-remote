//! Bounded prefetch for file-backed ARD uploads. The reader belongs to a
//! single job. It never accesses the protocol writer or a future session.
use super::{Step, StudioEvent, message};
use std::{
    io::{self, Read},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::Duration,
};

const CHUNK: usize = 32 * 1024;
const AHEAD: usize = 4;
const READ_FAILED: &str = "无法读取所选文件。";
const CHANGED: &str = "文件已更改，请重新选择。";

type Reader = Box<dyn Read + Send>;
type Item = Result<Option<Vec<u8>>, &'static str>;

struct Prefetch {
    packets: Receiver<Item>,
    cancelled: Arc<AtomicBool>,
    #[cfg_attr(not(windows), allow(dead_code))]
    worker: thread::JoinHandle<()>,
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        // Dropping the receiver wakes a producer blocked on a full queue.
        // Do not join from the protocol or UI thread. For a pending Win32
        // ReadFile, also interrupt this exact worker before releasing it.
        #[cfg(windows)]
        if !self.worker.is_finished() {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the JoinHandle owns this thread handle until this
            // Drop call completes. No other job shares this worker.
            unsafe {
                windows_sys::Win32::System::IO::CancelSynchronousIo(self.worker.as_raw_handle());
            }
        }
    }
}

fn packet(id: u32, len: usize) -> Vec<u8> {
    let mut bytes = message(102, id, 4 + len);
    bytes[14..18].copy_from_slice(&(len as u32).to_be_bytes());
    bytes
}

fn read_some(
    input: &mut dyn Read,
    bytes: &mut [u8],
    cancelled: &AtomicBool,
) -> Result<usize, &'static str> {
    while !cancelled.load(Ordering::Acquire) {
        match input.read(bytes) {
            Ok(n) if n <= bytes.len() => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(CHANGED),
            _ => return Err(READ_FAILED),
        }
    }
    Err(READ_FAILED)
}

fn read_chunk(input: &mut dyn Read, remaining: usize, id: u32, cancelled: &AtomicBool) -> Item {
    if remaining == 0 {
        return if read_some(input, &mut [0], cancelled)? == 0 {
            Ok(None)
        } else {
            Err(CHANGED)
        };
    }
    let mut bytes = packet(id, remaining.min(CHUNK));
    let mut payload = &mut bytes[18..];
    while !payload.is_empty() {
        let n = read_some(input, payload, cancelled)?;
        if n == 0 {
            return Err(CHANGED);
        }
        payload = &mut payload[n..];
    }
    Ok(Some(bytes))
}

impl Prefetch {
    fn start(
        mut reader: Reader,
        id: u32,
        mut remaining: usize,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let (tx, packets) = mpsc::sync_channel(AHEAD);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let worker = thread::Builder::new()
            .name("ard-upload".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let item = read_chunk(&mut reader, remaining, id, &stop);
                    let done = match &item {
                        Ok(Some(bytes)) => {
                            remaining -= bytes.len() - 18;
                            false
                        }
                        _ => true,
                    };
                    if stop.load(Ordering::Acquire) || tx.send(item).is_err() {
                        break;
                    }
                    wake();
                    if done {
                        break;
                    }
                }
            })?;
        Ok(Self {
            packets,
            cancelled,
            worker,
        })
    }
}

enum Source {
    Memory(Vec<u8>),
    Pending(Reader),
    Running(Prefetch),
    Done,
}

pub(super) struct Upload {
    source: Source,
    size: usize,
    pos: usize,
}

impl Upload {
    pub fn memory(data: Vec<u8>) -> Self {
        Self {
            size: data.len(),
            source: Source::Memory(data),
            pos: 0,
        }
    }
    pub fn reader(size: usize, reader: Reader) -> Self {
        Self {
            size,
            source: Source::Pending(reader),
            pos: 0,
        }
    }
    pub fn activate(&mut self, id: u32, wake: impl Fn() + Send + 'static) -> io::Result<()> {
        if matches!(self.source, Source::Pending(_)) {
            let Source::Pending(reader) = std::mem::replace(&mut self.source, Source::Done) else {
                unreachable!()
            };
            self.source = Source::Running(Prefetch::start(reader, id, self.size, wake)?);
        }
        Ok(())
    }
    pub fn size(&self) -> usize {
        self.size
    }
    pub fn finished(&self) -> bool {
        matches!(self.source, Source::Done)
    }
    pub fn next(&mut self, id: u32, wait: Duration) -> Step {
        let bytes = match &self.source {
            Source::Memory(_) if self.pos == self.size => None,
            Source::Memory(data) => {
                let n = CHUNK.min(self.size - self.pos);
                let mut bytes = packet(id, n);
                bytes[18..].copy_from_slice(&data[self.pos..self.pos + n]);
                Some(bytes)
            }
            Source::Pending(_) => return Step::Fail(READ_FAILED),
            Source::Done => return Step::Wait(wait),
            Source::Running(worker) => match worker.packets.try_recv() {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(reason)) => return Step::Fail(reason),
                Err(TryRecvError::Empty) => return Step::Wait(wait),
                Err(TryRecvError::Disconnected) => return Step::Fail(READ_FAILED),
            },
        };
        if let Some(bytes) = bytes {
            self.pos += bytes.len() - 18;
            Step::Send(
                bytes,
                Some(StudioEvent::TransferProgress {
                    done: self.pos as u64,
                    total: self.size as u64,
                }),
            )
        } else if self.pos == self.size {
            self.source = Source::Done;
            Step::Send(message(104, id, 0), None)
        } else {
            Step::Fail(CHANGED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Piecewise {
        source: Cursor<Vec<u8>>,
        interrupt: bool,
    }
    impl Read for Piecewise {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.interrupt = !self.interrupt;
            if self.interrupt {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = buf.len().min(137);
            self.source.read(&mut buf[..n])
        }
    }
    fn drain(mut upload: Upload) -> Result<Vec<Vec<u8>>, &'static str> {
        let (tx, rx) = mpsc::channel();
        upload
            .activate(17, move || {
                let _ = tx.send(());
            })
            .unwrap();
        let mut out = Vec::new();
        let mut done = 0;
        loop {
            match upload.next(17, Duration::from_secs(30)) {
                Step::Send(bytes, progress) => {
                    if let Some(StudioEvent::TransferProgress { done: n, total }) = progress {
                        done += bytes.len() - 18;
                        assert_eq!(done, n as usize);
                        assert_eq!(total as usize, upload.size());
                    }
                    out.push(bytes);
                    if upload.finished() {
                        assert_eq!(done, upload.size());
                        return Ok(out);
                    }
                }
                Step::Wait(_) => rx.recv_timeout(Duration::from_secs(3)).unwrap(),
                Step::Fail(reason) => {
                    assert!(!upload.finished());
                    return Err(reason);
                }
            }
        }
    }

    #[test]
    fn interrupted_and_partial_reads_emit_the_exact_memory_source_packets() {
        for size in [0, 1, 32767, 32768, 32769, 183_749] {
            let data = (0..size).map(|i| (i * 43) as u8).collect::<Vec<_>>();
            let file = Piecewise {
                source: Cursor::new(data.clone()),
                interrupt: false,
            };
            assert!(
                drain(Upload::reader(size, Box::new(file))).unwrap()
                    == drain(Upload::memory(data)).unwrap()
            );
        }
    }

    #[test]
    fn early_eof_growth_and_failed_io_never_emit_the_completion_record() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("synthetic failure"))
            }
        }
        for (expected, actual) in [
            (0, 1),
            (1, 0),
            (32768, 32769),
            (32769, 32768),
            (170_000, 163_900),
        ] {
            let read = Cursor::new(vec![43; actual]);
            assert_eq!(
                drain(Upload::reader(expected, Box::new(read))).unwrap_err(),
                CHANGED
            );
        }
        assert_eq!(
            drain(Upload::reader(42, Box::new(Broken))).unwrap_err(),
            READ_FAILED
        );
    }
}
