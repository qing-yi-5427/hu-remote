//! AAC-ELD compatibility path for devices without a working platform decoder.
//! The optional library can be rebuilt and replaced independently of libhurelay.
//! Nothing from FFmpeg is linked into the session or video pipeline.

#[cfg(any(target_os = "android", test))]
fn pcm16(sample: f32) -> [i8; 2] {
    // Match AudioTrack's old bridge (Math.round, then clamp, little-endian).
    let signed = ((sample * 32768.0 + 0.5).floor() as i32).clamp(-32768, 32767) as i16;
    signed.to_le_bytes().map(|byte| byte as i8)
}

#[cfg(target_os = "android")]
pub(super) use android::Decoder;

#[cfg(target_os = "android")]
mod android {
    use super::super::{jni_result, sink};
    use super::pcm16;
    use ard_core::hp_media::{AUDIO_CHANNELS, AUDIO_SAMPLES, AUDIO_SPECIFIC_CONFIG};
    use jni::{
        JNIEnv,
        objects::{JByteArray, JObject},
        sys::{jint, jlong},
    };
    use std::{ffi::c_void, ptr::NonNull};

    // Versioned ABI in tools/build_native_audio/decoder.c.
    type Open = unsafe extern "C" fn(*const u8, usize) -> *mut c_void;
    type Close = unsafe extern "C" fn(*mut c_void);
    type Decode = unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut f32, usize) -> i32;
    const SAMPLES: usize = AUDIO_CHANNELS * AUDIO_SAMPLES;
    const HEADER: i32 = 8;

    struct Library(NonNull<c_void>);

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: one matching successful dlopen, after the last symbol use.
            unsafe { libc::dlclose(self.0.as_ptr()) };
        }
    }

    pub(in super::super) struct Decoder {
        generation: u64,
        _library: Library,
        instance: NonNull<c_void>,
        decode: Decode,
        close: Close,
    }

    // SAFETY: There is exactly one owner of the decoder. A per-session Mutex
    // serializes every call including destruction. The C ABI has no thread
    // affinity and does not keep pointers to any client-owned buffers.
    unsafe impl Send for Decoder {}

    impl Decoder {
        fn open(generation: u64) -> Option<Self> {
            // SAFETY: bionic resolves only a fixed soname in the app namespace.
            // Each versioned symbol has the C ABI above and is checked for null.
            unsafe {
                let library = Library(NonNull::new(libc::dlopen(
                    c"libhuaac.so".as_ptr(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                ))?);
                let handle = library.0.as_ptr();
                let open = NonNull::new(libc::dlsym(handle, c"hu_aac_open_v1".as_ptr()))?;
                let decode = NonNull::new(libc::dlsym(handle, c"hu_aac_decode_v1".as_ptr()))?;
                let close = NonNull::new(libc::dlsym(handle, c"hu_aac_close_v1".as_ptr()))?;
                let config = AUDIO_SPECIFIC_CONFIG;
                let open = std::mem::transmute::<*mut c_void, Open>(open.as_ptr());
                Some(Self {
                    generation,
                    _library: library,
                    instance: NonNull::new(open(config.as_ptr(), config.len()))?,
                    decode: std::mem::transmute::<*mut c_void, Decode>(decode.as_ptr()),
                    close: std::mem::transmute::<*mut c_void, Close>(close.as_ptr()),
                })
            }
        }

        fn read(&mut self, unit: &[u8], output: &mut [i8; SAMPLES * 2]) -> bool {
            let mut samples = [0f32; SAMPLES];
            // SAFETY: input and output remain live throughout this synchronous
            // call. Capacity is measured in frames, each containing two samples.
            let n = unsafe {
                (self.decode)(
                    self.instance.as_ptr(),
                    unit.as_ptr(),
                    unit.len(),
                    samples.as_mut_ptr(),
                    AUDIO_SAMPLES,
                )
            };
            if n != AUDIO_SAMPLES as i32 {
                return false;
            }
            for (pair, sample) in output.chunks_exact_mut(2).zip(samples) {
                pair.copy_from_slice(&pcm16(sample));
            }
            true
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: successful open, unique ownership, library still live.
            unsafe { (self.close)(self.instance.as_ptr()) };
        }
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_top_qyvega_hu_SessionNative_decodeEld(
        env: JNIEnv,
        _: JObject,
        id: jlong,
        epoch: jint,
        generation: jlong,
        token: jint,
        target: JByteArray,
    ) -> jint {
        jni_result(env, "Invalid audio output", |env| {
            let Some(sink) = sink(id, epoch) else {
                return Ok(0);
            };
            if token >= 0
                || generation <= 0
                || env.get_array_length(&target).map_err(|_| ())? != HEADER + (SAMPLES * 2) as i32
            {
                return Err(());
            }
            let generation = generation as u64;
            let Some(unit) = sink.packets.lock().unwrap().take(generation, token) else {
                return Ok(0);
            };
            // Release the network packet mutex before touching the decoder.
            let mut bytes = [0i8; SAMPLES * 2];
            {
                let mut current = sink.software.lock().unwrap();
                if current.as_ref().is_some_and(|d| d.generation > generation) {
                    return Ok(0);
                }
                if current.as_ref().is_none_or(|d| d.generation != generation) {
                    *current = Decoder::open(generation);
                }
                let Some(decoder) = current.as_mut() else {
                    return Ok(-2);
                };
                if !decoder.read(&unit, &mut bytes) {
                    return Ok(-1);
                }
            }
            env.set_byte_array_region(&target, HEADER, &bytes)
                .map_err(|_| ())?;
            Ok(AUDIO_SAMPLES as i32)
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn little_endian_audio_clips_and_rounds_towards_positive_infinity_on_ties() {
        let pcm = |sample| i16::from_le_bytes(super::pcm16(sample).map(|v| v as u8));
        assert_eq!(pcm(-1.2), i16::MIN);
        assert_eq!(pcm(1.0), i16::MAX);
        assert_eq!(pcm(-0.5 / 32768.0), 0);
        assert_eq!(pcm(0.5 / 32768.0), 1);
        assert_eq!(pcm(f32::NAN), 0);
        assert_eq!(super::pcm16(-0.5), [0, -64]);
    }
}
