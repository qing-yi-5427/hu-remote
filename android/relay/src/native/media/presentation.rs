//! Ordered authority to show an HP surface, independent of decoder readiness.
//! The session pump is the sole producer. Media packets can arrive before
//! its activation notice, but they never grant permission to show pixels.

use super::StreamConfig;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

pub(super) enum Notice {
    Activate(StreamConfig),
    Hold,
    Ready(u64),
}

#[derive(Clone, Copy, Default)]
pub(super) struct Snapshot {
    pub config: Option<StreamConfig>,
    pub hide_through: Option<u64>,
    pub held: bool,
}

/// Bounded even if the UI stalls. Preserve an intervening hide when a
/// matching reveal or a newer activation arrives before the next poll.
#[derive(Default)]
pub(super) struct Mailbox {
    state: Mutex<Snapshot>,
    pending: AtomicBool,
}

impl Mailbox {
    pub fn publish(&self, notice: Notice, wake: impl FnOnce()) {
        let mut state = self.state.lock().unwrap();
        let generation = state.config.map(|config| config.generation);
        match notice {
            Notice::Activate(config) if generation.is_none_or(|n| config.generation > n) => {
                state.config = Some(config);
                state.held = false;
            }
            Notice::Hold => {
                state.hide_through = generation;
                state.held = true;
            }
            Notice::Ready(n) if generation == Some(n) => state.held = false,
            _ => return,
        }
        let signal = !self.pending.swap(true, Ordering::AcqRel);
        drop(state);
        if signal {
            // A full channel is already awake. The consumer inspects this
            // mailbox ahead of every item, including queued frame callbacks.
            wake();
        }
    }

    pub fn take(&self) -> Option<Snapshot> {
        if !self.pending.load(Ordering::Acquire) {
            return None;
        }
        let mut state = self.state.lock().unwrap();
        self.pending.store(false, Ordering::Release);
        let update = *state;
        state.hide_through = None;
        Some(update)
    }
}

/// Retaining an image is different from authorizing more output. Only a
/// picture previously acknowledged by the shared route can be frozen, and
/// each later hold rechecks permission for that very generation.
#[derive(Default)]
pub(super) struct Layers {
    confirmed: Option<u64>,
}

impl Layers {
    pub fn shown(&mut self, generation: u64) {
        self.confirmed = Some(generation);
    }

    pub fn withdraw(&mut self, through: u64, frozen: impl FnOnce(u64) -> bool) -> Option<u64> {
        let confirmed = self.confirmed.filter(|id| *id <= through)?;
        if frozen(confirmed) {
            Some(confirmed)
        } else {
            self.confirmed = None;
            None
        }
    }
}

#[derive(Default, PartialEq)]
enum State {
    #[default]
    AwaitingActivation,
    Eligible,
    AwaitingMetadata,
    Held,
    Frozen,
}

#[derive(Default)]
pub(super) struct Gate {
    state: State,
    // A reused stream can receive old placement events even after a new
    // Ready. Require a commit issued after the last explicit Hold.
    last_withdrawn: i32,
    requested: Option<i32>,
}

impl Gate {
    pub fn blocked(&self) -> bool {
        self.state != State::Eligible
    }

    pub fn withdraw(&mut self, submitted: i32) {
        self.last_withdrawn = submitted;
        self.requested = None;
        if !self.frozen() {
            self.state = State::Held;
        }
    }

    pub fn freeze(&mut self) {
        self.state = State::Frozen;
        self.requested = None;
    }

    pub fn frozen(&self) -> bool {
        self.state == State::Frozen
    }

    pub fn activate(&mut self, held: bool) {
        if self.frozen() {
            return;
        }
        self.state = if held { State::Held } else { State::Eligible };
    }

    pub fn wait_for_metadata(&mut self) {
        if !self.blocked() {
            self.state = State::AwaitingMetadata;
        }
    }

    pub fn tick(&mut self) {
        if self.state == State::AwaitingMetadata {
            self.state = State::Eligible;
        }
    }

    pub fn place(&mut self, serial: i32, commit: i32, submitted: i32) -> bool {
        if self.blocked() || commit <= self.last_withdrawn || commit > submitted {
            return false;
        }
        self.requested = Some(serial);
        true
    }

    pub fn confirm(&mut self, serial: i32) -> bool {
        if self.blocked() || self.requested != Some(serial) {
            return false;
        }
        self.requested = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    fn activate(generation: u64) -> Notice {
        Notice::Activate(StreamConfig {
            generation,
            ..StreamConfig::default()
        })
    }

    #[test]
    fn a_saturated_media_channel_cannot_drop_a_hold() {
        let notices = Mailbox::default();
        let (tx, rx) = sync_channel(1);
        tx.send(1).unwrap();
        notices.publish(activate(7), || assert!(tx.try_send(2).is_err()));
        notices.publish(Notice::Hold, || panic!("unneeded wake"));
        assert_eq!(rx.recv().unwrap(), 1);
        let delivery = notices.take().unwrap();
        assert_eq!(delivery.config.unwrap().generation, 7);
        assert!(delivery.held);
        assert_eq!(delivery.hide_through, Some(7));
        assert!(notices.take().is_none());
        notices.publish(Notice::Ready(7), || tx.try_send(3).unwrap());
        assert_eq!(rx.recv().unwrap(), 3);
        let delivery = notices.take().unwrap();
        assert!(!delivery.held);
        assert_eq!(delivery.hide_through, None);
    }

    #[test]
    fn a_late_ready_or_configuration_cannot_reverse_a_newer_hold() {
        let notices = Mailbox::default();
        for command in [activate(4), Notice::Hold, activate(5)] {
            notices.publish(command, || {});
        }
        let delivery = notices.take().unwrap();
        assert_eq!(delivery.config.unwrap().generation, 5);
        assert!(!delivery.held);
        assert_eq!(delivery.hide_through, Some(4));
        notices.publish(Notice::Hold, || {});
        notices.publish(activate(5), || {});
        notices.publish(Notice::Ready(4), || {});
        notices.publish(activate(3), || {});
        let delivery = notices.take().unwrap();
        assert_eq!(delivery.config.unwrap().generation, 5);
        assert!(delivery.held);
        assert_eq!(delivery.hide_through, Some(5));
    }

    #[test]
    fn timeout_retries_metadata_only_and_does_not_authorize_early_media() {
        let mut gate = Gate::default();
        gate.tick();
        assert!(gate.blocked());
        gate.activate(false);
        assert!(!gate.blocked());
        gate.wait_for_metadata();
        assert!(gate.blocked());
        gate.tick();
        assert!(!gate.blocked());
        gate.withdraw(12);
        gate.wait_for_metadata();
        gate.tick();
        assert!(gate.blocked());
        assert!(!gate.place(1, 13, 13));
        gate.activate(true);
        assert!(gate.blocked());
    }

    #[test]
    fn only_the_last_confirmed_still_can_survive_a_recovery_hold() {
        let mut layers = Layers::default();
        assert!(layers.withdraw(3, |_| true).is_none());
        layers.shown(3);
        assert_eq!(layers.withdraw(4, |id| id == 3), Some(3));
        assert_eq!(layers.withdraw(4, |_| false), None);
        assert_eq!(layers.withdraw(4, |_| true), None);
        layers.shown(5);
        assert_eq!(layers.withdraw(4, |_| true), None);
        assert_eq!(layers.withdraw(5, |id| id == 5), Some(5));
    }

    #[test]
    fn a_frozen_decoder_is_never_reactivated_by_the_same_generation() {
        let mut gate = Gate::default();
        gate.activate(false);
        assert!(gate.place(1, 1, 1));
        gate.freeze();
        gate.activate(false);
        gate.withdraw(1);
        gate.activate(false);
        gate.tick();
        assert!(gate.frozen() && gate.blocked());
        assert!(!gate.confirm(1));
        assert!(!gate.place(2, 2, 2));
        let mut replacement = Gate::default();
        assert!(replacement.blocked());
        replacement.activate(false);
        assert!(replacement.place(3, 1, 1));
    }

    #[test]
    fn same_generation_resume_requires_a_fresh_commit_and_matching_placement() {
        let notices = Mailbox::default();
        notices.publish(activate(8), || {});
        let mut gate = Gate::default();
        gate.activate(notices.take().unwrap().held);
        assert!(gate.place(3, 12, 12));
        notices.publish(Notice::Hold, || {});
        notices.publish(Notice::Ready(8), || {});
        let delivery = notices.take().unwrap();
        assert_eq!(delivery.hide_through, Some(8));
        gate.withdraw(12);
        gate.activate(delivery.held);
        assert!(!gate.blocked());
        assert!(!gate.confirm(3));
        assert!(!gate.place(4, 12, 13));
        assert!(!gate.place(5, 14, 13));
        assert!(gate.place(6, 13, 13));
        assert!(!gate.confirm(5));
        assert!(gate.confirm(6));
        assert!(!gate.confirm(6));
    }
}
