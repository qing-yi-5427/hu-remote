//! The only native AAC ABI boundary. Decoder context, frame, packet and
//! FFmpeg-specific layout stay inside the replaceable LGPL library.

use std::{ffi::c_void, ptr::NonNull};

use ard_core::hp_media::{AUDIO_SAMPLES, AUDIO_SPECIFIC_CONFIG};
use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
};

use super::{AudioError, Stereo};

pub(super) const LIBRARY_NAME: &str = "hu-avcodec-aac.dll";

type Open = unsafe extern "C" fn(*const u8, usize) -> *mut c_void;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut f32, usize) -> i32;
type Close = unsafe extern "C" fn(*mut c_void);

pub(super) struct Decoder {
    context: NonNull<c_void>,
    decode: Decode,
    close: Close,
    _library: Library,
}

impl Decoder {
    pub(super) fn library() -> Result<Library, AudioError> {
        let mut path = std::env::current_exe().map_err(|_| AudioError::Library)?;
        if !path.is_absolute() || !path.pop() {
            return Err(AudioError::Library);
        }
        path.push(LIBRARY_NAME);
        // SAFETY: Trust the same directory as the executable, and system
        // DLLs for imports. No working directory or PATH search.
        unsafe {
            Library::load_with_flags(
                path.as_path(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .map_err(|_| AudioError::Library)
        }
    }

    pub fn open() -> Result<Self, AudioError> {
        let library = Self::library()?;
        // SAFETY: ABI v1 signatures are shared with tools/build_native_audio/decoder.c.
        // Library lives through the final close call. The context never leaves
        // this worker and is constructed only after an authorized audio frame.
        unsafe {
            let open = *library
                .get::<Open>(c"hu_aac_open_v1")
                .map_err(|_| AudioError::Abi)?;
            let decode = *library
                .get::<Decode>(c"hu_aac_decode_v1")
                .map_err(|_| AudioError::Abi)?;
            let close = *library
                .get::<Close>(c"hu_aac_close_v1")
                .map_err(|_| AudioError::Abi)?;
            let ctx = open(AUDIO_SPECIFIC_CONFIG.as_ptr(), AUDIO_SPECIFIC_CONFIG.len());
            let context = NonNull::new(ctx).ok_or(AudioError::Decoder)?;
            Ok(Self {
                context,
                decode,
                close,
                _library: library,
            })
        }
    }

    pub fn decode(&mut self, unit: &[u8], pcm: &mut [Stereo; AUDIO_SAMPLES]) -> bool {
        if unit.is_empty() || unit.len() > u16::MAX as usize {
            return false;
        }
        // SAFETY: Interleaved stereo is [[f32;2];480]. The DLL receives its
        // capacity in pairs, copies the compressed data with padding, and
        // neither borrows the input nor retains any Rust buffer after return.
        let count = unsafe {
            (self.decode)(
                self.context.as_ptr(),
                unit.as_ptr(),
                unit.len(),
                pcm.as_mut_ptr().cast(),
                pcm.len(),
            )
        };
        count == AUDIO_SAMPLES as i32
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: A successful open creates exactly one owned context.
        unsafe { (self.close)(self.context.as_ptr()) };
    }
}
