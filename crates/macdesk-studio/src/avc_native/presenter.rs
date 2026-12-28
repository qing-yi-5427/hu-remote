//! D3D11 input adapters for the shared native composition path.
//! This submodule lives under hevc::gpu to keep the atlas internals private.

use super::*;
use crate::native_video::{Position, VideoSurface};
use ard_core::hp_media::{AvcGeometry, StreamConfig};
use windows::Win32::Graphics::Direct3D::{D3D_SHADER_MACRO, D3D_SRV_DIMENSION_TEXTURE2D};

pub(crate) struct I420<'a> {
    pub width: u16,
    pub height: u16,
    pub planes: [&'a [u8]; 3],
    pub strides: [usize; 3],
}

pub(crate) struct NativePresenter {
    target: Presenter,
    conversion: Option<Pack>,
    planar: bool,
    perf: PerfTrace,
    _peer: PresentationLifetime,
    _surface: VideoSurface,
}

impl NativePresenter {
    pub(crate) fn new(
        surface: &VideoSurface,
        stream: StreamConfig,
        wide: bool,
        device: &ID3D11Device,
    ) -> Report<Self> {
        let video = stream.answer.video;
        let window = surface.window.clone();
        let peer = window.peer();
        let lifetime = peer.socket_lifetime();
        let binding = GpuTarget {
            kind: match stream.codec {
                ard_core::hp_media::VideoCodec::H264 => NativeFormat::Avc420,
                ard_core::hp_media::VideoCodec::Hevc => NativeFormat::Hevc444,
            },
            window,
            peer,
            width: video.width,
            height: video.height,
            stripes: video.stripes,
            wide,
        };
        let target = Presenter::with_device(binding, &mut ColdTrace::new(false), None, |_| {
            // SAFETY: The D3D11 device owns this immediate context and remains
            // on the generation's video worker.
            let context = unsafe { device.GetImmediateContext() }.map_err(|_| "AVC context")?;
            Ok((None, device.clone(), context))
        })?;
        Ok(Self {
            target,
            conversion: None,
            planar: false,
            perf: PerfTrace::new(true),
            _peer: lifetime,
            _surface: surface.clone(),
        })
    }

    pub(crate) fn place(&mut self, position: Option<&Position>) -> Report<bool> {
        let rounded_menu = position
            .and_then(|p| p.rounded_menu)
            .map(|(edges, radius)| RoundedExclusion::new(edges, radius))
            .transpose()?;
        self.target.place(
            position.map(|p| Placement {
                image: p.image,
                clip: p.clip,
                exclusions: p.exclusions.clone(),
                rounded_menu,
            }),
            &mut self.perf,
        )
    }

    #[cfg(feature = "qa")]
    pub(crate) fn mark_references(&mut self, range: std::ops::Range<u64>) -> bool {
        self.target.mark_references(range)
    }

    #[cfg(feature = "qa")]
    pub(crate) fn reference_only(&self, token: i64) -> bool {
        let reference = self.target.reference_only(token);
        debug_assert!(!reference || !self.target.staged.contains_key(&token));
        reference
    }

    pub(crate) fn release(&mut self, token: i64) {
        self.target.release(token);
    }

    pub(crate) fn commit(&mut self, rows: u16, stripes: &[(u8, i64)]) -> Report<()> {
        self.target.commit(rows, stripes, &mut self.perf)
    }

    pub(crate) fn pointer(
        &mut self,
        next: Option<&crate::native_video::LocalPointer>,
    ) -> Report<()> {
        self.target.pointer(next)
    }

    pub(crate) fn refresh_display(&mut self) -> Report<()> {
        self.target.check_output_mode(&mut self.perf)
    }

    pub(crate) fn sample(&mut self, x: u16, y: u16) {
        self.target.copy_cursor(x, y);
    }

    pub(crate) fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        out.clear();
        self.target.read_cursor(out);
        out.len() == CURSOR_SIDE * CURSOR_SIDE
    }

    pub(crate) fn wait<T>(&mut self, wait: impl FnOnce() -> T) -> T {
        self.perf.time(Phase::CommandIdle, wait)
    }

    pub(crate) fn batch(&mut self, count: usize) {
        self.perf.decode_batch(count);
    }

    /// Install the same color conversion and chroma filter, compiled for
    /// side-by-side planar chroma instead of an interleaved NV12 row. This
    /// avoids a full CPU copy of both chroma planes on the fallback path.
    fn enable_planar(&mut self) -> Report<()> {
        if self.planar {
            return Ok(());
        }
        let macros = [
            D3D_SHADER_MACRO {
                Name: s!("HU_PLANAR_420"),
                Definition: s!("1"),
            },
            D3D_SHADER_MACRO::default(),
        ];
        // SAFETY: Macro list is null-terminated, shader source is checked
        // in and immutable. The context retains the selected pixel shader.
        unsafe {
            let mut compiled = None;
            D3DCompile(
                SHADER.as_ptr().cast(),
                SHADER.len(),
                None,
                Some(macros.as_ptr()),
                None,
                s!("color"),
                s!("ps_5_0"),
                0,
                0,
                &mut compiled,
                None,
            )
            .map_err(|_| "AVC planar shader compilation")?;
            let shader = compiled.ok_or("missing AVC planar shader")?;
            let context = &self.target.context;
            let device = context.GetDevice().map_err(|_| "AVC planar D3D device")?;
            let mut pixel = None;
            device
                .CreatePixelShader(blob_bytes(&shader), None, Some(&mut pixel))
                .map_err(|_| "AVC planar shader")?;
            let pixel = pixel.ok_or("missing AVC planar pixel shader")?;
            context.PSSetShader(&pixel, None);
        }
        self.planar = true;
        Ok(())
    }

    pub(crate) fn stage_cpu(&mut self, token: i64, image: I420<'_>, color: [u8; 4]) -> Report<()> {
        self.enable_planar()?;
        let t = &mut self.target;
        let frame = t.reserve_layer(token, image.width, image.height, color)?;
        let width = usize::from(t.width).next_multiple_of(2);
        let height = frame.rows;
        if width > usize::from(image.width) || height & 1 != 0 {
            return Err("invalid I420 stripe geometry");
        }
        let [y, u, v] = image.planes;
        for (plane, stride, w, h) in [
            (y, image.strides[0], width, height),
            (u, image.strides[1], width / 2, height / 2),
            (v, image.strides[2], width / 2, height / 2),
        ] {
            if stride < w
                || stride > u32::MAX as usize
                || (h - 1)
                    .checked_mul(stride)
                    .and_then(|off| off.checked_add(w))
                    .is_none_or(|n| n > plane.len())
            {
                return Err("invalid OpenH264 strides");
            }
        }
        #[cfg(feature = "qa")]
        if t.reference_only(token) {
            return Ok(());
        }
        // SAFETY: Row and plane extents were checked above. UpdateSubresource
        // completes the input copy before returning to the OpenH264 caller.
        unsafe {
            for (data, pitch, left, top, right, bottom) in [
                (y, image.strides[0], 0, 0, width, height),
                (
                    u,
                    image.strides[1],
                    0,
                    height,
                    width / 2,
                    height + height / 2,
                ),
                (
                    v,
                    image.strides[2],
                    width / 2,
                    height,
                    width,
                    height + height / 2,
                ),
            ] {
                let area = D3D11_BOX {
                    left: left as u32,
                    top: top as u32,
                    front: 0,
                    right: right as u32,
                    bottom: bottom as u32,
                    back: 1,
                };
                t.context.UpdateSubresource(
                    &t.atlas.texture,
                    frame.layer as u32,
                    Some(&area),
                    data.as_ptr().cast(),
                    pitch as u32,
                    0,
                );
            }
        }
        t.color = Some(color);
        t.staged.insert(token, frame);
        Ok(())
    }

    /// Upload 8-bit HEVC stripes without chroma subsampling or an RGB round trip.
    pub(crate) fn stage_i444(
        &mut self,
        token: i64,
        size: (u16, u16),
        planes: [(&[u8], u32); 3],
        color: [u8; 4],
    ) -> Report<()> {
        let t = &mut self.target;
        if t.kind != NativeFormat::Hevc444 {
            return Err("expected HEVC stripe");
        }
        let frame = t.reserve_layer(token, size.0, size.1, color)?;
        let w = u32::from(t.width);
        let h = u32::from(size.1);
        for (i, (bytes, pitch)) in planes.into_iter().enumerate() {
            if pitch < w || u64::from(h - 1) * u64::from(pitch) + u64::from(w) > bytes.len() as u64
            {
                return Err("invalid HEVC plane");
            }
            #[cfg(feature = "qa")]
            if t.reference_only(token) {
                continue;
            }
            let area = D3D11_BOX {
                left: 0,
                top: i as u32 * h,
                front: 0,
                right: w,
                bottom: (i as u32 + 1) * h,
                back: 1,
            };
            // SAFETY: Extents checked above, immediate context copies all
            // required bytes before the caller can recycle the AVFrame.
            unsafe {
                t.context.UpdateSubresource(
                    &t.atlas.texture,
                    frame.layer as u32,
                    Some(&area),
                    bytes.as_ptr().cast(),
                    pitch,
                    0,
                );
            }
        }
        #[cfg(feature = "qa")]
        if t.reference_only(token) {
            return Ok(());
        }
        t.color = Some(color);
        t.staged.insert(token, frame);
        Ok(())
    }

    pub(crate) fn stage_gpu(
        &mut self,
        token: i64,
        texture: &ID3D11Texture2D,
        index: u32,
        visible: AvcGeometry,
        color: [u8; 4],
    ) -> Report<()> {
        let t = &mut self.target;
        let frame = t.reserve_layer(token, visible.width, visible.height, color)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: The caller pins the IMFSample and texture until this copy.
        unsafe {
            texture.GetDesc(&mut desc);
        }
        let width = u32::from(t.width).next_multiple_of(2);
        let height = u32::from(visible.height);
        if desc.Format != DXGI_FORMAT_NV12
            || desc.MipLevels != 1
            || index >= desc.ArraySize
            || desc.BindFlags & D3D11_BIND_DECODER.0 as u32 == 0
            || width > u32::from(visible.width)
            || width + u32::from(visible.left) > desc.Width
            || height + u32::from(visible.top) > desc.Height
            || desc.Width > 8192
            || desc.Height > 8192
            || desc.SampleDesc.Count != 1
        {
            return Err("unexpected AVC decoder surface");
        }
        #[cfg(feature = "qa")]
        if t.reference_only(token) {
            return Ok(());
        }
        let pack = match self.conversion.as_mut() {
            Some(existing) => existing,
            None => self.conversion.insert(Pack::new(t)?),
        };
        pack.store(t, texture, index, &desc, visible, frame.layer)?;
        t.color = Some(color);
        t.staged.insert(token, frame);
        Ok(())
    }
}

// D3D11 decoder-bound texture arrays cannot be sampled directly. Copy only
// the selected subresource into one reusable NV12 texture on the same device.
// Pack the planes losslessly with the existing full-screen vertex shader.
struct Transfer {
    size: (u32, u32),
    texture: ID3D11Texture2D,
    views: [Option<ID3D11ShaderResourceView>; 2],
}

impl Transfer {
    fn new(device: &ID3D11Device, size: (u32, u32)) -> Report<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        // SAFETY: The two views expose the corresponding NV12 planes. A
        // device lacking this capability falls back before any publication.
        unsafe {
            let mut texture = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|_| "AVC NV12 texture")?;
            let texture = texture.ok_or("missing AVC NV12 texture")?;
            let mut views = [None, None];
            for (view, format) in views
                .iter_mut()
                .zip([DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM])
            {
                let srv = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV {
                            MostDetailedMip: 0,
                            MipLevels: 1,
                        },
                    },
                };
                device
                    .CreateShaderResourceView(&texture, Some(&srv), Some(view))
                    .map_err(|_| "AVC NV12 view")?;
                if view.is_none() {
                    return Err("missing AVC NV12 view");
                }
            }
            Ok(Self {
                size,
                texture,
                views,
            })
        }
    }
}

struct Pack {
    device: ID3D11Device,
    shader: ID3D11PixelShader,
    color_shader: ID3D11PixelShader,
    transfer: Option<Transfer>,
    layers: Vec<Option<ID3D11RenderTargetView>>,
}

impl Pack {
    fn new(t: &Presenter) -> Report<Self> {
        const PACK: &[u8] = include_bytes!("pack.hlsl");
        let (mut compiled, mut shader, mut color_shader) = (None, None, None);
        // SAFETY: Fixed checked-in source, null-terminated shader identifiers,
        // and COM objects on the worker's device.
        unsafe {
            D3DCompile(
                PACK.as_ptr().cast(),
                PACK.len(),
                None,
                None,
                None,
                s!("pack_nv12"),
                s!("ps_5_0"),
                0,
                0,
                &mut compiled,
                None,
            )
            .map_err(|_| "AVC transfer shader compilation")?;
            let device = t.context.GetDevice().map_err(|_| "AVC D3D device")?;
            let bytes = compiled.ok_or("missing AVC transfer shader")?;
            device
                .CreatePixelShader(blob_bytes(&bytes), None, Some(&mut shader))
                .map_err(|_| "AVC transfer shader")?;
            t.context.PSGetShader(&mut color_shader, None, None);
            Ok(Self {
                device,
                shader: shader.ok_or("missing AVC shader")?,
                color_shader: color_shader.ok_or("missing AVC color conversion")?,
                transfer: None,
                layers: Vec::new(),
            })
        }
    }

    fn store(
        &mut self,
        t: &Presenter,
        texture: &ID3D11Texture2D,
        index: u32,
        desc: &D3D11_TEXTURE2D_DESC,
        visible: AvcGeometry,
        layer: usize,
    ) -> Report<()> {
        let width = u32::from(t.width).next_multiple_of(2);
        let height = u32::from(visible.height);
        let size = (desc.Width, desc.Height);
        if !self.transfer.as_ref().is_some_and(|a| a.size == size) {
            self.transfer = Some(Transfer::new(&self.device, size)?);
        }
        let transfer = self.transfer.as_ref().unwrap();
        if t.atlas.layers != self.layers.len() {
            // Atlas growth reallocated all slices.
            self.layers = vec![None; t.atlas.layers];
        }
        let view = self
            .layers
            .get_mut(layer)
            .ok_or("invalid AVC atlas slice")?;
        // SAFETY: Copy and draw use a single worker-owned context. The
        // decoder and transfer surfaces have matching dimensions. Unbind
        // both SRVs and the RTV before restoring the composition shader.
        unsafe {
            let source = texture.GetDevice().map_err(|_| "AVC surface owner")?;
            if source != self.device {
                return Err("cross-device AVC texture");
            }
            if view.is_none() {
                let rtv = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: DXGI_FORMAT_R8_UNORM,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2DArray: D3D11_TEX2D_ARRAY_RTV {
                            MipSlice: 0,
                            FirstArraySlice: layer as u32,
                            ArraySize: 1,
                        },
                    },
                };
                self.device
                    .CreateRenderTargetView(&t.atlas.texture, Some(&rtv), Some(view))
                    .map_err(|_| "AVC atlas target")?;
                if view.is_none() {
                    return Err("missing AVC atlas target");
                }
            }
            let context = &t.context;
            context.CopySubresourceRegion(&transfer.texture, 0, 0, 0, 0, texture, index, None);
            let mut constants = [0u32; 16];
            constants[..4].copy_from_slice(&[
                visible.left.into(),
                visible.top.into(),
                width,
                height,
            ]);
            context.UpdateSubresource(&t.constants, 0, None, constants.as_ptr().cast(), 0, 0);
            context.PSSetConstantBuffers(0, Some(&[Some(t.constants.clone())]));
            context.PSSetShader(&self.shader, None);
            context.PSSetShaderResources(0, Some(&transfer.views));
            context.OMSetRenderTargets(Some(slice::from_ref(view)), None);
            let viewport = |w: u32, h: u32| D3D11_VIEWPORT {
                Width: w as f32,
                Height: h as f32,
                MaxDepth: 1.0,
                ..Default::default()
            };
            context.RSSetViewports(Some(&[viewport(width, height + height / 2)]));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None, None]));
            context.OMSetRenderTargets(None, None);
            context.PSSetShader(&self.color_shader, None);
            context.RSSetViewports(Some(&[viewport(t.width.into(), t.height.into())]));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "readback.rs"]
mod readback;
