//! Optional in-box Microsoft H.264 MFT. Load mfplat from System32 only, so
//! machines without Media Foundation can start and use OpenH264. No media
//! sessions, sources, helper processes, or uncompressed CPU buffers.

use ard_core::hp_media::AvcGeometry;
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
use std::{ffi::c_void, mem::ManuallyDrop, ptr, slice};
use windows::Win32::{
    Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_NV12},
    Media::MediaFoundation::*,
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Variant::VARIANT,
    },
};
use windows_core::{Error, HRESULT, Interface};

use super::{Flow, Report};

type Out = *mut *mut c_void;
type Start = unsafe extern "system" fn(u32, u32) -> HRESULT;
type Stop = unsafe extern "system" fn() -> HRESULT;
type Create = unsafe extern "system" fn(Out) -> HRESULT;
type Buffer = unsafe extern "system" fn(u32, Out) -> HRESULT;
type Manager = unsafe extern "system" fn(*mut u32, Out) -> HRESULT;

fn failed(stage: &'static str) -> impl FnOnce(Error) -> &'static str {
    move |error| {
        #[cfg(any(test, feature = "qa"))]
        eprintln!("{stage} HRESULT={:08X}", error.code().0);
        let _ = error;
        stage
    }
}

struct Apartment;

impl Apartment {
    fn enter() -> Report<Self> {
        // SAFETY: The dedicated video worker pairs successes with CoUninitialize.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(failed("MF COM startup"))?;
        }
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This is the last field dropped after the MFT and MF platform.
        unsafe {
            CoUninitialize();
        }
    }
}

/// # Safety
/// The factory must return one owned reference to T through its argument.
unsafe fn create<T: Interface>(f: impl FnOnce(Out) -> HRESULT, stage: &'static str) -> Report<T> {
    let mut raw = ptr::null_mut();
    let result = f(&mut raw);
    // SAFETY: The caller selects the exact interface returned by this API.
    let interface = (!raw.is_null()).then(|| unsafe { T::from_raw(raw) });
    result.ok().map_err(failed(stage))?;
    interface.ok_or(stage)
}

struct Platform {
    sample: Create,
    buffer: Buffer,
    media_type: Create,
    manager: Manager,
    shutdown: Stop,
    _library: Library,
}

impl Platform {
    fn open() -> Report<Self> {
        // SAFETY: The symbols below match mfapi.h. Keep mfplat.dll loaded
        // until every associated object has dropped and MFShutdown returns.
        unsafe {
            let library = Library::load_with_flags("mfplat.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| "Media Foundation missing")?;
            let start = *library
                .get::<Start>(c"MFStartup")
                .map_err(|_| "MFStartup missing")?;
            let shutdown = *library
                .get::<Stop>(c"MFShutdown")
                .map_err(|_| "MFShutdown missing")?;
            let manager = *library
                .get::<Manager>(c"MFCreateDXGIDeviceManager")
                .map_err(|_| "MF DXGI manager missing")?;
            let media_type = *library
                .get::<Create>(c"MFCreateMediaType")
                .map_err(|_| "MF media type missing")?;
            let sample = *library
                .get::<Create>(c"MFCreateSample")
                .map_err(|_| "MF sample missing")?;
            let buffer = *library
                .get::<Buffer>(c"MFCreateMemoryBuffer")
                .map_err(|_| "MF buffer missing")?;
            start(MF_VERSION, MFSTARTUP_LITE)
                .ok()
                .map_err(failed("MFStartup"))?;
            Ok(Self {
                sample,
                buffer,
                media_type,
                manager,
                shutdown,
                _library: library,
            })
        }
    }

    fn input(
        &self,
        data: &[u8],
        token: i64,
        duration: i64,
        key: bool,
        first: bool,
    ) -> Report<IMFSample> {
        let time = token.checked_mul(duration).ok_or("MF timestamp overflow")?;
        let size = u32::try_from(data.len()).map_err(|_| "MF AVC length")?;
        // SAFETY: MFCreateMemoryBuffer reserves size bytes. The only copy is
        // of the encoded input, which the MFT is free to retain asynchronously.
        unsafe {
            let sample: IMFSample = create(|p| (self.sample)(p), "MFCreateSample")?;
            let buffer: IMFMediaBuffer =
                create(|p| (self.buffer)(size, p), "MFCreateMemoryBuffer")?;
            let mut dest = ptr::null_mut();
            let mut capacity = 0;
            buffer
                .Lock(&mut dest, Some(&mut capacity), None)
                .map_err(failed("MF lock input"))?;
            if dest.is_null() || capacity < size {
                let _ = buffer.Unlock();
                return Err("invalid MF input buffer");
            }
            ptr::copy_nonoverlapping(data.as_ptr(), dest, data.len());
            buffer.Unlock().map_err(failed("MF unlock input"))?;
            buffer
                .SetCurrentLength(size)
                .map_err(failed("MF input size"))?;
            sample
                .AddBuffer(&buffer)
                .map_err(failed("MF input buffer"))?;
            sample
                .SetSampleTime(time)
                .map_err(failed("MF input timestamp"))?;
            sample
                .SetSampleDuration(duration)
                .map_err(failed("MF input duration"))?;
            if key {
                sample
                    .SetUINT32(&MFSampleExtension_CleanPoint, 1)
                    .map_err(failed("MF clean point"))?;
            }
            if first {
                sample
                    .SetUINT32(&MFSampleExtension_Discontinuity, 1)
                    .map_err(failed("MF discontinuity"))?;
            }
            Ok(sample)
        }
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: open succeeded, and the platform outlives its interfaces.
        let _ = unsafe { (self.shutdown)() };
    }
}

pub(super) struct Hardware {
    transform: IMFTransform,
    _manager: IMFDXGIDeviceManager,
    device: ID3D11Device,
    platform: Platform,
    _com: Apartment,
    started: bool,
    duration: i64,
    #[cfg(test)]
    pub(super) reject_token: Option<i64>,
}

impl Hardware {
    pub fn new(device: &ID3D11Device, stripes: u8) -> Report<Self> {
        let com = Apartment::enter()?;
        let platform = Platform::open()?;
        // SAFETY: The worker owns this protected D3D11 device. The manager
        // and COM apartment outlive the MFT. Never set a D3D manager on an
        // MFT that has not advertised the D3D11-aware attribute.
        unsafe {
            let video: ID3D11VideoDevice = device.cast().map_err(failed("D3D11 video device"))?;
            if !video
                .CheckVideoDecoderFormat(&D3D11_DECODER_PROFILE_H264_VLD_NOFGT, DXGI_FORMAT_NV12)
                .map_err(failed("AVC hardware profile"))?
                .as_bool()
            {
                return Err("no AVC hardware profile");
            }
            let mut reset = 0;
            let manager: IMFDXGIDeviceManager =
                create(|out| (platform.manager)(&mut reset, out), "MF DXGI manager")?;
            manager
                .ResetDevice(device, reset)
                .map_err(failed("MF DXGI device"))?;
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                    .map_err(failed("MF H.264 decoder"))?;
            let attributes = transform.GetAttributes().map_err(failed("MF attributes"))?;
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err("MF H.264 is not D3D11-aware");
            }
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            if let Ok(codec) = transform.cast::<ICodecAPI>() {
                // The Microsoft H.264 MFT requires VT_UI4 for low latency.
                // VT_BOOL, valid on other codecs, returns E_INVALIDARG here.
                let enabled = VARIANT::from(1u32);
                let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &enabled);
                let _ = codec.SetValue(&CODECAPI_AVDecVideoAcceleration_H264, &enabled);
            }
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(failed("MF D3D manager binding"))?;
            Ok(Self {
                transform,
                _manager: manager,
                device: device.clone(),
                platform,
                _com: com,
                started: false,
                duration: 10_000_000 / (60 * i64::from(stripes.max(1))),
                #[cfg(test)]
                reject_token: None,
            })
        }
    }

    fn configure(&mut self, geometry: AvcGeometry) -> Report<()> {
        // SAFETY: A synchronous decoder and media type local to the worker.
        unsafe {
            let video: ID3D11VideoDevice =
                self.device.cast().map_err(failed("D3D11 video device"))?;
            let desc = D3D11_VIDEO_DECODER_DESC {
                Guid: D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
                SampleWidth: geometry.coded_width.into(),
                SampleHeight: geometry.coded_height.into(),
                OutputFormat: DXGI_FORMAT_NV12,
            };
            if video
                .GetVideoDecoderConfigCount(&desc)
                .map_err(failed("AVC configuration"))?
                == 0
            {
                return Err("unsupported AVC dimensions");
            }
            let input: IMFMediaType =
                create(|out| (self.platform.media_type)(out), "MF input type")?;
            let size = (u64::from(geometry.width) << 32) | u64::from(geometry.height);
            let rate = ((10_000_000 / self.duration) as u64) << 32 | 1;
            input
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(failed("MF major type"))?;
            input
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(failed("MF AVC subtype"))?;
            input
                .SetUINT64(&MF_MT_FRAME_SIZE, size)
                .map_err(failed("MF AVC size"))?;
            input
                .SetUINT64(&MF_MT_FRAME_RATE, rate)
                .map_err(failed("MF AVC rate"))?;
            input
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
                .map_err(failed("MF AVC aspect"))?;
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(failed("MF AVC progressive"))?;
            self.transform
                .SetInputType(0, &input, 0)
                .map_err(failed("MF set AVC input"))?;
            self.select_output()?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(failed("MF begin streaming"))?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(failed("MF start stream"))?;
            self.started = true;
            Ok(())
        }
    }

    fn select_output(&self) -> Report<()> {
        // SAFETY: The Microsoft decoder exposes a finite list of output
        // types. Select its own NV12 type, including the coded aperture.
        unsafe {
            for i in 0..32 {
                let Ok(output) = self.transform.GetOutputAvailableType(0, i) else {
                    break;
                };
                if output.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_NV12) {
                    continue;
                }
                self.transform
                    .SetOutputType(0, &output, 0)
                    .map_err(failed("MF set NV12 output"))?;
                let info = self
                    .transform
                    .GetOutputStreamInfo(0)
                    .map_err(failed("MF output stream"))?;
                let owned =
                    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
                if info.dwFlags & owned as u32 == 0 {
                    return Err("MF requests CPU output buffers");
                }
                return Ok(());
            }
        }
        Err("missing MF NV12 output")
    }

    pub fn submit(&mut self, token: i64, data: &[u8], key: bool, flow: &mut Flow) -> Report<()> {
        let geometry = flow
            .pending
            .get(&token)
            .and_then(|m| m.geometry)
            .ok_or("missing active AVC geometry")?;
        #[cfg(test)]
        if self.reject_token == Some(token) {
            assert!(self.started && !flow.started);
            assert_eq!(flow.pending.len(), 5);
            return Err("test rejected fifth MF input");
        }
        let first = !self.started;
        if first {
            self.configure(geometry)?;
        }
        let sample = self
            .platform
            .input(data, token, self.duration, key, first)?;
        // SAFETY: Synchronous IMFTransform. If its previous output is ready,
        // drain it before resubmitting the same unconsumed input exactly once.
        unsafe {
            if let Err(err) = self.transform.ProcessInput(0, &sample, 0) {
                if err.code() != MF_E_NOTACCEPTING {
                    return Err(failed("MF AVC decode")(err));
                }
                self.output(flow)?;
                self.transform
                    .ProcessInput(0, &sample, 0)
                    .map_err(failed("MF AVC retry input"))?;
            }
        }
        self.output(flow)
    }

    #[cfg(test)]
    pub fn finish_clip(&mut self, flow: &mut Flow) -> Report<()> {
        // SAFETY: Only the private-desktop test can mark an actual end of
        // stream. Never drain a live connection on a pause or a static frame.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
                .map_err(failed("MF test EOS"))?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(failed("MF test drain"))?;
        }
        self.output(flow)
    }

    fn output(&mut self, flow: &mut Flow) -> Report<()> {
        for _ in 0..super::MAX_PENDING + 4 {
            let mut buffer = MFT_OUTPUT_DATA_BUFFER::default();
            let mut status = 0;
            // SAFETY: We request transform-owned samples. ProcessOutput can
            // return event and sample references even on an error. Recover
            // each returned COM reference once before branching on HRESULT.
            unsafe {
                let result =
                    self.transform
                        .ProcessOutput(0, slice::from_mut(&mut buffer), &mut status);
                let sample = ManuallyDrop::take(&mut buffer.pSample);
                let _events = ManuallyDrop::take(&mut buffer.pEvents);
                if let Err(error) = result {
                    match error.code() {
                        MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                        MF_E_TRANSFORM_STREAM_CHANGE => {
                            self.select_output()?;
                            continue;
                        }
                        _ => return Err(failed("MF AVC output")(error)),
                    }
                }
                let Some(sample) = sample else {
                    continue;
                };
                let time = sample.GetSampleTime().map_err(failed("MF output time"))?;
                if time <= 0 || time % self.duration != 0 {
                    return Err("invalid MF AVC timestamp");
                }
                let token = time / self.duration;
                let visible = flow
                    .pending
                    .get(&token)
                    .and_then(|m| m.geometry)
                    .ok_or("unknown MF AVC token")?;
                let color = flow.color(token)?;
                let media = sample
                    .GetBufferByIndex(0)
                    .map_err(failed("MF output buffer"))?;
                let dxgi: IMFDXGIBuffer =
                    media.cast().map_err(failed("MF AVC has no DXGI surface"))?;
                let texture: ID3D11Texture2D = create(
                    |out| {
                        dxgi.GetResource(&ID3D11Texture2D::IID, out)
                            .map_or_else(|e| e.code(), |_| HRESULT(0))
                    },
                    "MF AVC D3D texture",
                )?;
                let index = dxgi
                    .GetSubresourceIndex()
                    .map_err(failed("MF AVC subresource"))?;
                flow.target
                    .stage_gpu(token, &texture, index, visible, color)?;
                flow.emit(token, visible.width, visible.height);
            }
        }
        Err("MF output did not drain")
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        // SAFETY: Flush old samples before releasing the manager and device.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
    }
}

/// Query the installed H.265 transform without submitting media. No GPU
/// profile or successful SetInputType is evidence of 4:4:4 output on its own.
#[cfg(test)]
pub(super) fn hevc_outputs(device: &ID3D11Device) -> Report<Vec<windows_core::GUID>> {
    let _com = Apartment::enter()?;
    let platform = Platform::open()?;
    // SAFETY: The device and MFT are owned by this dedicated test thread.
    unsafe {
        let mut reset = 0;
        let manager: IMFDXGIDeviceManager = create(
            |out| (platform.manager)(&mut reset, out),
            "MF probe manager",
        )?;
        manager
            .ResetDevice(device, reset)
            .map_err(failed("MF probe reset"))?;
        let transform: IMFTransform =
            CoCreateInstance(&CLSID_MSH265DecoderMFT, None, CLSCTX_INPROC_SERVER)
                .map_err(failed("Microsoft HEVC MFT unavailable"))?;
        if transform
            .GetAttributes()
            .ok()
            .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
            .unwrap_or(0)
            != 0
        {
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(failed("MF HEVC manager"))?;
        }
        let input: IMFMediaType = create(|out| (platform.media_type)(out), "MF HEVC probe type")?;
        input
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(failed("MF probe video"))?;
        input
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_HEVC)
            .map_err(failed("MF probe HEVC"))?;
        input
            .SetUINT64(&MF_MT_FRAME_SIZE, (3840u64 << 32) | 544)
            .map_err(failed("MF probe dimensions"))?;
        input
            .SetUINT64(&MF_MT_FRAME_RATE, (240u64 << 32) | 1)
            .map_err(failed("MF probe rate"))?;
        transform
            .SetInputType(0, &input, 0)
            .map_err(failed("MF HEVC input"))?;
        let mut subtypes = Vec::new();
        for index in 0..32 {
            let Ok(media) = transform.GetOutputAvailableType(0, index) else {
                break;
            };
            subtypes.push(
                media
                    .GetGUID(&MF_MT_SUBTYPE)
                    .map_err(failed("MF probe output"))?,
            );
        }
        let _ = transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        Ok(subtypes)
    }
}
