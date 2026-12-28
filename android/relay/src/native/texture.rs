//! Upload damaged rectangles directly from the shared framebuffer on the
//! GLSurfaceView render thread. No Java pixel arrays or full-frame swizzles.
//! A 16K multi-display desktop may be larger than GL_MAX_TEXTURE_SIZE.

use ard_core::Rect;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tile {
    index: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Upload {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    start: usize,
    end: usize,
}

fn tiles(width: usize, height: usize, limit: usize) -> impl Iterator<Item = Tile> {
    (0..height).step_by(limit).flat_map(move |y| {
        (0..width).step_by(limit).map(move |x| Tile {
            index: y / limit * width.div_ceil(limit) + x / limit,
            x,
            y,
            width: (width - x).min(limit),
            height: (height - y).min(limit),
        })
    })
}

impl Tile {
    fn intersect(self, damage: Rect, row: usize) -> Option<Upload> {
        let x = self.x.max(damage.x.into());
        let y = self.y.max(damage.y.into());
        let r = (self.x + self.width).min(damage.x as usize + damage.width as usize);
        let b = (self.y + self.height).min(damage.y as usize + damage.height as usize);
        if r <= x || b <= y {
            return None;
        }
        Some(Upload {
            x: x - self.x,
            y: y - self.y,
            width: r - x,
            height: b - y,
            start: (y * row + x) * 4,
            end: ((b - 1) * row + r) * 4,
        })
    }
}

#[cfg(target_os = "android")]
mod gl {
    use super::*;
    use crate::native::{connection, jni_result};
    use jni::{
        JNIEnv,
        objects::{JIntArray, JObject},
        sys::{jboolean, jint, jlong},
    };
    use std::ffi::c_void;

    const TEXTURE: u32 = 0x0de1;
    const ROW_LENGTH: u32 = 0x0cf2;
    const RGBA: u32 = 0x1908;
    const U8: u32 = 0x1401;
    const LINEAR: i32 = 0x2601;
    const CLAMP: i32 = 0x812f;
    const MIN_FILTER: u32 = 0x2801;
    const MAG_FILTER: u32 = 0x2800;
    const WRAP_S: u32 = 0x2802;
    const WRAP_T: u32 = 0x2803;

    #[link(name = "GLESv2")]
    unsafe extern "C" {
        fn glBindTexture(target: u32, texture: u32);
        fn glTexParameteri(target: u32, pname: u32, value: i32);
        fn glPixelStorei(pname: u32, param: i32);
        fn glTexImage2D(
            target: u32,
            level: i32,
            internal: i32,
            w: i32,
            h: i32,
            border: i32,
            format: u32,
            kind: u32,
            data: *const c_void,
        );
        fn glTexSubImage2D(
            target: u32,
            level: i32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            format: u32,
            kind: u32,
            data: *const c_void,
        );
        fn glGetError() -> u32;
    }

    fn upload(
        frame: &ard_core::Frame,
        limit: usize,
        names: &[i32],
        full: bool,
        stride: bool,
    ) -> bool {
        let (width, height) = (frame.width as usize, frame.height as usize);
        if width == 0
            || height == 0
            || width > 16384
            || height > 16384
            || frame.bgra.len() != width * height * 4
            || width.div_ceil(limit) * height.div_ceil(limit) > names.len()
        {
            return false;
        }
        let all = [Rect {
            x: 0,
            y: 0,
            width: frame.width,
            height: frame.height,
        }];
        let changes = if full { &all[..] } else { &frame.damage[..] };
        // SAFETY: invoked only from the owner GL thread with its own context
        // and no pixel unpack buffer bound. All ranges intersect the checked
        // frame above, the stride equals its row width, and ES copies the data
        // before returning. No GL call retains a pointer into the mailbox.
        unsafe {
            if stride {
                glPixelStorei(ROW_LENGTH, width as i32)
            }
            for tile in tiles(width, height, limit) {
                let mut bound = false;
                for &damage in changes {
                    let Some(area) = tile.intersect(damage, width) else {
                        continue;
                    };
                    if !bound {
                        glBindTexture(TEXTURE, names[tile.index] as u32);
                        bound = true;
                    }
                    let pixels = &frame.bgra[area.start..area.end];
                    let w = area.width as i32;
                    let h = area.height as i32;
                    if full {
                        glTexParameteri(TEXTURE, MIN_FILTER, LINEAR);
                        glTexParameteri(TEXTURE, MAG_FILTER, LINEAR);
                        glTexParameteri(TEXTURE, WRAP_S, CLAMP);
                        glTexParameteri(TEXTURE, WRAP_T, CLAMP);
                        // Allocate and initialize in one call on the direct path.
                        let direct = stride || width == area.width;
                        let data = if direct {
                            pixels.as_ptr().cast()
                        } else {
                            std::ptr::null()
                        };
                        glTexImage2D(TEXTURE, 0, RGBA as i32, w, h, 0, RGBA, U8, data);
                        if direct {
                            continue;
                        }
                    }
                    let (x, y) = (area.x as i32, area.y as i32);
                    if stride || width == area.width {
                        glTexSubImage2D(TEXTURE, 0, x, y, w, h, RGBA, U8, pixels.as_ptr().cast());
                    } else {
                        // GLES2 without EXT_unpack_subimage: no intermediate
                        // buffers and no accidental upload of neighboring rows.
                        for (line, chunk) in pixels.chunks(width * 4).enumerate() {
                            glTexSubImage2D(
                                TEXTURE,
                                0,
                                x,
                                y + line as i32,
                                w,
                                1,
                                RGBA,
                                U8,
                                chunk.as_ptr().cast(),
                            );
                        }
                    }
                }
            }
            if stride {
                glPixelStorei(ROW_LENGTH, 0)
            }
            glGetError() == 0
        }
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_top_qyvega_hu_SessionNative_upload(
        env: JNIEnv,
        _: JObject,
        id: jlong,
        epoch: jint,
        textures: JIntArray,
        limit: jint,
        stride: jboolean,
        previous: jlong,
    ) -> jlong {
        jni_result(env, "Desktop texture upload failed", |env| {
            let Some(conn) = connection(id, epoch) else {
                return Ok(0);
            };
            let Some(frame) = conn.control.take_frame() else {
                return Ok(0);
            };
            let size = (i64::from(frame.width) << 16) | i64::from(frame.height);
            let mut names = [0; 64];
            let ok = (2048..=16384).contains(&limit)
                && env.get_int_array_region(&textures, 0, &mut names).is_ok()
                && upload(
                    &frame,
                    limit as usize,
                    &names,
                    size != previous,
                    stride != 0,
                );
            conn.control.recycle_frame(frame);
            Ok(if ok { size } else { -1 })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_damage_at_tile_boundary_uploads_only_the_changed_pixels() {
        let damage = Rect {
            x: 2045,
            y: 2047,
            width: 5,
            height: 4,
        };
        let touched: Vec<_> = tiles(3840, 2160, 2048)
            .filter_map(|tile| {
                let u = tile.intersect(damage, 3840)?;
                assert!(u.end <= 3840 * 2160 * 4 && u.end > u.start);
                assert_eq!(u.end - u.start, ((u.height - 1) * 3840 + u.width) * 4);
                Some((tile.index, u.width, u.height))
            })
            .collect();
        assert_eq!(touched, [(0, 3, 1), (1, 2, 1), (2, 3, 3), (3, 2, 3)]);
    }

    #[test]
    fn full_frame_coverage_and_last_pixel_across_oversized_desktops() {
        for (w, h) in [
            (1920, 1080),
            (3840, 2160),
            (7679, 2161),
            (16384, 2048),
            (2048, 16384),
        ] {
            for limit in [2048, 4096, 8192, 16384] {
                let mut pixels = 0;
                let mut end = 0;
                for (index, t) in tiles(w, h, limit).enumerate() {
                    assert_eq!(t.index, index);
                    assert!(index < 64);
                    let all = t
                        .intersect(
                            Rect {
                                x: 0,
                                y: 0,
                                width: w as u16,
                                height: h as u16,
                            },
                            w,
                        )
                        .unwrap();
                    pixels += all.width * all.height;
                    end = end.max(all.end);
                }
                assert_eq!(pixels, w * h);
                assert_eq!(end, w * h * 4);
            }
        }
    }
}
