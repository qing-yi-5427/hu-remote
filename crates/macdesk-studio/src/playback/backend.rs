//! Decoder and presentation stay on the same thread. Selecting a local
//! decoder never renegotiates resolution, stripes, or chroma.
use super::{Layer, Output, Position, Result, StreamConfig, VideoPicture, VideoSurface};
use crate::{avc_native::AvcDecoder, native_video::GpuDecoder};
use ard_core::{hp_cursor::Readback, hp_media::VideoCodec};

pub(super) enum Backend {
    Nvdec(Box<GpuDecoder>),
    Direct(Box<AvcDecoder>),
}

impl Backend {
    pub fn open(
        surface: &VideoSurface,
        stream: StreamConfig,
        wide: bool,
        nvdec: bool,
    ) -> Result<Self> {
        match stream.codec {
            VideoCodec::Hevc => {
                let original = if nvdec {
                    match GpuDecoder::new(surface, stream, wide) {
                        Ok(decoder) => return Ok(Self::Nvdec(Box::new(decoder))),
                        Err(reason) => reason,
                    }
                } else {
                    "HEVC 4:4:4 requires NVDEC"
                };
                // The codec was already negotiated. Never promote software
                // support to the hardware probe that controls Auto mode.
                match AvcDecoder::hevc(surface, stream, wide) {
                    Ok(decoder) => Ok(Self::Direct(Box::new(decoder))),
                    Err(_reason) => {
                        #[cfg(any(test, feature = "qa"))]
                        eprintln!("HEVC compatibility decoder unavailable: {_reason}");
                        Err(original)
                    }
                }
            }
            VideoCodec::H264 => {
                if nvdec
                    && stream.answer.video.stripes == 4
                    && let Ok(gpu) = GpuDecoder::new(surface, stream, wide)
                {
                    return Ok(Self::Nvdec(Box::new(gpu)));
                }
                AvcDecoder::new(surface, stream, wide)
                    .map(|decoder| Self::Direct(Box::new(decoder)))
            }
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Nvdec(_) => "nvdec-d3d11",
            Self::Direct(gpu) => gpu.backend(),
        }
    }

    #[cfg(feature = "qa")]
    pub fn mark_references(&mut self, range: std::ops::Range<u64>) -> bool {
        match self {
            Self::Nvdec(gpu) => gpu.mark_references(range),
            Self::Direct(gpu) => gpu.mark_references(range),
        }
    }

    pub fn decode(&mut self, pictures: &[VideoPicture]) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.decode(pictures),
            Self::Direct(gpu) => gpu.decode(pictures),
        }
    }

    pub fn next_output(&mut self) -> Option<Output> {
        match self {
            Self::Nvdec(gpu) => gpu.next_output(),
            Self::Direct(gpu) => gpu.next_output(),
        }
    }

    pub fn commit(&mut self, rows: u32, stripes: &mut [(u8, Layer)]) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.commit(rows, stripes),
            Self::Direct(gpu) => gpu.commit(rows, stripes),
        }
    }

    pub fn place(&mut self, position: Option<&Position>) -> Result<bool> {
        match self {
            Self::Nvdec(gpu) => gpu.place(position),
            Self::Direct(gpu) => gpu.place(position),
        }
    }

    pub fn freeze(&mut self) -> Result<Option<crate::hevc::gpu::Still>> {
        match self {
            Self::Nvdec(gpu) => gpu.freeze(),
            Self::Direct(gpu) => gpu.freeze(),
        }
    }

    pub fn refresh_display(&mut self) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.refresh_display(),
            Self::Direct(gpu) => gpu.refresh_display(),
        }
    }

    pub fn pointer(&mut self, next: Option<&crate::native_video::LocalPointer>) -> Result<()> {
        match self {
            Self::Nvdec(gpu) => gpu.pointer(next),
            Self::Direct(gpu) => gpu.pointer(next),
        }
    }

    pub fn wait<T>(&mut self, wait: impl FnOnce() -> T) -> T {
        match self {
            Self::Nvdec(gpu) => gpu.wait(wait),
            Self::Direct(gpu) => gpu.wait(wait),
        }
    }
}

impl Readback for Backend {
    fn sample(&mut self, x: u16, y: u16) {
        match self {
            Self::Nvdec(gpu) => gpu.sample(x, y),
            Self::Direct(gpu) => gpu.sample(x, y),
        }
    }

    fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        match self {
            Self::Nvdec(gpu) => gpu.luma(out),
            Self::Direct(gpu) => gpu.luma(out),
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "private window, synthetic codec configuration, explicit DLL selection"]
fn private_hevc_route() {
    use crate::{avc_native::tests::Window, native_video::supported};
    let win = Window::new();
    let surface = VideoSurface::new(win.0 as isize).unwrap();
    let mut config = StreamConfig {
        generation: 1,
        codec: VideoCodec::Hevc,
        ..Default::default()
    };
    config.answer.video.width = 3840;
    config.answer.video.height = 2160;
    config.answer.video.stripes = 4;
    let expected = std::env::var("HU_QA_AVC_HEVC").as_deref() == Ok("1");
    let hardware = supported(VideoCodec::Hevc);
    let software = crate::avc_native::hevc_software_supported();
    assert_eq!(expected, software);
    for enabled in [false, true] {
        let result = Backend::open(&surface, config, true, enabled);
        let selected = result.as_ref().ok().map(Backend::name);
        eprintln!(
            "hevc hardware={hardware} software={software} allow_nvdec={enabled} selected={selected:?}"
        );
        if hardware && enabled {
            assert_eq!(selected, Some("nvdec-d3d11"));
        } else if software {
            assert_eq!(selected, Some("ffmpeg-hevc444-d3d11"));
        } else {
            assert!(result.is_err());
        }
    }
}
