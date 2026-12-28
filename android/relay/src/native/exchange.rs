//! Untrusted names are validated again by the Android content adapter.
//! Only one image and one file may cross the app boundary concurrently.
//! Java streams are never called while a session or mailbox lock is held.
use super::*;
use jni::{JavaVM, objects::GlobalRef};
use std::{
    io::{self, Read},
    sync::{atomic::AtomicI32, mpsc},
};

const MAX_IMAGE: usize = 8 * 1024 * 1024;
const MAX_FILE: usize = 128 * 1024 * 1024;
const CHUNK: usize = 128 * 1024;

struct Blob {
    token: jint,
    data: Vec<u8>,
    ticket: jlong,
}

#[derive(Default)]
pub(super) struct Transfers {
    tokens: AtomicI32,
    // The first slot is for files and the second one for clipboard images.
    tickets: [AtomicI64; 2],
    storage: [Mutex<Option<Blob>>; 2],
}

impl Transfers {
    fn limit(image: bool) -> usize {
        if image { MAX_IMAGE } else { MAX_FILE }
    }

    fn ticket(&self, image: bool) -> jlong {
        self.tickets[image as usize].load(Ordering::Acquire)
    }

    fn invalidate(&self, image: bool) -> jlong {
        self.tickets[image as usize].fetch_add(1, Ordering::AcqRel) + 1
    }

    fn store(&self, image: bool, data: Vec<u8>) -> Option<jint> {
        if data.len() > Self::limit(image) || (image && data.is_empty()) {
            return None;
        }
        let mut slot = self.storage[image as usize].lock().unwrap();
        if slot.is_some() {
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
            ticket: self.ticket(image),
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
        let size = data.len() as i64;
        let Some(token) = self.store(image, data) else {
            return notify(env, listener, if image { 14 } else { 13 }, 0, None, None);
        };
        notify(
            env,
            listener,
            if image { 9 } else { 12 },
            i64::from(token) << 32 | size,
            Some(label),
            None,
        )
    }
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
    path: JString,
) -> jboolean {
    jni_result(env, "Invalid transfer", |env| {
        let Some(c) = connection(id, epoch) else {
            return Ok(0);
        };
        Ok((c.writable() && c.control.download_file(read(env, &path)?).is_ok()).into())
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
            c.writable() && ticket == c.exchange.ticket(image) && connection(id, epoch).is_some()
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
            if c.control
                .upload_reader(
                    read(env, &name)?,
                    read(env, &folder)?,
                    expected as u64,
                    modified_now(),
                    source,
                )
                .is_err()
            {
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
        let mut temp = Zeroizing::new(vec![0i8; CHUNK]);
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(usize::try_from(expected).unwrap_or(CHUNK))
            .map_err(|_| ())?;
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
            if !(1..=CHUNK as i32).contains(&n) || bytes.len() + n as usize > limit {
                return Ok(0);
            }
            let part = &mut temp[..n as usize];
            env.get_byte_array_region(&array, 0, part).map_err(|_| ())?;
            bytes.try_reserve(part.len()).map_err(|_| ())?;
            bytes.extend(part.iter().map(|b| *b as u8));
        }
        if !valid() || (expected >= 0 && bytes.len() != expected as usize) {
            return Ok(0);
        }
        let result = if image {
            c.control.clipboard_image(bytes)
        } else {
            c.control.upload_file(
                read(env, &name)?,
                read(env, &folder)?,
                bytes,
                modified_now(),
            )
        };
        Ok(result.is_ok().into())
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
                && c.exchange.ticket(image) == blob.ticket
                && connection(id, epoch).is_some()
        };
        for bytes in blob.data.chunks(CHUNK) {
            if !valid() {
                return Ok(0);
            }
            env.with_local_frame(3, |env| -> jni::errors::Result<()> {
                let part = env.byte_array_from_slice(bytes)?;
                env.call_method(
                    &output,
                    "write",
                    "([BII)V",
                    &[
                        JValue::Object(&part),
                        JValue::Int(0),
                        JValue::Int(bytes.len() as i32),
                    ],
                )?;
                Ok(())
            })
            .map_err(|_| ())?;
        }
        Ok(valid().into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_one_shot_payloads_are_scoped_per_operation() {
        let transfers = Transfers::default();
        let image = transfers.store(true, vec![1, 2, 3]).unwrap();
        assert!(transfers.store(true, vec![4]).is_none());
        let file = transfers.store(false, vec![]).unwrap();
        assert_ne!(image, file);
        assert!(transfers.take(file + 1).is_none());
        transfers.invalidate(false);
        let (is_image, old) = transfers.take(file).unwrap();
        assert!(!is_image);
        assert_ne!(old.ticket, transfers.ticket(false));
        let (_, untouched) = transfers.take(image).unwrap();
        assert_eq!(untouched.ticket, transfers.ticket(true));
        assert_eq!(untouched.data, [1, 2, 3]);
        assert!(transfers.take(image).is_none());
        assert!(transfers.store(true, vec![]).is_none());
        assert!(transfers.store(true, vec![0; MAX_IMAGE + 1]).is_none());
    }
}
