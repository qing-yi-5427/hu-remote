//! Exercise a live DirectComposition swap chain with synthetic pictures.
//! Keep the display's actual settings untouched and never read the desktop.

use super::*;

impl Presenter {
    /// Repeat the active draw without a Present. The constants and PS are
    /// exactly those installed by the preceding production render. Read
    /// a vertical strip spanning every source stripe in the private window.
    fn sampled_backbuffer(&self, wide: bool) -> Vec<u8> {
        const COLUMNS: usize = 64;
        assert!(self.width as usize >= COLUMNS);
        let bytes = COLUMNS * if wide { 8 } else { 4 };
        let height = self.height as usize;
        // SAFETY: No desktop duplication. We own this test swap chain, and
        // unbind and release all back-buffer references before resizing it.
        unsafe {
            let target = self.target.as_ref().unwrap();
            let context = &self.context;
            let frame: ID3D11Texture2D = self.chain.GetBuffer(0).unwrap();
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            frame.GetDesc(&mut desc);
            assert_eq!(desc.Format, output_format(wide));
            assert_eq!(
                (desc.Width, desc.Height),
                (self.width.into(), self.height.into())
            );
            let staging = D3D11_TEXTURE2D_DESC {
                Width: COLUMNS as u32,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            let mut readback = None;
            context
                .GetDevice()
                .unwrap()
                .CreateTexture2D(&staging, None, Some(&mut readback))
                .unwrap();
            let readback = readback.unwrap();
            context.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(self.atlas.view.clone())]));
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);
            let region = D3D11_BOX {
                right: COLUMNS as u32,
                bottom: self.height.into(),
                back: 1,
                ..Default::default()
            };
            context.CopySubresourceRegion(&readback, 0, 0, 0, 0, &frame, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&readback, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let pitch = mapped.RowPitch as usize;
            assert!(pitch >= bytes && !mapped.pData.is_null());
            let mut result = Vec::with_capacity(height * bytes);
            for row in 0..height {
                let ptr = mapped.pData.cast::<u8>().add(row * pitch);
                result.extend_from_slice(slice::from_raw_parts(ptr, bytes));
            }
            context.Unmap(&readback, 0);
            result
        }
    }

    pub(crate) fn check_display_switch(&mut self, perf: &mut PerfTrace) {
        assert_eq!(self.color_policy, display_color::Policy::FollowDisplay);
        assert!(self.stride.is_some() && self.regions_visible);
        let white = self.wide_white;
        let active = |p: &Self| p.active.map(|s| s.map(|f| (f.token, f.layer, f.rows)));
        let layers = active(self);
        let atlas = self.atlas.texture.as_raw();
        let chain = self.chain.as_raw();
        let mut sample = |next: Option<f32>| {
            self.apply_display(next, perf, true).unwrap();
            // SAFETY: Obtain a read-only count on this test worker.
            let count = unsafe { self.chain.GetLastPresentCount() }.unwrap();
            self.apply_display(next, perf, true).unwrap();
            assert_eq!(
                count,
                unsafe { self.chain.GetLastPresentCount() }.unwrap(),
                "unchanged white level must not submit another picture"
            );
            assert_eq!(self.wide_white, next);
            assert_eq!(self.chain.as_raw(), chain);
            assert_eq!(active(self), layers);
            assert_eq!(self.atlas.texture.as_raw(), atlas);
            self.sampled_backbuffer(next.is_some())
        };
        let sdr = sample(None);
        let wcg = sample(Some(1.0));
        let hdr = sample(Some(3.25));
        compare_fp16(&wcg, &hdr);
        assert!(sample(Some(1.0)) == wcg, "WCG did not round-trip");
        assert!(sample(None) == sdr, "SDR did not round-trip");
        let path = std::path::PathBuf::from(std::env::var_os("HU_QA_AVC_PATH").unwrap());
        if path.join("expected.cicp").is_file() {
            assert_eq!(self.kind, NativeFormat::Hevc444);
            let raw = self.color.unwrap();
            assert_eq!(
                raw.as_slice(),
                std::fs::read(path.join("expected.cicp")).unwrap()
            );
            // Write only generated test pixels from this private swap chain.
            // The Python harness pairs these with an otherwise identical
            // stream carrying the corresponding explicit HEVC VUI tags.
            for (name, bytes) in [("sdr", &sdr), ("wcg", &wcg), ("hdr", &hdr)] {
                std::fs::write(path.join(format!("{name}.sample")), bytes).unwrap();
            }
        }
        self.apply_display(white, perf, true).unwrap();
        eprintln!("display transitions verified, initial scRGB white={white:?}");
    }
}

fn compare_fp16(wcg: &[u8], hdr: &[u8]) {
    assert_eq!(wcg.len(), hdr.len());
    assert!(wcg.len().is_multiple_of(8));
    let mut lit = 0;
    for (before, after) in wcg.as_chunks::<8>().0.iter().zip(hdr.as_chunks::<8>().0) {
        let channel = |bytes: &[u8], i: usize| {
            super::tests::half(u16::from_le_bytes([bytes[i], bytes[i + 1]]))
        };
        assert_eq!((channel(before, 6), channel(after, 6)), (1.0, 1.0));
        for i in [0, 2, 4] {
            let expected = channel(before, i) * 3.25;
            let actual = channel(after, i);
            // Scaling two independently rounded FP16 samples permits
            // one half-ulp per rounding, including subnormals.
            let bound = expected.abs() * 0.000_98 + 1.3e-7;
            assert!((expected - actual).abs() <= bound, "{actual} vs {expected}");
            lit += usize::from(actual > 0.25);
        }
    }
    assert!(lit > 0, "unexpected black QA image");
}

impl WindowSurface {
    pub(crate) fn has_attached_video(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| s.root.attached.is_some())
    }
}
