//! The GPU owner is one dedicated worker per window. The only objects sent to
//! other threads are the window binding, encoded access units and statistics.
//! Surface handles are local and cannot outlive the decoder that staged them.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use ard_core::hp_media::{StreamConfig, VideoCodec, VideoPicture};

use super::{Decoder, GpuTarget, NATIVE_DECODE_BATCH, NativeFormat, PictureOutput, Report, gpu};

#[path = "pointer.rs"]
mod pointer;
pub use pointer::{LocalPointer, PointerImage};

pub const BATCH: usize = NATIVE_DECODE_BATCH;

fn format(codec: VideoCodec) -> NativeFormat {
    match codec {
        VideoCodec::Hevc => NativeFormat::Hevc444,
        VideoCodec::H264 => NativeFormat::Avc420,
    }
}

/// Run this on a probe thread or in the dedicated probe process. Creating a
/// temporary CUDA context on a thread with a live decoder would displace it.
pub fn supported(codec: VideoCodec) -> bool {
    super::probe_available(format(codec))
}

/// Coordinates in physical client pixels, all rectangles are x, y, width, height.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub image: [i32; 4],
    pub clip: [i32; 4],
    pub exclusions: Vec<[i32; 4]>,
    /// Left/top/right/bottom edges and corner radius in client pixels.
    pub rounded_menu: Option<([i32; 4], i32)>,
}

impl Position {
    pub fn full(width: i32, height: i32) -> Self {
        let bounds = [0, 0, width, height];
        Self {
            image: bounds,
            clip: bounds,
            exclusions: Vec::new(),
            rounded_menu: None,
        }
    }
}

pub(crate) struct Release(pub(crate) RefCell<Vec<i64>>);

/// An uncommitted GPU texture layer. Late callbacks, queue supersession and
/// decode failures all release the staging slot on the owning GPU thread.
pub struct Layer {
    pub(crate) token: i64,
    pub(crate) owner: Rc<Release>,
}

impl Drop for Layer {
    fn drop(&mut self) {
        if self.token != 0 {
            self.owner.0.borrow_mut().push(self.token);
        }
    }
}

pub enum Output {
    Frame {
        don: u64,
        width: u32,
        height: u32,
        layer: Layer,
    },
    Reference {
        don: u64,
    },
}

/// One binding per HWND. A second generation can replace the old composition
/// root only once the first complete frame has been staged and authorized.
#[derive(Clone)]
pub struct VideoSurface {
    pub(crate) window: Arc<gpu::WindowSurface>,
    _lifetime: Arc<gpu::PresentationLifetime>,
}

impl VideoSurface {
    pub fn new(hwnd: isize) -> Report<Self> {
        if hwnd == 0 {
            return Err("missing video window");
        }
        let window = gpu::WindowSurface::for_native(hwnd);
        let lifetime = window.begin_media().ok_or("video window lifetime")?;
        Ok(Self {
            window,
            _lifetime: Arc::new(lifetime),
        })
    }

    pub fn revoke(&self) {
        self.window.navigating();
    }
}

pub struct GpuDecoder {
    owner: Rc<Release>,
    decoder: Decoder,
    stream: StreamConfig,
    _peer: gpu::PresentationLifetime,
    _surface: VideoSurface,
}

impl GpuDecoder {
    pub fn new(surface: &VideoSurface, stream: StreamConfig, wide: bool) -> Report<Self> {
        let video = stream.answer.video;
        let kind = format(stream.codec);
        let target = GpuTarget::new(
            surface.window.clone(),
            video.width,
            video.height,
            video.stripes,
            wide,
            kind,
        )
        .ok_or("unsupported NVDEC dimensions")?;
        let peer = target.peer.socket_lifetime();
        let decoder = Decoder::new(
            kind,
            #[cfg(feature = "legacy")]
            None,
            #[cfg(feature = "legacy")]
            None,
            Some(target),
        )
        .ok_or("NVDEC or Direct3D interop unavailable")?;
        Ok(Self {
            owner: Rc::new(Release(RefCell::new(Vec::with_capacity(BATCH)))),
            decoder,
            stream,
            _peer: peer,
            _surface: surface.clone(),
        })
    }

    /// Only an unused decoder created on this worker for generation zero
    /// may take the first negotiated stream. Never reuse a parser across
    /// streams, even with identical dimensions.
    pub(crate) fn activate(mut self, stream: StreamConfig) -> Option<Self> {
        let initial = self.stream;
        let before = initial.answer.video;
        let video = stream.answer.video;
        if initial.generation != 0
            || stream.generation == 0
            || initial.codec != stream.codec
            || before.width != video.width
            || before.height != video.height
            || before.stripes != video.stripes
            || self.decoder.last_gpu_token != 0
        {
            return None;
        }
        self.stream = stream;
        Some(self)
    }

    fn collect(&mut self) {
        let gpu = self.decoder.flow.gpu.as_mut().expect("GPU decoder");
        for token in self.owner.0.borrow_mut().drain(..) {
            gpu.release(token);
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn mark_references(&mut self, range: std::ops::Range<u64>) -> bool {
        self.decoder
            .flow
            .gpu
            .as_mut()
            .is_some_and(|target| target.mark_references(range))
    }

    /// Parse at most one batch already waiting on the worker. No time is
    /// spent waiting for another stripe, and no encoded packet is copied.
    pub fn decode(&mut self, pictures: &[VideoPicture]) -> Report<()> {
        if pictures.is_empty() || pictures.len() > BATCH || !self.decoder.flow.staged.is_empty() {
            return Err("invalid native decode batch");
        }
        self.collect();
        for picture in pictures {
            let token = i64::try_from(picture.don)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or("invalid native DON")?;
            let data = &picture.data;
            if picture.generation != self.stream.generation
                || picture.codec != self.stream.codec
                || picture.stripe >= self.stream.answer.video.stripes
                || data.len() > u32::MAX as usize
                || !data.starts_with(&[0, 0, 1]) && !data.starts_with(&[0, 0, 0, 1])
            {
                return Err("incorrect native stream or access unit");
            }
            self.decoder
                .submit_unit(token, PictureOutput::Pixels, data)?;
        }
        let flow = &mut self.decoder.flow;
        flow.flush_outputs(flow.deferred_outputs.len())?;
        flow.gpu_perf.decode_batch(pictures.len());
        Ok(())
    }

    /// Keep the D3D surface and current CUDA context, but never reuse a
    /// decoder or parser after NVDEC reported a damaged reference. The
    /// caller must wait for an independent, complete desktop before decode.
    pub(crate) fn restart_damaged(&mut self) -> Report<bool> {
        let flow = &mut self.decoder.flow;
        let gpu = flow.gpu.as_mut().expect("GPU decoder");
        if !std::mem::take(&mut gpu.damaged) {
            return Ok(false);
        }
        // Earlier outputs in this batch never became Layer handles. Only
        // release their reserved slots. The committed atlas stays visible.
        for staged in flow.staged.drain(..) {
            gpu.release(staged.token);
        }
        flow.deferred_outputs.clear();
        flow.pending.clear();
        flow.pictures.fill(None);
        flow.geometry = None;
        flow.surface_count = 0;
        // SAFETY: Parse and all callbacks returned and the last mapping was
        // released. Both handles belong exclusively to this playback thread.
        let parser = std::mem::replace(&mut self.decoder.parser, std::ptr::null_mut());
        unsafe { super::check((flow.driver.destroy_parser)(parser), "reset NVDEC parser")? };
        let decoder = std::mem::replace(&mut flow.decoder, std::ptr::null_mut());
        unsafe {
            super::check(
                (flow.driver.destroy_decoder)(decoder),
                "reset NVDEC decoder",
            )?
        };
        self.decoder.create_parser()?;
        Ok(true)
    }

    pub fn next_output(&mut self) -> Option<Output> {
        let staged = self.decoder.flow.staged.pop_front()?;
        let don = (staged.token - 1) as u64;
        Some(match staged.geometry {
            None => Output::Reference { don },
            Some(geometry) => Output::Frame {
                don,
                width: geometry.width.into(),
                height: geometry.height.into(),
                layer: Layer {
                    token: staged.token,
                    owner: self.owner.clone(),
                },
            },
        })
    }

    pub fn commit(&mut self, rows: u32, stripes: &mut [(u8, Layer)]) -> Report<()> {
        let stride = u16::try_from(rows).map_err(|_| "invalid stripe height")?;
        let mut entries = [(0, 0); super::MAX_STRIPES];
        if stripes.is_empty() || stripes.len() > entries.len() {
            return Err("invalid stripe count");
        }
        for (entry, (index, layer)) in entries.iter_mut().zip(stripes.iter()) {
            if layer.token == 0 || !Rc::ptr_eq(&layer.owner, &self.owner) {
                return Err("stale or repeated GPU layer");
            }
            *entry = (*index, layer.token);
        }
        self.collect();
        let flow = &mut self.decoder.flow;
        flow.gpu.as_mut().expect("GPU decoder").commit(
            stride,
            &entries[..stripes.len()],
            &mut flow.gpu_perf,
        )?;
        for (_, layer) in stripes {
            layer.token = 0;
        }
        Ok(())
    }

    pub fn wait<T>(&mut self, wait: impl FnOnce() -> T) -> T {
        self.decoder
            .flow
            .gpu_perf
            .time(gpu::Phase::CommandIdle, wait)
    }

    pub fn place(&mut self, position: Option<&Position>) -> Report<bool> {
        let placement = position.map(gpu::Placement::try_from).transpose()?;
        let flow = &mut self.decoder.flow;
        flow.gpu
            .as_mut()
            .expect("GPU decoder")
            .place(placement, &mut flow.gpu_perf)
    }

    pub(crate) fn freeze(&mut self) -> Report<Option<gpu::Still>> {
        self.decoder
            .flow
            .gpu
            .as_mut()
            .expect("GPU decoder")
            .freeze()
    }

    pub(crate) fn pointer(&mut self, next: Option<&LocalPointer>) -> Report<()> {
        self.decoder
            .flow
            .gpu
            .as_mut()
            .expect("GPU decoder")
            .pointer(next)
    }

    pub(crate) fn refresh_display(&mut self) -> Report<()> {
        let flow = &mut self.decoder.flow;
        flow.gpu
            .as_mut()
            .expect("GPU decoder")
            .check_output_mode(&mut flow.gpu_perf)
    }

    pub fn sample(&mut self, x: u16, y: u16) {
        self.decoder
            .flow
            .gpu
            .as_mut()
            .expect("GPU decoder")
            .copy_cursor(x, y);
    }

    pub fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        out.clear();
        self.decoder
            .flow
            .gpu
            .as_mut()
            .expect("GPU decoder")
            .read_cursor(out);
        out.len() == 64 * 64
    }
}

#[cfg(test)]
impl GpuDecoder {
    pub(crate) fn present_count(&self) -> u32 {
        self.decoder.flow.gpu.as_ref().unwrap().present_count()
    }

    pub(crate) fn check_display_switch(&mut self) {
        let flow = &mut self.decoder.flow;
        flow.gpu
            .as_mut()
            .unwrap()
            .check_display_switch(&mut flow.gpu_perf);
    }

    pub(crate) fn staged_pixels(&self, token: i64) -> Vec<u8> {
        self.decoder.flow.gpu.as_ref().unwrap().staged_pixels(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_uncommitted_layers_return_to_the_owner() {
        let owner = Rc::new(Release(RefCell::new(Vec::new())));
        let layer = |token| Layer {
            token,
            owner: owner.clone(),
        };
        let mut committed = layer(3);
        committed.token = 0;
        drop([layer(1), committed, layer(2)]);
        assert_eq!(*owner.0.borrow(), [1, 2]);
    }
}
