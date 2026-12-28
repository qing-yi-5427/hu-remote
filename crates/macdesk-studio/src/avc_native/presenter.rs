//! D3D11 input adapters for the shared native composition path.
//! This submodule lives under hevc::gpu to keep the atlas internals private.

use super::*;
use crate::native_video::{Position, VideoSurface};
use ard_core::hp_media::{AvcGeometry, StreamConfig};
use windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D;

pub(crate) struct I420<'a> {
    pub width: u16,
    pub height: u16,
    pub planes: [&'a [u8]; 3],
    pub strides: [usize; 3],
}

pub(crate) struct NativePresenter {
    target: Presenter,
    conversion: Option<Pack>,
    uv: Vec<u8>,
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
            kind: NativeFormat::Avc420,
            window,
            peer,
            width: video.width,
            height: video.height,
            stripes: video.stripes,
            wide,
        };
        let target = Presenter::with_device(binding, &mut ColdTrace::new(false), None, || {
            // SAFETY: The D3D11 device owns this immediate context and remains
            // on the generation's video worker.
            let context = unsafe { device.GetImmediateContext() }.map_err(|_| "AVC context")?;
            Ok((None, device.clone(), context))
        })?;
        Ok(Self {
            target,
            conversion: None,
            uv: Vec::new(),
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

    pub(crate) fn release(&mut self, token: i64) {
        self.target.release(token);
    }

    pub(crate) fn commit(&mut self, rows: u16, stripes: &[(u8, i64)]) -> Report<()> {
        self.target.commit(rows, stripes, &mut self.perf)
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

    pub(crate) fn stage_cpu(&mut self, token: i64, image: I420<'_>, color: [u8; 4]) -> Report<()> {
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
        self.uv.resize(width * height / 2, 0);
        for (row, dst) in self.uv.chunks_exact_mut(width).enumerate() {
            let a = &u[row * image.strides[1]..][..width / 2];
            let b = &v[row * image.strides[2]..][..width / 2];
            for ((pair, a), b) in dst.as_chunks_mut::<2>().0.iter_mut().zip(a).zip(b) {
                *pair = [*a, *b];
            }
        }
        // SAFETY: Row and plane extents were checked above. UpdateSubresource
        // completes the input copy before returning to the OpenH264 caller.
        unsafe {
            for (data, pitch, top, bottom) in [
                (y, image.strides[0], 0, height),
                (self.uv.as_slice(), width, height, height + height / 2),
            ] {
                let area = D3D11_BOX {
                    left: 0,
                    top: top as u32,
                    front: 0,
                    right: width as u32,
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
impl NativePresenter {
    /// Explicit QA readback of one staged layer. Production presentation
    /// keeps the complete frame on the GPU, reading only optional cursor luma.
    pub(crate) fn staged_pixels(&self, token: i64) -> Vec<u8> {
        let t = &self.target;
        let image = t.staged[&token];
        let width = usize::from(t.width).next_multiple_of(2);
        let rows = image.rows * 3 / 2;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width as u32,
            Height: rows as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        // SAFETY: Test-owned staging texture. The mapped slice is copied and
        // released on the immediate context before either resource drops.
        unsafe {
            let device = t.context.GetDevice().unwrap();
            let mut texture = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .unwrap();
            let staging = texture.unwrap();
            let source = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width as u32,
                bottom: rows as u32,
                back: 1,
            };
            t.context.CopySubresourceRegion(
                &staging,
                0,
                0,
                0,
                0,
                &t.atlas.texture,
                image.layer as u32,
                Some(&source),
            );
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            t.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let pitch = mapped.RowPitch as usize;
            assert!(pitch >= width && !mapped.pData.is_null());
            let mut out = Vec::with_capacity(width * rows);
            for row in 0..rows {
                out.extend_from_slice(slice::from_raw_parts(
                    mapped.pData.cast::<u8>().add(row * pitch),
                    width,
                ));
            }
            t.context.Unmap(&staging, 0);
            out
        }
    }
}
