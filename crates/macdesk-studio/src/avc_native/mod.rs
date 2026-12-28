//! Native AVC decode and presentation. This path needs no CUDA, socket,
//! browser or clipboard. The GPU worker owns all decoder and D3D11 objects.

mod foundation;
mod graphics;
mod hevc_compat;
mod software;

use ard_core::hp_media::{AvcColor, AvcMetadata, StreamConfig, VideoCodec, VideoPicture};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;

use crate::{
    hevc::gpu::avc::{I420, NativePresenter},
    native_video::{BATCH, Layer, Output, Position, Release, VideoSurface},
};

type Report<T> = Result<T, &'static str>;
const MAX_PENDING: usize = 64;
// A High profile POC 0 stream can use all sixteen reference slots.
// In-box H.264 can emit its first DXGI output only on submission 17.
const MAX_STARTUP_PICTURES: usize = 16;
const MAX_STARTUP_BYTES: usize = 8 << 20;

/// Probe only the optional software decoder and D3D11 presentation.
/// This is a separate, opt-in capability. Never use it to enable Auto
/// HEVC or report hardware decoding support.
pub fn hevc_software_supported() -> bool {
    hevc_compat::available() && graphics::device(None, false, false).is_ok()
}

pub fn supported() -> bool {
    graphics::choose().is_ok() && software::Software::new().is_ok()
}

/// Keep metadata keyed by decoder token, independent of callback order.
struct Flow {
    owner: Rc<Release>,
    target: NativePresenter,
    ready: VecDeque<Output>,
    pending: BTreeMap<i64, AvcMetadata>,
    metadata: AvcColor,
    started: bool,
}

impl Flow {
    fn collect(&mut self) {
        for token in self.owner.0.borrow_mut().drain(..) {
            self.target.release(token);
        }
    }

    fn color(&self, token: i64) -> Report<[u8; 4]> {
        let info = self.pending.get(&token).ok_or("unknown AVC output token")?;
        Ok(match info.color {
            Some(c) => [c.primaries, c.transfer, c.matrix, u8::from(c.full_range)],
            None => [1, 1, 1, 0],
        })
    }

    fn emit(&mut self, token: i64, width: u16, height: u16) {
        self.pending.remove(&token);
        self.started = true;
        #[cfg(feature = "qa")]
        if self.target.reference_only(token) {
            self.ready.push_back(Output::Reference {
                don: (token - 1) as u64,
            });
            return;
        }
        self.ready.push_back(Output::Frame {
            don: (token - 1) as u64,
            width: width.into(),
            height: height.into(),
            layer: Layer {
                token,
                owner: self.owner.clone(),
            },
        });
    }

    fn cpu(&mut self, token: i64, image: I420<'_>) -> Report<()> {
        let color = self.color(token)?;
        let (width, height) = (image.width, image.height);
        self.target.stage_cpu(token, image, color)?;
        self.emit(token, width, height);
        Ok(())
    }

    fn skip(&mut self, token: i64) -> Report<()> {
        self.pending
            .remove(&token)
            .ok_or("unknown skipped AVC token")?;
        self.ready.push_back(Output::Reference {
            don: (token - 1) as u64,
        });
        Ok(())
    }
}

enum Engine {
    Hardware(Box<foundation::Hardware>),
    Software(software::Software),
    Hevc(hevc_compat::Decoder),
}

impl Engine {
    fn open(device: &ID3D11Device, stripes: u8, video: bool) -> Report<Self> {
        if video {
            match foundation::Hardware::new(device, stripes) {
                Ok(hardware) => return Ok(Self::Hardware(Box::new(hardware))),
                Err(_reason) => {
                    #[cfg(any(test, feature = "qa"))]
                    eprintln!("AVC fallback on startup: {_reason}");
                }
            }
        }
        Ok(Self::Software(software::Software::new()?))
    }
}

pub struct AvcDecoder {
    stream: StreamConfig,
    flow: Flow,
    engine: Engine,
    startup: Vec<(i64, Vec<u8>)>,
    warp: bool,
}

impl AvcDecoder {
    pub fn new(surface: &VideoSurface, stream: StreamConfig, wide: bool) -> Report<Self> {
        let (device, video, warp) = graphics::choose()?;
        // QA can compare the software route on the same rendering adapter.
        #[cfg(feature = "qa")]
        let video = video && std::env::var("HU_QA_AVC_SOFTWARE").as_deref() != Ok("1");
        Self::with_device(surface, stream, wide, device, video, warp)
    }

    fn with_device(
        surface: &VideoSurface,
        stream: StreamConfig,
        wide: bool,
        device: ID3D11Device,
        video: bool,
        warp: bool,
    ) -> Report<Self> {
        if stream.codec != VideoCodec::H264 || stream.generation == 0 {
            return Err("invalid AVC stream");
        }
        let target = NativePresenter::new(surface, stream, wide, &device)?;
        let engine = Engine::open(&device, stream.answer.video.stripes, video)?;
        Ok(Self::with_engine(stream, target, engine, warp))
    }

    fn with_engine(
        stream: StreamConfig,
        target: NativePresenter,
        engine: Engine,
        warp: bool,
    ) -> Self {
        Self {
            stream,
            flow: Flow {
                owner: Rc::new(Release(RefCell::new(Vec::with_capacity(BATCH)))),
                target,
                ready: VecDeque::with_capacity(BATCH),
                pending: BTreeMap::new(),
                metadata: AvcColor::default(),
                started: false,
            },
            engine,
            startup: Vec::new(),
            warp,
        }
    }

    #[cfg(all(test, feature = "qa"))]
    pub(crate) fn staged_pixels(&self, token: i64) -> Vec<u8> {
        self.flow.target.staged_pixels(token)
    }

    #[cfg(feature = "qa")]
    pub(crate) fn mark_references(&mut self, range: std::ops::Range<u64>) -> bool {
        self.flow.started && self.flow.target.mark_references(range)
    }

    pub fn backend(&self) -> &'static str {
        match self.engine {
            Engine::Hardware(_) => "mf-d3d11",
            Engine::Hevc(_) => "ffmpeg-hevc444-d3d11",
            Engine::Software(_) if self.warp => "openh264-warp",
            Engine::Software(_) => "openh264-d3d11",
        }
    }

    fn submit(&mut self, token: i64, pic: &VideoPicture) -> Report<()> {
        let hardware = match &mut self.engine {
            Engine::Software(sw) => return sw.submit(token, &pic.data, &mut self.flow),
            Engine::Hardware(hw) => hw,
            Engine::Hevc(sw) => return sw.submit(token, &pic.data, &mut self.flow),
        };
        let result = hardware.submit(token, &pic.data, pic.random_access, &mut self.flow);
        if self.flow.started {
            self.startup.clear();
            return result;
        }

        // Some drivers advertise DXVA before inspecting the SPS and then
        // silently switch to system memory. Keep only the bounded compressed
        // startup prefix until we confirm a GPU surface. Never replay output.
        let bytes = self
            .startup
            .iter()
            .map(|(_, data)| data.len())
            .sum::<usize>();
        if result.is_ok()
            && self.startup.len() < MAX_STARTUP_PICTURES
            && pic.data.len() <= MAX_STARTUP_BYTES - bytes
        {
            self.startup.push((token, pic.data.clone()));
            return Ok(());
        }
        #[cfg(any(test, feature = "qa"))]
        eprintln!("AVC fallback before first output: {result:?}");
        let mut sw = software::Software::new()?;
        // Restore the precise first-picture and reference handling that
        // software-only startup would have seen, including skip semantics.
        let mut metadata = std::mem::take(&mut self.flow.pending);
        for (old, bytes) in self.startup.drain(..) {
            let meta = metadata.remove(&old).ok_or("missing AVC replay metadata")?;
            self.flow.pending.insert(old, meta);
            sw.submit(old, &bytes, &mut self.flow)?;
        }
        let meta = metadata
            .remove(&token)
            .ok_or("missing AVC input metadata")?;
        self.flow.pending.insert(token, meta);
        sw.submit(token, &pic.data, &mut self.flow)?;
        self.engine = Engine::Software(sw);
        Ok(())
    }

    pub fn decode(&mut self, pictures: &[VideoPicture]) -> Report<()> {
        if pictures.is_empty() || pictures.len() > BATCH || !self.flow.ready.is_empty() {
            return Err("invalid AVC decode batch");
        }
        self.flow.collect();
        for pic in pictures {
            if pic.generation != self.stream.generation
                || pic.codec != self.stream.codec
                || pic.stripe >= self.stream.answer.video.stripes
                || pic.data.len() > i32::MAX as usize
                || (!pic.data.starts_with(&[0, 0, 1]) && !pic.data.starts_with(&[0, 0, 0, 1]))
            {
                return Err("incorrect AVC stream or access unit");
            }
            let token = i64::try_from(pic.don)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or("invalid AVC DON")?;
            let meta = if pic.codec == VideoCodec::H264 {
                self.flow
                    .metadata
                    .metadata_for_picture(&pic.data)
                    .unwrap_or_default()
            } else {
                AvcMetadata::default()
            };
            if self.flow.pending.len() >= MAX_PENDING
                || self.flow.pending.insert(token, meta).is_some()
            {
                return Err("AVC decoder pending queue exhausted");
            }
            self.submit(token, pic)?;
        }
        self.flow.target.batch(pictures.len());
        Ok(())
    }

    pub fn next_output(&mut self) -> Option<Output> {
        self.flow.ready.pop_front()
    }

    pub fn commit(&mut self, rows: u32, stripes: &mut [(u8, Layer)]) -> Report<()> {
        let rows = u16::try_from(rows).map_err(|_| "invalid AVC stripe height")?;
        let mut entries = [(0, 0); 4];
        if stripes.is_empty() || stripes.len() > entries.len() {
            return Err("invalid AVC stripe count");
        }
        for (entry, (stripe, layer)) in entries.iter_mut().zip(stripes.iter()) {
            if layer.token == 0 || !Rc::ptr_eq(&layer.owner, &self.flow.owner) {
                return Err("stale or repeated AVC layer");
            }
            *entry = (*stripe, layer.token);
        }
        self.flow.collect();
        self.flow.target.commit(rows, &entries[..stripes.len()])?;
        for (_, layer) in stripes {
            layer.token = 0;
        }
        Ok(())
    }

    pub fn wait<T>(&mut self, wait: impl FnOnce() -> T) -> T {
        self.flow.target.wait(wait)
    }
    pub fn place(&mut self, position: Option<&Position>) -> Report<bool> {
        self.flow.target.place(position)
    }
    pub(crate) fn freeze(&mut self) -> Report<Option<crate::hevc::gpu::Still>> {
        self.flow.target.freeze()
    }

    pub(crate) fn pointer(
        &mut self,
        next: Option<&crate::native_video::LocalPointer>,
    ) -> Report<()> {
        self.flow.target.pointer(next)
    }

    pub(crate) fn refresh_display(&mut self) -> Report<()> {
        self.flow.target.refresh_display()
    }

    pub fn sample(&mut self, x: u16, y: u16) {
        self.flow.target.sample(x, y);
    }
    pub fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        self.flow.target.luma(out)
    }
}

#[cfg(test)]
pub(crate) mod tests;
