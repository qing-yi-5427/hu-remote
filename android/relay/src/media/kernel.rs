//! Explicit, per-session UDP diagnostics. Only intervals are exposed.
//! Kernel software receive timestamps use CLOCK_REALTIME, not Instant.
use serde_json::Value;
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

#[cfg(any(target_os = "android", target_os = "linux"))]
mod socket;
#[cfg(any(target_os = "android", target_os = "linux"))]
pub(super) use socket::Probe;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Stats {
    requested: AtomicBool,
    channels: [Counts; 2],
}

#[derive(Default)]
struct Counts {
    unavailable: AtomicU64,
    packets: AtomicU64,
    invalid: AtomicU64,
    gaps: AtomicU64,
    peak_us: AtomicU64,
    timed: AtomicU64,
    at_kernel: AtomicU64,
    queue_peak_us: AtomicU64,
}

impl Stats {
    pub(super) fn report(&self, mut report: Value, request: bool) -> Value {
        if request {
            self.requested.store(true, Relaxed);
        }
        if self.requested.load(Relaxed) {
            for (prefix, c) in ["audio", "video"].into_iter().zip(&self.channels) {
                for (name, value) in [
                    ("KernelUnavailable", &c.unavailable),
                    ("KernelPackets", &c.packets),
                    ("KernelInvalid", &c.invalid),
                    ("KernelGaps", &c.gaps),
                    ("KernelGapPeakUs", &c.peak_us),
                    ("ReceiveGapsTimed", &c.timed),
                    ("ReceiveGapsAtKernel", &c.at_kernel),
                    ("ReceiveGapQueuePeakUs", &c.queue_peak_us),
                ] {
                    report[format!("{prefix}{name}")] = value.load(Relaxed).into();
                }
            }
        }
        report
    }
}

struct Sample {
    arrival: Duration,
    wall: Duration,
    read: Instant,
}

// A new reader never compares its first datagram with the previous socket.
#[derive(Default)]
struct Timing(Option<Sample>);

impl Timing {
    fn record(
        &mut self,
        c: &Counts,
        read: Instant,
        wall: Option<Duration>,
        stamp: Option<Duration>,
    ) {
        let previous = self.0.take();
        let Some((arrival, wall)) = stamp.zip(wall).filter(|(a, w)| a <= w) else {
            c.invalid.fetch_add(1, Relaxed);
            return;
        };
        if let Some(prev) = previous {
            let Some(((gap, elapsed), _)) = arrival
                .checked_sub(prev.arrival)
                .zip(read.checked_duration_since(prev.read))
                .zip(wall.checked_sub(prev.wall))
                .filter(|((_, elapsed), real)| real.abs_diff(*elapsed) <= Duration::from_millis(2))
            else {
                // Missing or reversed timestamps, time adjustments and reader
                // preemption between the two clock reads all break the pair.
                c.invalid.fetch_add(1, Relaxed);
                return;
            };
            let long = Duration::from_millis(50);
            let micros = gap.as_micros() as u64;
            if micros > c.peak_us.load(Relaxed) {
                c.peak_us.fetch_max(micros, Relaxed);
            }
            if gap > long {
                c.gaps.fetch_add(1, Relaxed);
            }
            if elapsed > long {
                c.timed.fetch_add(1, Relaxed);
                if gap > long {
                    c.at_kernel.fetch_add(1, Relaxed);
                }
                c.queue_peak_us
                    .fetch_max((wall - arrival).as_micros() as u64, Relaxed);
            }
        }
        self.0 = Some(Sample {
            arrival,
            wall,
            read,
        });
        c.packets.fetch_add(1, Relaxed);
    }
}

// Linux cmsg_len and alignment use the native word size. The NEW payload
// always has two native-endian i64s, even on 32-bit Android. Copy bytes so
// that a 4-byte-aligned payload never becomes an unaligned i64 reference.
fn timestamp(mut bytes: &[u8], word: usize, level: i32, kind: i32) -> Option<Duration> {
    let header = word + 8;
    while bytes.len() >= header {
        let len = match word {
            4 => u32::from_ne_bytes(bytes[..4].try_into().ok()?) as usize,
            8 => usize::try_from(u64::from_ne_bytes(bytes[..8].try_into().ok()?)).ok()?,
            _ => return None,
        };
        let data = bytes.get(header..len)?;
        if bytes[word..word + 4] == level.to_ne_bytes()
            && bytes[word + 4..header] == kind.to_ne_bytes()
        {
            let sec = i64::from_ne_bytes(data.get(..8)?.try_into().ok()?);
            let ns = i64::from_ne_bytes(data.get(8..)?.try_into().ok()?);
            if sec <= 0 || !(0..1_000_000_000).contains(&ns) {
                return None;
            }
            return Some(Duration::new(sec as u64, ns as u32));
        }
        bytes = bytes.get(len.next_multiple_of(word)..)?;
    }
    None
}
