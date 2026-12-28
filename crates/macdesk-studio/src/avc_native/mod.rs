//! Native AVC decode and presentation. This path needs no CUDA, socket,
//! browser or clipboard. The GPU worker owns all decoder and D3D11 objects.

mod graphics;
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

pub struct AvcDecoder {
    stream: StreamConfig,
    flow: Flow,
    software: software::Software,
    warp: bool,
}

impl AvcDecoder {
    pub fn new(surface: &VideoSurface, stream: StreamConfig, wide: bool) -> Report<Self> {
        let (device, video, warp) = graphics::choose()?;
        Self::with_device(surface, stream, wide, device, video, warp)
    }

    fn with_device(
        surface: &VideoSurface,
        stream: StreamConfig,
        wide: bool,
        device: ID3D11Device,
        _video: bool,
        warp: bool,
    ) -> Report<Self> {
        if stream.codec != VideoCodec::H264 || stream.generation == 0 {
            return Err("invalid AVC stream");
        }
        let target = NativePresenter::new(surface, stream, wide, &device)?;
        Ok(Self {
            stream,
            flow: Flow {
                owner: Rc::new(Release(RefCell::new(Vec::with_capacity(BATCH)))),
                target,
                ready: VecDeque::with_capacity(BATCH),
                pending: BTreeMap::new(),
                metadata: AvcColor::default(),
                started: false,
            },
            software: software::Software::new()?,
            warp,
        })
    }

    pub fn backend(&self) -> &'static str {
        if self.warp {
            "openh264-warp"
        } else {
            "openh264-d3d11"
        }
    }

    pub fn decode(&mut self, pictures: &[VideoPicture]) -> Report<()> {
        if pictures.is_empty() || pictures.len() > BATCH || !self.flow.ready.is_empty() {
            return Err("invalid AVC decode batch");
        }
        self.flow.collect();
        for pic in pictures {
            if pic.generation != self.stream.generation
                || pic.codec != VideoCodec::H264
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
            let meta = self
                .flow
                .metadata
                .metadata_for_picture(&pic.data)
                .unwrap_or_default();
            if self.flow.pending.len() >= MAX_PENDING
                || self.flow.pending.insert(token, meta).is_some()
            {
                return Err("AVC decoder pending queue exhausted");
            }
            self.software.submit(token, &pic.data, &mut self.flow)?;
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
    pub fn sample(&mut self, x: u16, y: u16) {
        self.flow.target.sample(x, y);
    }
    pub fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        self.flow.target.luma(out)
    }
}

#[cfg(test)]
mod tests;
