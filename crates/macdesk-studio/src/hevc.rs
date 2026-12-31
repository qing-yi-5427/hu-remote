//! NVDEC parser, decode surfaces and GPU staging shared by the in-process
//! viewer and the optional reference transport. Callbacks execute synchronously
//! on the decoder thread. The direct path passes only typed picture descriptors.

use std::{
    collections::{BTreeMap, VecDeque, btree_map::Entry},
    ffi::{OsString, c_int, c_uint, c_void},
    mem::MaybeUninit,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr,
    sync::{Arc, OnceLock},
};

use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
use mini_cuda::{CUDA_MEMCPY2D_st, CUcontext, CUdevice, CUmemorytype, CUresult};
use mini_nvcodec::cuvid_sys::*;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

#[path = "hevc_gpu.rs"]
pub(crate) mod gpu;
use gpu::Phase;

const MAX_WIDTH: u32 = 4096;
const MAX_HEIGHT: u32 = 2304;
const MAX_STRIPES: usize = 4;
const MAX_PENDING: usize = 64;
// Matches the browser's four sent-but-unparsed HEVC access units. Shared
// and raw-picture transports retain their one-command, immediate path.
const NATIVE_DECODE_BATCH: usize = 4;
// The worker is dedicated to this decoder. Let it sleep instead of
// busy-waiting on CUDA when the driver needs to synchronize a surface.
const CU_CTX_SCHED_BLOCKING_SYNC: c_uint = 0x04;
const SURFACES: usize = MAX_NUM_REGISTERED_DECODE_SURFACES as usize;
type Report<T> = Result<T, &'static str>;

struct Driver {
    _cuda: Library,
    _nvcuvid: Library,
    init: unsafe extern "C" fn(c_uint) -> CUresult,
    device_count: unsafe extern "C" fn(*mut c_int) -> CUresult,
    device: unsafe extern "C" fn(*mut CUdevice, c_int) -> CUresult,
    create_context: unsafe extern "C" fn(*mut CUcontext, c_uint, CUdevice) -> CUresult,
    destroy_context: unsafe extern "C" fn(CUcontext) -> CUresult,
    copy_2d: unsafe extern "C" fn(*const CUDA_MEMCPY2D_st) -> CUresult,
    caps: tcuvidGetDecoderCaps,
    create_parser: tcuvidCreateVideoParser,
    parse: tcuvidParseVideoData,
    destroy_parser: tcuvidDestroyVideoParser,
    create_decoder: tcuvidCreateDecoder,
    decode: tcuvidDecodePicture,
    status: tcuvidGetDecodeStatus,
    destroy_decoder: tcuvidDestroyDecoder,
    map: tcuvidMapVideoFrame64,
    unmap: tcuvidUnmapVideoFrame64,
}

impl Driver {
    fn load() -> Option<Self> {
        let mut directory = [0_u16; 260];
        // SAFETY: GetSystemDirectoryW writes at most the declared capacity.
        let length = unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) };
        let length = usize::try_from(length).ok()?;
        if length == 0 || length >= directory.len() {
            return None;
        }
        let system = PathBuf::from(OsString::from_wide(&directory[..length]));
        // SAFETY: Only OS-owned driver paths and the System32 dependency
        // search are used. The handles outlive all resolved SDK entrypoints.
        unsafe {
            let cuda =
                Library::load_with_flags(system.join("nvcuda.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32)
                    .ok()?;
            let nvcuvid =
                Library::load_with_flags(system.join("nvcuvid.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32)
                    .ok()?;
            Some(Self {
                init: *cuda.get(b"cuInit\0").ok()?,
                device_count: *cuda.get(b"cuDeviceGetCount\0").ok()?,
                device: *cuda.get(b"cuDeviceGet\0").ok()?,
                create_context: *cuda.get(b"cuCtxCreate_v2\0").ok()?,
                destroy_context: *cuda.get(b"cuCtxDestroy_v2\0").ok()?,
                copy_2d: *cuda.get(b"cuMemcpy2D_v2\0").ok()?,
                caps: *nvcuvid.get(b"cuvidGetDecoderCaps\0").ok()?,
                create_parser: *nvcuvid.get(b"cuvidCreateVideoParser\0").ok()?,
                parse: *nvcuvid.get(b"cuvidParseVideoData\0").ok()?,
                destroy_parser: *nvcuvid.get(b"cuvidDestroyVideoParser\0").ok()?,
                create_decoder: *nvcuvid.get(b"cuvidCreateDecoder\0").ok()?,
                decode: *nvcuvid.get(b"cuvidDecodePicture\0").ok()?,
                status: *nvcuvid.get(b"cuvidGetDecodeStatus\0").ok()?,
                destroy_decoder: *nvcuvid.get(b"cuvidDestroyDecoder\0").ok()?,
                map: *nvcuvid.get(b"cuvidMapVideoFrame64\0").ok()?,
                unmap: *nvcuvid.get(b"cuvidUnmapVideoFrame64\0").ok()?,
                _cuda: cuda,
                _nvcuvid: nvcuvid,
            })
        }
    }
}

fn check(status: CUresult, detail: &'static str) -> Report<()> {
    if status == CUresult::CUDA_SUCCESS {
        Ok(())
    } else {
        Err(detail)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeFormat {
    Hevc444,
    Avc420,
}

impl NativeFormat {
    fn codec(self) -> cudaVideoCodec {
        match self {
            Self::Hevc444 => cudaVideoCodec::HEVC,
            Self::Avc420 => cudaVideoCodec::H264,
        }
    }

    fn chroma(self) -> cudaVideoChromaFormat {
        match self {
            Self::Hevc444 => cudaVideoChromaFormat::YUV444,
            Self::Avc420 => cudaVideoChromaFormat::YUV420,
        }
    }

    fn surface(self) -> cudaVideoSurfaceFormat {
        match self {
            Self::Hevc444 => cudaVideoSurfaceFormat::YUV444,
            Self::Avc420 => cudaVideoSurfaceFormat::NV12,
        }
    }
}

struct Context {
    driver: &'static Driver,
    handle: CUcontext,
    device: CUdevice,
}

impl Context {
    fn open(kind: NativeFormat, trace: &mut gpu::ColdTrace) -> Option<(Self, CUVIDDECODECAPS)> {
        static DRIVER: OnceLock<Option<Driver>> = OnceLock::new();
        let loaded = DRIVER.get_or_init(Driver::load);
        trace.point("cuda-driver-table");
        let driver = loaded.as_ref()?;
        let mut count = 0;
        // SAFETY: The owned blocking thread calls driver init first and
        // retains the chosen CUDA context as current until it is destroyed.
        unsafe {
            let init = (driver.init)(0);
            trace.point("cuda-init");
            check(init, "CUDA initialization").ok()?;
            let enumerated = (driver.device_count)(&mut count);
            trace.point("cuda-device-count");
            check(enumerated, "CUDA device count").ok()?;
            for number in 0..count {
                // Retain the first attempt separately. Remaining adapters
                // share one duration, without recording any device identity.
                if number == 1 {
                    trace.point("cuda-next-adapters");
                }
                let mut device = 0;
                let found = (driver.device)(&mut device, number);
                if number == 0 {
                    trace.point("cuda-first-device");
                }
                if found != CUresult::CUDA_SUCCESS {
                    continue;
                }
                let mut handle = ptr::null_mut();
                let created =
                    (driver.create_context)(&mut handle, CU_CTX_SCHED_BLOCKING_SYNC, device);
                if number == 0 {
                    trace.point("cuda-first-context");
                }
                if created != CUresult::CUDA_SUCCESS {
                    continue;
                }
                let context = Self {
                    driver,
                    handle,
                    device,
                };
                // The POD capability structure permits initialization to zero.
                let mut caps: CUVIDDECODECAPS = std::mem::zeroed();
                caps.eCodecType = kind.codec();
                caps.eChromaFormat = kind.chroma();
                let queried = (driver.caps)(&mut caps);
                if number == 0 {
                    trace.point("cuda-first-caps");
                }
                if queried == CUresult::CUDA_SUCCESS && supports_4k(&caps, kind) {
                    return Some((context, caps));
                }
            }
        }
        None
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: This thread is the sole context owner. Parser and decoder
        // are destroyed before the context by Decoder::drop.
        unsafe { (self.driver.destroy_context)(self.handle) };
    }
}

fn fits_caps(caps: &CUVIDDECODECAPS, width: u32, height: u32) -> bool {
    width >= u32::from(caps.nMinWidth)
        && height >= u32::from(caps.nMinHeight)
        && width <= caps.nMaxWidth
        && height <= caps.nMaxHeight
        && width.div_ceil(16) * height.div_ceil(16) <= caps.nMaxMBCount
}

fn supports_4k(caps: &CUVIDDECODECAPS, kind: NativeFormat) -> bool {
    caps.bIsSupported != 0
        && caps.nOutputFormatMask & (1 << kind.surface().0) != 0
        && fits_caps(caps, 3840, 2160)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    coded_width: u32,
    coded_height: u32,
    left: usize,
    top: usize,
    width: u16,
    height: u16,
}

impl Geometry {
    fn from_format(format: &CUVIDEOFORMAT, caps: &CUVIDDECODECAPS) -> Option<Self> {
        let (coded_width, coded_height) = (format.coded_width, format.coded_height);
        let area = format.display_area;
        if coded_width == 0
            || coded_height == 0
            || coded_width > MAX_WIDTH
            || coded_height > MAX_HEIGHT
            || (coded_width | coded_height) & 1 != 0
            || !fits_caps(caps, coded_width, coded_height)
            || area.left < 0
            || area.top < 0
            || area.right <= area.left
            || area.bottom <= area.top
            || area.right as u32 > coded_width
            || area.bottom as u32 > coded_height
        {
            return None;
        }
        Some(Self {
            coded_width,
            coded_height,
            left: area.left as usize,
            top: area.top as usize,
            width: (area.right - area.left) as u16,
            height: (area.bottom - area.top) as u16,
        })
    }

    fn copy_regions(
        self,
        output: &mut [MaybeUninit<u8>],
    ) -> impl Iterator<Item = (usize, usize, &mut [MaybeUninit<u8>])> {
        let height = usize::from(self.height);
        // Y, U and V have equal pitch and coded height. A horizontal crop
        // applies the same byte offset on every row, even across plane edges.
        let rows = if self.top == 0 && height == self.coded_height as usize {
            3 * height
        } else {
            height
        };
        output
            .chunks_exact_mut(usize::from(self.width) * rows)
            .enumerate()
            .map(move |(plane, target)| {
                (plane * self.coded_height as usize + self.top, rows, target)
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PictureOutput {
    Pixels,
    ReferenceOnly,
}

struct DisplayedPicture {
    info: CUVIDPARSERDISPINFO,
    geometry: Geometry,
    color: [u8; 4],
    output: PictureOutput,
}

#[cfg(feature = "legacy")]
include!("hevc_web.rs");

#[path = "native_video.rs"]
pub mod native;

struct Staged {
    token: i64,
    geometry: Option<Geometry>,
}

enum Delivery {
    Picture(DisplayedPicture),
    #[cfg(feature = "legacy")]
    Buffered(i64),
}

fn outputs_before_reuse(outputs: &VecDeque<Delivery>, index: c_int) -> usize {
    outputs
        .iter()
        .position(|output| matches!(output, Delivery::Picture(picture) if picture.info.picture_index == index))
        .map_or(0, |position| position + 1)
}

struct Flow {
    kind: NativeFormat,
    driver: &'static Driver,
    caps: CUVIDDECODECAPS,
    decoder: CUvideodecoder,
    geometry: Option<Geometry>,
    surface_count: c_int,
    color: [u8; 4],
    pictures: [Option<(Geometry, [u8; 4])>; SURFACES],
    pending: BTreeMap<i64, PictureOutput>,
    staged: VecDeque<Staged>,
    #[cfg(feature = "legacy")]
    output: Option<mpsc::Sender<Message>>,
    callback_error: Option<&'static str>,
    #[cfg(feature = "legacy")]
    shared: Option<Arc<Peer>>,
    #[cfg(feature = "legacy")]
    mapping: Option<Mapping>,
    gpu: Option<gpu::Presenter>,
    deferred_outputs: VecDeque<Delivery>,
    cold_gpu: gpu::ColdTrace,
    gpu_perf: gpu::PerfTrace,
    #[cfg(feature = "legacy")]
    host_pictures: PictureBuffers<2>,
}

impl Flow {
    fn sequence(&mut self, format: &CUVIDEOFORMAT) -> Report<c_int> {
        self.cold_gpu.point("first-sequence");
        if format.codec != self.kind.codec()
            || format.chroma_format != self.kind.chroma()
            || format.bit_depth_luma_minus8 != 0
            || format.bit_depth_chroma_minus8 != 0
            || format.progressive_sequence == 0
        {
            return Err("unsupported NVDEC codec, chroma format or scan mode");
        }
        let geometry = Geometry::from_format(format, &self.caps).ok_or("invalid NVDEC geometry")?;
        if self.kind == NativeFormat::Avc420
            && (self.gpu.is_none()
                || (geometry.left
                    | geometry.top
                    | usize::from(geometry.width)
                    | usize::from(geometry.height))
                    & 1
                    != 0)
        {
            return Err("AVC presentation requires an aligned 4:2:0 crop");
        }
        let surfaces = c_int::from(format.min_num_decode_surfaces).max(2);
        if surfaces as usize > SURFACES {
            return Err("too many NVDEC decode surfaces");
        }
        let vui = format.video_signal_description;
        self.color = [
            vui.color_primaries,
            vui.transfer_characteristics,
            vui.matrix_coefficients,
            vui.video_full_range_flag() as u8,
        ];
        if let Some(current) = self.geometry {
            if surfaces > self.surface_count
                || current.coded_width != geometry.coded_width
                || current.coded_height != geometry.coded_height
                || (self.gpu.is_none() && current != geometry)
            {
                return Err("NVDEC stream changed geometry");
            }
            // The GPU path can accept a different conformance crop inside
            // the same coded surface. Reordered output retains its own crop.
            self.geometry = Some(geometry);
            return Ok(self.surface_count);
        }
        // SAFETY: All reserved fields of this POD SDK struct must be zero.
        let mut request: CUVIDDECODECREATEINFO = unsafe { std::mem::zeroed() };
        request.CodecType = self.kind.codec();
        request.ChromaFormat = self.kind.chroma();
        request.OutputFormat = self.kind.surface();
        request.DeinterlaceMode = cudaVideoDeinterlaceMode::WEAVE;
        request.ulCreationFlags = cudaVideoCreate_PreferCUVID;
        request.ulWidth = geometry.coded_width;
        request.ulHeight = geometry.coded_height;
        request.ulNumDecodeSurfaces = surfaces as u32;
        request.ulNumOutputSurfaces = 1;
        // Keep the coded raster. The copy below applies only the conformance
        // crop, with no driver scaling, padding sampling or chroma conversion.
        request.ulTargetWidth = geometry.coded_width;
        request.ulTargetHeight = geometry.coded_height;
        request.display_area = CUVIDRECT {
            left: 0,
            top: 0,
            right: geometry.coded_width as i16,
            bottom: geometry.coded_height as i16,
        };
        // SAFETY: The current CUDA context is held by the relay worker.
        check(
            unsafe { (self.driver.create_decoder)(&mut self.decoder, &mut request) },
            "NVDEC decoder creation",
        )?;
        self.cold_gpu.point("decoder-surfaces");
        self.geometry = Some(geometry);
        self.surface_count = surfaces;
        #[cfg(feature = "legacy")]
        if let Some(shared) = &self.shared {
            self.mapping =
                shared.register(3 * usize::from(geometry.width) * usize::from(geometry.height));
            if self.mapping.is_some() {
                self.send(Message::Text(
                    format!("shared:{}", shared.generation()).into(),
                ))?;
            }
        }
        Ok(surfaces)
    }

    fn decode(&mut self, picture: &mut CUVIDPICPARAMS) -> Report<c_int> {
        let index = picture_index(picture.CurrPicIdx, self.surface_count)?;
        if self.decoder.is_null() || picture.field_pic_flag != 0 {
            return Err("invalid NVDEC picture");
        }
        if self.gpu.is_some() {
            // Returning from the display callback does not reserve the
            // decode surface. Finish every earlier output through this
            // index before NVDEC may overwrite it.
            let consume = outputs_before_reuse(&self.deferred_outputs, picture.CurrPicIdx);
            self.flush_outputs(consume)?;
        }
        // SAFETY: The SDK parser owns picture and its bitstream until this
        // synchronous callback returns; the same worker owns the decoder.
        check(
            self.gpu_perf.time(Phase::NvdecDecode, || unsafe {
                (self.driver.decode)(self.decoder, picture)
            }),
            "NVDEC decode",
        )?;
        self.cold_gpu.point("first-decode");
        self.pictures[index] = Some((self.geometry.ok_or("missing NVDEC geometry")?, self.color));
        if self.kind == NativeFormat::Avc420 {
            // The four AVC regions share one low-delay reference chain.
            // Each input is one progressive I/P picture, keyed by its own
            // authenticated DON. The sink groups these by Mac capture ID.
            // A display reorder queue would retain otherwise ready stripes
            // (notably the last one after motion stops).
            let (&token, _) = self
                .pending
                .first_key_value()
                .ok_or("unexpected extra AVC picture")?;
            return self.display(&CUVIDPARSERDISPINFO {
                picture_index: picture.CurrPicIdx,
                timestamp: token,
                progressive_frame: 1,
                top_field_first: 0,
                repeat_first_field: 0,
            });
        }
        Ok(1)
    }

    fn display(&mut self, info: &CUVIDPARSERDISPINFO) -> Report<c_int> {
        let index = picture_index(info.picture_index, self.surface_count)?;
        let (geometry, color) = self.pictures[index]
            .take()
            .ok_or("missing NVDEC picture geometry or color")?;
        let output = self
            .pending
            .remove(&info.timestamp)
            .ok_or("unknown NVDEC picture timestamp")?;
        let displayed = DisplayedPicture {
            info: *info,
            geometry,
            color,
            output,
        };
        if self.gpu.is_some() {
            self.cold_gpu.point("first-display");
            self.queue_output(Delivery::Picture(displayed))?;
        } else {
            self.deliver_picture(displayed)?;
        }
        Ok(1)
    }

    fn queue_output(&mut self, output: Delivery) -> Report<()> {
        if self.deferred_outputs.len() == NATIVE_DECODE_BATCH {
            self.flush_outputs(1)?;
        }
        self.deferred_outputs.push_back(output);
        Ok(())
    }

    fn flush_outputs(&mut self, count: usize) -> Report<()> {
        for _ in 0..count {
            match self
                .deferred_outputs
                .pop_front()
                .ok_or("missing NVDEC output")?
            {
                Delivery::Picture(picture) => self.deliver_picture(picture)?,
                #[cfg(feature = "legacy")]
                Delivery::Buffered(token) => self.send(receipt(token, Receipt::Buffered))?,
            }
        }
        Ok(())
    }

    fn deliver_picture(&mut self, picture: DisplayedPicture) -> Report<()> {
        let DisplayedPicture {
            info,
            geometry,
            color,
            output,
        } = picture;
        #[cfg(feature = "qa")]
        let output = if let Some(target) = self.gpu.as_ref()
            && target.reference_only(info.timestamp)
        {
            target.validate_layer(info.timestamp, geometry.width, geometry.height, color)?;
            PictureOutput::ReferenceOnly
        } else {
            output
        };
        if output == PictureOutput::ReferenceOnly {
            // A concealed reference can corrupt later pictures. Map to
            // synchronize its decode and check the status, then omit bytes.
            Self::read_surface(
                self.driver,
                self.decoder,
                info.picture_index,
                geometry,
                None,
                &mut self.gpu_perf,
            )?;
            #[cfg(feature = "legacy")]
            if self.output.is_some() {
                return self.send(receipt(info.timestamp, Receipt::ReferenceOnly));
            }
            self.staged.push_back(Staged {
                token: info.timestamp,
                geometry: None,
            });
            return Ok(());
        }

        if let Some(presenter) = &mut self.gpu {
            presenter.stage(
                self.driver,
                self.decoder,
                &info,
                geometry,
                color,
                &mut self.gpu_perf,
            )?;
            self.cold_gpu.point("first-stage");
            #[cfg(feature = "legacy")]
            if self.output.is_some() {
                let header = picture_header(info.timestamp, geometry, color);
                self.send(Message::Binary(header.to_vec().into()))?;
                self.cold_gpu.point("first-reply");
                return Ok(());
            }
            self.staged.push_back(Staged {
                token: info.timestamp,
                geometry: Some(geometry),
            });
            self.cold_gpu.point("first-reply");
            return Ok(());
        }
        #[cfg(feature = "legacy")]
        if self.output.is_some() {
            return self.transfer_pixels(info, geometry, color);
        }
        Err("native GPU presenter unavailable")
    }

    fn read_surface(
        driver: &Driver,
        decoder: CUvideodecoder,
        index: c_int,
        geometry: Geometry,
        target: Option<&mut [MaybeUninit<u8>]>,
        perf: &mut gpu::PerfTrace,
    ) -> Report<()> {
        // SAFETY: CUVIDPROCPARAMS is POD and all unused fields must be zero.
        let mut params: CUVIDPROCPARAMS = unsafe { std::mem::zeroed() };
        params.progressive_frame = 1;
        let (mut device, mut pitch) = (0, 0);
        // SAFETY: The display callback owns this valid surface index until
        // unmap. The pointers remain alive for the synchronous map call.
        check(
            perf.time(Phase::NvdecMap, || unsafe {
                (driver.map)(decoder, index, &mut device, &mut pitch, &mut params)
            }),
            "NVDEC map",
        )?;
        let result = (|| {
            // SAFETY: The driver-written POD status may be zeroed. Mapping
            // synchronized decode completion before we query its result.
            let mut status: CUVIDGETDECODESTATUS = unsafe { std::mem::zeroed() };
            check(
                perf.time(Phase::NvdecStatus, || unsafe {
                    (driver.status)(decoder, index, &mut status)
                }),
                "NVDEC decode status",
            )?;
            if status.decodeStatus != cuvidDecodeStatus::SUCCESS
                || device == 0
                || pitch < geometry.coded_width
            {
                return Err("NVDEC rejected or concealed a picture");
            }
            if let Some(target) = target {
                Self::copy_frame(driver, geometry, device, pitch as usize, target)?;
            }
            Ok(())
        })();
        // SAFETY: Always release the exact mapping, even on status/copy error.
        let unmapped = perf.time(Phase::NvdecUnmap, || unsafe {
            (driver.unmap)(decoder, device)
        });
        result?;
        check(unmapped, "NVDEC unmap")
    }

    fn copy_frame(
        driver: &Driver,
        geometry: Geometry,
        device: u64,
        pitch: usize,
        output: &mut [MaybeUninit<u8>],
    ) -> Report<()> {
        let width = usize::from(geometry.width);
        if output.len() != 3 * width * usize::from(geometry.height) {
            return Err("invalid NVDEC transfer size");
        }
        for (source_row, rows, target) in geometry.copy_regions(output) {
            let copy = CUDA_MEMCPY2D_st {
                srcXInBytes: geometry.left,
                srcY: source_row,
                srcMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
                srcHost: ptr::null(),
                srcDevice: device,
                srcArray: ptr::null_mut(),
                srcPitch: pitch,
                dstXInBytes: 0,
                dstY: 0,
                dstMemoryType: CUmemorytype::CU_MEMORYTYPE_HOST,
                dstHost: target.as_mut_ptr().cast(),
                dstDevice: 0,
                dstArray: ptr::null_mut(),
                dstPitch: width,
                WidthInBytes: width,
                Height: rows,
            };
            // SAFETY: NVDEC YUV444 stores Y, U and V with equal pitch and
            // surface height. Geometry bounds the source crop and target.
            check(unsafe { (driver.copy_2d)(&copy) }, "NVDEC plane copy")?;
        }
        Ok(())
    }

    fn record(&mut self, result: Report<c_int>) -> c_int {
        match result {
            Ok(value) => value,
            Err(detail) => {
                self.callback_error = Some(detail);
                0
            }
        }
    }
}

fn picture_index(index: c_int, surfaces: c_int) -> Report<usize> {
    if index < 0 || index >= surfaces {
        return Err("invalid NVDEC surface index");
    }
    Ok(index as usize)
}

unsafe extern "C" fn sequence(user: *mut c_void, format: *mut CUVIDEOFORMAT) -> c_int {
    // SAFETY: The worker owns the boxed Flow indefinitely across parser
    // callbacks. The SDK calls synchronously with a valid format pointer.
    let (flow, format) = unsafe { (&mut *user.cast::<Flow>(), &*format) };
    if flow.callback_error.is_some() {
        return 0;
    }
    let result = flow.sequence(format);
    flow.record(result)
}

unsafe extern "C" fn decode(user: *mut c_void, picture: *mut CUVIDPICPARAMS) -> c_int {
    // SAFETY: These are live, exclusively borrowed for the parser callback.
    let (flow, picture) = unsafe { (&mut *user.cast::<Flow>(), &mut *picture) };
    if flow.callback_error.is_some() {
        return 0;
    }
    let result = flow.decode(picture);
    flow.record(result)
}

unsafe extern "C" fn display(user: *mut c_void, info: *mut CUVIDPARSERDISPINFO) -> c_int {
    // SAFETY: The worker owns Flow. Null display info is reserved for an
    // explicit NOTIFY_EOS packet, which this protocol does not send.
    let (flow, info) = unsafe { (&mut *user.cast::<Flow>(), info.as_ref()) };
    if flow.callback_error.is_some() {
        return 0;
    }
    let result = info.map_or(Err("missing NVDEC display data"), |info| flow.display(info));
    flow.record(result)
}

struct Decoder {
    context: Context,
    parser: CUvideoparser,
    flow: Box<Flow>,
    last_gpu_token: i64,
}

pub(super) fn probe_available(kind: NativeFormat) -> bool {
    Decoder::new(
        kind,
        #[cfg(feature = "legacy")]
        None,
        #[cfg(feature = "legacy")]
        None,
        None,
    )
    .is_some()
}

impl Decoder {
    fn new(
        kind: NativeFormat,
        #[cfg(feature = "legacy")] output: Option<mpsc::Sender<Message>>,
        #[cfg(feature = "legacy")] shared: Option<Arc<Peer>>,
        gpu: Option<GpuTarget>,
    ) -> Option<Self> {
        let native = gpu.is_some();
        let mut cold_gpu = gpu::ColdTrace::new(native);
        cold_gpu.point("socket-worker");
        let (context, caps) = Context::open(kind, &mut cold_gpu)?;
        cold_gpu.point("cuda-context");
        let gpu = gpu
            .map(|target| {
                gpu::Presenter::new(context.driver, context.device, target, &mut cold_gpu)
            })
            .transpose()
            .ok()?;
        let mut this = Self {
            parser: ptr::null_mut(),
            last_gpu_token: 0,
            flow: Box::new(Flow {
                kind,
                driver: context.driver,
                caps,
                decoder: ptr::null_mut(),
                geometry: None,
                surface_count: 0,
                color: [2, 2, 2, 0],
                pictures: [None; SURFACES],
                pending: BTreeMap::new(),
                staged: VecDeque::with_capacity(NATIVE_DECODE_BATCH),
                #[cfg(feature = "legacy")]
                output,
                callback_error: None,
                #[cfg(feature = "legacy")]
                shared,
                #[cfg(feature = "legacy")]
                mapping: None,
                gpu,
                deferred_outputs: VecDeque::new(),
                cold_gpu,
                gpu_perf: gpu::PerfTrace::new(native),
                #[cfg(feature = "legacy")]
                host_pictures: PictureBuffers::default(),
            }),
            context,
        };
        this.create_parser().ok()?;
        Some(this)
    }

    fn create_parser(&mut self) -> Report<()> {
        let kind = self.flow.kind;
        // SAFETY: Zeroed reserved fields and nullable callback pointers in the SDK POD.
        let mut params: CUVIDPARSERPARAMS = unsafe { std::mem::zeroed() };
        params.CodecType = kind.codec();
        params.ulMaxNumDecodeSurfaces = 1;
        params.ulMaxDisplayDelay = 0;
        params.pUserData = (&raw mut *self.flow).cast();
        params.pfnSequenceCallback = Some(sequence);
        params.pfnDecodePicture = Some(decode);
        if kind == NativeFormat::Hevc444 {
            params.pfnDisplayPicture = Some(display);
        }
        // SAFETY: One parser on this thread uses the stable boxed callbacks;
        // the parser is destroyed before its callbacks or context.
        check(
            unsafe { (self.context.driver.create_parser)(&mut self.parser, &mut params) },
            "NVDEC parser creation",
        )?;
        self.flow.cold_gpu.point("parser");
        Ok(())
    }

    fn submit_unit(&mut self, token: i64, output: PictureOutput, data: &[u8]) -> Report<()> {
        if self.flow.kind == NativeFormat::Avc420
            && (!self.flow.pending.is_empty() || !avc_in_decode_order(data))
        {
            return Err("AVC requires a reordering decoder");
        }
        if self.flow.pending.len() >= MAX_PENDING {
            return Err("NVDEC input queue or timestamp");
        }
        if self.flow.gpu.is_some() {
            advance_gpu_token(&mut self.last_gpu_token, token)?;
        }
        let Entry::Vacant(entry) = self.flow.pending.entry(token) else {
            return Err("NVDEC input queue or timestamp");
        };
        entry.insert(output);
        let mut packet = CUVIDSOURCEDATAPACKET {
            flags: CUVID_PKT_TIMESTAMP | CUVID_PKT_ENDOFPICTURE,
            payload_size: data.len() as u32,
            payload: data.as_ptr(),
            timestamp: token,
        };
        self.flow.cold_gpu.point("first-submit");
        // The parse call can synchronously invoke several nested phases.
        let sample = self.flow.gpu_perf.begin(Phase::ParserSubmit);
        let parsed = self.parse(&mut packet);
        self.flow.gpu_perf.end(sample);
        parsed?;
        if self.flow.pending.contains_key(&token) {
            if self.flow.kind == NativeFormat::Avc420 {
                return Err("AVC did not produce one picture per access unit");
            }
            #[cfg(feature = "legacy")]
            if self.flow.output.is_some() && self.flow.deferred_outputs.is_empty() {
                self.flow.send(receipt(token, Receipt::Buffered))?;
            } else {
                if self.flow.output.is_none() {
                    return Ok(());
                }
                // A parser-held acknowledgment stays behind earlier
                // display callbacks even while their mappings are deferred.
                self.flow.queue_output(Delivery::Buffered(token))?;
            }
        }
        Ok(())
    }

    fn parse(&mut self, packet: &mut CUVIDSOURCEDATAPACKET) -> Report<()> {
        // SAFETY: The SDK reads packet and invokes callbacks within this call
        // on the sole thread that owns this context and parser.
        let status = unsafe { (self.context.driver.parse)(self.parser, packet) };
        if let Some(detail) = self.flow.callback_error.take() {
            return Err(detail);
        }
        check(status, "NVDEC parse")
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // CUDA graphics registrations must be released with this context current.
        drop(self.flow.gpu.take());
        // SAFETY: Both handles were created and used on this worker. No
        // callbacks or mappings remain before destruction.
        unsafe {
            if !self.parser.is_null() {
                (self.context.driver.destroy_parser)(self.parser);
            }
            if !self.flow.decoder.is_null() {
                (self.context.driver.destroy_decoder)(self.flow.decoder);
            }
        }
    }
}

// Read first_mb_in_slice and slice_type only. These two bounded
// Exp-Golomb fields fit within the first five unescaped bytes.
fn avc_slice_prefix(payload: &[u8]) -> Option<(u32, u32)> {
    let mut bits = payload
        .iter()
        .copied()
        .scan(0, |zeros, b| {
            let escape = *zeros == 2 && b == 3;
            *zeros = if b == 0 { *zeros + 1 } else { 0 };
            Some((!escape).then_some(b))
        })
        .flatten()
        .take(5)
        .flat_map(|byte| (0..8).rev().map(move |bit| (byte >> bit) & 1));
    let mut ue = || {
        let mut zeros = 0;
        while bits.next()? == 0 {
            zeros += 1;
            if zeros > 15 {
                return None;
            }
        }
        let mut value = 1_u32;
        for _ in 0..zeros {
            value = (value << 1) | u32::from(bits.next()?);
        }
        Some(value - 1)
    };
    Some((ue()?, ue()?))
}

fn avc_in_decode_order(data: &[u8]) -> bool {
    let mut started = false;
    for unit in openh264::nal_units(data) {
        let [0, 0, 1, header, payload @ ..] = unit else {
            return false;
        };
        if header & 0x80 != 0 {
            return false;
        }
        match header & 31 {
            1 | 5 => {
                let Some((first, kind)) = avc_slice_prefix(payload) else {
                    return false;
                };
                if (first == 0) == started || !matches!(kind, 0 | 2 | 5 | 7) {
                    return false;
                }
                started = true;
            }
            6..=12 => (), // SEI, parameter sets, delimiters and padding.
            _ => return false,
        }
    }
    started
}

fn advance_gpu_token(last: &mut i64, token: i64) -> Report<()> {
    // Input is emitted in decoding order. Output can reorder; rejecting
    // reuse on input prevents a stale release from closing a new stripe.
    if token <= *last {
        return Err("NVDEC GPU picture token was reused or went backwards");
    }
    *last = token;
    Ok(())
}

pub(crate) struct GpuTarget {
    kind: NativeFormat,
    window: Arc<gpu::WindowSurface>,
    peer: gpu::PresentationPeer,
    width: u16,
    height: u16,
    stripes: u8,
    wide: bool,
}

impl GpuTarget {
    pub(crate) fn new(
        window: Arc<gpu::WindowSurface>,
        width: u16,
        height: u16,
        stripes: u8,
        wide: bool,
        kind: NativeFormat,
    ) -> Option<Self> {
        if kind == NativeFormat::Avc420 && (stripes != 4 || (width | height) & 1 != 0) {
            return None;
        }
        if width == 0
            || u32::from(width) > MAX_WIDTH
            || height == 0
            || u32::from(height) > MAX_HEIGHT
            || !(1..=MAX_STRIPES as u8).contains(&stripes)
        {
            return None;
        }
        Some(Self {
            kind,
            peer: window.peer(),
            window,
            width,
            height,
            stripes,
            wide,
        })
    }
}
