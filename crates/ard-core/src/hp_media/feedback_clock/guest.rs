//! One isolated, three-generation loopback test per guest process. There
//! is no clock offset assumption between the device and its ADB host.
//! The media and control workers can finish their callbacks in either order.
use super::Channel;
use std::{
    sync::{Mutex, OnceLock},
    time::Instant,
};

static PROBE: Mutex<Probe> = Mutex::new(Probe::Idle);

pub(crate) fn ticks() -> i64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let elapsed = ORIGIN.get_or_init(Instant::now).elapsed().as_nanos();
    i64::try_from(elapsed + 1).unwrap_or_default()
}

/// Arm once in the disposable guest. Reopening a used probe is forbidden
/// so that callbacks from a previous test can never enter the next report.
pub fn begin_probe() -> bool {
    PROBE.lock().is_ok_and(|mut p| p.begin())
}

/// Return three rows of 12 integers only when the transcript closes.
/// Reading a partial transcript consumes it, including on test failure.
pub fn take_probe() -> Option<[i64; 36]> {
    PROBE.lock().ok()?.take()
}

pub(super) fn active() -> bool {
    PROBE.lock().is_ok_and(|p| matches!(*p, Probe::Open(_)))
}

pub(super) fn received(next: u64, read: i64, dispatch: i64) {
    if let Ok(mut probe) = PROBE.lock() {
        probe.record(next, Event::Read { read, dispatch });
    }
}

pub(super) fn activated(
    previous: u64,
    next: u64,
    worker: i64,
    activated: i64,
    channels: [Channel; 2],
) {
    if let Ok(mut probe) = PROBE.lock() {
        probe.record(
            next,
            Event::Swap {
                previous,
                worker,
                activated,
                channels,
            },
        );
    }
}

enum Event {
    Read {
        read: i64,
        dispatch: i64,
    },
    Swap {
        previous: u64,
        worker: i64,
        activated: i64,
        channels: [Channel; 2],
    },
}

#[derive(Default)]
struct Row {
    reader: Option<[i64; 2]>,
    media: Option<(i64, i64, [Channel; 2])>,
}

enum Probe {
    Idle,
    Open(Box<[Row; 3]>),
    Closed,
}

impl Probe {
    fn begin(&mut self) -> bool {
        if !matches!(self, Self::Idle) {
            return false;
        }
        *self = Self::Open(Box::default());
        true
    }

    fn record(&mut self, next: u64, event: Event) {
        let Self::Open(rows) = self else { return };
        if !(1..=3).contains(&next) {
            *self = Self::Closed;
            return;
        }
        let row = &mut rows[next as usize - 1];
        match event {
            Event::Read { read, dispatch } if row.reader.is_none() => {
                row.reader = Some([read, dispatch])
            }
            Event::Swap {
                previous,
                worker,
                activated,
                channels,
            } if row.media.is_none() && previous == next - 1 => {
                row.media = Some((worker, activated, channels));
            }
            _ => *self = Self::Closed,
        }
    }

    fn take(&mut self) -> Option<[i64; 36]> {
        let Self::Open(rows) = std::mem::replace(self, Self::Closed) else {
            return None;
        };
        let mut output = [0; 36];
        let mut last = 0;
        for (previous, (row, dst)) in (*rows)
            .into_iter()
            .zip(output.as_chunks_mut::<12>().0)
            .enumerate()
        {
            let [read, dispatch] = row.reader?;
            let (worker, activated, channels) = row.media?;
            if !(last < read && read <= dispatch && dispatch <= worker && worker <= activated) {
                return None;
            }
            let prev = previous as i64;
            dst[..6].copy_from_slice(&[prev, prev + 1, read, dispatch, worker, activated]);
            for (channel, slot) in channels.into_iter().zip(dst[6..].as_chunks_mut::<3>().0) {
                let Channel { count, start, end } = channel;
                if count == 0 {
                    if start != 0 || end != 0 {
                        return None;
                    }
                } else if previous == 0 || !(last <= start && start <= end && end <= worker) {
                    // A single worker serializes send and commit, so a
                    // completed old send cannot extend past worker entry.
                    return None;
                }
                slot.copy_from_slice(&[i64::try_from(count).ok()?, start, end]);
            }
            last = activated;
        }
        Some(output)
    }
}

#[cfg(test)]
mod tests;
