//! Two HEVC stripe credits. The decode thread can work on the next
//! reference while the EGL owner uploads the previous output. No JNI
//! object or raw address names a frame. Every handle lives on one side
//! of the bounded channel and has exactly one owner.

use super::{Api, CURRENT, Close, Decoder, Detach, Planes, TextureSlots, jni_result};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JByteBuffer, JIntArray, JObject},
    sys::{jboolean, jint, jlong},
};
use std::{
    cell::RefCell,
    ffi::c_void,
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const DEPTH: usize = 2;

struct Unit {
    token: i32,
    data: Vec<u8>,
}

struct Frame {
    token: i32,
    planes: Planes,
    owner: NonNull<c_void>,
    release: Close,
    _api: Arc<Api>,
}

// SAFETY: the detached AVFrame retains immutable plane buffers across
// decoder calls and even decoder close. Only its single owner can release
// those references. The library stays loaded until that release returns.
unsafe impl Send for Frame {}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: unique ownership from a successful matching detach.
        unsafe { (self.release)(self.owner.as_ptr()) }
    }
}

type Output = Result<Option<Frame>, ()>;

struct Worker {
    decoder: Decoder,
    detach: Detach,
    release: Close,
}

impl Worker {
    fn open(width: jint, height: jint) -> Option<Self> {
        let api = Arc::new(Api::load()?);
        Some(Self {
            detach: api.detach?,
            release: api.release?,
            decoder: Decoder::with_api(width, height, api)?,
        })
    }

    fn decode(&mut self, Unit { token, mut data }: Unit) -> Output {
        // FFmpeg needs AV_INPUT_BUFFER_PADDING_SIZE writable bytes. The
        // adapter zeroes them each time. Do not copy an adequately sized AU.
        data.try_reserve_exact(64).map_err(|_| ())?;
        // SAFETY: the Vec is exclusively owned, writable through capacity
        // and never retained by the adapter. Detach the returned frame
        // before allowing another read or closing the decoder.
        unsafe {
            let d = &mut self.decoder;
            let Some((token, planes)) =
                d.read(token, data.as_mut_ptr(), data.len(), data.capacity())?
            else {
                return Ok(None);
            };
            let owner = NonNull::new((self.detach)(d.instance.as_ptr())).ok_or(())?;
            Ok(Some(Frame {
                token,
                planes,
                owner,
                release: self.release,
                _api: d.api.clone(),
            }))
        }
    }
}

struct Pipeline {
    input: Option<SyncSender<Unit>>,
    output: Receiver<Output>,
    worker: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    outstanding: usize,
    active: Option<Frame>,
    allocated: TextureSlots,
}

impl Pipeline {
    fn open(width: jint, height: jint, vm: JavaVM, signal: GlobalRef) -> Option<Self> {
        let (input, receive) = sync_channel(DEPTH);
        let (send, output) = sync_channel(DEPTH);
        let (ready, started) = sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let worker = thread::Builder::new()
            .name("hu-hevc".into())
            .spawn(move || {
                let Ok(mut env) = vm.attach_current_thread_as_daemon() else {
                    return;
                };
                let _ = super::super::display_priority();
                let Some(mut worker) = Worker::open(width, height) else {
                    return;
                };
                if ready.try_send(()).is_err() {
                    return;
                }
                while let Ok(unit) = receive.recv() {
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                    let result = worker.decode(unit);
                    let failed = result.is_err();
                    if done.load(Ordering::Acquire) || send.try_send(result).is_err() {
                        break;
                    }
                    // Runnable.run only posts to the GL looper. The worker
                    // never waits for the renderer to free a frame or queue.
                    let posted = env.with_local_frame(4, |env| {
                        env.call_method(&signal, "run", "()V", &[]).map(|_| ())
                    });
                    if posted.is_err() {
                        let _ = env.exception_clear();
                        break;
                    }
                    if failed {
                        break;
                    }
                }
            })
            .ok()?;
        let pipeline = Self {
            input: Some(input),
            output,
            worker: Some(worker),
            stop,
            outstanding: 0,
            active: None,
            allocated: TextureSlots::default(),
        };
        started.recv_timeout(Duration::from_secs(5)).ok()?;
        Some(pipeline)
    }

    fn queue(&mut self, unit: Unit) -> Result<(), ()> {
        if self.outstanding >= DEPTH || self.active.is_some() {
            return Err(());
        }
        self.input
            .as_ref()
            .ok_or(())?
            .try_send(unit)
            .map_err(|_| ())?;
        self.outstanding += 1;
        Ok(())
    }

    fn poll(&mut self, env: &mut JNIEnv, info: &JIntArray) -> Result<jint, ()> {
        if self.active.is_some() {
            return Err(());
        }
        if self.outstanding == 0 {
            return Ok(-1);
        }
        let output = match self.output.try_recv() {
            Ok(result) => result?,
            Err(TryRecvError::Empty) => return Ok(-1),
            Err(TryRecvError::Disconnected) => return Err(()),
        };
        self.outstanding -= 1;
        let Some(frame) = output else {
            return Ok(0);
        };
        env.set_int_array_region(info, 4, &frame.planes.fields())
            .map_err(|_| ())?;
        let token = frame.token;
        self.active = Some(frame);
        Ok(token)
    }

    fn resolve(&mut self, names: Option<[i32; 4]>) -> Result<(), ()> {
        let frame = self.active.take().ok_or(())?;
        if let Some(names) = names {
            // SAFETY: called on the owning GL thread. The detached AVFrame
            // remains live until all three client memory uploads return.
            unsafe {
                frame.planes.upload(&names, &mut self.allocated)?;
            }
        }
        Ok(())
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.input.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

thread_local! {
    static PIPE: RefCell<Option<Pipeline>> = const { RefCell::new(None) };
}

pub(super) fn active() -> bool {
    PIPE.with_borrow(Option::is_some)
}
pub(super) fn close() {
    PIPE.with_borrow_mut(|slot| *slot = None);
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_startHevc(
    env: JNIEnv,
    _: JObject,
    width: jint,
    height: jint,
    signal: JObject,
) -> jboolean {
    jni_result(env, "Invalid HEVC worker", |env| {
        if signal.is_null() || CURRENT.with_borrow(Option::is_some) || active() {
            return Err(());
        }
        let vm = env.get_java_vm().map_err(|_| ())?;
        let signal = env.new_global_ref(signal).map_err(|_| ())?;
        // The original v1 adapter has no detach symbols. Keep the inline
        // path available for older, ABI-compatible replacement libraries.
        PIPE.with_borrow_mut(|slot| {
            *slot = Pipeline::open(width, height, vm, signal);
            Ok(slot.is_some().into())
        })
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_queueHevc(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    generation: jlong,
    token: jint,
    size: jint,
    input: JByteBuffer,
) -> jboolean {
    jni_result(env, "Invalid HEVC input", |env| {
        if token <= 0 || !(1..=16 * 1024 * 1024).contains(&size) {
            return Err(());
        }
        let size = size as usize;
        let data = if input.is_null() {
            let Some(sink) = super::super::sink(id, epoch) else {
                return Ok(0);
            };
            let Some(bytes) = sink.packets.lock().unwrap().take(generation as u64, token) else {
                return Ok(0);
            };
            if bytes.len() != size {
                return Err(());
            }
            bytes
        } else {
            // Offline codec diagnostics have no session or packet mailbox.
            if id != 0
                || epoch != 0
                || generation != 0
                || env.get_direct_buffer_capacity(&input).map_err(|_| ())? < size
            {
                return Err(());
            }
            let p = env.get_direct_buffer_address(&input).map_err(|_| ())?;
            // SAFETY: Kotlin exclusively owns the direct input during this
            // call. Copy this synthetic packet before returning the buffer.
            unsafe { std::slice::from_raw_parts(p, size) }.to_vec()
        };
        PIPE.with_borrow_mut(|slot| slot.as_mut().ok_or(())?.queue(Unit { token, data }))?;
        Ok(1)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_pollHevc(
    env: JNIEnv,
    _: JObject,
    info: JIntArray,
) -> jint {
    jni_result(env, "Invalid HEVC output", |env| {
        if env.get_array_length(&info).map_err(|_| ())? != 10 {
            return Err(());
        }
        PIPE.with_borrow_mut(|slot| slot.as_mut().ok_or(())?.poll(env, &info))
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_resolveHevc(
    env: JNIEnv,
    _: JObject,
    info: JIntArray,
) {
    jni_result(env, "Invalid HEVC textures", |env| {
        let names = if info.is_null() {
            None
        } else {
            if env.get_array_length(&info).map_err(|_| ())? != 10 {
                return Err(());
            }
            let mut names = [0; 4];
            env.get_int_array_region(&info, 0, &mut names)
                .map_err(|_| ())?;
            if names[..3].contains(&0) {
                return Err(());
            }
            Some(names)
        };
        PIPE.with_borrow_mut(|slot| slot.as_mut().ok_or(())?.resolve(names))
    })
}
