//! Optional local transport for batches already authenticated by SRTP.
//! Only a small descriptor goes through WebView2's network service. Opening
//! the mapping, copying a batch and returning slots never delay a packet.
use crate::hevc_shared::{MEDIA_SLOT_BYTES, Mapping, Peer};
use bytes::Bytes;
use std::{mem::MaybeUninit, sync::Arc};
use tokio::sync::oneshot::{self, error::TryRecvError};

const MAX_BATCH_BYTES: usize = 65_536;
const DESCRIPTOR: u8 = 9;
pub(super) const RELEASE: u8 = 10;
const ACK_COUNT: usize = 8;

pub(super) struct MediaRing {
    peer: Arc<Peer>,
    requested: bool,
    accepted: bool,
    outstanding: usize,
    pending: Option<oneshot::Receiver<Mapping>>,
    mapping: Option<Mapping>,
}

impl MediaRing {
    pub(super) fn new(peer: Arc<Peer>) -> Self {
        Self {
            peer,
            requested: false,
            accepted: false,
            outstanding: 0,
            pending: None,
            mapping: None,
        }
    }

    pub(super) fn offer(&self) -> String {
        format!("media-ring:{}", self.peer.generation())
    }

    pub(super) fn control(&mut self, text: &str) {
        let generation = Some(self.peer.generation());
        if !self.requested && text.strip_prefix("media-open:") == generation {
            self.requested = true;
            let (tx, rx) = oneshot::channel();
            self.pending = Some(rx);
            let peer = self.peer.clone();
            tokio::task::spawn_blocking(move || {
                if let Some(mapping) = peer.register(MEDIA_SLOT_BYTES) {
                    let _ = tx.send(mapping);
                }
            });
        } else if self.requested && text.strip_prefix("media-ready:") == generation {
            self.accepted = true;
        }
    }

    pub(super) fn release(&mut self, message: &[u8]) {
        if let Some(acks) = acknowledgements(message) {
            for (index, number) in acks {
                if self.peer.acknowledge(index, number) {
                    self.outstanding -= 1;
                }
            }
        }
    }

    pub(super) fn busy(&self, length: usize) -> bool {
        self.mapping.is_some() && use_mapping(length, self.outstanding)
    }

    pub(super) fn describe(&mut self, batch: &[u8]) -> Option<Bytes> {
        if !self.accepted || !use_mapping(batch.len(), self.outstanding) {
            return None;
        }
        if let Some(pending) = &mut self.pending {
            // Script readiness can race the UI thread's return to register().
            // Keep the ordinary socket path until both have completed.
            match pending.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Closed) => self.pending = None,
                Ok(mapping) => {
                    self.pending = None;
                    self.mapping = Some(mapping);
                    self.peer.ready(self.peer.generation());
                }
            }
        }
        let mapping = self.mapping.as_mut()?;
        let lease = self
            .peer
            .acquire_slots(batch.len().div_ceil(MEDIA_SLOT_BYTES))?;
        let descriptor = write_batch(mapping.slot(lease)?, lease.index, lease.number, batch)?;
        if !self.peer.publish(lease) {
            return None;
        }
        self.outstanding += 1;
        Some(descriptor)
    }
}

impl Drop for MediaRing {
    fn drop(&mut self) {
        self.peer.close();
    }
}

fn use_mapping(length: usize, outstanding: usize) -> bool {
    // Inline delivery saves a copy and an ACK for small packets. When
    // several groups of leases are in flight, keep single video packets
    // off the network service as well. Audio can still go straight through.
    let minimum = if outstanding >= ACK_COUNT * 4 {
        1024
    } else {
        MEDIA_SLOT_BYTES
    };
    (minimum..=MAX_BATCH_BYTES).contains(&length)
}

fn write_batch(
    slot: &mut [MaybeUninit<u8>],
    index: u32,
    number: u32,
    batch: &[u8],
) -> Option<Bytes> {
    slot.get_mut(..batch.len())?.write_copy_of_slice(batch);
    let mut bytes = [0; 13];
    bytes[0] = DESCRIPTOR;
    bytes[1..5].copy_from_slice(&index.to_be_bytes());
    bytes[5..9].copy_from_slice(&number.to_be_bytes());
    bytes[9..].copy_from_slice(&(batch.len() as u32).to_be_bytes());
    Some(Bytes::copy_from_slice(&bytes))
}

fn acknowledgements(message: &[u8]) -> Option<[(u32, u32); ACK_COUNT]> {
    let (&RELEASE, body) = message.split_first()? else {
        return None;
    };
    let entries: &[[u8; 8]; ACK_COUNT] = body.as_chunks::<8>().0.try_into().ok()?;
    if body.len() != ACK_COUNT * 8 {
        return None;
    }
    Some(entries.map(|entry| {
        (
            u32::from_be_bytes(entry[0..4].try_into().unwrap()),
            u32::from_be_bytes(entry[4..8].try_into().unwrap()),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_packets_use_shared_pages_only_during_backpressure() {
        assert!(!use_mapping(1400, ACK_COUNT * 4 - 1));
        assert!(use_mapping(1400, ACK_COUNT * 4));
        assert!(!use_mapping(200, ACK_COUNT * 8));
        assert!(use_mapping(MEDIA_SLOT_BYTES, 0));
        assert!(use_mapping(MAX_BATCH_BYTES, 0));
        assert!(!use_mapping(MAX_BATCH_BYTES + 1, ACK_COUNT * 8));
    }

    #[test]
    fn a_full_batch_preserves_every_byte_and_names_only_its_lease() {
        let mut slot = vec![MaybeUninit::uninit(); MAX_BATCH_BYTES];
        let data = (0..MAX_BATCH_BYTES).map(|i| i as u8).collect::<Vec<_>>();
        let descriptor = write_batch(&mut slot, 31, 330, &data).unwrap();
        assert_eq!(&descriptor[..], &[9, 0, 0, 0, 31, 0, 0, 1, 74, 0, 1, 0, 0]);
        // SAFETY: The successful write above initialized the entire slot.
        let actual = unsafe { slot.assume_init_ref() };
        assert_eq!(actual, data);
        assert!(write_batch(&mut slot[..100], 31, 330, &data).is_none());
    }

    #[test]
    fn lease_return_requires_a_complete_bounded_command() {
        let mut bytes = vec![RELEASE];
        let leases = std::array::from_fn::<_, ACK_COUNT, _>(|i| ((31 - i) as u32, 999 + i as u32));
        for (index, number) in leases {
            bytes.extend_from_slice(&index.to_be_bytes());
            bytes.extend_from_slice(&number.to_be_bytes());
        }
        assert_eq!(acknowledgements(&bytes), Some(leases));
        assert!(acknowledgements(&bytes[..bytes.len() - 1]).is_none());
        bytes.push(0);
        assert!(acknowledgements(&bytes).is_none());
        bytes.pop();
        bytes[0] = DESCRIPTOR;
        assert!(acknowledgements(&bytes).is_none());
    }
}
