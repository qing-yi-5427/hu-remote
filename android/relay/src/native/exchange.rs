//! Untrusted names are validated again by the Android content adapter.
//! Only one image and one file may cross the app boundary concurrently.
//! Java streams are never called while a session or mailbox lock is held.
use super::*;
use std::sync::atomic::AtomicI32;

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
            let modified = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            c.control
                .upload_file(read(env, &name)?, read(env, &folder)?, bytes, modified)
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
