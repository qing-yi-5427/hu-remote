//! Sparse captures have deadlines shorter than a Windows scheduler tick.
//! Use a private one-shot timer, never a system-wide timer period change.
use super::{Duration, Instant, Mutex, Pending};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{Condvar, MutexGuard},
};
use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, SetEvent,
        SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
    },
};

struct Handles {
    event: OwnedHandle,
    timer: OwnedHandle,
}

impl Handles {
    fn open() -> Option<Self> {
        // SAFETY: both objects are unnamed, auto-reset and exclusively owned.
        unsafe {
            let timer = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            if timer.is_null() {
                return None;
            }
            let timer = OwnedHandle::from_raw_handle(timer);
            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if event.is_null() {
                return None;
            }
            Some(Self {
                event: OwnedHandle::from_raw_handle(event),
                timer,
            })
        }
    }
}

pub(super) struct Wake {
    handles: Option<Handles>,
    fallback: Condvar,
}

impl Default for Wake {
    fn default() -> Self {
        Self {
            handles: Handles::open(),
            fallback: Condvar::new(),
        }
    }
}

impl Wake {
    pub(super) fn notify_one(&self) {
        if let Some(h) = &self.handles {
            // SAFETY: the event lives at least as long as this shared borrow.
            unsafe {
                SetEvent(h.event.as_raw_handle());
            }
        }
        self.fallback.notify_one();
    }

    pub(super) fn wait<'a>(
        &self,
        queue: &'a Mutex<Pending>,
        deadline: Instant,
        idle: impl Fn(&Pending) -> bool,
    ) -> MutexGuard<'a, Pending> {
        let mut state = queue.lock().unwrap();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !idle(&state) {
            return state;
        }
        // Keep the ordinary condition variable for idle waits, older OS
        // versions and any failure to arm a short deadline.
        if remaining < Duration::from_millis(50)
            && let Some(h) = &self.handles
        {
            let handles = [h.event.as_raw_handle(), h.timer.as_raw_handle()];
            let due = -(remaining.as_nanos().div_ceil(100) as i64);
            // SAFETY: bounded relative interval, no callback, both handles
            // borrowed until the single consumer has finished waiting.
            if unsafe { SetWaitableTimer(handles[1], &due, 0, None, std::ptr::null(), 0) } != 0 {
                while idle(&state) && Instant::now() < deadline {
                    // The auto-reset event retains a concurrent wake across
                    // unlock. Recheck after stale events and partial batches.
                    drop(state);
                    let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 50) };
                    state = queue.lock().unwrap();
                    if result == WAIT_FAILED {
                        break;
                    }
                    if result != WAIT_OBJECT_0 {
                        break;
                    }
                }
            }
        }
        self.fallback
            .wait_timeout_while(
                state,
                deadline.saturating_duration_since(Instant::now()),
                |s| idle(s),
            )
            .unwrap()
            .0
    }
}

#[test]
fn stale_notification_does_not_end_a_wait_and_new_work_wakes_it() {
    for handles in [Handles::open(), None] {
        let wake = Wake {
            handles,
            fallback: Condvar::new(),
        };
        let queue = Mutex::new(Pending::default());
        wake.notify_one();
        let end = Instant::now() + Duration::from_millis(4);
        let state = wake.wait(&queue, end, |s| !s.dirty);
        assert!(!state.dirty);
        drop(state);
        assert!(Instant::now() >= end);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let state = wake.wait(&queue, Instant::now() + Duration::from_millis(40), |s| {
                    let _ = tx.send(());
                    !s.dirty
                });
                assert!(state.dirty);
            });
            rx.recv().unwrap();
            queue.lock().unwrap().dirty = true;
            wake.notify_one();
        });
    }
}
