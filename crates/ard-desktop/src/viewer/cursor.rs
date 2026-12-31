//! System shapes for relative mouse and trackpad mode. Render into a small
//! memory DIB using stock cursor resources. No screen or window DC is read.
use super::{Cursor, CursorImage, Pos2, Rect, Vec2, egui};
use macdesk_studio::native_video::LocalPointer;
use std::ptr::null_mut;
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

impl CursorImage {
    pub(super) fn bounds(&self, point: Pos2, scale: Vec2) -> Option<Rect> {
        let texture = self.texture.as_ref()?;
        Some(Rect::from_min_size(
            point - self.hotspot * scale,
            texture.size_vec2() * scale,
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
}

impl System {
    pub(super) fn get(&mut self, ctx: &egui::Context, icon: egui::CursorIcon) -> &CursorImage {
        let dpi = (96. * ctx.pixels_per_point()).round() as u32;
        if self
            .last
            .as_ref()
            .is_none_or(|(i, d, _)| *i != icon || *d != dpi)
        {
            let cursor = read(icon).unwrap_or_else(fallback);
            self.last = Some((icon, dpi, super::cursor_texture(ctx, cursor)));
        }
        &self.last.as_ref().unwrap().2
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
