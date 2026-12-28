//! Local bitmap ownership. Only the shape change uploads pixels. Movement
//! shares the immutable bitmap and uses physical, clipped client coordinates.

use std::sync::Arc;

#[derive(Debug)]
pub struct PointerImage {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) bytes: Vec<u8>,
}

impl PointerImage {
    /// RFB cursors use straight BGRA. DirectComposition consumes premultiplied BGRA.
    pub fn from_bgra(width: u16, height: u16, mut bytes: Vec<u8>) -> Option<Arc<Self>> {
        if !(1..=256).contains(&width)
            || !(1..=256).contains(&height)
            || bytes.len() != usize::from(width) * usize::from(height) * 4
        {
            return None;
        }
        for pixel in bytes.as_chunks_mut::<4>().0 {
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
        Some(Arc::new(Self {
            width,
            height,
            bytes,
        }))
    }

    pub fn place(self: &Arc<Self>, bounds: [i32; 4]) -> Option<LocalPointer> {
        let [x, y, width, height] = bounds;
        if !(-65536..=65536).contains(&x)
            || !(-65536..=65536).contains(&y)
            || !(1..=16384).contains(&width)
            || !(1..=16384).contains(&height)
        {
            return None;
        }
        Some(LocalPointer {
            image: self.clone(),
            bounds,
        })
    }
}

#[derive(Clone, Debug)]
pub struct LocalPointer {
    pub(crate) image: Arc<PointerImage>,
    pub(crate) bounds: [i32; 4],
}

impl PartialEq for LocalPointer {
    fn eq(&self, other: &Self) -> bool {
        self.bounds == other.bounds && Arc::ptr_eq(&self.image, &other.image)
    }
}

impl Eq for LocalPointer {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_pixels_never_leak_color_and_motion_shares_the_bitmap() {
        let bitmap = PointerImage::from_bgra(
            3,
            1,
            vec![150, 20, 30, 0, 255, 20, 99, 128, 10, 20, 30, 255],
        )
        .unwrap();
        assert_eq!(
            bitmap.bytes,
            [0, 0, 0, 0, 128, 10, 50, 128, 10, 20, 30, 255]
        );
        let at = bitmap.place([-1, 0, 3, 1]).unwrap();
        let next = bitmap.place([0, 0, 3, 1]).unwrap();
        assert_eq!(at, at.clone());
        assert_ne!(at, next);
        assert!(Arc::ptr_eq(&at.image, &next.image));
        assert!(bitmap.place([0, 0, 0, 0]).is_none());
        assert!(bitmap.place([i32::MIN, 0, 3, 1]).is_none());
        assert!(PointerImage::from_bgra(257, 1, vec![0; 1028]).is_none());
        assert!(PointerImage::from_bgra(1, 1, vec![1; 3]).is_none());
    }
}
