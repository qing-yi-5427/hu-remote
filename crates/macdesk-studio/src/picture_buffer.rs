use bytes::{Bytes, BytesMut};
use std::collections::TryReserveError;

/// Remember a bounded number of owned socket replies at the current geometry.
/// A reply is writable again only after the socket releases its reference.
pub(crate) struct PictureBuffers<const N: usize> {
    length: usize,
    replies: [Option<Bytes>; N],
}

impl<const N: usize> Default for PictureBuffers<N> {
    fn default() -> Self {
        Self {
            length: 0,
            replies: [const { None }; N],
        }
    }
}

impl<const N: usize> PictureBuffers<N> {
    pub(crate) fn allocate(&mut self, length: usize) -> Result<BytesMut, TryReserveError> {
        if self.length != length {
            self.length = length;
            self.replies.fill(None);
        }
        for slot in &mut self.replies {
            let Some(previous) = slot.take() else {
                continue;
            };
            match previous.try_into_mut() {
                Ok(mut buffer) => {
                    debug_assert!(buffer.capacity() >= length);
                    buffer.clear();
                    return Ok(buffer);
                }
                Err(busy) => *slot = Some(busy),
            }
        }
        let mut fresh = Vec::new();
        fresh.try_reserve_exact(length)?;
        let mut buffer = BytesMut::from(Bytes::from(fresh));
        // Promote once to BytesMut's shared backing, which survives later
        // freeze/try_into_mut cycles without allocating metadata again.
        drop(buffer.split());
        Ok(buffer)
    }

    pub(crate) fn remember(&mut self, reply: &Bytes) {
        if let Some(slot) = self.replies.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(reply.clone());
        } else {
            self.replies.rotate_left(1);
            self.replies[N - 1] = Some(reply.clone());
        }
    }

    pub(crate) fn clear(&mut self) {
        self.replies.fill(None);
        self.length = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_pixels_are_immutable_and_same_geometry_can_reuse() {
        let mut pool = PictureBuffers::<2>::default();
        let mut a = pool.allocate(1024).unwrap();
        a.resize(1024, 17);
        let a = a.freeze();
        let address = a.as_ptr();
        pool.remember(&a);
        let mut b = pool.allocate(1024).unwrap();
        b.resize(1024, 23);
        let b = b.freeze();
        pool.remember(&b);
        assert_eq!(a[1023], 17);
        drop(a);
        let available = pool.allocate(1024).unwrap();
        assert_eq!(available.as_ptr(), address);
        assert!(available.is_empty());
        assert_eq!(b[1023], 23);

        let next_size = pool.allocate(512).unwrap();
        assert_eq!(next_size.capacity(), 512);
        assert!(pool.replies.iter().all(Option::is_none));
    }
}
