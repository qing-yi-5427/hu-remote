//! Private QA stream. No endpoint settings or system-wide changes.
//! SetSampleRate must never run on a real-time audio processing thread.
//! The thread that acquired IAudioClockAdjustment must release it.
use super::{AUDIO_RATE, Apartment, IAudioClient};
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::{Win32::Media::Audio::IAudioClockAdjustment, core::Interface};

pub(super) const MAX_MILLIHZ: u32 = AUDIO_RATE * 40 / 1000;

#[derive(Default)]
struct Mailbox {
    closing: AtomicBool,
    requested: AtomicU32,
    applied: AtomicU32,
    #[cfg(test)]
    rate_bits: AtomicU32,
    changed: AtomicU32,
    failed: AtomicBool,
    reset_failed: AtomicBool,
}

pub(super) struct Control {
    mail: Arc<Mailbox>,
    worker: Option<JoinHandle<()>>,
    pulse: mpsc::SyncSender<()>,
    _owner: IAudioClockAdjustment,
}

// SAFETY: Both threads have entered the same COM MTA. This is a non-owning
// borrow, used by one worker for SetSampleRate only. Control owns the sole
// interface reference returned by GetService and joins the worker before
// releasing that reference on the original thread. No AddRef or Release
// from the helper, no pointer crossing to an STA or to another process.
struct BorrowedService(*mut c_void);
unsafe impl Send for BorrowedService {}

impl BorrowedService {
    fn run(self, mail: Arc<Mailbox>, ready: mpsc::SyncSender<()>, events: mpsc::Receiver<()>) {
        let Ok(_apartment) = Apartment::enter() else {
            return;
        };
        // SAFETY: See BorrowedService. The reference ends before MTA exit.
        let Some(service) = (unsafe { IAudioClockAdjustment::from_raw_borrowed(&self.0) }) else {
            return;
        };
        let set = |millihz: u32| {
            let rate = (f64::from(AUDIO_RATE) + f64::from(millihz) / 1000.) as f32;
            // SAFETY: Dedicated ordinary-priority MTA worker, bounded
            // application-stream rates, client initialized for rate control.
            let result = unsafe { service.SetSampleRate(rate) };
            #[cfg(test)]
            if result.is_ok() {
                mail.rate_bits.store(rate.to_bits(), Ordering::Release);
            }
            result
        };
        if set(0).is_err() || ready.send(()).is_err() {
            return;
        }
        let mut rate = 0;
        loop {
            let closing = mail.closing.load(Ordering::Acquire);
            let next = if closing {
                0
            } else {
                mail.requested.load(Ordering::Acquire)
            };
            if next != rate {
                if set(next).is_err() {
                    let failed = set(0).is_err();
                    if !failed {
                        mail.applied.store(0, Ordering::Release);
                    }
                    mail.reset_failed.store(failed, Ordering::Release);
                    mail.failed.store(true, Ordering::Release);
                    return;
                }
                rate = next;
                mail.applied.store(rate, Ordering::Release);
                mail.changed.fetch_add(1, Ordering::Relaxed);
            }
            if closing || events.recv().is_err() {
                return;
            }
        }
    }
}

impl Control {
    /// Called by the MTA stream owner, before MMCSS registration or Start.
    pub(super) fn open(client: &IAudioClient) -> Option<Self> {
        // SAFETY: The caller initialized this client's shared stream with
        // RATEADJUST. The returned interface is released on this same thread.
        let owner: IAudioClockAdjustment = unsafe { client.GetService() }.ok()?;
        let borrow = BorrowedService(owner.as_raw());
        let mail = Arc::<Mailbox>::default();
        let worker_mail = mail.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let (pulse, events) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("hu-audio-qa-rate".into())
            .spawn(move || borrow.run(worker_mail, tx, events))
            .ok()?;
        let control = Self {
            mail,
            pulse,
            worker: Some(worker),
            _owner: owner,
        };
        rx.recv_timeout(Duration::from_secs(1)).ok()?;
        Some(control)
    }

    pub(super) fn request_millihz(&self, millihz: u32) {
        let value = millihz.min(MAX_MILLIHZ);
        if self.mail.requested.swap(value, Ordering::AcqRel) != value {
            // At most one pending notification. A queued pulse already
            // causes the helper to load the latest absolute request.
            let _ = self.pulse.try_send(());
        }
    }

    pub(super) fn applied_millihz(&self) -> u32 {
        self.mail.applied.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn applied_bits(&self) -> u32 {
        self.mail.rate_bits.load(Ordering::Acquire)
    }

    pub(super) fn changes(&self) -> u32 {
        self.mail.changed.load(Ordering::Relaxed)
    }

    pub(super) fn failed(&self) -> bool {
        self.mail.failed.load(Ordering::Acquire)
    }

    pub(super) fn reset_failed(&self) -> bool {
        self.mail.reset_failed.load(Ordering::Acquire)
    }

    pub(super) fn close(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.mail.closing.store(true, Ordering::Release);
            let _ = self.pulse.try_send(());
            // Never let the worker outlive the borrowed COM interface.
            if worker.join().is_err() {
                self.mail.reset_failed.store(true, Ordering::Release);
                self.mail.failed.store(true, Ordering::Release);
            }
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.close();
    }
}
