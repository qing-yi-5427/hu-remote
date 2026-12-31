//! Small monochrome Mac pointer atlases lose their borders when enlarged.
//! Only redraw a known silhouette after checking the incoming pixels.
use super::{Cursor, Vec2};
use eframe::egui::vec2;

const ARROW: &[(f32, f32)] = &[
    (5., 5.),
    (13.8, 14.),
    (10.2, 14.),
    (12.25, 18.7),
    (10.5, 19.5),
    (8.4, 14.7),
    (5., 17.5),
];
const CORNER: &[(f32, f32)] = &[(4.6, 4.6), (11., 6.7), (6.7, 11.)];
const VERTICAL: &[(f32, f32)] = &[(9., 5.), (12., 11.), (6., 11.)];
const HORIZONTAL: &[(f32, f32)] = &[(3., 9.), (9., 6.), (9., 12.)];

struct Shape {
    vertices: &'static [(f32, f32)],
    mirror: bool,
    pair: bool,
}

impl Shape {
    // Signed distance to the nearest edge. The second resize tip is
    // rotated about the click point, without rounding either tip.
    fn distance(&self, mut p: Vec2, size: Vec2) -> f32 {
        if self.mirror {
            p.x = size.x - p.x;
        }
        if self.pair {
            let second = if size.x == size.y {
                p.x + p.y > size.x
            } else if size.x > size.y {
                p.x > size.x / 2.
            } else {
                p.y > size.y / 2.
            };
            if second {
                p = size - p;
            }
        }
        let &(x, y) = self.vertices.last().unwrap();
        let mut a = vec2(x, y);
        let mut inside = false;
        let mut nearest = f32::INFINITY;
        for &(x, y) in self.vertices {
            let b = vec2(x, y);
            let edge = b - a;
            let rel = p - a;
            let t = (rel.dot(edge) / edge.length_sq()).clamp(0., 1.);
            nearest = nearest.min((rel - edge * t).length_sq());
            if (a.y > p.y) != (b.y > p.y) && rel.x < edge.x * rel.y / edge.y {
                inside = !inside;
            }
            a = b;
        }
        if inside {
            -nearest.sqrt()
        } else {
            nearest.sqrt()
        }
    }

    fn matches(&self, c: &Cursor, size: Vec2) -> bool {
        let mut misses = 0;
        for (i, &[b, g, r, a]) in c.bgra.as_chunks::<4>().0.iter().enumerate() {
            let w = c.width as usize;
            let p = vec2((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
            let d = self.distance(p, size);
            if a > 100 && r.max(g).max(b) - r.min(g).min(b) > 12 {
                return false;
            }
            // Tolerate antialiasing and a faint drop shadow, but require
            // a black interior, light outline and transparent surround.
            if (d < -0.3 && (a < 200 || r > 105))
                || (d > 0.5 && d < 1.05 && (a < 80 || r < 105))
                || (d > 1.9 && a > 140)
            {
                misses += 1;
            }
        }
        misses <= 4
    }

    fn raster(&self, size: Vec2, w: u16, h: u16) -> Vec<u8> {
        let scale = vec2(w as f32, h as f32) / size;
        let px = scale.min_elem();
        let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h {
            for x in 0..w {
                let p = vec2(x as f32 + 0.5, y as f32 + 0.5) / scale;
                let d = (self.distance(p, size) - if self.pair { 0.4 } else { 0. }) * px;
                let gray = ((d + 0.5) * 255.).round() as u8;
                let alpha = ((px + 0.5 - d) * 255.).round() as u8;
                pixels.extend_from_slice(&[gray, gray, gray, alpha]);
            }
        }
        pixels
    }
}

const DEFAULT: Shape = Shape {
    vertices: ARROW,
    mirror: false,
    pair: false,
};

pub(super) fn arrow() -> Cursor {
    Cursor {
        width: 28,
        height: 40,
        hotspot_x: 5,
        hotspot_y: 5,
        bgra: DEFAULT.raster(vec2(28., 40.), 28, 40),
    }
}

pub(super) fn enlarge(c: &Cursor, w: u16, h: u16) -> Option<Vec<u8>> {
    if w <= c.width || h <= c.height || c.bgra.len() != c.width as usize * c.height as usize * 4 {
        return None;
    }
    let size = vec2(c.width as f32, c.height as f32);
    let shape = match (c.width, c.height, c.hotspot_x, c.hotspot_y) {
        (28, 40, 5, 5) => DEFAULT,
        (22, 22, 11, 11) => Shape {
            vertices: CORNER,
            pair: true,
            mirror: c.bgra[(5 * 22 + 5) * 4 + 3] < 128,
        },
        (18, 28, 9, 14) => Shape {
            vertices: VERTICAL,
            pair: true,
            mirror: false,
        },
        (24, 18, 12, 9) => Shape {
            vertices: HORIZONTAL,
            pair: true,
            mirror: false,
        },
        _ => return None,
    };
    shape.matches(c, size).then(|| shape.raster(size, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enlarged_arrows_have_a_solid_core_and_preserve_custom_images() {
        let mut c = arrow();
        for factor in [1.25, 1.5, 2., 2.5] {
            let w = (factor * 28.) as u16;
            let h = (factor * 40.) as u16;
            let pixels = enlarge(&c, w, h).unwrap();
            let y = (factor * 12.) as usize;
            let row = &pixels[y * 4 * w as usize..(y + 1) * 4 * w as usize];
            assert!(row.as_chunks::<4>().0.contains(&[0, 0, 0, 255]));
            assert!(
                row.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[0] > 200 && p[3] > 200)
            );
        }
        assert!(enlarge(&c, 28, 40).is_none());
        c.bgra[(10 * 28 + 7) * 4] = 200;
        assert!(enlarge(&c, 56, 80).is_none());
        c.bgra.fill(255);
        assert!(enlarge(&c, 56, 80).is_none());
    }

    #[test]
    fn opposite_corner_tips_do_not_merge_or_flip_when_enlarged() {
        for mirror in [false, true] {
            let shape = Shape {
                vertices: CORNER,
                mirror,
                pair: true,
            };
            let mut c = Cursor {
                width: 22,
                height: 22,
                hotspot_x: 11,
                hotspot_y: 11,
                bgra: shape.raster(Vec2::splat(22.), 22, 22),
            };
            let pixels = enlarge(&c, 44, 44).unwrap();
            let at = |x: usize, y: usize| &pixels[(y * 44 + x) * 4..(y * 44 + x) * 4 + 4];
            let x = if mirror { 30 } else { 13 };
            assert_eq!(at(x, 13), [0, 0, 0, 255]);
            assert_eq!(at(43 - x, 30), [0, 0, 0, 255]);
            assert_eq!(at(22, 22)[3], 0);
            assert_eq!(at(43 - x, 13)[3], 0);
            c.hotspot_x = 1;
            assert!(enlarge(&c, 44, 44).is_none());
        }
    }
}
