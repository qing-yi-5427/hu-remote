//! GPU readback is isolated to private-desktop QA.

use super::*;

impl Presenter {
    /// Explicit QA readback of one staged layer. Production presentation
    /// keeps the complete frame on the GPU, reading only optional cursor luma.
    pub(crate) fn staged_pixels(&self, token: i64) -> Vec<u8> {
        let t = self;
        let image = t.staged[&token];
        let width = usize::from(t.width).next_multiple_of(2);
        let rows = plane_rows(t.kind, image.rows);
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

impl NativePresenter {
    /// Compare 8-bit HEVC stripes without chroma subsampling or an RGB round trip.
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
        t.color = Some(color);
        t.staged.insert(token, frame);
        Ok(())
    }

    pub(crate) fn check_display_switch(&mut self) {
        self.target.check_display_switch(&mut self.perf);
    }

    pub(crate) fn staged_pixels(&self, token: i64) -> Vec<u8> {
        let mut out = self.target.staged_pixels(token);
        let width = usize::from(self.target.width).next_multiple_of(2);
        let image = self.target.staged[&token];
        if self.planar {
            // QA exposes canonical NV12 so both decoder paths use the
            // same byte-for-byte reference. Production never interleaves.
            let mut row = vec![0u8; width];
            for data in out[image.rows * width..].chunks_exact_mut(width) {
                row.copy_from_slice(data);
                for (i, pair) in data.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    *pair = [row[i], row[width / 2 + i]];
                }
            }
        }
        out
    }

    /// Render the uploaded OpenH264 planes, then temporarily upload the
    /// corresponding canonical NV12 rows and use the unmodified shader. All
    /// color conversion, chroma reconstruction and rounding must agree.
    pub(crate) fn check_planar_color(&self, token: i64, reference: &[u8]) {
        if !self.planar {
            return;
        }
        let t = &self.target;
        let frame = t.staged[&token];
        let width = u32::from(t.width).next_multiple_of(2);
        let rows = frame.rows as u32;
        let color = t.color.unwrap();
        let linear = color[0] == 12;
        let mut params = [0u32; 16];
        params[..8].copy_from_slice(&[
            rows,
            color[3].into(),
            color[2].into(),
            color[0].into(),
            color[1].into(),
            u32::from(linear),
            1f32.to_bits(),
            width,
        ]);
        params[8] = frame.layer as u32;
        params[12] = rows;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: rows,
            MipLevels: 1,
            ArraySize: 1,
            Format: if linear {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let staging = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..desc
        };
        // SAFETY: Private desktop test. Every resource uses the same device
        // and the QA worker restores shader, viewport and atlas before commit.
        unsafe {
            let context = &t.context;
            let device = context.GetDevice().unwrap();
            let texture = |description: &D3D11_TEXTURE2D_DESC| {
                let mut texture = None;
                device
                    .CreateTexture2D(description, None, Some(&mut texture))
                    .unwrap();
                texture.unwrap()
            };
            let output = texture(&desc);
            let readback = texture(&staging);
            let mut view = None;
            device
                .CreateRenderTargetView(&output, None, Some(&mut view))
                .unwrap();
            let view = view.unwrap();
            let mut planar = None;
            context.PSGetShader(&mut planar, None, None);
            let normal = compile(s!("color"), s!("ps_5_0")).unwrap();
            let mut shader = None;
            device
                .CreatePixelShader(blob_bytes(&normal), None, Some(&mut shader))
                .unwrap();
            let viewport = |w: u32, h: u32| D3D11_VIEWPORT {
                Width: w as f32,
                Height: h as f32,
                MaxDepth: 1.0,
                ..Default::default()
            };
            context.RSSetViewports(Some(&[viewport(width, rows)]));
            let draw = || {
                draw_picture(context, &t.constants, &params, &t.atlas.view, &view);
                context.OMSetRenderTargets(None, None);
                context.CopyResource(&readback, &output);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                context
                    .Map(&readback, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .unwrap();
                let pitch = mapped.RowPitch as usize;
                let length = width as usize * if linear { 8 } else { 4 };
                assert!(pitch >= length && !mapped.pData.is_null());
                let mut result = Vec::with_capacity(rows as usize * length);
                for y in 0..rows as usize {
                    result.extend_from_slice(slice::from_raw_parts(
                        mapped.pData.cast::<u8>().add(y * pitch),
                        length,
                    ));
                }
                context.Unmap(&readback, 0);
                result
            };
            let actual = draw();
            let upload = |data: &[u8]| {
                assert_eq!(data.len(), (width * rows / 2) as usize);
                let area = D3D11_BOX {
                    left: 0,
                    top: rows,
                    front: 0,
                    right: width,
                    bottom: rows + rows / 2,
                    back: 1,
                };
                context.UpdateSubresource(
                    &t.atlas.texture,
                    frame.layer as u32,
                    Some(&area),
                    data.as_ptr().cast(),
                    width,
                    0,
                );
            };
            let chroma = &reference[(width * rows) as usize..];
            upload(chroma);
            context.PSSetShader(shader.as_ref(), None);
            let expected = draw();
            let mut packed = vec![0u8; chroma.len()];
            for (src, dst) in chroma
                .chunks_exact(width as usize)
                .zip(packed.chunks_exact_mut(width as usize))
            {
                let (cb, cr) = dst.split_at_mut(width as usize / 2);
                for (i, uv) in src.as_chunks::<2>().0.iter().enumerate() {
                    cb[i] = uv[0];
                    cr[i] = uv[1];
                }
            }
            upload(&packed);
            context.PSSetShader(planar.as_ref(), None);
            context.RSSetViewports(Some(&[viewport(t.width.into(), t.height.into())]));
            assert_eq!(
                actual
                    .iter()
                    .zip(expected.iter())
                    .filter(|(a, b)| a != b)
                    .count(),
                0,
                "OpenH264 color conversion changed"
            );
        }
    }
}
