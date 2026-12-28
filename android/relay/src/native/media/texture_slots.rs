//! Track storage per YUV texture set on one EGL owner thread. Texture
//! names are fixed for this generation. The shader can retain up to the
//! compositor's 16 slots without sharing mutable allocation state.

#[derive(Default)]
struct Slot {
    textures: [i32; 3],
    size: (i32, i32),
}

#[derive(Default)]
pub(super) struct TextureSlots([Slot; 16]);

impl TextureSlots {
    /// A failed allocation leaves size unchanged so that a retry must issue
    /// glTexImage2D again. Y/U/V may not alias each other or another set.
    pub(super) fn size(&mut self, textures: [i32; 3]) -> Result<&mut (i32, i32), ()> {
        let [y, u, v] = textures;
        if textures.contains(&0) || y == u || y == v || u == v {
            return Err(());
        }
        for slot in &mut self.0 {
            if slot.textures == textures {
                return Ok(&mut slot.size);
            }
            if slot.textures[0] == 0 {
                slot.textures = textures;
                return Ok(&mut slot.size);
            }
            if slot.textures.iter().any(|name| textures.contains(name)) {
                return Err(());
            }
        }
        Err(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_retained_stripe_owns_its_dimensions_until_close() {
        let mut slots = TextureSlots::default();
        for i in 1..=16 {
            let key = [i, i + 16, i + 32];
            let size = slots.size(key).unwrap();
            assert_eq!(*size, (0, 0));
            *size = (1920, i + 256);
        }
        assert!(slots.size([49, 50, 51]).is_err());
        *slots.size([16, 32, 48]).unwrap() = (3840, 544);
        for i in 1..16 {
            assert_eq!(*slots.size([i, i + 16, i + 32]).unwrap(), (1920, i + 256));
        }
        assert_eq!(*slots.size([16, 32, 48]).unwrap(), (3840, 544));
    }

    #[test]
    fn conflicts_and_partial_uploads_do_not_reassign_the_slot() {
        let mut slots = TextureSlots::default();
        assert_eq!(*slots.size([5, 6, 7]).unwrap(), (0, 0));
        for invalid in [[1, 0, 3], [1, 2, 1], [5, 2, 3], [6, 7, 5], [3, 4, 7]] {
            assert!(slots.size(invalid).is_err());
        }
        assert_eq!(*slots.size([5, 6, 7]).unwrap(), (0, 0));
        assert_eq!(*slots.size([1, 2, 3]).unwrap(), (0, 0));
    }
}
