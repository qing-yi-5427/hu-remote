//! Decoder and presentation stay on the same thread. An AVC fallback changes
//! the decoder only. It never renegotiates resolution, stripes, or chroma.
use super::{Layer, Output, Position, Result, StreamConfig, VideoPicture, VideoSurface};
use crate::{avc_native::AvcDecoder, native_video::GpuDecoder};
use ard_core::{hp_cursor::Readback, hp_media::VideoCodec};

pub(super) enum Backend {
    Nvdec(Box<GpuDecoder>),
    Avc(Box<AvcDecoder>),
}

impl Backend {
    pub fn open(
        surface: &VideoSurface,
        stream: StreamConfig,
        wide: bool,
        nvdec: bool,
    ) -> Result<Self> {
        match stream.codec {
            VideoCodec::Hevc if !nvdec => Err("HEVC 4:4:4 requires NVDEC"),
            VideoCodec::Hevc => {
                GpuDecoder::new(surface, stream, wide).map(|decoder| Self::Nvdec(Box::new(decoder)))
            }
            VideoCodec::H264 => {
                if nvdec
                    && stream.answer.video.stripes == 4
                    && let Ok(gpu) = GpuDecoder::new(surface, stream, wide)
                {
                    return Ok(Self::Nvdec(Box::new(gpu)));
                }
                AvcDecoder::new(surface, stream, wide).map(|decoder| Self::Avc(Box::new(decoder)))
            }
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Nvdec(_) => "nvdec-d3d11",
            Self::Avc(gpu) => gpu.backend(),
        }
    }

    pub fn decode(&mut self, pictures: &[VideoPicture]) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.decode(pictures),
            Self::Avc(gpu) => gpu.decode(pictures),
        }
    }

    pub fn next_output(&mut self) -> Option<Output> {
        match self {
            Self::Nvdec(gpu) => gpu.next_output(),
            Self::Avc(gpu) => gpu.next_output(),
        }
    }

    pub fn commit(&mut self, rows: u32, stripes: &mut [(u8, Layer)]) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.commit(rows, stripes),
            Self::Avc(gpu) => gpu.commit(rows, stripes),
        }
    }

    pub fn place(&mut self, position: Option<&Position>) -> Result<bool> {
        match self {
            Self::Nvdec(gpu) => gpu.place(position),
            Self::Avc(gpu) => gpu.place(position),
        }
    }

    pub fn refresh_display(&mut self) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.refresh_display(),
            Self::Avc(gpu) => gpu.refresh_display(),
        }
    }

    pub fn pointer(&mut self, next: Option<&crate::native_video::LocalPointer>) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.pointer(next),
            Self::Avc(gpu) => gpu.pointer(next),
        }
    }

    pub fn wait<T>(&mut self, wait: impl FnOnce() -> T) -> T {
        match self {
            Self::Nvdec(gpu) => gpu.wait(wait),
            Self::Avc(gpu) => gpu.wait(wait),
        }
    }
}

impl Readback for Backend {
    fn sample(&mut self, x: u16, y: u16) {
        match self {
            Self::Nvdec(gpu) => gpu.sample(x, y),
            Self::Avc(gpu) => gpu.sample(x, y),
        }
    }

    fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        match self {
            Self::Nvdec(gpu) => gpu.luma(out),
            Self::Avc(gpu) => gpu.luma(out),
        }
    }
}
