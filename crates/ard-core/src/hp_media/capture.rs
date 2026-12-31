// SPDX-License-Identifier: MPL-2.0
// Native presentation rules ported from vendor/viewer/ard/hp/video-sink.js.
// See vendor/viewer/LICENSE.

//! Group decoded stripes by Mac capture ID, never by arrival order. Handles in
//! this queue stay owned until presentation or until every owed row has a
//! replacement. The caller must release platform resources in the handle's Drop.

use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

use super::{AssemblyGate, MediaStamp, StreamConfig, VideoCodec, VideoPicture, rtp::extend};

#[cfg(any(test, feature = "qa"))]
#[path = "waiting.rs"]
mod waiting;

const DESKTOP_PRESSURE: usize = 24;
const DESKTOP_AGE_MS: u128 = 110;
const FORCE_PRESSURE: usize = 52;
const MAX_DECODE: usize = 256;
const MAX_DECODED: usize = 64;
const MAX_ACKS: usize = 16;
const ORDINARY_MS: u64 = 36;
const IDLE_MS: u64 = 12;
const TAIL_MS: u64 = 120;
const REPEAT_MS: u64 = 8;
const REPEATED: u8 = 3;
const STABLE: u8 = 6;
const LATE_MS: f64 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureError {
    Geometry,
    Generation,
    Order,
    Capacity,
    Held,
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Geometry => "decoded stripe does not cover the negotiated desktop",
            Self::Generation => "picture belongs to another negotiated stream",
            Self::Order => "decoder input is not in decoding order",
            Self::Capacity => "native presentation queue is full",
            Self::Held => "native presentation is on hold",
        })
    }
}
impl std::error::Error for CaptureError {}

pub struct Capture<T> {
    pub generation: u64,
    /// Extended frame number. Greater than 65535 after a wrap.
    pub source: i64,
    /// Actual visible height of a non-final stripe. Crop only the last
    /// stripe's bottom padding against the negotiated desktop height.
    pub stripe_height: u32,
    /// Whether the surface after this commit contains every desktop row.
    pub complete: bool,
    pub stripes: Vec<(u8, T)>,
    pub first_at: Instant,
    /// First submitted stripe in screen order with its own sender-report
    /// mapping, or the first submitted stripe if none is correlated.
    pub stamp: MediaStamp,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureStats {
    pub submitted: u64,
    pub decoded: u64,
    pub retired: u64,
    pub late: u64,
    pub superseded: u64,
    /// Minimum cumulative eligible output count across the negotiated stripes.
    /// As in the legacy sink, these need not belong to the same capture.
    pub stripe_sets: u64,
    pub presented: u64,
    pub commits: u64,
    /// Committed captures carrying a timestamp from a submitted stripe's SR.
    pub correlated_commits: u64,
    /// Same denominator under the original first-decoder-output selection.
    pub first_correlated_commits: u64,
    pub catch_ups: u64,
    pub input_waits: u64,
    pub adaptive_waits: u64,
    /// An early timer fired, the capture remained queued and the guarded
    /// fallback deadline was armed. Excludes prefix-tail waits.
    pub guarded_waits: u64,
    pub tail_waits: u64,
    pub tail_timeouts: u64,
}

struct Meta {
    source: i64,
    stripe: u8,
    stamp: MediaStamp,
    first_at: Instant,
}

struct Output<T> {
    don: u64,
    stamp: MediaStamp,
    frame: T,
    height: u32,
}

struct Group<T> {
    frames: [Option<Output<T>>; 4],
    mask: u8,
    first_at: Instant,
    first_correlated: bool,
    start: Instant,
    spread_ms: f64,
    wait: Wait,
}

struct Ack {
    source: i64,
    mask: u8,
    complete: bool,
    correlated: bool,
    first_correlated: bool,
}

#[derive(Clone, Copy)]
struct Run {
    source: i64,
    mask: u8,
    at: Instant,
    count: u8,
}

impl Run {
    fn continues(self, source: i64, mask: u8, now: Instant, steps: i64) -> bool {
        source > self.source
            && source <= self.source + steps
            && self.mask == mask
            && now.saturating_duration_since(self.at) <= Duration::from_millis(TAIL_MS)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timer {
    Ordinary,
    Expedite,
    Rearmed,
}

struct Wait {
    normal: u64,
    ordinary: u64,
    next: Option<u64>,
    expected: u8,
    repeating: bool,
    short: bool,
    waited: bool,
    tail: bool,
}

fn is_prefix(mask: u8, expected: u8) -> bool {
    let differing = mask ^ expected;
    differing.isolate_lowest_one() > mask
}

struct Timing {
    gate: Option<AssemblyGate>,
    guard_seen: u64,
    last_output: Option<Instant>,
    last_ack: Option<i64>,
    last_mask: u8,
    mask_run: u8,
    smooth_transitions: bool,
    dragging: bool,
    stable: u8,
    spread_ms: f64,
    repeated: Option<Run>,
    visible: bool,
}

impl Timing {
    fn invalidate(&mut self) {
        self.last_mask = 0;
        self.mask_run = 0;
        self.dragging = false;
        self.stable = 0;
    }

    fn guard(&mut self, now: Instant) {
        if let Some(gate) = &self.gate {
            gate.guard(now);
            self.guard_seen = gate.guard_until();
        }
        self.invalidate();
    }

    fn check_guard(&mut self) {
        if let Some(gate) = &self.gate
            && gate.guard_until() != self.guard_seen
        {
            self.guard_seen = gate.guard_until();
            self.invalidate();
        }
    }

    fn trained(&self, now: Instant) -> bool {
        self.visible
            && self.stable >= STABLE
            && self.gate.as_ref().is_some_and(|gate| !gate.guarded(now))
    }

    fn interactive(&self, now: Instant) -> bool {
        self.gate.as_ref().is_some_and(|g| g.interactive(now))
    }

    fn wait(&self, source: i64, mask: u8, now: Instant, full: u8, avc: bool, idle: bool) -> Wait {
        let expect_avc = avc && self.last_mask == full;
        let normal = if idle && !expect_avc {
            IDLE_MS
        } else {
            ORDINARY_MS
        };
        let repeating = self
            .repeated
            .is_some_and(|run| run.count >= REPEATED && run.continues(source, mask, now, 2));
        // Snapshot the expected regions. A late output invalidates future
        // training, but must not shorten this in-progress capture's tail.
        let expected = if self.visible
            && full == 15
            && self.last_output.is_some_and(|prev| {
                now.saturating_duration_since(prev) <= Duration::from_millis(TAIL_MS)
            })
            && ((!idle && self.last_mask == full) || self.mask_run >= 2)
        {
            self.last_mask
        } else {
            0
        };
        let trained = self.trained(now);
        let ordinary = if trained && !expect_avc {
            if repeating {
                4
            } else if idle {
                8
            } else {
                16.max((self.spread_ms + 7.0).ceil() as u64)
            }
        } else if repeating {
            REPEAT_MS
        } else {
            normal
        };
        let interactive =
            trained && self.interactive(now) && self.mask_run >= 2 && self.last_mask != full;
        let input = if self.mask_run >= 3 && self.last_mask.count_ones() > 1 {
            4.max((self.spread_ms + 3.0).ceil() as u64)
        } else {
            6.max((self.spread_ms + 5.0).ceil() as u64)
        };
        // Crossing a stripe boundary repeatedly switches between the
        // ordinary deadline and the shorter interactive one. Hold the first
        // four samples, then advance the probe by at most 1 ms per capture.
        // A full picture or a newer capture can still release it immediately.
        let input = if self.smooth_transitions && self.last_mask.count_ones() > 1 {
            let steady = self.mask_run.saturating_sub(4);
            // While dragging, leave at most a 2 ms step back up to the
            // ordinary 16 ms wait at the next boundary. Wheel and keyboard
            // input can still reach the shortest trained deadline.
            let floor = if self.dragging { 14 } else { 0 };
            input
                .max(floor)
                .max(16u64.saturating_sub(u64::from(steady)))
        } else {
            input
        };
        Wait {
            normal,
            ordinary,
            next: Some(if interactive {
                input.min(ordinary)
            } else {
                ordinary
            }),
            expected,
            repeating,
            short: false,
            waited: false,
            tail: false,
        }
    }

    fn acknowledged(&mut self, ack: &Ack, now: Instant, striped: bool) {
        let new_source = self.last_ack.is_none_or(|prev| ack.source > prev);
        if new_source {
            self.stable = if self.visible && self.last_ack == Some(ack.source - 1) {
                (self.stable + 1).min(STABLE)
            } else {
                0
            };
            self.last_ack = Some(ack.source);
        } else {
            self.guard(now);
        }
        self.repeated = if new_source && self.visible && striped && ack.mask.count_ones() == 1 {
            let count = self
                .repeated
                .filter(|r| r.continues(ack.source, ack.mask, now, 1))
                .map_or(1, |r| r.count.saturating_add(1));
            Some(Run {
                source: ack.source,
                mask: ack.mask,
                at: now,
                count,
            })
        } else {
            None
        };
        self.visible |= ack.complete;
    }
}

/// Own exactly one queue for each negotiated decoder. Submit pictures in DON
/// order, return actual *visible* dimensions in decoder callbacks, then poll
/// until empty. Call acknowledge in presentation order after successful GPU
/// commits. Recreate the queue on resize instead of reusing decoder tokens.
pub struct CaptureQueue<T> {
    config: StreamConfig,
    full: u8,
    established: u8,
    stride: Option<u32>,
    last_don: Option<u64>,
    latest: Option<i64>,
    minimum_source: Option<i64>,
    catching_up_to: Option<i64>,
    shown: [Option<(i64, u64)>; 4],
    stripe_draws: [u64; 4],
    pending: BTreeMap<u64, Meta>,
    groups: BTreeMap<i64, Group<T>>,
    decoded_count: usize,
    acks: VecDeque<Ack>,
    timing: Timing,
    held: bool,
    pub stats: CaptureStats,
}

impl<T> CaptureQueue<T> {
    pub fn new(config: StreamConfig) -> Result<Self, CaptureError> {
        let v = config.answer.video;
        if v.width == 0 || v.height == 0 || !(1..=4).contains(&v.stripes) {
            return Err(CaptureError::Geometry);
        }
        Ok(Self {
            config,
            full: (1 << v.stripes) - 1,
            established: 0,
            stride: None,
            last_don: None,
            latest: None,
            minimum_source: None,
            catching_up_to: None,
            shown: [None; 4],
            stripe_draws: [0; 4],
            pending: BTreeMap::new(),
            groups: BTreeMap::new(),
            decoded_count: 0,
            acks: VecDeque::new(),
            held: false,
            stats: CaptureStats::default(),
            timing: Timing {
                gate: None,
                guard_seen: 0,
                last_output: None,
                last_ack: None,
                last_mask: 0,
                mask_run: 0,
                smooth_transitions: false,
                dragging: false,
                stable: 0,
                spread_ms: 0.0,
                repeated: None,
                visible: false,
            },
        })
    }

    /// Ease into shorter interactive waits when the updated rows change.
    pub fn smooth_transitions(mut self) -> Self {
        self.timing.smooth_transitions = true;
        self
    }

    pub fn submit(&mut self, picture: &VideoPicture) -> Result<(), CaptureError> {
        if self.held {
            return Err(CaptureError::Held);
        }
        if picture.generation != self.config.generation || picture.codec != self.config.codec {
            return Err(CaptureError::Generation);
        }
        if picture.stripe >= self.config.answer.video.stripes {
            return Err(CaptureError::Geometry);
        }
        if self.last_don.is_some_and(|last| last >= picture.don) {
            return Err(CaptureError::Order);
        }
        if self.pending.len() >= MAX_DECODE {
            return Err(CaptureError::Capacity);
        }
        self.timing
            .gate
            .get_or_insert_with(|| picture.assembly.clone());
        let latest = self.latest.get_or_insert(i64::from(picture.frame));
        let source = extend(*latest, picture.frame);
        *latest = (*latest).max(source);
        if picture.don != 0 && picture.don == picture.assembly.repair_floor() {
            // Keep the old surface visible, but never use it to fill a sparse
            // update after a broken prediction chain.
            self.established = 0;
            self.begin_catch_up(source, picture.first_at);
        }
        self.pending.insert(
            picture.don,
            Meta {
                source,
                stripe: picture.stripe,
                stamp: picture.stamp,
                first_at: picture.first_at,
            },
        );
        self.stats.submitted += 1;
        self.last_don = Some(picture.don);
        Ok(())
    }

    /// After losing compressed input, only resume from a complete independent
    /// desktop. The caller must submit these units in order before presenting.
    /// Mark the same cut used by the assembler so old callbacks cannot fill
    /// missing rows. No decoder resources are released under the inbox lock.
    pub fn mark_restart(&self, waiting: &VecDeque<VideoPicture>) -> bool {
        let Some(first) = waiting.front() else {
            return false;
        };
        let count = usize::from(self.config.answer.video.stripes);
        if self.held
            || self.stats.commits == 0
            || !matches!(count, 1 | 4)
            || waiting.len() < count
            || !first.random_access
            || self.last_don.is_none_or(|don| first.don <= don)
            || self
                .latest
                .is_none_or(|last| extend(last, first.frame) <= last)
            || !waiting.iter().take(count).enumerate().all(|(i, p)| {
                p.generation == self.config.generation
                    && p.codec == self.config.codec
                    && first.don.checked_add(i as u64) == Some(p.don)
                    && p.stripe as usize == i
                    && p.frame == first.frame
            })
        {
            return false;
        }
        first.assembly.repair_at(first.don);
        first.assembly.repair_floor() == first.don
    }

    /// Retire a decoder token explicitly consumed as a reference without
    /// producing an output. Never use this to skip an unsubmitted access unit.
    pub fn retire(&mut self, don: u64) -> bool {
        let retired = self.pending.remove(&don).is_some();
        self.stats.retired += u64::from(retired);
        retired
    }

    /// Only after the worker confirms a queued input never entered the codec.
    /// The successor must be a complete, independently decodable desktop.
    pub fn skip_before_decode(&mut self, don: u64) -> bool {
        if self.held
            || self.full != 1
            || self.config.codec != VideoCodec::H264
            || self.stats.commits == 0
            || self.last_don.is_none_or(|last| don >= last)
        {
            return false;
        }
        self.pending.remove(&don).is_some()
    }

    pub fn backlog(&self) -> usize {
        self.pending.len() + self.acks.len()
    }

    pub fn holding(&self) -> bool {
        self.held
    }

    /// Freeze the last committed surface while the next decoder starts.
    /// Platform outputs still held here are released immediately.
    pub fn hold(&mut self) {
        self.held = true;
        self.catching_up_to = None;
        self.pending.clear();
        self.groups.clear();
        self.acks.clear();
        self.decoded_count = 0;
    }

    pub fn note_desktop_input(&mut self, now: Instant, dragging: bool) {
        self.timing.dragging = dragging;
        self.note_input(now);
    }

    pub fn note_input(&self, now: Instant) {
        if !self.held
            && let Some(gate) = &self.timing.gate
        {
            gate.note_input(now);
        }
    }

    fn newer(&self, stripe: u8, source: i64, don: u64) -> bool {
        self.shown[usize::from(stripe)].is_none_or(|pair| (source, don) > pair)
    }

    fn geometry(&mut self, stripe: u8, width: u32, height: u32) -> bool {
        let v = self.config.answer.video;
        if width < u32::from(v.width) || height == 0 || height > u32::from(u16::MAX) {
            return false;
        }
        let last = v.stripes - 1;
        if self.stride.is_none() && (stripe < last || last == 0) {
            let Some(tail) = u32::from(v.height).checked_sub(u32::from(last) * height) else {
                return false;
            };
            if tail == 0
                || tail > height
                || self.groups.values().any(|g| {
                    g.frames[usize::from(last)]
                        .as_ref()
                        .is_some_and(|frame| frame.height < tail)
                })
            {
                return false;
            }
            self.stride = Some(height);
        }
        if let Some(stride) = self.stride {
            let needed = if stripe == last {
                u32::from(v.height) - u32::from(last) * stride
            } else {
                stride
            };
            return height >= needed;
        }
        true
    }

    pub fn decoded(
        &mut self,
        don: u64,
        width: u32,
        height: u32,
        frame: T,
        now: Instant,
    ) -> Result<(), CaptureError> {
        let Some(meta) = self.pending.remove(&don) else {
            // A retired, duplicate or stale callback cannot steal another
            // picture's slot. Its owned surface drops on this path.
            self.stats.late += 1;
            return Ok(());
        };
        let Meta {
            source,
            stripe,
            stamp,
            first_at,
        } = meta;
        let i = usize::from(stripe);
        self.stats.decoded += 1;
        if self.minimum_source.is_some_and(|floor| source < floor) {
            // A surface already in the decoder may beat the omission notice.
            // Drop the handle immediately while preserving its reference work.
            self.stats.superseded += 1;
            return Ok(());
        }
        self.stripe_draws[i] += 1;
        if self.stripe_draws[i] == self.stats.stripe_sets + 1
            && self.stripe_draws[..usize::from(self.config.answer.video.stripes)]
                .iter()
                .all(|&n| n > self.stats.stripe_sets)
        {
            self.stats.stripe_sets += 1;
        }
        self.timing.check_guard();
        let previous = self.groups.get(&source).and_then(|g| g.frames[i].as_ref());
        if !self.newer(stripe, source, don) || previous.is_some_and(|f| f.don > don) {
            self.stats.late += 1;
            self.timing.guard(now);
            return Ok(());
        }
        if previous.is_none() && self.decoded_count >= MAX_DECODED {
            self.hold();
            return Err(CaptureError::Capacity);
        }
        if !self.geometry(stripe, width, height) {
            self.hold();
            return Err(CaptureError::Geometry);
        }
        let idle = self.established == self.full
            && self.groups.is_empty()
            && self.timing.last_output.is_none_or(|prev| {
                now.saturating_duration_since(prev) >= Duration::from_millis(ORDINARY_MS)
            });
        let group = self.groups.entry(source).or_insert_with(|| Group {
            frames: std::array::from_fn(|_| None),
            mask: 0,
            first_at,
            first_correlated: stamp.sender_ntp.is_some(),
            start: now,
            spread_ms: 0.0,
            wait: self.timing.wait(
                source,
                1 << stripe,
                now,
                self.full,
                self.config.codec == VideoCodec::H264,
                idle,
            ),
        });
        self.timing.last_output = Some(now);
        group.first_at = group.first_at.min(first_at);
        group.spread_ms = now.saturating_duration_since(group.start).as_secs_f64() * 1000.0;
        if group.spread_ms >= LATE_MS {
            self.timing.guard(now);
        }
        if group.frames[i]
            .replace(Output {
                don,
                stamp,
                frame,
                height,
            })
            .is_none()
        {
            self.decoded_count += 1;
        } else {
            self.stats.superseded += 1;
        }
        group.mask |= 1 << stripe;
        if group.wait.tail {
            group.wait.next = Some(group.wait.ordinary);
        }
        Ok(())
    }

    fn owed(&self, source: i64) -> (u8, u8) {
        let mut earlier = 0;
        let mut same = 0;
        for (&don, p) in &self.pending {
            if p.source > source
                || self.minimum_source.is_some_and(|floor| p.source < floor)
                || !self.newer(p.stripe, p.source, don)
            {
                continue;
            }
            let current = self
                .groups
                .get(&p.source)
                .and_then(|g| g.frames[usize::from(p.stripe)].as_ref());
            if current.is_some_and(|out| out.don > don) {
                continue;
            }
            if p.source == source {
                same |= 1 << p.stripe;
            } else {
                earlier |= 1 << p.stripe;
            }
        }
        (earlier, same)
    }

    fn check_timer(&mut self, source: i64, now: Instant) -> Timer {
        let single = self.groups.len() == 1;
        let Some(g) = self.groups.get_mut(&source) else {
            return Timer::Ordinary;
        };
        if g.mask == self.full {
            return Timer::Ordinary;
        }
        let wait = &mut g.wait;
        let elapsed = now.saturating_duration_since(g.start).as_millis() as u64;
        if wait.next.is_none_or(|deadline| elapsed < deadline) {
            return Timer::Ordinary;
        }
        wait.next = None;
        if wait.expected != 0
            && elapsed >= wait.ordinary
            && elapsed < TAIL_MS
            && is_prefix(g.mask, wait.expected)
        {
            if !wait.tail {
                self.stats.tail_waits += 1;
            }
            wait.tail = true;
            wait.next = Some(TAIL_MS);
            return Timer::Ordinary;
        }
        if wait.tail && elapsed >= TAIL_MS {
            self.stats.tail_timeouts += 1;
        }
        wait.tail = false;
        if elapsed >= wait.normal {
            wait.waited = true;
            return Timer::Ordinary;
        }
        if wait.repeating && elapsed >= REPEAT_MS {
            wait.short = true;
        } else if (elapsed >= wait.ordinary
            || (self.timing.interactive(now)
                && self.timing.mask_run >= 2
                && g.mask == self.timing.last_mask))
            && self.timing.trained(now)
            && self.timing.last_ack == Some(source - 1)
            && self.latest == Some(source)
            && single
            && self.acks.is_empty()
            && self.pending.is_empty()
            && self
                .timing
                .gate
                .as_ref()
                .is_some_and(|gate| !gate.blocks(source as u16, true))
            && (!wait.repeating
                || self
                    .timing
                    .repeated
                    .is_some_and(|r| r.continues(source, g.mask, now, 1)))
        {
            self.stats.adaptive_waits += 1;
            if elapsed < wait.ordinary {
                self.stats.input_waits += 1;
            }
            return Timer::Expedite;
        }
        let fallback = if wait.repeating && !wait.short {
            REPEAT_MS
        } else {
            wait.normal
        };
        wait.next = Some(if elapsed < wait.ordinary {
            fallback.min(wait.ordinary)
        } else {
            fallback
        });
        Timer::Rearmed
    }

    fn eligible(&self, source: i64, last: i64, expedited: bool, now: Instant) -> bool {
        let g = &self.groups[&source];
        if g.mask == self.full {
            return true;
        }
        // Do not expose a replacement video layer until all initial rows
        // have been decoded. No old-generation pixels serve as its base.
        if self.established != self.full {
            return false;
        }
        let Some(gate) = &self.timing.gate else {
            return false;
        };
        if !g.wait.waited && !expedited && source == last {
            return g.wait.short
                && self.groups.len() == 1
                && self.timing.visible
                && self.acks.is_empty()
                && self.pending.is_empty()
                && self.latest == Some(source)
                && self
                    .timing
                    .repeated
                    .is_some_and(|r| r.count >= REPEATED && r.continues(source, g.mask, now, 1))
                && !gate.blocks(source as u16, true);
        }
        !gate.blocks(source as u16, false)
    }

    /// Recheck after every output, acknowledgement, assembly wake or timer.
    /// A newer sparse update can supersede older decoder debt only when it
    /// covers all of those dirty regions. Whole desktops may supersede any.
    pub fn poll(&mut self, now: Instant) -> Option<Capture<T>> {
        if self.held || self.acks.len() >= MAX_ACKS {
            return None;
        }
        let stride = self.stride?;
        let first = *self.groups.first_key_value()?.0;
        let last = *self.groups.last_key_value()?.0;
        self.timing.check_guard();
        let timer = self.check_timer(last, now);
        let mut source = None;
        let mut debt = 0u8;
        for (&n, g) in &self.groups {
            let (earlier, same) = self.owed(n);
            let eligible =
                same == 0 && self.eligible(n, last, n == last && timer == Timer::Expedite, now);
            if eligible && earlier == 0 && n == first {
                source = Some(n);
                break;
            }
            if eligible && (earlier | debt) & !g.mask == 0 {
                source = Some(n);
            }
            debt |= g.mask;
        }
        if timer == Timer::Rearmed && source != Some(last) {
            self.stats.guarded_waits += 1;
        }
        let source = source?;
        let last_don = self.last_don?;
        let gate = self.timing.gate.as_ref()?;
        // A sparse timer can expire while a fragment is missing. Seeing the
        // hole clear before the decoder has received the other stripes must
        // not expose a partial update. Once a newer capture has reached us,
        // normal decoder debt checks suffice, even under continuous input.
        if last_don < gate.repair_floor()
            || (self.latest == Some(source)
                && self.groups[&source].mask != self.full
                && last_don < gate.released())
        {
            return None;
        }
        while self
            .groups
            .first_key_value()
            .is_some_and(|(&n, _)| n < source)
        {
            let (_, g) = self.groups.pop_first().unwrap();
            self.stats.superseded += u64::from(g.mask.count_ones());
            self.decoded_count -= g.mask.count_ones() as usize;
        }
        let g = self.groups.remove(&source)?;
        self.decoded_count -= g.mask.count_ones() as usize;
        self.timing.mask_run = if self.timing.last_mask == g.mask {
            self.timing.mask_run.saturating_add(1)
        } else {
            1
        };
        self.timing.last_mask = g.mask;
        self.timing.spread_ms = (self.timing.spread_ms * 0.93).max(g.spread_ms.min(LATE_MS));
        let mut stripes = Vec::with_capacity(g.mask.count_ones() as usize);
        // A capture can span independent SSRCs. The first decoded output
        // may have no sender report, or may already have been replaced.
        // Choose by stripe index only, never by observed latency. Use the
        // selected stripe's own (RTP, NTP) projection without extrapolating
        // from another source or a prior capture.
        let stamp = g
            .frames
            .iter()
            .flatten()
            .find(|out| out.stamp.sender_ntp.is_some())
            .or_else(|| g.frames.iter().flatten().next())?
            .stamp;
        for (i, out) in g.frames.into_iter().enumerate() {
            if let Some(output) = out {
                self.shown[i] = Some((source, output.don));
                stripes.push((i as u8, output.frame));
            }
        }
        self.established |= g.mask;
        let complete = self.established == self.full;
        self.acks.push_back(Ack {
            source,
            mask: g.mask,
            complete,
            correlated: stamp.sender_ntp.is_some(),
            first_correlated: g.first_correlated,
        });
        self.stats.presented += 1;
        Some(Capture {
            generation: self.config.generation,
            source,
            stripe_height: stride,
            complete,
            stripes,
            first_at: g.first_at,
            stamp,
        })
    }

    /// Earliest timer still needed after poll returned None. The decoder
    /// callbacks and FIFO presentation acknowledgements are independent wakes.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.held || self.acks.len() >= MAX_ACKS {
            return None;
        }
        let (&source, g) = self.groups.last_key_value()?;
        if g.mask == self.full || self.established != self.full {
            return None;
        }
        if let Some(ms) = g.wait.next {
            return Some(now.max(g.start + Duration::from_millis(ms)));
        }
        // An assembler hole can clear with no new decoded output, e.g. when
        // a later fragment proves which capture the missing DON belongs to.
        if self
            .timing
            .gate
            .as_ref()
            .is_some_and(|gate| gate.blocks(source as u16, false))
        {
            return Some(now + Duration::from_millis(4));
        }
        None
    }

    /// Only confirmed FIFO presentations can train shorter interactive waits.
    pub fn acknowledge(&mut self, source: i64, now: Instant) -> bool {
        if self.acks.front().is_none_or(|ack| ack.source != source) {
            return false;
        }
        let ack = self.acks.pop_front().unwrap();
        self.timing.check_guard();
        self.timing.acknowledged(&ack, now, self.full > 1);
        if let Some(target) = self.catching_up_to {
            self.timing.invalidate();
            if source >= target {
                self.catching_up_to = None;
            }
        }
        self.stats.commits += 1;
        self.stats.correlated_commits += u64::from(ack.correlated);
        self.stats.first_correlated_commits += u64::from(ack.first_correlated);
        true
    }

    /// Return the DONs eligible for *reference-only decode* under sustained
    /// queue pressure. All access units still pass through the same decoder.
    /// No caller is obliged to use this optimization.
    pub fn reference_only(&self, now: Instant, android: bool) -> Vec<u64> {
        let Some(source) = self.catch_up_target(now, android) else {
            return Vec::new();
        };
        self.pending
            .iter()
            .filter_map(|(&don, p)| (p.source < source).then_some(don))
            .collect()
    }

    /// A decoder has accepted an omission request. Do not issue another
    /// skip until this complete desktop or a newer one is acknowledged.
    pub fn catching_up(&self) -> bool {
        self.catching_up_to.is_some()
    }

    /// Commit a nonempty subset returned by reference_only, using the same
    /// instant and with no intervening queue mutation. Continue to call
    /// retire(don) on each actual decoder completion, never at request time.
    pub fn commit_reference_only(&mut self, now: Instant, android: bool, omitted: &[u64]) -> bool {
        if omitted.is_empty() {
            return false;
        }
        let Some(source) = self.catch_up_target(now, android) else {
            return false;
        };
        if !omitted
            .iter()
            .all(|don| self.pending.get(don).is_some_and(|p| p.source < source))
        {
            return false;
        }
        self.begin_catch_up(source, now);
        true
    }

    fn begin_catch_up(&mut self, source: i64, now: Instant) {
        self.timing.guard(now);
        self.catching_up_to = Some(source);
        self.minimum_source = Some(source);
        self.stats.catch_ups += 1;
        while self
            .groups
            .first_key_value()
            .is_some_and(|(&n, _)| n < source)
        {
            let (_, g) = self.groups.pop_first().unwrap();
            self.stats.superseded += u64::from(g.mask.count_ones());
            self.decoded_count -= g.mask.count_ones() as usize;
        }
    }

    fn catch_up_target(&self, now: Instant, android: bool) -> Option<i64> {
        let stripes = usize::from(self.config.answer.video.stripes);
        let queued = self.pending.len();
        let threshold = if android {
            5 * stripes
        } else {
            DESKTOP_PRESSURE
        };
        if self.held || self.catching_up() || self.established != self.full || queued < threshold {
            return None;
        }
        let oldest = self.pending.values().map(|p| p.first_at).min().unwrap();
        let age = now.saturating_duration_since(oldest).as_millis();
        if queued < FORCE_PRESSURE && age < if android { 80 } else { DESKTOP_AGE_MS } {
            return None;
        }
        let mut masks = BTreeMap::<i64, u8>::new();
        for p in self.pending.values() {
            if self.minimum_source.is_some_and(|floor| p.source <= floor) {
                continue;
            }
            *masks.entry(p.source).or_default() |= 1 << p.stripe;
        }
        let mut source = self.latest?;
        if self.minimum_source.is_some_and(|floor| source <= floor) {
            return None;
        }
        if android && ((stripes == 1 && queued < 12 && age < 200) || (stripes > 1 && queued < 64)) {
            let skip = if queued < 8 * stripes { 1 } else { 2 };
            if let Some((&n, _)) = masks
                .iter()
                .skip(skip)
                .find(|(_, mask)| **mask == self.full)
            {
                source = n;
            }
        }
        let covered = self.groups.get(&source).map_or(0, |g| g.mask)
            | masks.get(&source).copied().unwrap_or(0);
        if covered != self.full {
            return None;
        }
        Some(source)
    }
}
