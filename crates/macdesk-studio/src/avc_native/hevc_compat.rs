//! Optional HEVC 4:4:4 software backend, shared with Android through
//! the replaceable v1 decoder interface. NVDEC remains first choice.

use super::*;
use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
};
use std::{ffi::c_void, ptr::NonNull, slice};

const MAX_UNIT: usize = 16 << 20;
const PADDING: usize = 64;

#[derive(Default)]
#[repr(C)]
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

pub(super) struct Decoder {
    context: NonNull<c_void>,
    decode: Decode,
    close: Close,
    _library: Library,
    input: Vec<u8>,
    width: i32,
    max_rows: i32,
}

impl Decoder {
    fn open(stream: StreamConfig) -> Report<Self> {
        let video = stream.answer.video;
        let width = i32::from(video.width);
        let max_rows = i32::from(video.height) / 4 + 64;
        if stream.codec != VideoCodec::Hevc
            || stream.generation == 0
            || video.stripes != 4
            || !(16..=4096).contains(&width)
            || !(16..=2304).contains(&video.height)
        {
            return Err("invalid 4:4:4 stream");
        }
        let path = std::env::current_exe()
            .map_err(|_| "HEVC executable path")?
            .with_file_name("hu-avcodec-aac.dll");
        if !path.is_absolute() {
            return Err("invalid codec library location");
        }
        // SAFETY: Use only the executable directory and system imports,
        // never PATH or the working directory. Signatures mirror the v1 C
        // exports in android/tools/hevc.c. Keep the library until close.
        unsafe {
            let library = Library::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .map_err(|_| "HEVC library unavailable")?;
            let open = *library
                .get::<Open>(c"hu_hevc_open_v1")
                .map_err(|_| "HEVC open entry")?;
            let decode = *library
                .get::<Decode>(c"hu_hevc_decode_v1")
                .map_err(|_| "HEVC decode entry")?;
            let close = *library
                .get::<Close>(c"hu_hevc_close_v1")
                .map_err(|_| "HEVC close entry")?;
            let context = NonNull::new(open(width + 64, max_rows)).ok_or("HEVC decoder")?;
            Ok(Self {
                context,
                decode,
                close,
                _library: library,
                input: Vec::new(),
                width,
                max_rows,
            })
        }
    }

    pub(super) fn submit(&mut self, token: i64, unit: &[u8], flow: &mut Flow) -> Report<()> {
        let token = i32::try_from(token).map_err(|_| "invalid 4:4:4 timestamp")?;
        if unit.is_empty() || unit.len() > MAX_UNIT {
            return Err("invalid HEVC input");
        }
        self.input.clear();
        self.input
            .try_reserve(unit.len() + PADDING)
            .map_err(|_| "HEVC access unit capacity")?;
        self.input.extend_from_slice(unit);
        let mut out = Planes::default();
        // SAFETY: The wrapper fills at most PADDING writable spare bytes.
        // It does not retain this input. Decoded planes are exclusively
        // borrowed until the next call on this worker.
        let id = unsafe {
            (self.decode)(
                self.context.as_ptr(),
                self.input.as_mut_ptr(),
                self.input.len(),
                self.input.capacity(),
                token,
                &mut out,
            )
        };
        if id == 0 {
            return Ok(());
        }
        let (w, h) = (out.width, out.height);
        if !(1..=token).contains(&id)
            || !flow.pending.contains_key(&i64::from(id))
            || !(self.width..=self.width + 64).contains(&w)
            || !(1..=self.max_rows).contains(&h)
            || out.data.iter().any(|p| p.is_null())
            || out.stride.iter().any(|s| !(w..=16_384).contains(s))
        {
            return Err("invalid 4:4:4 plane descriptor");
        }
        let mut color = [0u8; 4];
        for (value, source) in color.iter_mut().zip(out.color) {
            *value = u8::try_from(source).map_err(|_| "invalid HEVC CICP")?;
        }
        // SAFETY: The C wrapper checks plane lengths against AVBufferRef.
        // No slice extends past the last visible byte. D3D consumes all
        // three planes synchronously before the next decode or close.
        let planes = std::array::from_fn(|i| {
            let length = (h - 1) * out.stride[i] + w;
            let data = unsafe { slice::from_raw_parts(out.data[i], length as usize) };
            (data, out.stride[i] as u32)
        });
        let size = (w as u16, h as u16);
        flow.target.stage_i444(i64::from(id), size, planes, color)?;
        flow.emit(i64::from(id), size.0, size.1);
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: The library outlives this one successful open.
        unsafe { (self.close)(self.context.as_ptr()) }
    }
}

pub(super) fn available() -> bool {
    // A decoder context with the negotiated full 4K upper test geometry.
    // Opening it checks all v1 exports, the FFmpeg registration and ABI.
    let mut stream = StreamConfig {
        codec: VideoCodec::Hevc,
        generation: 1,
        ..Default::default()
    };
    stream.answer.video.width = 3840;
    stream.answer.video.height = 2160;
    stream.answer.video.stripes = 4;
    Decoder::open(stream).is_ok()
}

impl AvcDecoder {
    pub(crate) fn hevc(surface: &VideoSurface, stream: StreamConfig, wide: bool) -> Report<Self> {
        let device = graphics::device(None, false, false)?;
        Self::hevc_with_device(surface, stream, wide, &device)
    }

    pub(super) fn hevc_with_device(
        surface: &VideoSurface,
        stream: StreamConfig,
        wide: bool,
        device: &ID3D11Device,
    ) -> Report<Self> {
        let decoder = Decoder::open(stream)?;
        let target = NativePresenter::new(surface, stream, wide, device)?;
        Ok(Self::with_engine(
            stream,
            target,
            Engine::Hevc(decoder),
            false,
        ))
    }
}
