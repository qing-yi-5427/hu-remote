//! Untrusted names are validated again by the Android content adapter.
//! Only one image and one file may cross the app boundary concurrently.
//! Java streams are never called while a session or mailbox lock is held.
mod payload;

use super::*;
use ard_core::{DownloadReceipt, DownloadToken, ExchangePermit};
use jni::{JavaVM, objects::GlobalRef};
use payload::{Payload, private_stage};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::Path,
    sync::{Condvar, MutexGuard, atomic::AtomicI32, mpsc},
    time::{Duration, Instant},
};

const MAX_IMAGE: usize = 8 * 1024 * 1024;
const MAX_FILE: usize = 128 * 1024 * 1024;
const CHUNK: usize = 128 * 1024;

struct Blob {
    token: jint,
    data: Payload,
    ticket: jlong,
}

struct Transfer {
    ticket: jlong,
    download: Option<DownloadReceipt<File>>,
    last_progress: Option<Instant>,
}

impl Transfer {
    fn new(ticket: jlong, download: Option<DownloadReceipt<File>>) -> Self {
        Self {
            ticket,
            download,
            last_progress: None,
        }
    }
}

/// One opaque serial per connection grant. Java may retain a serial in
/// pending provider work, never a pointer or a strong session reference.
#[derive(Default)]
struct Access {
    serial: jlong,
    permit: Option<ExchangePermit>,
}

impl Access {
    fn valid(&self) -> bool {
        self.permit.as_ref().is_some_and(ExchangePermit::valid)
    }
}

#[derive(Default)]
pub(super) struct Transfers {
    access: Mutex<Access>,
    tokens: AtomicI32,
    // The first slot is for files and the second one for clipboard images.
    tickets: [AtomicI64; 2],
    storage: [Mutex<Option<Blob>>; 2],
    // Lock only across native admission and token changes. Never wait
    // for the provider, the session worker or an Android callback here.
    job: Mutex<Option<Transfer>>,
    retired: Condvar,
}

impl Transfers {
    fn permitted(&self) -> bool {
        self.access.lock().unwrap().valid()
    }

    fn limit(image: bool) -> usize {
        if image { MAX_IMAGE } else { MAX_FILE }
    }

    fn ticket(&self, image: bool) -> jlong {
        self.tickets[image as usize].load(Ordering::Acquire)
    }

    fn invalidate(&self, image: bool) -> jlong {
        // Pair file invalidation with admission. A worker that has already
        // passed the ticket check must publish its job before cancel runs.
        let _slot = (!image).then(|| self.job.lock().unwrap());
        let ticket = self.tickets[image as usize].fetch_add(1, Ordering::AcqRel) + 1;
        if !image {
            // Uploaded and TransferError carry no token. Keep their owner
            // installed until the pump consumes the terminal event.
            self.retired.notify_all();
        }
        ticket
    }

    /// File workers only. Releasing the lock during the wait allows the
    /// event pump and UI cancellation to proceed while the old job retires.
    fn reserve(&self, ticket: jlong) -> Option<MutexGuard<'_, Option<Transfer>>> {
        let (slot, _) = self
            .retired
            .wait_timeout_while(self.job.lock().unwrap(), Duration::from_secs(2), |slot| {
                self.ticket(false) == ticket
                    && slot.as_ref().is_some_and(|job| job.ticket != ticket)
            })
            .unwrap();
        (self.ticket(false) == ticket && slot.is_none()).then_some(slot)
    }

    pub(super) fn progress(&self, now: Instant, done: u64, total: u64) -> Option<jlong> {
        let mut slot = self.job.lock().unwrap();
        let job = slot.as_mut()?;
        if self.ticket(false) != job.ticket
            || (done < total
                && job
                    .last_progress
                    .is_some_and(|t| now.duration_since(t) < Duration::from_millis(100)))
        {
            return None;
        }
        job.last_progress = Some(now);
        Some(job.ticket)
    }

    pub(super) fn finish(&self, upload_only: bool) -> Option<jlong> {
        let mut slot = self.job.lock().unwrap();
        if upload_only && slot.as_ref()?.download.is_some() {
            return None;
        }
        let job = slot.take()?;
        self.retired.notify_all();
        (self.ticket(false) == job.ticket).then_some(job.ticket)
    }

    fn upload(
        &self,
        control: &SessionControl,
        ticket: jlong,
        name: String,
        folder: String,
        size: u64,
        source: impl Read + Send + 'static,
    ) -> bool {
        let Some(mut job) = self.reserve(ticket) else {
            return false;
        };
        if !self.permitted() {
            return false;
        }
        if control
            .upload_reader(name, folder, size, modified_now(), source)
            .is_err()
        {
            return false;
        }
        *job = Some(Transfer::new(ticket, None));
        true
    }

    fn store(&self, image: bool, data: Payload, ticket: jlong) -> Option<jint> {
        if data.len() > Self::limit(image) || (image && data.len() == 0) {
            return None;
        }
        let mut slot = self.storage[image as usize].lock().unwrap();
        if slot.is_some() || self.ticket(image) != ticket {
            return None;
        }
        let token = self
            .tokens
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()?
            + 1;
        *slot = Some(Blob {
            token,
            data,
            ticket,
        });
        Some(token)
    }

    fn take(&self, token: jint) -> Option<(bool, Blob)> {
        for (index, slot) in self.storage.iter().enumerate() {
            let mut slot = slot.lock().unwrap();
            if slot.as_ref().is_some_and(|b| b.token == token) {
                return slot.take().map(|b| (index != 0, b));
            }
        }
        None
    }

    pub(super) fn publish(
        &self,
        env: &mut JNIEnv,
        listener: &JObject,
        image: bool,
        label: &str,
        data: Vec<u8>,
    ) -> Result<(), ()> {
        self.deliver(
            env,
            listener,
            image,
            label,
            Payload::Memory(data),
            self.ticket(image),
        )
    }

    pub(super) fn downloaded(
        &self,
        env: &mut JNIEnv,
        listener: &JObject,
        label: &str,
        token: DownloadToken,
        size: u64,
    ) -> Result<(), ()> {
        let job = {
            let mut slot = self.job.lock().unwrap();
            if slot
                .as_ref()
                .and_then(|job| job.download.as_ref())
                .is_none_or(|receipt| receipt.token() != token)
            {
                return Ok(()); // A cancelled operation must not consume its successor.
            }
            self.retired.notify_all();
            slot.take().unwrap()
        };
        if job.ticket != self.ticket(false) {
            return Ok(());
        }
        let Some(file) = job
            .download
            .and_then(|receipt| receipt.take(token))
            .filter(|_| size <= MAX_FILE as u64)
        else {
            return notify(env, listener, 13, job.ticket, None, None);
        };
        self.deliver(
            env,
            listener,
            false,
            label,
            Payload::Staged(file, size as usize),
            job.ticket,
        )
    }

    fn deliver(
        &self,
        env: &mut JNIEnv,
        listener: &JObject,
        image: bool,
        label: &str,
        data: Payload,
        ticket: jlong,
    ) -> Result<(), ()> {
        let size = data.len() as i64;
        let Some(token) = self.store(image, data, ticket) else {
            if self.ticket(image) != ticket {
                // A concurrent local copy invalidated this payload. Keep
                // the Kotlin read FIFO aligned even though there is no
                // image to deliver. File batches use independent tickets.
                return if image {
                    notify(env, listener, 4, 0, None, None)
                } else {
                    Ok(())
                };
            }
            return notify(
                env,
                listener,
                if image { 14 } else { 13 },
                ticket,
                None,
                None,
            );
        };
        let batch = ticket.to_be_bytes();
        notify(
            env,
            listener,
            if image { 9 } else { 12 },
            i64::from(token) << 32 | size,
            Some(label),
            (!image).then_some(&batch[..]),
        )
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_exchangePermit(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    serial: jlong,
) -> jlong {
    jni_result(env, "Invalid content permission", |_| {
        let Some(c) = connection(id, epoch) else {
            return Ok(0);
        };
        let access = &c.exchange.access;
        if serial > 0 {
            let active = access.lock().unwrap();
            return Ok(
                if active.serial == serial && c.writable() && active.valid() {
                    serial
                } else {
                    0
                },
            );
        }

        // Only the UI issues or revokes grants. Never hold access across
        // invalidate, as file workers recheck under the admission lock.
        access.lock().unwrap().permit = None;
        c.exchange.invalidate(true);
        c.exchange.invalidate(false);
        if serial != 0 || !c.writable() {
            return Ok(0);
        }
        let Some(permit) = c.control.exchange_permit() else {
            return Ok(0);
        };
        let mut active = access.lock().unwrap();
        active.serial = active.serial.checked_add(1).ok_or(())?;
        active.permit = Some(permit);
        Ok(active.serial)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_invalidate(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    image: jboolean,
) -> jlong {
    jni_result(env, "Unable to cancel pending operation", |_| {
        let Some(c) = connection(id, epoch) else {
            return Ok(0);
        };
        let ticket = c.exchange.invalidate(image != 0);
        if image == 0 {
            let _ = c.control.cancel_transfer();
        }
        Ok(ticket)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_download(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    ticket: jlong,
    path: JString,
    stage: JString,
) -> jboolean {
    jni_result(env, "Invalid transfer", |env| {
        let Some(c) = connection(id, epoch) else {
            return Ok(0);
        };
        if !c.writable()
            || !c.exchange.permitted()
            || ticket <= 0
            || c.exchange.ticket(false) != ticket
        {
            return Ok(0);
        }
        let path = read(env, &path)?;
        let Ok(file) = private_stage(Path::new(&read(env, &stage)?)) else {
            return Ok(0);
        };
        // Serialize installation of the receipt with DownloadReady and
        // cancellation. Even an empty file can finish immediately.
        let Some(mut slot) = c.exchange.reserve(ticket) else {
            return Ok(0);
        };
        if !c.writable() || !c.exchange.permitted() {
            return Ok(0);
        }
        let Ok(receipt) = c.control.download_writer(path, file) else {
            return Ok(0);
        };
        *slot = Some(Transfer::new(ticket, Some(receipt)));
        Ok(1)
    })
}

// Keep an Android provider open only for the lifetime of the core's upload
// worker. One reusable Java read buffer feeds four 32 KiB wire packets. The
// worker owns no route or connection Arc and never blocks the session pump.
struct Provider {
    vm: JavaVM,
    input: GlobalRef,
    buffer: GlobalRef,
    offset: usize,
    length: usize,
    remaining: usize,
    eof: bool,
    done: mpsc::Sender<bool>,
}

impl Read for Provider {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.eof {
            return Ok(0);
        }
        let failed = || io::Error::other("Document provider did not supply the selected file");
        let mut env = self
            .vm
            .attach_current_thread_as_daemon()
            .map_err(|_| failed())?;
        let result = env.with_local_frame(4, |env| -> jni::errors::Result<bool> {
            if self.offset == self.length {
                let capacity = CHUNK.min(self.remaining + 1);
                let n = env
                    .call_method(
                        self.input.as_obj(),
                        "read",
                        "([BII)I",
                        &[
                            JValue::Object(self.buffer.as_obj()),
                            JValue::Int(0),
                            JValue::Int(capacity as i32),
                        ],
                    )?
                    .i()?;
                if n == -1 {
                    self.eof = self.remaining == 0;
                    return Ok(self.eof);
                }
                if n <= 0 || n as usize > capacity || n as usize > self.remaining {
                    return Ok(false);
                }
                self.offset = 0;
                self.length = n as usize;
            }
            let array: &JByteArray = self.buffer.as_obj().into();
            let n = out.len().min(self.length - self.offset);
            // SAFETY: signed and unsigned byte slices have identical layout.
            // `out` is exclusively borrowed and n never exceeds its length.
            let target =
                unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<i8>(), n) };
            env.get_byte_array_region(array, self.offset as i32, target)?;
            Ok(true)
        });
        match result {
            Err(_) => {
                // This is an attached native worker. Map provider exceptions
                // to a failed transfer without propagating Android paths.
                let _ = env.exception_clear();
                Err(failed())
            }
            Ok(false) => Err(io::ErrorKind::InvalidData.into()),
            Ok(true) if self.eof => Ok(0),
            Ok(true) => {
                let n = out.len().min(self.length - self.offset);
                self.offset += n;
                self.remaining -= n;
                Ok(n)
            }
        }
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        let _ = self.done.send(self.eof);
    }
}

fn modified_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_source(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    image: jboolean,
    ticket: jlong,
    name: JString,
    folder: JString,
    expected: jlong,
    input: JObject,
    stage: JString,
) -> jboolean {
    jni_result(env, "Unable to read selection", |env| {
        let Some(c) = connection(id, epoch) else {
            return Ok(0);
        };
        let image = image != 0;
        let limit = Transfers::limit(image);
        if ticket <= 0 || !(-1..=limit as i64).contains(&expected) {
            return Ok(0);
        }
        let valid = || {
            c.writable()
                && c.exchange.permitted()
                && ticket == c.exchange.ticket(image)
                && connection(id, epoch).is_some()
        };
        if !valid() {
            return Ok(0);
        }
        let array = env.new_byte_array(CHUNK as i32).map_err(|_| ())?;
        if !image && expected >= 0 {
            let (done, outcome) = mpsc::channel();
            let source = Provider {
                vm: env.get_java_vm().map_err(|_| ())?,
                input: env.new_global_ref(&input).map_err(|_| ())?,
                buffer: env.new_global_ref(&array).map_err(|_| ())?,
                offset: 0,
                length: 0,
                remaining: expected as usize,
                eof: false,
                done,
            };
            if !c.exchange.upload(
                &c.control,
                ticket,
                read(env, &name)?,
                read(env, &folder)?,
                expected as u64,
                source,
            ) {
                return Ok(0);
            }
            // The caller is Kotlin's I/O pool and closes InputStream in use{}.
            // Let it close a blocking provider promptly on cancel or reconnect.
            while valid() {
                match outcome.recv_timeout(Duration::from_millis(100)) {
                    Ok(finished) => return Ok((finished && valid()).into()),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                }
            }
            return Ok(0);
        }
        // Pasteboard images and providers without a known size must be
        // complete before their protocol header can declare the byte count.
        let mut temp = Zeroizing::new(vec![0u8; CHUNK]);
        let mut bytes = Zeroizing::new(Vec::new());
        let mut staged = if image {
            bytes
                .try_reserve_exact(usize::try_from(expected).unwrap_or(CHUNK))
                .map_err(|_| ())?;
            None
        } else {
            let Ok(file) = private_stage(Path::new(&read(env, &stage)?)) else {
                return Ok(0);
            };
            Some(file)
        };
        let mut total = 0;
        loop {
            if !valid() {
                return Ok(0);
            }
            let n = env
                .call_method(&input, "read", "([B)I", &[JValue::Object(&array)])
                .and_then(|v| v.i())
                .map_err(|_| ())?;
            if n == -1 {
                break;
            }
            if !(1..=CHUNK as i32).contains(&n) || total + n as usize > limit {
                return Ok(0);
            }
            total += n as usize;
            let part = &mut temp[..n as usize];
            // SAFETY: i8 and u8 have the same layout, and part is exclusive.
            let signed = unsafe {
                std::slice::from_raw_parts_mut(part.as_mut_ptr().cast::<i8>(), part.len())
            };
            env.get_byte_array_region(&array, 0, signed)
                .map_err(|_| ())?;
            if let Some(file) = staged.as_mut() {
                if file.write_all(part).is_err() {
                    return Ok(0);
                }
            } else {
                bytes.try_reserve(part.len()).map_err(|_| ())?;
                bytes.extend_from_slice(part);
            }
        }
        if !valid() || (expected >= 0 && total != expected as usize) {
            return Ok(0);
        }
        let result = if let Some(mut file) = staged {
            if file.rewind().is_err() {
                return Ok(0);
            }
            c.exchange.upload(
                &c.control,
                ticket,
                read(env, &name)?,
                read(env, &folder)?,
                total as u64,
                file,
            )
        } else {
            let Ok(prepared) = ard_core::PreparedClipboardImage::prepare(&bytes) else {
                return Ok(0);
            };
            valid() && c.control.clipboard_image_prepared(prepared).is_ok()
        };
        Ok(result.into())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_destination(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    token: jint,
    output: JObject,
) -> jboolean {
    jni_result(env, "Unable to save selection", |env| {
        let Some(c) = connection(id, epoch) else {
            return Ok(0);
        };
        let Some((image, blob)) = c.exchange.take(token) else {
            return Ok(0);
        };
        if output.is_null() {
            return Ok(0);
        }
        let valid = || {
            c.writable()
                && c.exchange.permitted()
                && c.exchange.ticket(image) == blob.ticket
                && connection(id, epoch).is_some()
        };
        if !valid() {
            return Ok(0);
        }
        let array = env
            .new_byte_array(CHUNK.min(blob.data.len()) as i32)
            .map_err(|_| ())?;
        let copied = blob.data.copy(|bytes| {
            if !valid() {
                return false;
            }
            // SAFETY: signed and unsigned bytes are layout-compatible and
            // the immutable slice is live through the synchronous JNI copy.
            let signed =
                unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<i8>(), bytes.len()) };
            env.set_byte_array_region(&array, 0, signed).is_ok()
                && env
                    .call_method(
                        &output,
                        "write",
                        "([BII)V",
                        &[
                            JValue::Object(&array),
                            JValue::Int(0),
                            JValue::Int(bytes.len() as i32),
                        ],
                    )
                    .is_ok()
        });
        Ok((copied && valid()).into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_one_shot_payloads_are_scoped_per_operation() {
        let transfers = Transfers::default();
        let image = transfers
            .store(true, Payload::Memory(vec![1, 2, 3]), 0)
            .unwrap();
        assert!(transfers.store(true, Payload::Memory(vec![4]), 0).is_none());
        let file = transfers.store(false, Payload::Memory(vec![]), 0).unwrap();
        assert_ne!(image, file);
        assert!(transfers.take(file + 1).is_none());
        transfers.invalidate(false);
        let (is_image, old) = transfers.take(file).unwrap();
        assert!(!is_image);
        assert_ne!(old.ticket, transfers.ticket(false));
        let (_, untouched) = transfers.take(image).unwrap();
        assert_eq!(untouched.ticket, transfers.ticket(true));
        assert!(matches!(untouched.data, Payload::Memory(data) if data == [1, 2, 3]));
        assert!(transfers.take(image).is_none());
        assert!(
            transfers
                .store(false, Payload::Memory(vec![0]), 0)
                .is_none()
        );
        assert!(transfers.store(true, Payload::Memory(vec![]), 0).is_none());
        assert!(
            transfers
                .store(true, Payload::Memory(vec![0; MAX_IMAGE + 1]), 0)
                .is_none()
        );
    }

    #[test]
    fn invalidate_stops_an_old_completion_from_affecting_the_next_batch() {
        let exchange = Transfers::default();
        let first = exchange.invalidate(false);
        *exchange.reserve(first).unwrap() = Some(Transfer::new(first, None));
        let current = exchange.invalidate(false);
        assert_ne!(current, first);
        assert!(exchange.reserve(first).is_none());
        assert_eq!(exchange.job.lock().unwrap().as_ref().unwrap().ticket, first);
        assert_eq!(exchange.progress(Instant::now(), 1, 2), None);
        assert_eq!(exchange.finish(true), None);
        *exchange.reserve(current).unwrap() = Some(Transfer::new(current, None));
        assert!(exchange.reserve(current).is_none());
        assert_eq!(exchange.finish(true), Some(current));
        assert_eq!(exchange.finish(false), None);
    }

    #[test]
    fn replacement_waits_for_the_previous_error_and_rate_limits_progress_before_jni() {
        let exchange = Transfers::default();
        let first = exchange.invalidate(false);
        *exchange.reserve(first).unwrap() = Some(Transfer::new(first, None));
        let current = exchange.invalidate(false);
        std::thread::scope(|scope| {
            let next = scope.spawn(|| {
                let mut slot = exchange.reserve(current).unwrap();
                *slot = Some(Transfer::new(current, None));
            });
            // Discard the untagged terminal error of the cancelled job.
            assert_eq!(exchange.finish(false), None);
            next.join().unwrap();
        });
        let at = Instant::now();
        assert_eq!(exchange.progress(at, 1, 4), Some(current));
        assert_eq!(
            exchange.progress(at + Duration::from_millis(99), 2, 4),
            None
        );
        assert_eq!(
            exchange.progress(at + Duration::from_millis(100), 3, 4),
            Some(current)
        );
        assert_eq!(
            exchange.progress(at + Duration::from_millis(101), 4, 4),
            Some(current)
        );
        assert_eq!(exchange.finish(false), Some(current));
        assert_eq!(exchange.progress(at, 4, 4), None);
    }
}
