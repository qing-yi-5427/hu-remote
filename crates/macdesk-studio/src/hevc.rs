//! Local NVDEC relay for one Annex B stream per socket. The normal path
//! is 8-bit HEVC 4:4:4. AVC 4:2:0 is restricted to native presentation.
//!
//! After `ready`, input is [f64 BE DON][access unit]. A signed DON of
//! -(DON + 1) requests decoding without transferring that picture's pixels.
//! Output is
//! [f64 BE DON][u16 BE width][u16 BE height][primaries, transfer, matrix,
//! fullRange][Y][U][V]. Planes are tightly packed at visible dimensions.
//! Nine bytes (nonnegative DON and zero) acknowledge buffered input. DON
//! and one mark a reference-only picture completed by the parser. Eight
//! bytes mark an undisplayed DON at end of stream. Text `drain` ends with
//! `drained`.
//! Shared WebView2 slots are negotiated separately on the same socket.
//! The opt-in GPU transport emits only the 16-byte picture header. GPU
//! commands start with 0xff and can commit, release, and place that socket's
//! pictures. Completed commit and placement reply with [0xff, 0] and
//! [0xff, 2, visible] respectively, with visible either 0 or 1.
//! Cursor sampling uses a local copy request [0xff, 3, x:u16be, y:u16be]
//! followed by a nonblocking read [0xff, 4]. The read replies [0xff, 3]
//! with 64 × 64 luma bytes appended only when the GPU copy has completed.

use std::{
    collections::{BTreeMap, VecDeque, btree_map::Entry},
    ffi::{OsString, c_int, c_uint, c_void},
    mem::MaybeUninit,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr,
    sync::{Arc, OnceLock},
};

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
use mini_cuda::{CUDA_MEMCPY2D_st, CUcontext, CUdevice, CUmemorytype, CUresult};
use mini_nvcodec::cuvid_sys::*;
use tokio::sync::mpsc;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use crate::hevc_shared::{Mapping, Peer};
use crate::picture_buffer::PictureBuffers;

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
const MAX_TIMESTAMP: f64 = (1_u64 << 53) as f64 - 1.0;
const OUTPUT_HEADER: usize = 16;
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
    pub(super) fn probe_arg(self) -> &'static str {
        match self {
            Self::Hevc444 => "--probe-hevc",
            Self::Avc420 => "--probe-avc",
        }
    }

    pub(super) fn for_probe(arg: &str) -> Option<Self> {
        [Self::Hevc444, Self::Avc420]
            .into_iter()
            .find(|kind| kind.probe_arg() == arg)
    }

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
    fn open(kind: NativeFormat) -> Option<(Self, CUVIDDECODECAPS)> {
        static DRIVER: OnceLock<Option<Driver>> = OnceLock::new();
        let driver = DRIVER.get_or_init(Driver::load).as_ref()?;
        let mut count = 0;
        // SAFETY: The owned blocking thread calls driver init first and
        // retains the chosen CUDA context as current until it is destroyed.
        unsafe {
            check((driver.init)(0), "CUDA initialization").ok()?;
            check((driver.device_count)(&mut count), "CUDA device count").ok()?;
            for number in 0..count {
                let mut device = 0;
                if (driver.device)(&mut device, number) != CUresult::CUDA_SUCCESS {
                    continue;
                }
                let mut handle = ptr::null_mut();
                if (driver.create_context)(&mut handle, CU_CTX_SCHED_BLOCKING_SYNC, device)
                    != CUresult::CUDA_SUCCESS
                {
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
                if (driver.caps)(&mut caps) == CUresult::CUDA_SUCCESS && supports_4k(&caps, kind) {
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

enum Delivery {
    Picture(DisplayedPicture),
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
    output: mpsc::Sender<Message>,
    callback_error: Option<&'static str>,
    shared: Option<Arc<Peer>>,
    mapping: Option<Mapping>,
    gpu: Option<gpu::Presenter>,
    deferred_outputs: VecDeque<Delivery>,
    cold_gpu: gpu::ColdTrace,
    gpu_perf: gpu::PerfTrace,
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
            return self.send(receipt(info.timestamp, Receipt::ReferenceOnly));
        }
        let header = picture_header(info.timestamp, geometry, color);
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
            self.send(Message::Binary(header.to_vec().into()))?;
            self.cold_gpu.point("first-reply");
            return Ok(());
        }
        if self.kind != NativeFormat::Hevc444 {
            return Err("no host transfer for NV12");
        }
        let width = usize::from(geometry.width);
        let height = usize::from(geometry.height);
        let pixels = 3 * width * height;
        let lease = self.shared.as_ref().and_then(|shared| shared.acquire());
        let length = OUTPUT_HEADER + if lease.is_some() { 8 } else { pixels };
        let mut reply = if lease.is_some() {
            // A normal shared-slot path doesn't retain earlier raw fallback frames.
            self.host_pictures.clear();
            BytesMut::with_capacity(length)
        } else {
            self.host_pictures
                .allocate(length)
                .map_err(|_| "NVDEC frame allocation")?
        };
        reply.extend_from_slice(&header);
        let target = if let Some(lease) = lease {
            reply.extend_from_slice(&lease.index.to_be_bytes());
            reply.extend_from_slice(&lease.number.to_be_bytes());
            self.mapping
                .as_mut()
                .and_then(|mapping| mapping.slot(lease))
                .ok_or("NVDEC shared slot")?
        } else {
            &mut reply.spare_capacity_mut()[..pixels]
        };

        Self::read_surface(
            self.driver,
            self.decoder,
            info.picture_index,
            geometry,
            Some(target),
            &mut self.gpu_perf,
        )?;
        if let Some(lease) = lease {
            if !self
                .shared
                .as_ref()
                .is_some_and(|shared| shared.publish(lease))
            {
                return Err("NVDEC shared slot closed");
            }
        } else {
            // SAFETY: The synchronous CUDA transfer filled every pixel of
            // the three planes in the reserved spare capacity.
            unsafe { reply.set_len(length) };
        }
        let reply = reply.freeze();
        if lease.is_none() {
            self.host_pictures.remember(&reply);
        }
        self.send(Message::Binary(reply))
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

    fn send(&self, message: Message) -> Report<()> {
        self.output
            .blocking_send(message)
            .map_err(|_| "viewer disconnected")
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
    let (output, _receiver) = mpsc::channel(1);
    Decoder::new(kind, output, None, None).is_some()
}

impl Decoder {
    fn new(
        kind: NativeFormat,
        output: mpsc::Sender<Message>,
        shared: Option<Arc<Peer>>,
        gpu: Option<GpuTarget>,
    ) -> Option<Self> {
        let native = gpu.is_some();
        let mut cold_gpu = gpu::ColdTrace::new(native);
        cold_gpu.point("socket-worker");
        let (context, caps) = Context::open(kind)?;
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
                output,
                callback_error: None,
                shared,
                mapping: None,
                gpu,
                deferred_outputs: VecDeque::new(),
                cold_gpu,
                gpu_perf: gpu::PerfTrace::new(native),
                host_pictures: PictureBuffers::default(),
            }),
            context,
        };
        // SAFETY: Zeroed reserved fields and nullable callback pointers in the SDK POD.
        let mut params: CUVIDPARSERPARAMS = unsafe { std::mem::zeroed() };
        params.CodecType = kind.codec();
        params.ulMaxNumDecodeSurfaces = 1;
        params.ulMaxDisplayDelay = 0;
        params.pUserData = (&raw mut *this.flow).cast();
        params.pfnSequenceCallback = Some(sequence);
        params.pfnDecodePicture = Some(decode);
        if kind == NativeFormat::Hevc444 {
            params.pfnDisplayPicture = Some(display);
        }
        // SAFETY: One parser on this thread uses the stable boxed callbacks;
        // the parser is destroyed before its callbacks or context.
        check(
            unsafe { (this.context.driver.create_parser)(&mut this.parser, &mut params) },
            "NVDEC parser creation",
        )
        .ok()?;
        this.flow.cold_gpu.point("parser");
        Some(this)
    }

    fn submit(&mut self, input: &[u8]) -> Report<()> {
        let (token, output, data) = request(input)?;
        if self.flow.kind == NativeFormat::Avc420
            && (!self.flow.pending.is_empty() || !avc_in_decode_order(data))
        {
            return Err("AVC requires browser reordering");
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
            if self.flow.deferred_outputs.is_empty() {
                self.flow.send(receipt(token, Receipt::Buffered))?;
            } else {
                // A parser-held acknowledgment stays behind earlier
                // display callbacks even while their mappings are deferred.
                self.flow.queue_output(Delivery::Buffered(token))?;
            }
        }
        Ok(())
    }

    fn submit_native_batch(
        &mut self,
        first: &[u8],
        commands: &mut mpsc::Receiver<Message>,
    ) -> Report<Option<Message>> {
        self.submit(first)?;
        let mut fence = None;
        let mut count = 1;
        for _ in 1..NATIVE_DECODE_BATCH {
            match next_queued_native(commands, self.last_gpu_token) {
                Some(DecodeAhead::AccessUnit(data)) => {
                    self.submit(&data)?;
                    count += 1;
                }
                Some(DecodeAhead::Fence(message)) => {
                    fence = Some(message);
                    break;
                }
                None => break,
            }
        }
        self.flow.flush_outputs(self.flow.deferred_outputs.len())?;
        self.flow.gpu_perf.decode_batch(count);
        Ok(fence)
    }

    fn drain(&mut self) -> Report<()> {
        let mut packet = CUVIDSOURCEDATAPACKET {
            flags: CUVID_PKT_ENDOFSTREAM,
            payload_size: 0,
            payload: ptr::null(),
            timestamp: 0,
        };
        self.parse(&mut packet)?;
        self.flow.flush_outputs(self.flow.deferred_outputs.len())?;
        for (token, _) in std::mem::take(&mut self.flow.pending) {
            self.flow
                .send(Message::Binary(timestamp(token).to_vec().into()))?;
        }
        self.flow.send(Message::Text("drained".into()))
    }

    fn gpu_command(&mut self, input: &[u8]) -> Report<()> {
        let gpu = self.flow.gpu.as_mut().ok_or("unexpected GPU command")?;
        match gpu_command(input)? {
            GpuCommand::Commit {
                stride,
                entries,
                len,
            } => {
                gpu.commit(stride, &entries[..len], &mut self.flow.gpu_perf)?;
                self.flow.cold_gpu.point("first-commit");
                self.flow.cold_gpu.finish();
                self.flow.send(Message::Binary([0xff, 0].as_slice().into()))
            }
            GpuCommand::Release(token) => {
                gpu.release(token);
                Ok(())
            }
            GpuCommand::Place(placement) => {
                let visible = gpu.place(placement, &mut self.flow.gpu_perf)?;
                let ack = if visible {
                    b"\xff\x02\x01"
                } else {
                    b"\xff\x02\x00"
                };
                self.flow.send(Message::Binary(Bytes::from_static(ack)))
            }
            // Local viewer only. Never wait for the GPU or fail presentation
            // when an optional cursor sample is unavailable.
            GpuCommand::CursorCopy(x, y) => {
                gpu.copy_cursor(x, y);
                Ok(())
            }
            GpuCommand::CursorRead => {
                let mut reply = vec![0xff, 3];
                gpu.read_cursor(&mut reply);
                self.flow.send(Message::Binary(reply.into()))
            }
        }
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

fn request(input: &[u8]) -> Report<(i64, PictureOutput, &[u8])> {
    let (header, data) = input
        .split_first_chunk::<8>()
        .ok_or("invalid NVDEC request")?;
    let wire_don = f64::from_be_bytes(*header);
    let (don, output) = if wire_don < 0.0 {
        (-wire_don - 1.0, PictureOutput::ReferenceOnly)
    } else {
        (wire_don, PictureOutput::Pixels)
    };
    if !(0.0..=MAX_TIMESTAMP).contains(&don)
        || wire_don.fract() != 0.0
        || !data.starts_with(&[0, 0, 0, 1]) && !data.starts_with(&[0, 0, 1])
    {
        return Err("invalid NVDEC timestamp or Annex B access unit");
    }
    Ok((don as i64 + 1, output, data))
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

fn timestamp(token: i64) -> [u8; 8] {
    ((token - 1) as f64).to_be_bytes()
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

fn picture_header(token: i64, geometry: Geometry, color: [u8; 4]) -> [u8; OUTPUT_HEADER] {
    let mut bytes = [0; OUTPUT_HEADER];
    bytes[..8].copy_from_slice(&timestamp(token));
    bytes[8..10].copy_from_slice(&geometry.width.to_be_bytes());
    bytes[10..12].copy_from_slice(&geometry.height.to_be_bytes());
    bytes[12..].copy_from_slice(&color);
    bytes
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

enum GpuCommand {
    Commit {
        stride: u16,
        entries: [(u8, i64); MAX_STRIPES],
        len: usize,
    },
    Release(i64),
    Place(Option<gpu::Placement>),
    CursorCopy(u16, u16),
    CursorRead,
}

fn gpu_don(bytes: &[u8]) -> Report<i64> {
    let don = f64::from_be_bytes(bytes.try_into().map_err(|_| "invalid GPU picture token")?);
    if !(0.0..=MAX_TIMESTAMP).contains(&don) || don.fract() != 0.0 {
        return Err("invalid GPU picture token");
    }
    Ok(don as i64 + 1)
}

fn gpu_command(input: &[u8]) -> Report<GpuCommand> {
    match input {
        [0xff, 0, count, high, low, payload @ ..] => {
            let stride = u16::from_be_bytes([*high, *low]);
            let len = usize::from(*count);
            if !(1..=MAX_STRIPES).contains(&len)
                || payload.len() != len * 9
                || stride == 0
                || u32::from(stride) > MAX_HEIGHT
            {
                return Err("invalid GPU commit size or stride");
            }
            let mut entries = [(0, 0); MAX_STRIPES];
            let mut mask = 0_u8;
            for (i, entry) in payload.as_chunks::<9>().0.iter().enumerate() {
                let stripe = entry[0];
                let token = gpu_don(&entry[1..])?;
                if usize::from(stripe) >= MAX_STRIPES
                    || mask & (1 << stripe) != 0
                    || entries[..i].iter().any(|&(_, existing)| existing == token)
                {
                    return Err("invalid or duplicate GPU stripe");
                }
                mask |= 1 << stripe;
                entries[i] = (stripe, token);
            }
            Ok(GpuCommand::Commit {
                stride,
                entries,
                len,
            })
        }
        [0xff, 1, payload @ ..] => Ok(GpuCommand::Release(gpu_don(payload)?)),
        [0xff, 3, xh, xl, yh, yl] => Ok(GpuCommand::CursorCopy(
            u16::from_be_bytes([*xh, *xl]),
            u16::from_be_bytes([*yh, *yl]),
        )),
        [0xff, 4] => Ok(GpuCommand::CursorRead),
        [0xff, 2] => Ok(GpuCommand::Place(None)),
        [0xff, 2, payload @ ..] => {
            // One menu may append four edges and its radius in 1/256 client
            // pixels. Every other exclusion keeps the established rectangle.
            let (rectangles, rounded_menu) = if payload.len() % 16 == 4 && payload.len() >= 52 {
                let (rectangles, shape) = payload.split_at(payload.len() - 20);
                let fields: &[[u8; 4]; 5] = shape
                    .as_chunks::<4>()
                    .0
                    .try_into()
                    .expect("rounded exclusion size");
                let [left, top, right, bottom, radius] = fields.map(i32::from_be_bytes);
                let shape = gpu::RoundedExclusion::new([left, top, right, bottom], radius)?;
                (rectangles, Some(shape))
            } else {
                (payload, None)
            };
            if !(32..=160).contains(&rectangles.len()) || !rectangles.len().is_multiple_of(16) {
                return Err("invalid GPU placement length");
            }
            let mut rects = rectangles.as_chunks::<16>().0.iter().map(gpu_rect);
            let image = rects.next().expect("image rectangle")?;
            let clip = rects.next().expect("clip rectangle")?;
            Ok(GpuCommand::Place(Some(gpu::Placement {
                image,
                clip,
                exclusions: rects.collect::<Report<Vec<_>>>()?,
                rounded_menu,
            })))
        }
        _ => Err("unknown GPU command"),
    }
}

fn gpu_rect(bytes: &[u8; 16]) -> Report<[i32; 4]> {
    let mut rect = [0_i32; 4];
    for (value, bytes) in rect.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *value = i32::from_be_bytes(*bytes);
    }
    let [x, y, width, height] = rect;
    if width <= 0
        || height <= 0
        || x.checked_add(width).is_none()
        || y.checked_add(height).is_none()
    {
        return Err("invalid GPU placement");
    }
    Ok(rect)
}

enum Receipt {
    Buffered = 0,
    ReferenceOnly = 1,
}

fn receipt(token: i64, kind: Receipt) -> Message {
    let mut bytes = timestamp(token).to_vec();
    bytes.push(kind as u8);
    Message::Binary(bytes.into())
}

enum DecodeAhead {
    AccessUnit(Bytes),
    Fence(Message),
}

fn next_queued_native(
    commands: &mut mpsc::Receiver<Message>,
    last_token: i64,
) -> Option<DecodeAhead> {
    // An empty queue is an immediate flush boundary. Consume neither an
    // extra command nor any future media to create a bigger batch.
    Some(match commands.try_recv().ok()? {
        Message::Binary(data) if request(&data).is_ok_and(|(token, _, _)| token > last_token) => {
            DecodeAhead::AccessUnit(data)
        }
        command => DecodeAhead::Fence(command),
    })
}

fn run(
    mut commands: mpsc::Receiver<Message>,
    output: mpsc::Sender<Message>,
    shared: Option<Arc<Peer>>,
    gpu: Option<GpuTarget>,
) {
    let kind = gpu
        .as_ref()
        .map_or(NativeFormat::Hevc444, |target| target.kind);
    let Some(mut decoder) = Decoder::new(kind, output.clone(), shared, gpu) else {
        let _ = output.blocking_send(Message::Text("unavailable".into()));
        return;
    };
    decoder.flow.cold_gpu.point("socket-ready");
    if decoder.flow.send(Message::Text("ready".into())).is_err() {
        return;
    }
    let has_presenter = decoder.flow.gpu.is_some();
    let mut drained = false;
    let mut next = None;
    while let Some(message) = next.take().or_else(|| {
        decoder
            .flow
            .gpu_perf
            .time(Phase::CommandIdle, || commands.blocking_recv())
    }) {
        let result = match message {
            Message::Binary(data) if has_presenter && data.first() == Some(&0xff) => {
                decoder.gpu_command(&data)
            }
            Message::Binary(data) if has_presenter && !drained => decoder
                .submit_native_batch(&data, &mut commands)
                .map(|fence| next = fence),
            Message::Binary(data) if !drained => decoder.submit(&data),
            Message::Text(text) if !drained && text.as_str() == "drain" => {
                drained = true;
                decoder.drain()
            }
            _ => Err("unsupported NVDEC command"),
        };
        if let Err(reason) = result {
            let _ = output.blocking_send(Message::Close(Some(CloseFrame {
                code: 1011,
                reason: reason.into(),
            })));
            return;
        }
        // Presentation still accepts commit and release for EOS output.
        if drained && !has_presenter {
            return;
        }
    }
}

// Flush the first reply immediately, together with any descriptors that
// the same decode pass has already produced. Never wait to fill a batch.
async fn flush_ready_replies<W: futures_util::Sink<Message> + Unpin>(
    writer: &mut W,
    first: Message,
    replies: &mut mpsc::Receiver<Message>,
    limit: usize,
) -> Result<(), W::Error> {
    writer.feed(first).await?;
    for _ in 1..limit {
        let Ok(message) = replies.try_recv() else {
            break;
        };
        writer.feed(message).await?;
    }
    writer.flush().await
}

pub async fn serve(socket: WebSocket, shared: Option<Arc<Peer>>, gpu: Option<GpuTarget>) {
    let socket_lifetime = gpu.as_ref().map(|target| target.peer.socket_lifetime());
    // Only the native renderer batches compressed commands. The decoder's
    // DPB retains the surfaces; the worker queue stores only display metadata.
    // One blocking worker keeps the CUDA context and all device work together.
    // A GPU reply is a tiny descriptor, not the raster. Give the worker
    // room to return one batch without blocking after each stripe. Raw
    // and shared-buffer transports keep the single-reply bound.
    let batch = if gpu.is_some() {
        NATIVE_DECODE_BATCH
    } else {
        1
    };
    let (commands, reader) = mpsc::channel(batch);
    let (output, mut replies) = mpsc::channel(batch);
    let shared_worker = shared.clone();
    let wait_for_presenter_drop = gpu.is_some();
    let worker = tokio::task::spawn_blocking(move || run(reader, output, shared_worker, gpu));
    let (mut writer, mut reader) = socket.split();
    let shared_receiver = shared.as_ref().map(Arc::clone);
    let receive = async move {
        while let Some(Ok(message)) = reader.next().await {
            if let Some(peer) = &shared_receiver {
                match &message {
                    Message::Text(text)
                        if let Some(generation) = text.as_str().strip_prefix("shared-ready:") =>
                    {
                        peer.ready(generation);
                        continue;
                    }
                    Message::Binary(bytes) if bytes.len() == 8 => {
                        let index = u32::from_be_bytes(bytes[..4].try_into().expect("four bytes"));
                        let lease = u32::from_be_bytes(bytes[4..].try_into().expect("four bytes"));
                        peer.acknowledge(index, lease);
                        continue;
                    }
                    _ => {}
                }
            }
            match message {
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => continue,
                message => {
                    if commands.send(message).await.is_err() {
                        // Let buffered terminal output reach the client first.
                        std::future::pending::<()>().await;
                    }
                }
            }
        }
    };
    let send = async move {
        while let Some(message) = replies.recv().await {
            if flush_ready_replies(&mut writer, message, &mut replies, batch)
                .await
                .is_err()
            {
                return;
            }
        }
        let _ = writer.close().await;
    };
    tokio::select! {
        () = receive => {}
        () = send => {}
    }
    drop(socket_lifetime);
    if let Some(peer) = shared {
        peer.close();
    }
    if wait_for_presenter_drop {
        let _ = worker.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AU: [u8; 5] = [0, 0, 0, 1, 0x02];

    #[tokio::test]
    async fn replies_flush_only_ready_messages_in_order_within_the_transport_limit() {
        let (tx, mut rx) = mpsc::channel(8);
        let sent = std::cell::RefCell::new(Vec::new());
        let mut writer = futures_util::sink::unfold((), |(), reply| {
            sent.borrow_mut().push(reply);
            std::future::ready(Ok::<_, std::convert::Infallible>(()))
        });
        let msg = |i| Message::Binary(Bytes::from(vec![i]));
        for id in 1..6 {
            tx.try_send(msg(id)).unwrap();
        }
        flush_ready_replies(&mut writer, msg(0), &mut rx, 1)
            .await
            .unwrap();
        assert_eq!(*sent.borrow(), [msg(0)]);
        for count in [5, 6] {
            let first = rx.try_recv().unwrap();
            flush_ready_replies(&mut writer, first, &mut rx, NATIVE_DECODE_BATCH)
                .await
                .unwrap();
            assert_eq!(*sent.borrow(), (0..count).map(msg).collect::<Vec<_>>());
        }
    }

    #[test]
    fn direct_avc_accepts_complete_i_and_p_pictures_only() {
        let i = [0, 0, 0, 1, 0x65, 0xb8]; // first_mb = 0, I
        let p = [0, 0, 1, 0x41, 0xc0]; // first_mb = 0, P
        let later = [0, 0, 1, 0x41, 0x50]; // first_mb = 1, P
        assert!(avc_in_decode_order(&i));
        assert!(avc_in_decode_order(&p));
        assert!(avc_in_decode_order(&[p, later].concat()));
        assert!(avc_in_decode_order(
            &[&[0, 0, 1, 0x67, 0x44][..], &i].concat()
        ));
        assert!(avc_in_decode_order(&[0, 0, 1, 0x65, 0x88, 0x80])); // all I
        assert!(avc_in_decode_order(&[0, 0, 1, 0x41, 0x98])); // all P
        assert!(!avc_in_decode_order(&later));
        assert!(!avc_in_decode_order(&[p, p].concat()));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0xa0])); // B
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0x9c])); // all B
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x81, 0xc0]));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x67, 0x44]));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0x80]));
        assert!(!avc_in_decode_order(&[0, 0, 1, 0x41, 0, 0, 3, 1]));
    }

    #[test]
    fn native_codec_probes_select_the_exact_parser_and_surface_format() {
        use NativeFormat::*;
        assert_eq!(NativeFormat::for_probe("--probe-hevc"), Some(Hevc444));
        assert_eq!(NativeFormat::for_probe("--probe-avc"), Some(Avc420));
        assert_eq!(NativeFormat::for_probe("--codec"), None);
        assert_eq!(NativeFormat::for_probe("--probe-avc=1"), None);
        assert!(Avc420.codec() == cudaVideoCodec::H264);
        assert!(Avc420.chroma() == cudaVideoChromaFormat::YUV420);
        assert!(Avc420.surface() == cudaVideoSurfaceFormat::NV12);
        assert!(Hevc444.codec() == cudaVideoCodec::HEVC);
        assert!(Hevc444.chroma() == cudaVideoChromaFormat::YUV444);
        assert!(Hevc444.surface() == cudaVideoSurfaceFormat::YUV444);
    }

    #[test]
    fn native_lookahead_consumes_only_present_ascending_access_units() {
        let (tx, mut rx) = mpsc::channel(NATIVE_DECODE_BATCH);
        assert!(next_queued_native(&mut rx, 1).is_none());
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(1.0))))
            .unwrap();
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(-3.0))))
            .unwrap();
        tx.try_send(Message::Binary(Bytes::from_static(&[0xff, 2])))
            .unwrap();
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(3.0))))
            .unwrap();

        let Some(DecodeAhead::AccessUnit(normal)) = next_queued_native(&mut rx, 1) else {
            panic!("normal queued input should be parsed");
        };
        assert_eq!(&normal[..], &packet(1.0));
        let Some(DecodeAhead::AccessUnit(reference)) = next_queued_native(&mut rx, 2) else {
            panic!("reference-only input should also be parsed");
        };
        assert_eq!(request(&reference).unwrap().1, PictureOutput::ReferenceOnly);
        assert!(matches!(next_queued_native(&mut rx, 3),
            Some(DecodeAhead::Fence(Message::Binary(bytes))) if bytes[..] == [0xff, 2]));
        assert_eq!(rx.len(), 1, "commands after the placement stay queued");
        assert!(matches!(
            next_queued_native(&mut rx, 3),
            Some(DecodeAhead::AccessUnit(_))
        ));
        tx.try_send(Message::Binary(Bytes::copy_from_slice(&packet(3.0))))
            .unwrap();
        assert!(matches!(
            next_queued_native(&mut rx, 4),
            Some(DecodeAhead::Fence(_))
        ));
        tx.try_send(Message::Text("drain".into())).unwrap();
        assert!(matches!(next_queued_native(&mut rx, 4),
            Some(DecodeAhead::Fence(Message::Text(text))) if text.as_str() == "drain"));
    }

    #[test]
    fn reusing_a_surface_flushes_its_prior_pictures_and_receipts_in_fifo_order() {
        let picture = |index, token, height, output| {
            Delivery::Picture(DisplayedPicture {
                info: CUVIDPARSERDISPINFO {
                    picture_index: index,
                    timestamp: token,
                    progressive_frame: 1,
                    top_field_first: 0,
                    repeat_first_field: 0,
                },
                geometry: Geometry {
                    coded_width: 3840,
                    coded_height: 544,
                    left: 0,
                    top: 0,
                    width: 3840,
                    height,
                },
                color: [12, 13, 1, 1],
                output,
            })
        };
        let mut outputs = VecDeque::from([
            picture(3, 3, 544, PictureOutput::Pixels),
            Delivery::Buffered(8),
            picture(0, 6, 528, PictureOutput::ReferenceOnly),
            picture(5, 8, 544, PictureOutput::Pixels),
        ]);
        assert_eq!(outputs_before_reuse(&outputs, 7), 0);
        assert_eq!(outputs_before_reuse(&outputs, 3), 1);
        let reuse = outputs_before_reuse(&outputs, 0);
        assert_eq!(reuse, 3);
        let emitted: Vec<_> = outputs
            .drain(..reuse)
            .map(|entry| match entry {
                Delivery::Picture(picture) => {
                    if picture.info.timestamp == 6 {
                        assert_eq!(picture.geometry.height, 528);
                        assert_eq!(picture.output, PictureOutput::ReferenceOnly);
                    }
                    picture.info.timestamp
                }
                Delivery::Buffered(token) => token,
            })
            .collect();
        assert_eq!(emitted, [3, 8, 6]);
        assert_eq!(outputs_before_reuse(&outputs, 0), 0);
        assert_eq!(outputs_before_reuse(&outputs, 5), 1);
    }

    #[test]
    fn full_height_i444_combines_planes_even_with_horizontal_crop() {
        let geometry = Geometry {
            coded_width: 3840,
            coded_height: 544,
            left: 2,
            top: 0,
            width: 3836,
            height: 544,
        };
        let mut output = vec![MaybeUninit::uninit(); 3 * 3836 * 544];
        let mut copies = geometry.copy_regions(&mut output);
        let (start, rows, target) = copies.next().unwrap();
        assert_eq!((start, rows, target.len()), (0, 1632, 3836 * 1632));
        assert!(copies.next().is_none());
    }

    #[test]
    fn vertical_crops_keep_coded_plane_gaps_out_of_the_packed_result() {
        let pitch = 8;
        let source: Vec<u8> = (0..96).collect();
        for top in [0, 1, 2] {
            let geometry = Geometry {
                coded_width: 6,
                coded_height: 4,
                left: 1,
                top,
                width: 4,
                height: 2,
            };
            let mut output = [MaybeUninit::uninit(); 24];
            let mut simulated = Vec::new();
            for (first, rows, target) in geometry.copy_regions(&mut output) {
                assert_eq!((rows, target.len()), (2, 8));
                for row in first..first + rows {
                    let offset = row * pitch + geometry.left;
                    simulated.extend_from_slice(&source[offset..offset + 4]);
                }
            }
            let expected: Vec<u8> = [1, 9, 33, 41, 65, 73]
                .into_iter()
                .flat_map(|start| (start + top as u8 * 8)..(start + top as u8 * 8 + 4))
                .collect();
            assert_eq!(simulated, expected);
        }
    }

    fn packet(wire_don: f64) -> [u8; 13] {
        let mut packet = [0; 13];
        packet[..8].copy_from_slice(&wire_don.to_be_bytes());
        packet[8..].copy_from_slice(&AU);
        packet
    }

    #[test]
    fn signed_requests_keep_the_same_positive_parser_token() {
        for don in [0.0, 7.0, MAX_TIMESTAMP] {
            let token = don as i64 + 1;
            assert_eq!(
                request(&packet(don)),
                Ok((token, PictureOutput::Pixels, &AU[..]))
            );
            assert_eq!(
                request(&packet(-(don + 1.0))),
                Ok((token, PictureOutput::ReferenceOnly, &AU[..]))
            );
        }
        assert_eq!(
            request(&packet(-0.0)),
            Ok((1, PictureOutput::Pixels, &AU[..]))
        );
    }

    #[test]
    fn reference_only_requests_obey_existing_annex_b_and_don_bounds() {
        for invalid in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1.5,
            -0.5,
            -1.5,
            MAX_TIMESTAMP + 1.0,
            -(MAX_TIMESTAMP + 3.0),
        ] {
            assert!(request(&packet(invalid)).is_err(), "accepted {invalid}");
        }
        let mut invalid = packet(-1.0);
        invalid[11] = 0;
        assert!(request(&invalid).is_err());
    }

    #[test]
    fn buffered_and_reference_only_responses_have_distinct_status_bytes() {
        for (kind, code) in [(Receipt::Buffered, 0), (Receipt::ReferenceOnly, 1)] {
            let Message::Binary(data) = receipt(8, kind) else {
                panic!("invalid receipt type");
            };
            assert_eq!(&data[..8], &7.0_f64.to_be_bytes());
            assert_eq!(&data[8..], &[code]);
        }
        assert_eq!(timestamp(8), 7.0_f64.to_be_bytes());
    }

    #[test]
    fn gpu_descriptor_is_the_existing_pixel_header_without_pixels() {
        let geometry = Geometry {
            coded_width: 3840,
            coded_height: 544,
            left: 0,
            top: 0,
            width: 3840,
            height: 540,
        };
        let data = picture_header(44, geometry, [12, 13, 1, 1]);
        assert_eq!(
            (&data[..8], &data[8..12], &data[12..]),
            (
                43.0_f64.to_be_bytes().as_slice(),
                [15, 0, 2, 28].as_slice(),
                [12, 13, 1, 1].as_slice()
            )
        );
    }

    fn commit(stride: u16, entries: &[(u8, f64)]) -> Vec<u8> {
        let mut command = vec![0xff, 0, entries.len() as u8];
        command.extend_from_slice(&stride.to_be_bytes());
        for (stripe, don) in entries {
            command.push(*stripe);
            command.extend_from_slice(&don.to_be_bytes());
        }
        command
    }

    #[test]
    fn gpu_cursor_requests_have_fixed_size_and_network_order() {
        assert!(matches!(
            gpu_command(&[0xff, 3, 0x04, 0xd2, 2, 32]),
            Ok(GpuCommand::CursorCopy(1234, 544))
        ));
        assert!(matches!(
            gpu_command(&[0xff, 4]),
            Ok(GpuCommand::CursorRead)
        ));
        for malformed in [&[0xff, 3][..], &[0xff, 3, 0, 1, 2], &[0xff, 4, 0]] {
            assert!(gpu_command(malformed).is_err());
        }
    }

    #[test]
    fn gpu_commit_preserves_sparse_stripe_indices_and_parser_tokens() {
        let command = commit(544, &[(3, 147.0), (1, 121.0)]);
        let Ok(GpuCommand::Commit {
            stride,
            entries,
            len,
        }) = gpu_command(&command)
        else {
            panic!("could not decode sparse commit");
        };
        assert_eq!(stride, 544);
        assert_eq!(&entries[..len], &[(3, 148), (1, 122)]);
        for bad in [
            commit(0, &[(1, 0.0)]),
            commit(544, &[]),
            commit(544, &[(4, 0.0)]),
            commit(544, &[(3, 0.0), (3, 1.0)]),
            commit(544, &[(2, 0.0), (3, 0.0)]),
            commit(544, &[(1, -1.0)]),
            commit(544, &[(1, MAX_TIMESTAMP + 1.0)]),
            commit(544, &[(1, f64::NAN)]),
            command[..command.len() - 1].to_vec(),
        ] {
            assert!(gpu_command(&bad).is_err(), "accepted {bad:?}");
        }
        let mut release = vec![0xff, 1];
        release.extend_from_slice(&0.0_f64.to_be_bytes());
        assert!(matches!(gpu_command(&release), Ok(GpuCommand::Release(1))));
    }

    #[test]
    fn gpu_tokens_cannot_be_reused_after_stage_release_or_reference_only() {
        let mut last = 0;
        let (first, _, _) = request(&packet(23.0)).unwrap();
        let (second, _, _) = request(&packet(-25.0)).unwrap();
        assert!(advance_gpu_token(&mut last, first).is_ok());
        assert!(advance_gpu_token(&mut last, second).is_ok());
        assert!(advance_gpu_token(&mut last, first).is_err());
        assert!(advance_gpu_token(&mut last, second).is_err());
        assert!(advance_gpu_token(&mut last, second + 2).is_ok());
    }

    #[test]
    fn gpu_placement_accepts_negative_image_origin_and_bounded_exclusions() {
        fn encode(rects: &[[i32; 4]]) -> Vec<u8> {
            let mut command = vec![0xff, 2];
            command.extend(rects.iter().flatten().flat_map(|value| value.to_be_bytes()));
            command
        }
        assert!(matches!(
            gpu_command(&[0xff, 2]),
            Ok(GpuCommand::Place(None))
        ));
        let image = [-40, 0, 4000, 2200];
        let clip = [0, 35, 3840, 2100];
        let tray = [0, 1990, 800, 145];
        let Ok(GpuCommand::Place(Some(placed))) = gpu_command(&encode(&[image, clip, tray])) else {
            panic!("could not decode placement");
        };
        assert_eq!(placed.image, image);
        assert_eq!(placed.clip, clip);
        assert_eq!(placed.exclusions, vec![tray]);
        assert_eq!(placed.rounded_menu, None);
        let edges = [64, 512, 8192, 23040];
        let mut rounded = encode(&[image, clip, tray]);
        rounded.extend(
            edges
                .into_iter()
                .chain([13 * 256])
                .flat_map(i32::to_be_bytes),
        );
        let Ok(GpuCommand::Place(Some(placed))) = gpu_command(&rounded) else {
            panic!("could not decode rounded tool menu");
        };
        assert_eq!(placed.exclusions, vec![tray]);
        assert_eq!(
            placed.rounded_menu,
            Some(gpu::RoundedExclusion::new(edges, 13 * 256).unwrap())
        );
        assert!(gpu_command(&rounded[..rounded.len() - 1]).is_err());
        assert!(gpu_command(&encode(&[image])).is_err());
        assert!(gpu_command(&encode(&[image; 11])).is_err());
        assert!(gpu_command(&encode(&[image, [0, 0, 0, 12]])).is_err());
        assert!(gpu_command(&encode(&[image, [i32::MAX, 0, 1, 12]])).is_err());
    }
}
