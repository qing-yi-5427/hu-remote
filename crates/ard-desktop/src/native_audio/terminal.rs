//! One QA-only closing observation. The receiver and worker have different
//! owners. Freeze the receiver under its own lock, then let the worker
//! finish the call it already entered and sample its still-live PCM ring.
//! Never wait for another packet or device callback to improve the result.

use super::{AudioDiagnostics, Inbox, Playout};
use ard_core::hp_media::PcmRing;
use serde::Serialize;

#[derive(Default)]
pub(super) struct Boundary {
    cancelled: u64,
    frozen: Option<Admission>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct Admission {
    revision: u64,
    generation: Option<u64>,
    accepted: u64,
    rejected: u64,
    queue_drops: u64,
    cancelled: u64,
    pending: usize,
}

impl Inbox {
    /// Called with the input mutex held. A reset racing the shutdown owner
    /// can also be the first observer of closing. Never overwrite that cut.
    pub(super) fn changing(&mut self, next: Option<u64>, revision: u64, closing: bool) {
        if next.is_none() && closing {
            self.freeze(revision);
        } else if self.boundary.frozen.is_none() {
            self.boundary.cancelled += self.input.len() as u64;
        }
    }

    pub(super) fn freeze(&mut self, revision: u64) -> Admission {
        if let Some(cut) = self.boundary.frozen {
            return cut;
        }
        let cut = Admission {
            revision,
            generation: self.generation,
            accepted: self.received,
            rejected: self.rejected,
            queue_drops: self.dropped,
            cancelled: self.boundary.cancelled,
            pending: self.input.len(),
        };
        self.boundary.frozen = Some(cut);
        cut
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(super) struct Worker {
    pub(super) revision: u64,
    pub(super) generation: Option<u64>,
    pub(super) dispatched: u64,
    cancelled: u64,
    pending: usize,
}

impl Worker {
    /// A partial batch happens only on supersession or closing. The count
    /// includes the current packet whose dispatch was refused.
    pub(super) fn abandon(&mut self, left: usize, closing: bool) {
        if closing {
            self.pending += left;
        } else {
            self.cancelled += left as u64;
        }
    }

    pub(super) fn finish(
        mut self,
        admission: Admission,
        pcm: &Playout,
        stats: &AudioDiagnostics,
    ) -> Snapshot {
        if self.revision != admission.revision {
            // A replacement reached the receiver but the worker still held
            // a superseded batch. Do not credit that batch to the new epoch.
            self.cancelled += self.pending as u64;
            self.pending = 0;
        }
        Snapshot {
            version: 1,
            admission,
            worker: self,
            decoded: stats.decoded,
            decode_errors: stats.decode_errors,
            unavailable: stats.unavailable,
            concealed: stats.concealed,
            device_starts: stats.device_starts,
            active: stats.active,
            errors: stats.errors,
            rendered: stats.rendered_samples,
            silent: stats.silent_samples,
            pcm: pcm.balance(),
            trim: pcm.trial.as_ref().map(|t| t.counts),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Pcm {
    written: u64,
    played: u64,
    queued: usize,
    dropped: u64,
    cleared: u64,
    underflows: u64,
}

impl Pcm {
    pub(super) fn new(ring: &PcmRing, cleared: u64) -> Self {
        Self {
            written: ring.stats.written,
            played: ring.stats.played,
            queued: ring.queued(),
            dropped: ring.stats.dropped,
            cleared,
            underflows: ring.stats.underruns,
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Snapshot {
    version: u8,
    admission: Admission,
    worker: Worker,
    decoded: u64,
    decode_errors: u64,
    unavailable: u64,
    concealed: u64,
    device_starts: u64,
    active: bool,
    errors: u64,
    rendered: u64,
    silent: u64,
    pcm: Pcm,
    #[serde(skip_serializing_if = "Option::is_none")]
    trim: Option<super::trim::Counts>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_audio::{AUDIO_SAMPLES, AudioFrame, MediaStamp};
    use std::time::Instant;

    fn frame(generation: u64) -> AudioFrame {
        let now = Instant::now();
        AudioFrame {
            generation,
            seq: 0,
            timestamp: 0,
            data: Vec::new(),
            lost: 0,
            first_at: now,
            arrivals: Default::default(),
            stamp: MediaStamp::arrival(now),
        }
    }

    fn write_silence(pcm: &mut Playout, frames: usize) {
        for _ in 0..frames {
            pcm.write(&[[0.0; 2]; AUDIO_SAMPLES], None);
        }
    }

    #[test]
    fn both_close_orders_freeze_the_same_admission_before_clearing() {
        for owner_first in [false, true] {
            let mut inbox = Inbox {
                generation: Some(7),
                received: 9,
                ..Inbox::default()
            };
            inbox.input.push_back(frame(7));
            if !owner_first {
                inbox.freeze(1);
            }
            inbox.changing(None, 1, true);
            inbox.input.clear();
            inbox.generation = None;
            // Later reset callbacks cannot replace the cut or its epoch.
            inbox.changing(None, 2, true);
            let cut = inbox.freeze(3);
            assert_eq!((cut.generation, cut.revision), (Some(7), 1));
            assert_eq!((cut.accepted, cut.pending, cut.cancelled), (9, 1, 0));
            let mut worker = Worker {
                revision: 1,
                generation: Some(7),
                dispatched: 6,
                ..Worker::default()
            };
            worker.abandon(2, true);
            let mut pcm = Playout::default();
            write_silence(&mut pcm, 6);
            let stats = AudioDiagnostics {
                decoded: 6,
                ..AudioDiagnostics::default()
            };
            // The cached stats predate the last writes.
            assert_eq!(stats.queued_samples, 0);
            let snapshot = worker.finish(cut, &pcm, &stats);
            assert_eq!(snapshot.worker.pending, 2);
            assert_eq!(snapshot.pcm.queued, 6 * AUDIO_SAMPLES);
            assert_eq!(snapshot.pcm.written, snapshot.pcm.queued as u64);
            assert_eq!(snapshot.worker.cancelled + snapshot.pcm.cleared, 0);
        }
    }

    #[test]
    fn superseded_input_does_not_become_pending_in_the_new_epoch() {
        let mut inbox = Inbox {
            received: 11,
            generation: Some(7),
            ..Inbox::default()
        };
        inbox.input.push_back(frame(7));
        inbox.changing(Some(8), 1, false);
        inbox.input.clear();
        inbox.generation = Some(8);
        inbox.input.push_back(frame(8));
        let cut = inbox.freeze(2);
        let mut worker = Worker {
            revision: 1,
            generation: Some(7),
            dispatched: 6,
            ..Worker::default()
        };
        worker.abandon(1, false);
        worker.abandon(2, true);
        let mut pcm = Playout::default();
        write_silence(&mut pcm, 5);
        pcm.reset();
        write_silence(&mut pcm, 1);
        let stats = AudioDiagnostics {
            decoded: 6,
            ..AudioDiagnostics::default()
        };
        let snapshot = worker.finish(cut, &pcm, &stats);
        assert_eq!((cut.cancelled, cut.pending), (1, 1));
        assert_eq!(snapshot.worker.generation, Some(7));
        assert_eq!(snapshot.admission.generation, Some(8));
        assert_eq!((snapshot.worker.cancelled, snapshot.worker.pending), (3, 0));
        assert_eq!(snapshot.pcm.cleared, 5 * AUDIO_SAMPLES as u64);
        assert_eq!(snapshot.pcm.queued, AUDIO_SAMPLES);
        assert_eq!(snapshot.pcm.written, 6 * AUDIO_SAMPLES as u64);
    }
}
