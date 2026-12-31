//! Pointer sizing and system shapes for relative mouse and trackpad mode. Render into a small
//! memory DIB using stock cursor resources. No screen or window DC is read.
use super::{Cursor, CursorImage, Pos2, Rect, Vec2, egui};
use macdesk_studio::native_video::LocalPointer;
use std::ptr::null_mut;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

impl CursorImage {
    // Rasterize once per physical size. Keep the original for zoom and DPI
    // changes so neither renderer repeatedly interpolates the same outline.
    pub(super) fn prepare(&mut self, ctx: &egui::Context, scale: Vec2, dpi: f32) {
        let Some(rect) = self.bounds(Pos2::ZERO, scale) else {
            return;
        };
        let size = (rect.size() * dpi)
            .round()
            .clamp(Vec2::splat(1.), Vec2::splat(256.));
        let (w, h) = (size.x as u16, size.y as u16);
        if self.texture.as_ref().is_some_and(|t| t.size_vec2() == size) {
            return;
        }
        let mut raster = self.source.clone();
        if (w, h) != (raster.width, raster.height) {
            // Filter premultiplied channels to keep transparent padding
            // from bleeding into light edges. BGRA order is preserved.
            for [b, g, r, a] in raster.bgra.as_chunks_mut::<4>().0 {
                for c in [b, g, r] {
                    *c = ((u16::from(*c) * u16::from(*a) + 127) / 255) as u8;
                }
            }
            let image =
                image::RgbaImage::from_raw(raster.width.into(), raster.height.into(), raster.bgra)
                    .unwrap();
            raster.bgra = image::imageops::resize(
                &image,
                w.into(),
                h.into(),
                image::imageops::FilterType::Lanczos3,
            )
            .into_raw();
            for [b, g, r, a] in raster.bgra.as_chunks_mut::<4>().0 {
                if *a != 0 {
                    let alpha = u16::from(*a);
                    for c in [b, g, r] {
                        *c = ((u16::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
                    }
                }
            }
            raster.width = w;
            raster.height = h;
        }
        let next = super::cursor_texture(ctx, raster, self.minimum_scale);
        self.texture = next.texture;
        self.bitmap = next.bitmap;
    }

    pub(super) fn bounds(&self, point: Pos2, scale: Vec2) -> Option<Rect> {
        self.texture.as_ref()?;
        // A scaled desktop can be much smaller than its source. Keep the
        // pointer legible, using the same transform for its tip and image.
        let scale = scale.max(Vec2::splat(self.minimum_scale));
        Some(Rect::from_min_size(
            point - self.hotspot * scale,
            Vec2::new(self.source.width.into(), self.source.height.into()) * scale,
        ))
    }

    pub(super) fn overlay(&self, point: Pos2, scale: Vec2, dpi: f32) -> Option<LocalPointer> {
        let rect = self.bounds(point, scale)?;
        self.bitmap.as_ref()?.place([
            (rect.min.x * dpi).round() as i32,
            (rect.min.y * dpi).round() as i32,
            (rect.width() * dpi).round().max(1.) as i32,
            (rect.height() * dpi).round().max(1.) as i32,
        ])
    }
}

#[derive(Default)]
pub(super) struct System {
    last: Option<(egui::CursorIcon, u32, CursorImage)>,
    arrow_points: Option<f32>,
}

// LoadCursorW returns a system-DPI resource. egui paints in logical points
// and the presentation layer applies the current monitor DPI exactly once.
fn system_scale() -> f32 {
    // SAFETY: queries the effective system DPI, without changing awareness.
    96. / unsafe { GetDpiForSystem() }.max(96) as f32
}

// Measure solid pixels, excluding the padding and shadow of a cursor atlas.
// Ignore the empty outline around a Retina image. Do this only on shape changes.
fn span(cursor: &Cursor) -> f32 {
    let mut lo = [cursor.width, cursor.height];
    let mut hi = [0, 0];
    if cursor.width != 0 && cursor.height != 0 {
        for (y, row) in cursor
            .bgra
            .chunks_exact(usize::from(cursor.width) * 4)
            .enumerate()
        {
            for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
                if pixel[3] >= 128 {
                    lo[0] = lo[0].min(x as u16);
                    lo[1] = lo[1].min(y as u16);
                    hi[0] = hi[0].max(x as u16 + 1);
                    hi[1] = hi[1].max(y as u16 + 1);
                }
            }
        }
    }
    f32::from(hi[0].saturating_sub(lo[0]).max(hi[1].saturating_sub(lo[1])))
}

impl System {
    pub(super) fn remote(&mut self, ctx: &egui::Context, cursor: Cursor) -> CursorImage {
        let minimum_scale = if cursor.width == 0 || cursor.height == 0 {
            0.
        } else {
            let arrow = *self.arrow_points.get_or_insert_with(|| {
                read(egui::CursorIcon::Default)
                    .map(|c| span(&c) * system_scale())
                    .filter(|&size| size > 0.)
                    .unwrap_or(20.)
            });
            // Bound the enlargement of deliberately small dots. The atlas can
            // have much more padding than content, even at standard density.
            arrow / span(&cursor).max(12.)
        };
        super::cursor_texture(ctx, cursor, minimum_scale)
    }

    pub(super) fn get(&mut self, ctx: &egui::Context, icon: egui::CursorIcon) -> &mut CursorImage {
        let dpi = (96. * ctx.pixels_per_point()).round() as u32;
        if self
            .last
            .as_ref()
            .is_none_or(|(i, d, _)| *i != icon || *d != dpi)
        {
            let (cursor, scale) = match read(icon) {
                Some(cursor) => (cursor, system_scale()),
                None => (fallback(), 1.),
            };
            self.last = Some((icon, dpi, super::cursor_texture(ctx, cursor, scale)));
        }
        &mut self.last.as_mut().unwrap().2
    }
}

fn stock(icon: egui::CursorIcon) -> *const u16 {
    use egui::CursorIcon::*;
    match icon {
        Text => IDC_IBEAM,
        Crosshair => IDC_CROSS,
        PointingHand | Grab | Grabbing => IDC_HAND,
        Wait => IDC_WAIT,
        Help => IDC_HELP,
        NotAllowed => IDC_NO,
        Move => IDC_SIZEALL,
        ResizeHorizontal => IDC_SIZEWE,
        ResizeVertical => IDC_SIZENS,
        _ => IDC_ARROW,
    }
}

fn fallback() -> Cursor {
    let mut bgra = vec![0; 16 * 20 * 4];
    for y in 0_usize..16 {
        for x in 0..=y * 2 / 3 {
            let color = if x == 0 || x == y * 2 / 3 || y == 15 {
                255
            } else {
                0
            };
            let i = 4 * (16 * y + x);
            bgra[i..i + 4].copy_from_slice(&[color, color, color, 255]);
        }
    }
    Cursor {
        width: 16,
        height: 20,
        hotspot_x: 0,
        hotspot_y: 0,
        bgra,
    }
}

fn read(icon: egui::CursorIcon) -> Option<Cursor> {
    // SAFETY: The shared cursor is owned by USER32. GetIconInfo returns two
    // caller-owned bitmaps, released even for unsupported cursor dimensions.
    let (handle, w, h, hot) = unsafe {
        let handle = LoadCursorW(null_mut(), stock(icon));
        let mut info = ICONINFO::default();
        if handle.is_null() || GetIconInfo(handle, &mut info) == 0 {
            return None;
        }
        let mono = info.hbmColor.is_null();
        let source = if mono { info.hbmMask } else { info.hbmColor };
        let mut bitmap = BITMAP::default();
        let got = GetObjectW(source, size_of::<BITMAP>() as i32, (&raw mut bitmap).cast());
        for image in [info.hbmMask, info.hbmColor] {
            if !image.is_null() {
                DeleteObject(image);
            }
        }
        if got == 0 {
            return None;
        }
        (
            handle,
            bitmap.bmWidth,
            bitmap.bmHeight / if mono { 2 } else { 1 },
            (info.xHotspot, info.yHotspot),
        )
    };
    if !(1..=256).contains(&w) || !(1..=256).contains(&h) {
        return None;
    }
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let len = (w * h * 4) as usize;
    // SAFETY: 32-bit top-down rows are naturally DWORD-aligned. The selected
    // bitmap is restored before freeing the DIB. GdiFlush orders each draw
    // before the bounded CPU read. No pointer to the DIB escapes this block.
    let (black, white) = unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut bits = null_mut();
        let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let result = if !dib.is_null() && !bits.is_null() {
            let old = SelectObject(dc, dib);
            if old.is_null() || old as isize == -1 {
                None
            } else {
                let draw = |color| {
                    std::ptr::write_bytes(bits.cast::<u8>(), color, len);
                    let ok = DrawIconEx(dc, 0, 0, handle, w, h, 0, null_mut(), DI_NORMAL);
                    let flushed = GdiFlush();
                    (ok != 0 && flushed != 0)
                        .then(|| std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec())
                };
                let samples = draw(0).zip(draw(255));
                SelectObject(dc, old);
                samples
            }
        } else {
            None
        };
        if !dib.is_null() {
            DeleteObject(dib);
        }
        DeleteDC(dc);
        result
    }?;
    let mut bgra = black;
    restore_alpha(&mut bgra, &white, w as usize);
    if bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        return None;
    }
    Some(Cursor {
        width: w as u16,
        height: h as u16,
        hotspot_x: hot.0.min(w as u32 - 1) as u16,
        hotspot_y: hot.1.min(h as u32 - 1) as u16,
        bgra,
    })
}

fn restore_alpha(black: &mut [u8], white: &[u8], width: usize) {
    let pixels = black.as_chunks_mut::<4>().0;
    let mut invert = Vec::new();
    for (i, (bgra, light)) in pixels.iter_mut().zip(white.as_chunks::<4>().0).enumerate() {
        // Monochrome XOR cursors invert the desktop. Keep these legible on
        // both backgrounds with a white stroke and black outline.
        if light[0] < bgra[0] {
            invert.push(i);
            *bgra = [255; 4];
            continue;
        }
        let alpha = 255 - (light[0] - bgra[0]);
        bgra[3] = alpha;
        if alpha > 0 {
            let a = u32::from(alpha);
            for c in &mut bgra[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    for i in invert {
        for j in [i.wrapping_sub(1), i + 1, i.wrapping_sub(width), i + width] {
            if i.abs_diff(j) == 1 && j / width != i / width {
                continue;
            }
            if let Some(color) = pixels.get_mut(j)
                && color[3] == 0
            {
                *color = [0, 0, 0, 255];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitted_desktop_preserves_local_pointer_size_and_click_tip_in_both_renderers() {
        let ctx = egui::Context::default();
        let mut system = System {
            arrow_points: Some(20.),
            ..Default::default()
        };
        for (density, side) in [(1u16, 32u16), (2, 64), (1, 64)] {
            let mut bgra = vec![0; usize::from(side).pow(2) * 4];
            for y in 6 * density..26 * density {
                for x in 4 * density..16 * density {
                    bgra[usize::from(y * side + x) * 4 + 3] = 255;
                }
            }
            bgra[3] = 20; // faint shadow in the padding
            let mut image = system.remote(
                &ctx,
                Cursor {
                    width: side,
                    height: side,
                    bgra,
                    hotspot_x: 4 * density,
                    hotspot_y: 6 * density,
                },
            );
            let point = egui::pos2(100., 80.);
            for dpi in [1., 1.5, 2.] {
                // A 4K desktop fitted into a 1920 x 1080 physical window.
                let fit = Vec2::splat(0.5 / dpi);
                image.prepare(&ctx, fit, dpi);
                let expected_px = f32::from(side / density) * dpi;
                assert_eq!(
                    image.texture.as_ref().unwrap().size_vec2(),
                    Vec2::splat(expected_px)
                );
                let cached = image.bitmap.clone().unwrap();
                image.prepare(&ctx, fit, dpi);
                assert!(std::sync::Arc::ptr_eq(
                    &cached,
                    image.bitmap.as_ref().unwrap()
                ));
                let bounds = image.bounds(point, fit).unwrap();
                assert_eq!(bounds.min, egui::pos2(96., 74.));
                let extent = f32::from(side / density);
                assert_eq!(bounds.size(), Vec2::splat(extent));
                assert_eq!(
                    image.overlay(point, fit, dpi),
                    image
                        .bitmap
                        .as_ref()
                        .unwrap()
                        .place([96., 74., extent, extent].map(|v| (v * dpi) as i32))
                );
            }
            let zoom = Vec2::splat(2.);
            let bounds = image.bounds(point, zoom).unwrap();
            assert_eq!(bounds.width(), f32::from(side) * 2.);
            assert_eq!(bounds.min + image.hotspot * zoom, point);
        }
    }

    #[test]
    fn system_shapes_have_transparency_hotspots_and_nonempty_content() {
        for id in 0..=11 {
            let c = read(super::super::standard_cursor(id)).unwrap();
            assert!(c.hotspot_x < c.width && c.hotspot_y < c.height);
            let px = c.bgra.as_chunks::<4>().0;
            assert!(px.iter().any(|px| px[3] != 0));
            assert!(px.iter().any(|px| px[3] == 0));
        }
    }

    #[test]
    fn restore_half_alpha_and_inverted_ibeam_without_crossing_rows() {
        let mut black = [0, 0, 0, 0, 255, 255, 255, 0, 0, 0, 0, 0, 128, 0, 64, 0];
        let white = [
            255, 255, 255, 0, 0, 0, 0, 0, 255, 255, 255, 0, 255, 127, 191, 0,
        ];
        restore_alpha(&mut black, &white, 2);
        assert_eq!(
            black,
            [
                0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 255, 0, 128, 128
            ]
        );
    }
}
