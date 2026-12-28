//! Hold the last authorized DirectComposition image across a decoder handoff.
//! Only the swap chain and its visual tree survive. No CUDA context, decoder,
//! atlas, capture queue, staging copy or CPU image is retained.
use super::*;
use crate::native_video::Position;

impl TryFrom<&Position> for Placement {
    type Error = &'static str;

    fn try_from(position: &Position) -> Report<Self> {
        Ok(Self {
            image: position.image,
            clip: position.clip,
            exclusions: position.exclusions.clone(),
            rounded_menu: position
                .rounded_menu
                .map(|(edges, radius)| RoundedExclusion::new(edges, radius))
                .transpose()?,
        })
    }
}

pub(crate) struct Still {
    window: Arc<WindowSurface>,
    generation: u64,
    peer: PresentationPeer,
    visuals: Visuals,
    chain: IDXGISwapChain1,
    size: (u16, u16),
    placement: Option<Placement>,
}

impl<R> RootState<R> {
    fn retain(
        &mut self,
        generation: u64,
        next: u64,
        owner: &PresentationPeer,
        still: &PresentationPeer,
    ) -> bool {
        if self.active != generation || next <= generation {
            return false;
        }
        let Some((_, current)) = self.attached.as_mut() else {
            return false;
        };
        if !Arc::ptr_eq(&current.socket, &owner.socket) {
            return false;
        }
        still.with_previous(owner, || {
            self.active = next;
            *current = still.clone();
            true
        }) == Some(true)
    }
}

impl Presenter {
    pub(crate) fn freeze(&mut self) -> Report<Option<Still>> {
        if !self.window.native || self.stride.is_none() || !self.regions_visible {
            return Ok(None);
        }
        self.pointer(None)?;
        let peer = self.window.peer();
        let generation = self.window.update(|state| {
            // Transfer the existing root in place. Its new generation fences
            // off the old Presenter's Drop before we open another decoder.
            let id = state.next;
            let next = id
                .checked_add(1)
                .ok_or("native video generation overflow")?;
            if state.root.retain(self.generation, id, &self.peer, &peer) {
                state.next = next;
                Ok(Some(id))
            } else {
                Ok(None)
            }
        })?;
        Ok(generation.map(|generation| Still {
            window: self.window.clone(),
            generation,
            peer,
            visuals: self.visuals.clone(),
            chain: self.chain.clone(),
            size: (self.width, self.height),
            placement: self.placement.clone(),
        }))
    }
}

impl Still {
    #[cfg(test)]
    pub(crate) fn present_count(&self) -> u32 {
        // SAFETY: The private test worker still owns the live chain.
        unsafe { self.chain.GetLastPresentCount() }.unwrap()
    }

    /// Preserve the same clipping and rounded menu exclusions as live video.
    /// A newer root, session revocation or hidden viewport retires the still.
    pub(crate) fn place(&mut self, position: Option<&Position>) -> Report<bool> {
        let Some(position) = position else {
            return Ok(false);
        };
        let placement = Placement::try_from(position)?;
        let window = self.window.clone();
        window.update(|state| {
            if self.generation != state.root.active || state.root.attached.is_none() {
                return Ok(false);
            }
            let Some(media) = self.peer.media.as_ref() else {
                return Ok(false);
            };
            let alive = media.lock().map_err(|_| "native video lifetime")?;
            if !*alive {
                return Ok(false);
            }
            if self.placement.as_ref() == Some(&placement) {
                return Ok(true);
            }
            if !self.visuals.configure(&self.chain, self.size, &placement)? {
                return Ok(false);
            }
            self.placement = Some(placement);
            state.publish(
                self.generation,
                &self.visuals.root,
                &self.peer,
                true,
                true,
                || Ok(()),
            )
        })
    }
}

impl Drop for Still {
    fn drop(&mut self) {
        PresentationLifetime::revoke(&self.peer.socket);
        let _ = self.window.update(|state| {
            state.publish(
                self.generation,
                &self.visuals.root,
                &self.peer,
                false,
                false,
                || Ok(()),
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_teardown_does_not_revoke_the_transferred_root() {
        let window = WindowSurface::new(0);
        let _media = window.begin_media().unwrap();
        let original = window.peer();
        let still = window.peer();
        let next = window.peer();
        let mut root = RootState {
            active: 3,
            attached: Some(("last full picture", original.clone())),
        };
        assert!(root.retain(3, 4, &original, &still));
        drop(original.socket_lifetime());
        assert_eq!(root.active, 4);
        assert_eq!(root_change(4, true, 3, false, false), RootChange::Unchanged);
        let (picture, peer) = root.attached.as_ref().unwrap();
        assert_eq!(*picture, "last full picture");
        assert_eq!(next.with_previous(peer, || true), Some(true));
        window.navigating();
        assert_eq!(next.with_previous(peer, || true), None);
    }

    #[test]
    fn hold_requires_a_live_root_from_the_same_session_and_owner() {
        let window = WindowSurface::new(0);
        let _media = window.begin_media().unwrap();
        let original = window.peer();
        let still = window.peer();
        let mut root = RootState {
            active: 5,
            attached: None,
        };
        assert!(!root.retain(5, 6, &original, &still));
        root.attached = Some(((), original.clone()));
        assert!(!root.retain(4, 6, &original, &still));
        assert!(!root.retain(5, 5, &original, &still));
        assert!(!root.retain(5, 6, &window.peer(), &still));
        assert!(!root.retain(5, 6, &original, &original));
        let _new_media = window.begin_media().unwrap();
        assert!(!root.retain(5, 6, &original, &still));
        assert!(!root.retain(5, 6, &original, &window.peer()));
        assert_eq!(root.active, 5);
    }
}
