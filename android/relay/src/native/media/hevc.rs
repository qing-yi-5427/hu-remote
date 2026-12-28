//! Eight-bit HEVC 4:4:4 for devices without a compatible MediaCodec.
//! The Android decoder thread owns a private EGL context and one decoder.
//! Planes travel from the decoded AVFrame directly to three GLES textures.

use super::library::Library;
use crate::{jni_result, native::gl::*};
use jni::{
    JNIEnv,
    objects::{JByteBuffer, JIntArray, JObject},
    sys::{jboolean, jint},
};
use std::{cell::RefCell, ffi::c_void, ptr::NonNull};

// Versioned C interface in android/tools/hevc.c. The views expire on the
// next decode or close. No native addresses cross the JNI boundary.
#[repr(C)]
#[derive(Default)]
struct Planes {
    data: [*const u8; 3],
    stride: [i32; 3],
    width: i32,
    height: i32,
    color: [i32; 4],
}

type Open = unsafe extern "C" fn(i32, i32) -> *mut c_void;
type Decode = unsafe extern "C" fn(*mut c_void, *mut u8, usize, usize, i32, *mut Planes) -> i32;
type Close = unsafe extern "C" fn(*mut c_void);

struct Api {
    _library: Library,
    open: Open,
    decode: Decode,
    close: Close,
}

impl Api {
    fn load() -> Option<Self> {
        let library = Library::open()?;
        // SAFETY: each versioned symbol has the signature above. The
        // non-null library handle is retained until after the last use.
        unsafe {
            Some(Self {
                open: std::mem::transmute::<*mut c_void, Open>(library.symbol(c"hu_hevc_open_v1")?),
                decode: std::mem::transmute::<*mut c_void, Decode>(
                    library.symbol(c"hu_hevc_decode_v1")?,
                ),
                close: std::mem::transmute::<*mut c_void, Close>(
                    library.symbol(c"hu_hevc_close_v1")?,
                ),
                _library: library,
            })
        }
    }
}

struct Decoder {
    api: Api,
    instance: NonNull<c_void>,
    width: i32,
    height: i32,
    allocated: (i32, i32),
}

impl Decoder {
    fn open(width: i32, height: i32) -> Option<Self> {
        if !(16..=7680).contains(&width)
            || !(16..=4320).contains(&height)
            || width * height > 8_388_608
        {
            return None;
        }
        let api = Api::load()?;
        // SAFETY: checked positive limits, four stripes, no client buffers.
        let instance = NonNull::new(unsafe { (api.open)(width + 64, height / 4 + 64) })?;
        Some(Self {
            api,
            instance,
            width,
            height,
            allocated: (0, 0),
        })
    }

    fn read(
        &mut self,
        token: i32,
        data: *mut u8,
        size: usize,
        capacity: usize,
        names: &[i32; 4],
    ) -> Result<Option<(i32, [i32; 6])>, ()> {
        let mut planes = Planes::default();
        // SAFETY: Kotlin passed a writable, exclusively owned direct buffer.
        // The decoder checks its length including padding, never retains the
        // input and returns only pointers owned by this decoder instance.
        let result = unsafe {
            (self.api.decode)(
                self.instance.as_ptr(),
                data,
                size,
                capacity,
                token,
                &mut planes,
            )
        };
        if result == 0 {
            return Ok(None);
        }
        let (w, h) = (planes.width, planes.height);
        if !(1..=token).contains(&result)
            || !(self.width..=self.width + 64).contains(&w)
            || !(1..=self.height / 4 + 64).contains(&h)
            || planes.data.iter().any(|p| p.is_null())
            || planes.stride.iter().any(|s| !(w..=16384).contains(s))
        {
            return Err(());
        }
        let allocate = self.allocated != (w, h);
        let stride = names[3] != 0;
        // SAFETY: owner EGL context, no unpack buffer. Each returned plane
        // has h rows of at least w readable bytes, checked by the C adapter
        // against its AVBufferRef. GLES consumes client memory synchronously.
        unsafe {
            glPixelStorei(ALIGNMENT, 1);
            for (i, &name) in names[..3].iter().enumerate() {
                glActiveTexture(TEXTURE0 + i as u32);
                glBindTexture(TEXTURE, name as u32);
                let row = planes.stride[i];
                let pixels = planes.data[i];
                if stride {
                    glPixelStorei(ROW_LENGTH, row);
                }
                if allocate {
                    glTexImage2D(
                        TEXTURE,
                        0,
                        LUMINANCE as i32,
                        w,
                        h,
                        0,
                        LUMINANCE,
                        U8,
                        if stride || row == w {
                            pixels.cast()
                        } else {
                            std::ptr::null()
                        },
                    );
                }
                if !stride && row != w {
                    for y in 0..h {
                        let p = pixels.add((row * y) as usize);
                        glTexSubImage2D(TEXTURE, 0, 0, y, w, 1, LUMINANCE, U8, p.cast());
                    }
                } else if !allocate {
                    glTexSubImage2D(TEXTURE, 0, 0, 0, w, h, LUMINANCE, U8, pixels.cast());
                }
            }
            if stride {
                glPixelStorei(ROW_LENGTH, 0);
            }
            glPixelStorei(ALIGNMENT, 4);
            glActiveTexture(TEXTURE0);
            if allocate && glGetError() != 0 {
                return Err(());
            }
        }
        self.allocated = (w, h);
        let [primaries, transfer, matrix, full] = planes.color;
        Ok(Some((result, [w, h, primaries, transfer, matrix, full])))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: exactly one close for each successful open, API still live.
        unsafe { (self.api.close)(self.instance.as_ptr()) }
    }
}

thread_local! {
    // Never shared across sessions or generations, including during handoff.
    static CURRENT: RefCell<Option<Decoder>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_hasHevc(env: JNIEnv, _: JObject) -> jboolean {
    jni_result(env, "Invalid HEVC library", |_| {
        Ok(Api::load().is_some().into())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_openHevc(
    env: JNIEnv,
    _: JObject,
    width: jint,
    height: jint,
) -> jboolean {
    jni_result(env, "HEVC decoder unavailable", |_| {
        CURRENT.with_borrow_mut(|slot| {
            if slot.is_some() {
                return Err(());
            }
            *slot = Decoder::open(width, height);
            Ok(slot.is_some().into())
        })
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_closeHevc(env: JNIEnv, _: JObject) {
    jni_result(env, "Invalid HEVC release", |_| {
        CURRENT.with_borrow_mut(|slot| *slot = None);
        Ok(())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_decodeHevc(
    env: JNIEnv,
    _: JObject,
    token: jint,
    input: JByteBuffer,
    size: jint,
    info: JIntArray,
) -> jint {
    jni_result(env, "Invalid HEVC access unit", |env| {
        if token <= 0
            || !(1..=16 * 1024 * 1024).contains(&size)
            || env.get_array_length(&info).map_err(|_| ())? != 10
        {
            return Err(());
        }
        let mut names = [0; 4];
        env.get_int_array_region(&info, 0, &mut names)
            .map_err(|_| ())?;
        if names[..3].contains(&0) {
            return Err(());
        }
        let capacity = env.get_direct_buffer_capacity(&input).map_err(|_| ())?;
        let data = env.get_direct_buffer_address(&input).map_err(|_| ())?;
        let output = CURRENT.with_borrow_mut(|slot| {
            slot.as_mut()
                .ok_or(())?
                .read(token, data, size as usize, capacity, &names)
        })?;
        if let Some((result, fields)) = output {
            env.set_int_array_region(&info, 4, &fields)
                .map_err(|_| ())?;
            Ok(result)
        } else {
            Ok(0)
        }
    })
}
