//! Direct OpenH264 fallback for adapters without D3D11 AVC decode. Preserve
//! opaque timestamps and the v0.3.5 first-frame policy. Borrow the decoder's
//! output planes only through the synchronous D3D upload.

use std::{ptr, slice};

use openh264::decoder::Decoder;
use openh264_sys2::{SBufferInfo, dsFramePending, videoFormatI420};

use super::{Flow, Report};
use crate::hevc::gpu::avc::I420;

#[cfg(test)]
#[path = "threaded.rs"]
mod threaded;

pub(super) enum Software {
    Single(Decoder),
    #[cfg(test)]
    Workers(Box<threaded::Pool>),
}

impl Software {
    pub fn new() -> Report<Self> {
        #[cfg(test)]
        if let Ok(n) = std::env::var("HU_QA_AVC_WORKERS")
            && n != "0"
            && std::env::var_os("HU_QA_AVC_DESKTOP").is_some()
        {
            return threaded::Pool::open(n.parse().map_err(|_| "invalid worker count")?)
                .map(Box::new)
                .map(Self::Workers);
        }
        Decoder::new()
            .map(Self::Single)
            .map_err(|_| "OpenH264 initialization")
    }

    pub fn submit(&mut self, token: i64, bytes: &[u8], flow: &mut Flow) -> Report<()> {
        let first = !flow.started && flow.pending.len() == 1;
        let low_delay = flow
            .pending
            .get(&token)
            .is_some_and(|m| m.can_release_first);
        match self.receive(Some((token, bytes)), flow) {
            Ok(false) if first && low_delay && matches!(self, Self::Single(_)) => {
                self.receive(None, flow)?;
            }
            Err("OpenH264 decode") if first => {
                // Apple may begin with a non-IDR that lacks a usable reference.
                flow.skip(token)?;
            }
            Err(err) => return Err(err),
            _ => {}
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn finish_clip(&mut self, flow: &mut Flow) -> Report<()> {
        while !flow.pending.is_empty() && self.receive(None, flow)? {}
        Ok(())
    }

    fn receive(&mut self, input: Option<(i64, &[u8])>, flow: &mut Flow) -> Report<bool> {
        let mut planes = [ptr::null_mut(); 3];
        let mut info = SBufferInfo::default();
        let status = match (self, input) {
            #[cfg(test)]
            (Self::Workers(pool), input) => pool.receive(input, &mut planes, &mut info)?,
            (Self::Single(decoder), Some((token, bytes))) => {
                info.uiInBsTimeStamp = token as u64;
                let len = i32::try_from(bytes.len()).map_err(|_| "oversized AVC access unit")?;
                // SAFETY: OpenH264 owns this initialized context. Input and
                // output descriptors remain valid until the call returns.
                unsafe {
                    decoder.raw_api().decode_frame_no_delay(
                        bytes.as_ptr(),
                        len,
                        planes.as_mut_ptr(),
                        &mut info,
                    )
                }
            }
            (Self::Single(decoder), None) => {
                // SAFETY: Only the first implicit-order, low-delay picture
                // may be flushed before the next input.
                unsafe {
                    decoder
                        .raw_api()
                        .flush_frame(planes.as_mut_ptr(), &mut info)
                }
            }
        };
        if status != 0 && !(status == dsFramePending && info.iBufferStatus == 0) {
            return Err("OpenH264 decode");
        }
        if info.iBufferStatus == 0 {
            return Ok(false);
        }
        if info.iBufferStatus != 1 || info.pDst != planes {
            return Err("invalid OpenH264 output");
        }
        // SAFETY: iBufferStatus=1 denotes an initialized system buffer.
        let descriptor = unsafe { info.UsrData.sSystemBuffer };
        let token = i64::try_from(info.uiOutYuvTimeStamp).map_err(|_| "invalid AVC timestamp")?;
        let width = u16::try_from(descriptor.iWidth).map_err(|_| "invalid I420 width")?;
        let height = u16::try_from(descriptor.iHeight).map_err(|_| "invalid I420 height")?;
        if descriptor.iFormat != videoFormatI420
            || width == 0
            || height == 0
            || (width | height) & 1 != 0
            || usize::from(width) * usize::from(height) > 8_388_608
        {
            return Err("unsupported OpenH264 picture");
        }
        let mut image = I420 {
            width,
            height,
            planes: [&[]; 3],
            strides: [0; 3],
        };
        for (n, ptr) in planes.into_iter().enumerate() {
            let chroma = usize::from(n != 0);
            let stride =
                usize::try_from(descriptor.iStride[chroma]).map_err(|_| "invalid I420 stride")?;
            let w = usize::from(width) >> chroma;
            let h = usize::from(height) >> chroma;
            let len = (h - 1)
                .checked_mul(stride)
                .and_then(|x| x.checked_add(w))
                .filter(|&len| len <= isize::MAX as usize)
                .ok_or("invalid I420 length")?;
            if ptr.is_null() || stride < w {
                return Err("missing OpenH264 plane");
            }
            // SAFETY: DecodeFrameNoDelay or FlushFrame has returned a ready
            // picture. Slices end on the last visible byte and are uploaded
            // before OpenH264 may reuse these planes.
            image.planes[n] = unsafe { slice::from_raw_parts(ptr, len) };
            image.strides[n] = stride;
        }
        flow.cpu(token, image)?;
        Ok(true)
    }
}
