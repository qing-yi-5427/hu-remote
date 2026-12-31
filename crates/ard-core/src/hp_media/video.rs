// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard/hp/rtp-video.js. See vendor/viewer/LICENSE.

//! One bitstream across all SSRCs. The decoding order number (DON) orders
//! pictures for the decoder, while the capture number groups dirty stripes
//! for presentation. Neither counter orders RTP fragments within a picture.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use super::{
    MediaStamp, StreamConfig, VideoCodec,
    nal::{self, AccessUnit, Part},
    rtp::{Rtp, delta, extend},
};

pub(super) const MAX_BYTES: usize = 64 << 20;
const MAX_BUFFERED: usize = 512;
const MAX_PARTS: usize = 8192;
const IDLE: Duration = Duration::from_millis(1000);
const REORDER: Duration = Duration::from_millis(40);

/// One coded stripe, ready to pass directly to a native decoder. Use DON as
/// the decoder's opaque callback token, not the RTP timestamp (which can be
/// shared by several stripes). Discard callbacks from earlier generations.
pub struct VideoPicture {
    pub generation: u64,
    pub don: u64,
    pub frame: u16,
    pub stripe: u8,
    pub key: bool,
    pub random_access: bool,
    pub codec: VideoCodec,
    pub data: Vec<u8>,
    pub timestamp: u32,
    pub first_at: Instant,
    pub stamp: MediaStamp,
    pub assembly: AssemblyGate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssemblyStats {
    pub packets: u64,
    pub ignored: u64,
    pub malformed: u64,
    pub duplicates: u64,
    pub pictures: u64,
    pub discarded: u64,
    pub skipped: u64,
    pub keys: u64,
    pub buffered: usize,
    pub buffered_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stall {
    pub expected_don: Option<u64>,
    pub buffered: usize,
}

// Keep one generation-specific signal for the presentation queue. A short
// high-frequency input window never opens when a sequence hole is observed.
struct Gate {
    origin: Instant,
    pending: AtomicU32,
    released: AtomicU64,
    repair_floor: AtomicU64,
    decoder_refresh: AtomicBool,
    guard_until: AtomicU64,
    input_until: AtomicU64,
}

const PENDING: u32 = 1 << 16;
const UNKNOWN: u32 = 1 << 17;

#[derive(Clone)]
pub struct AssemblyGate(Arc<Gate>);

impl AssemblyGate {
    pub fn new(now: Instant) -> Self {
        Self(Arc::new(Gate {
            origin: now,
            pending: AtomicU32::new(0),
            released: AtomicU64::new(0),
            repair_floor: AtomicU64::new(0),
            decoder_refresh: AtomicBool::new(false),
            guard_until: AtomicU64::new(0),
            input_until: AtomicU64::new(0),
        }))
    }

    // Moving pictures out of the assembler does not synchronously submit
    // them to the decoder. Publish the last released DON before clearing
    // pending, including when a single late packet releases a whole batch.
    pub(super) fn release_through(&self, don: u64) {
        self.0.released.store(don, Ordering::Release);
    }

    pub(super) fn released(&self) -> u64 {
        self.0.released.load(Ordering::Acquire)
    }

    // Publish the cut before clearing the hole. Decoder callbacks and poll()
    // can run before the first replacement unit reaches the presentation queue.
    pub(super) fn repair_at(&self, don: u64) {
        // An independent decoder restart may be selected while the network
        // has already advanced to a later complete replacement.
        self.0.repair_floor.fetch_max(don, Ordering::Release);
    }

    pub(super) fn repair_floor(&self) -> u64 {
        self.0.repair_floor.load(Ordering::Acquire)
    }

    /// The delivery callback can lose compressed units while the decoder
    /// is blocked. Let this generation's media worker send the request.
    pub fn request_decoder_refresh(&self) {
        self.0.decoder_refresh.store(true, Ordering::Release);
    }

    pub fn blocks(&self, frame: u16, include_future: bool) -> bool {
        let state = self.0.pending.load(Ordering::Acquire);
        state & UNKNOWN != 0
            || (state & PENDING != 0 && (include_future || delta(state as u16, frame) <= 0))
    }

    fn micros(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.0.origin).as_micros() as u64
    }

    pub(super) fn guard(&self, now: Instant) {
        self.0.input_until.store(0, Ordering::Release);
        self.0
            .guard_until
            .store(self.micros(now) + 500_000, Ordering::Release);
    }

    pub fn note_input(&self, now: Instant) {
        self.0
            .input_until
            .store(self.micros(now) + 140_000, Ordering::Release);
    }

    pub(super) fn interactive(&self, now: Instant) -> bool {
        self.micros(now) < self.0.input_until.load(Ordering::Acquire)
    }

    pub(super) fn guard_until(&self) -> u64 {
        self.0.guard_until.load(Ordering::Acquire)
    }

    pub(super) fn guarded(&self, now: Instant) -> bool {
        self.micros(now) < self.guard_until()
    }
}

struct Piece {
    order: i16,
    part: Part,
    offset: u32,
    len: u16,
}

#[derive(Default)]
struct Fragments {
    first_seq: i64,
    ordered: Vec<Piece>,
    bytes: Vec<u8>,
}

impl Fragments {
    fn order(&self, seq: i64) -> i16 {
        delta(seq as u16, self.first_seq as u16)
    }

    fn locate(&self, seq: i64) -> Result<usize, usize> {
        let order = self.order(seq);
        if self.ordered.last().is_none_or(|last| order > last.order) {
            return Err(self.ordered.len());
        }
        self.ordered.binary_search_by_key(&order, |part| part.order)
    }

    fn has(&self, seq: i64) -> bool {
        self.first_seq + i64::from(self.order(seq)) == seq && self.locate(seq).is_ok()
    }

    fn insert(&mut self, at: usize, seq: i64, part: Part, payload: &[u8]) {
        if self.ordered.is_empty() {
            self.first_seq = seq;
        }
        self.ordered.insert(
            at,
            Piece {
                order: self.order(seq),
                part,
                offset: self.bytes.len() as u32,
                len: payload.len() as u16,
            },
        );
        self.bytes.extend_from_slice(payload);
    }

    /// Within one fragmented NAL, a continuation requires its immediate
    /// predecessor and a non-final fragment its immediate successor on this
    /// SSRC (RFC 6184 §5.8, RFC 7798 §4.4.3). Don't infer packet numbers
    /// between separate NALs, or from the picture's advertised count.
    fn missing_expired_fragment(&self, highest: i64) -> bool {
        let cutoff = highest - super::srtp::REPLAY as i64;
        let seq = |piece: &Piece| self.first_seq + i64::from(piece.order);
        for (i, piece) in self.ordered.iter().enumerate() {
            let n = seq(piece);
            if n - 1 > cutoff {
                break;
            }
            let Part::Fragment(_, fu) = piece.part else {
                continue;
            };
            if fu & 0x80 == 0 && (i == 0 || seq(&self.ordered[i - 1]) != n - 1) {
                return true;
            }
            if fu & 0x40 == 0
                && n < cutoff
                && self
                    .ordered
                    .get(i + 1)
                    .is_none_or(|next| seq(next) != n + 1)
            {
                return true;
            }
        }
        false
    }

    fn assemble(&self, codec: VideoCodec) -> Option<AccessUnit> {
        nal::assemble(
            codec,
            self.ordered.iter().map(|p| {
                let start = p.offset as usize;
                (p.part, &self.bytes[start..start + usize::from(p.len)])
            }),
            self.bytes.len(),
        )
    }
}

struct Picture {
    stripe: u8,
    frame: u16,
    count: usize,
    first: Instant,
    updated: Instant,
    timestamp: u32,
    stamp: MediaStamp,
    fragments: Fragments,
    built: Option<AccessUnit>,
}

impl Picture {
    fn bytes(&self) -> usize {
        self.built
            .as_ref()
            .map_or(self.fragments.bytes.len(), |unit| unit.data.len())
    }
}

struct Parameters {
    stripe: u8,
    seq: i64,
    bytes: Vec<u8>,
}

pub(super) struct VideoAssembler {
    config: StreamConfig,
    pub stats: AssemblyStats,
    pub ready: VecDeque<VideoPicture>,
    pub gate: AssemblyGate,
    pub stall: Option<Stall>,
    pub allow_resync: bool,
    pub stall_after: Duration,
    params: VecDeque<Parameters>,
    highest_seq: [Option<i64>; 4],
    pictures: BTreeMap<i64, Picture>,
    recycled: Vec<Fragments>,
    first: Option<i64>,
    reference: Option<i64>,
    next: Option<i64>,
    last_frame: Option<u16>,
    repair_don: Option<i64>,
    pub(super) refresh_at: Option<Instant>,
    provisional: Option<(i64, Instant)>,
    stalled: bool,
}

impl VideoAssembler {
    pub fn new(config: StreamConfig, now: Instant) -> Self {
        Self {
            config,
            stats: AssemblyStats::default(),
            ready: VecDeque::new(),
            gate: AssemblyGate::new(now),
            stall: None,
            allow_resync: config.answer.video.stripes == 1,
            stall_after: Duration::from_millis(200),
            params: VecDeque::new(),
            highest_seq: [None; 4],
            pictures: BTreeMap::new(),
            recycled: Vec::new(),
            first: None,
            reference: None,
            next: None,
            last_frame: None,
            repair_don: None,
            refresh_at: None,
            provisional: None,
            stalled: false,
        }
    }

    pub fn push(&mut self, rtp: &Rtp<'_>, now: Instant, stamp: MediaStamp) {
        self.stats.packets += 1;
        if self.stalled {
            self.stats.ignored += 1;
            return;
        }
        self.collect(rtp, now, stamp);
        self.tick(now);
    }

    fn collect(&mut self, rtp: &Rtp<'_>, now: Instant, stamp: MediaStamp) {
        let video = self.config.answer.video;
        let stripe = rtp.ssrc.wrapping_sub(video.ssrc);
        if stripe >= u32::from(video.stripes) || rtp.extension.len() != 8 {
            self.stats.ignored += 1;
            return;
        }
        let stripe = stripe as u8;
        let count = usize::from(u16::from_be_bytes([rtp.extension[4], rtp.extension[5]]));
        let frame = u16::from_be_bytes([rtp.extension[6], rtp.extension[7]]);
        if !(1..=MAX_PARTS).contains(&count) || !(1..=65535).contains(&rtp.payload.len()) {
            self.stats.malformed += 1;
            return;
        }
        let Some(parsed) = nal::parse(rtp.payload, self.config.codec) else {
            self.stats.malformed += 1;
            return;
        };
        let reference = self.highest_seq[usize::from(stripe)].get_or_insert(i64::from(rtp.seq));
        let seq = extend(*reference, rtp.seq);
        *reference = (*reference).max(seq);
        if matches!(parsed.part, Part::AvcParameters) {
            // This envelope is not a picture. Its count and frame fields can
            // disagree with the adjacent packet that determines the actual DON.
            if let Some((&don, _)) = self.pictures.iter().find(|(_, p)| {
                p.stripe == stripe
                    && p.built.is_none()
                    && p.fragments.ordered.len() < p.count
                    && p.fragments.has(seq + 1)
            }) {
                self.add(don, seq, parsed.part, rtp.payload, now);
            } else {
                if self.params.len() >= 64 {
                    self.params.pop_front();
                }
                if let Some(index) = self
                    .params
                    .iter()
                    .position(|p| p.stripe == stripe && p.seq == seq)
                {
                    self.params.remove(index);
                }
                self.params.push_back(Parameters {
                    stripe,
                    seq,
                    bytes: rtp.payload.to_vec(),
                });
            }
            return;
        }
        let wire = parsed.don.unwrap_or(frame);
        let reference = *self.reference.get_or_insert(i64::from(wire));
        let don = extend(self.next.unwrap_or(reference), wire);
        if self.next.is_some_and(|n| don < n) {
            if self.first.is_some_and(|n| don >= n) {
                self.stats.duplicates += 1;
            } else {
                self.stats.ignored += 1;
            }
            return;
        }
        let pic = self.pictures.entry(don).or_insert_with(|| Picture {
            stripe,
            frame,
            count,
            first: now,
            updated: now,
            timestamp: rtp.timestamp,
            stamp,
            fragments: if count > 1 {
                self.recycled.pop().unwrap_or_default()
            } else {
                Fragments::default()
            },
            built: None,
        });
        if pic.stripe != stripe || pic.count != count {
            self.stats.malformed += 1;
            return;
        }
        if let Some(i) = self
            .params
            .iter()
            .position(|p| p.stripe == stripe && p.seq == seq - 1)
        {
            let previous = self.params.remove(i).unwrap();
            if pic.built.is_none()
                && pic.fragments.ordered.len() + 1 < count
                && !pic.fragments.has(seq)
            {
                self.add(don, seq - 1, Part::AvcParameters, &previous.bytes, now);
                if self.stalled {
                    return;
                }
            }
        }
        self.add(don, seq, parsed.part, rtp.payload, now);
    }

    fn add(&mut self, don: i64, seq: i64, part: Part, payload: &[u8], now: Instant) {
        let pic = self.pictures.get_mut(&don).unwrap();
        let index = match pic.fragments.locate(seq) {
            Err(index) if pic.built.is_none() => index,
            _ => {
                self.stats.duplicates += 1;
                return;
            }
        };
        if pic.fragments.ordered.len() >= pic.count {
            self.stats.malformed += 1;
            return;
        }
        if self.stats.buffered_bytes + payload.len() > MAX_BYTES {
            self.stop(0);
            return;
        }
        pic.updated = now;
        let direct = pic.count == 1;
        let complete = if direct {
            // Most partial desktop updates fit in one datagram. Build the
            // Annex B unit directly out of the authenticated receive buffer.
            nal::assemble(self.config.codec, [(part, payload)], payload.len())
        } else {
            pic.fragments.insert(index, seq, part, payload);
            self.stats.buffered_bytes += payload.len();
            if pic.fragments.ordered.len() < pic.count {
                return;
            }
            pic.fragments.assemble(self.config.codec)
        };
        let Some(unit) = complete else {
            if direct {
                pic.fragments.insert(index, seq, part, payload);
                self.stats.buffered_bytes += payload.len();
            }
            self.stats.malformed += 1;
            return;
        };
        self.stats.buffered_bytes -= pic.fragments.bytes.len();
        self.stats.buffered_bytes += unit.data.len();
        if self.stats.buffered_bytes > MAX_BYTES {
            self.stop(0);
            return;
        }
        if !direct {
            let mut fragments = std::mem::take(&mut pic.fragments);
            if self.recycled.len() < 4 && fragments.bytes.capacity() <= (1 << 20) {
                fragments.bytes.clear();
                fragments.ordered.clear();
                self.recycled.push(fragments);
            }
        }
        let key = unit.key;
        let provisional = self.config.initial
            && self.config.answer.video.stripes > 1
            && self.config.codec == VideoCodec::H264
            && !unit.random_access
            && pic.stripe != 0;
        let frame = pic.frame;
        pic.built = Some(unit);
        // A newer capture still arriving behind the same hole after the
        // reorder interval gives the sender more time to return an IDR.
        // Move only the request. emit() cancels it if this unit fills the gap.
        if self
            .refresh_at
            .is_some_and(|at| now < at && at - now <= REORDER)
            && self.pictures.values().any(|p| {
                p.built.is_some()
                    && delta(frame, p.frame) >= 2
                    && now.saturating_duration_since(p.updated) >= REORDER
            })
        {
            self.refresh_at = Some(now);
        }
        if self.next.is_none() && key {
            if provisional {
                // A later stripe's intra slice must not discard the first
                // stripe's partially assembled IDR. Never renew this interval.
                let candidate = self.provisional.get_or_insert((don, now + REORDER));
                candidate.0 = candidate.0.min(don);
                return;
            }
            self.start(don);
        }
        self.emit();
    }

    fn start(&mut self, don: i64) {
        self.provisional = None;
        self.discard_before(don, false);
        let start = if don < 0 {
            self.pictures = std::mem::take(&mut self.pictures)
                .into_iter()
                .map(|(n, p)| (n + 65536, p))
                .collect();
            don + 65536
        } else {
            don
        };
        self.first = Some(start);
        self.next = Some(start);
    }

    fn discard_before(&mut self, don: i64, resync: bool) {
        while self
            .pictures
            .first_key_value()
            .is_some_and(|(&n, _)| n < don)
        {
            let (_, pic) = self.pictures.pop_first().unwrap();
            self.stats.buffered_bytes -= pic.bytes();
            if resync {
                self.stats.skipped += 1;
            } else {
                self.stats.discarded += 1;
            }
        }
    }

    fn emit(&mut self) {
        let Some(mut don) = self.next else { return };
        while self
            .pictures
            .get(&don)
            .is_some_and(|pic| pic.built.is_some())
        {
            let pic = self.pictures.remove(&don).unwrap();
            let unit = pic.built.unwrap();
            self.stats.buffered_bytes -= unit.data.len();
            self.stats.pictures += 1;
            if self.last_frame.is_none_or(|f| delta(pic.frame, f) > 0) {
                self.last_frame = Some(pic.frame);
            }
            self.stats.keys += u64::from(unit.key);
            self.ready.push_back(VideoPicture {
                generation: self.config.generation,
                don: don as u64,
                frame: pic.frame,
                stripe: pic.stripe,
                key: unit.key,
                random_access: unit.random_access,
                codec: self.config.codec,
                data: unit.data,
                timestamp: pic.timestamp,
                first_at: pic.first,
                stamp: pic.stamp,
                assembly: self.gate.clone(),
            });
            don += 1;
        }
        if self.next != Some(don) {
            self.gate.release_through((don - 1) as u64);
            self.refresh_at = None;
        }
        self.next = Some(don);
        // Keep the first complete later unit's deadline even when many
        // more pictures arrive. A new gap needs its own evidence.
        if self.refresh_at.is_none() && self.can_refresh(don) {
            self.refresh_at = self
                .pictures
                .range((don + 1)..)
                .filter_map(|(_, p)| p.built.as_ref().map(|_| p.updated))
                .min()
                .map(|at| at + 2 * REORDER);
        }
    }

    fn can_refresh(&self, don: i64) -> bool {
        let stripes = self.config.answer.video.stripes;
        !self.pictures.is_empty()
            && matches!(stripes, 1 | 4)
            && self.config.feedback.full_intra
            && self.stats.pictures >= u64::from(stripes)
            && self.repair_don != Some(don)
    }

    fn stop(&mut self, buffered: usize) {
        self.stall = Some(Stall {
            expected_don: self.next.map(|n| n as u64),
            buffered,
        });
        self.stalled = true;
        self.refresh_at = None;
        self.pictures.clear();
        self.params.clear();
        self.stats.buffered_bytes = 0;
        self.stats.buffered = 0;
        self.gate.0.pending.store(UNKNOWN, Ordering::Release);
    }

    /// Ask once without discarding late packets or renewing the assembly timeout.
    pub fn request_refresh(&mut self, now: Instant) -> bool {
        let Some(next) = self.next else { return false };
        let requested = &self.gate.0.decoder_refresh;
        let decoder = requested.load(Ordering::Acquire)
            && requested.swap(false, Ordering::AcqRel)
            && self.config.feedback.full_intra
            && !self.stalled;
        // A static desktop can end on an incomplete update. With no complete
        // unit behind it, wait a full stall interval since the last progress.
        // The regular stream poll also runs when no new packets arrive.
        let due = self.refresh_at.map_or_else(
            || {
                self.can_refresh(next)
                    && self.pictures.values().all(|p| {
                        p.built.is_none()
                            && p.fragments.ordered.len() < p.count
                            && now.saturating_duration_since(p.updated) >= self.stall_after
                    })
            },
            |at| now >= at,
        );
        if !due {
            return decoder;
        }
        self.refresh_at = None;
        self.repair_don = Some(next);
        self.replacement(next).is_none() || decoder
    }

    fn replacement(&self, next: i64) -> Option<i64> {
        if !self.allow_resync && self.repair_don != Some(next) {
            return None;
        }
        self.pictures.range((next + 1)..).find_map(|(&don, p)| {
            if !p.built.as_ref()?.random_access {
                return None;
            }
            if self.allow_resync {
                return Some(don);
            }
            // Stripes share a decoder, but a random access point in a sparse
            // update cannot repair pixels that only the lost capture changed.
            // Require all four stripes in decode order from one newer capture.
            (p.stripe == 0
                && delta(p.frame, self.last_frame?) > 0
                && (1..4).all(|stripe| {
                    self.pictures
                        .get(&(don + i64::from(stripe)))
                        .is_some_and(|other| {
                            other.frame == p.frame
                                && other.stripe == stripe
                                && other.built.is_some()
                        })
                }))
            .then_some(don)
        })
    }

    pub fn tick(&mut self, now: Instant) {
        if self.stalled {
            return;
        }
        let overflow = self.pictures.len() > MAX_BUFFERED;
        if !overflow
            && let Some((don, deadline)) = self.provisional
            && now >= deadline
        {
            self.start(don);
            self.emit();
        }
        let expired = self.next.is_some()
            && self.pictures.values().any(|pic| {
                now.saturating_duration_since(pic.updated)
                    > if pic.built.is_some() {
                        self.stall_after
                    } else {
                        IDLE
                    }
            });
        // A quiet tail has already waited a full interval. On a busy
        // stream SRTP may stop accepting a required fragment even sooner.
        // In either case only a complete replacement can end the wait early.
        let can_replace = self.next.is_some_and(|next| {
            self.repair_don == Some(next)
                && self.pictures.get(&next).is_some_and(|p| {
                    p.built.is_none()
                        && (now.saturating_duration_since(p.updated) >= self.stall_after
                            || self.highest_seq[usize::from(p.stripe)].is_some_and(|highest| {
                                p.fragments.missing_expired_fragment(highest)
                            }))
                })
        });
        if overflow || expired || can_replace {
            if let Some(don) = self.next.and_then(|next| self.replacement(next)) {
                if !self.allow_resync {
                    self.gate.repair_at(don as u64);
                }
                self.discard_before(don, true);
                self.next = Some(don);
                self.emit();
            } else if overflow || expired {
                self.stop(self.pictures.len());
                return;
            }
        }
        self.stats.buffered = self.pictures.len();
        let pending =
            if let (Some(next), Some((&last, p))) = (self.next, self.pictures.last_key_value()) {
                if last - next + 1 > self.pictures.len() as i64 {
                    UNKNOWN
                } else {
                    let oldest = self.pictures.values().fold(p.frame, |oldest, pic| {
                        if delta(pic.frame, oldest) < 0 {
                            pic.frame
                        } else {
                            oldest
                        }
                    });
                    PENDING | u32::from(oldest)
                }
            } else {
                0
            };
        self.gate.0.pending.store(pending, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // One complete HEVC access unit per packet, with independent capture and DON counters.
    fn put(a: &mut VideoAssembler, at: Instant, don: u16, frame: u16, stripe: u8, kind: u8) {
        let [hi, lo] = don.to_be_bytes();
        let [fh, fl] = frame.to_be_bytes();
        a.push(
            &Rtp {
                ssrc: a.config.answer.video.ssrc.wrapping_add(stripe.into()),
                seq: don,
                timestamp: frame.into(),
                payload_type: VideoCodec::Hevc.payload_type(),
                extension: &[0, 0, 0, 0, 0, 1, fh, fl],
                payload: &[kind << 1, 1, hi, lo, 0x80],
            },
            at,
            MediaStamp::arrival(at),
        );
    }

    fn running(now: Instant) -> VideoAssembler {
        let mut config = StreamConfig {
            codec: VideoCodec::Hevc,
            ..Default::default()
        };
        config.answer.video.stripes = 4;
        let mut a = VideoAssembler::new(config, now);
        for i in 0..4 {
            let kind = if i == 0 { 19 } else { 1 };
            put(&mut a, now, 65530 + i, 65535, i as u8, kind);
        }
        assert_eq!(a.ready.drain(..).count(), 4);
        a
    }

    #[test]
    fn input_overflow_requests_once_on_its_own_stream_without_faking_packet_loss() {
        let now = Instant::now();
        let mut a = running(now);
        a.gate.request_decoder_refresh();
        a.gate.request_decoder_refresh();
        assert!(!running(now).request_refresh(now));
        assert!(a.request_refresh(now));
        assert!(!a.request_refresh(now));
        assert!(a.repair_don.is_none() && a.stall.is_none());
        a.config.feedback.full_intra = false;
        a.gate.request_decoder_refresh();
        assert!(!a.request_refresh(now));
    }

    #[test]
    fn refresh_only_for_a_persistent_hole_and_keep_the_original_deadline() {
        let now = Instant::now();
        let mut a = running(now);
        assert!(!a.request_refresh(now + IDLE));
        put(&mut a, now, 65535, 0, 1, 1);
        assert!(!a.request_refresh(now + REORDER));
        assert!(a.request_refresh(now + 2 * REORDER));
        assert!(!a.request_refresh(now + 3 * REORDER));
        for i in [2, 0, 3, 1] {
            let kind = if i == 0 { 19 } else { 1 };
            put(&mut a, now + 3 * REORDER, i, 1, i as u8, kind);
        }
        assert!(a.ready.is_empty());
        a.tick(now + a.stall_after + Duration::from_millis(1));
        assert_eq!(
            a.ready.iter().map(|p| p.don).collect::<Vec<_>>(),
            [65536, 65537, 65538, 65539]
        );
        assert_eq!(a.gate.repair_floor(), 65536);
        assert_eq!(
            (a.stats.skipped, a.stats.buffered_bytes, a.stall),
            (1, 0, None)
        );
    }

    #[test]
    fn progress_across_captures_advances_only_the_request() {
        let now = Instant::now();
        let mut a = running(now);
        put(&mut a, now, 65535, 0, 1, 1);
        put(&mut a, now + REORDER - Duration::from_millis(1), 0, 1, 2, 1);
        assert!(!a.request_refresh(now + REORDER));
        put(&mut a, now + REORDER, 1, 1, 3, 1);
        assert!(!a.request_refresh(now + REORDER));
        put(&mut a, now + REORDER, 2, 2, 0, 1);
        assert!(a.request_refresh(now + REORDER));
        assert!(!a.request_refresh(now + 2 * REORDER));
        put(&mut a, now + 4 * REORDER, 65534, 0, 0, 1);
        assert_eq!(a.ready.len(), 5);
        assert_eq!((a.stats.skipped, a.gate.repair_floor()), (0, 0));
    }

    #[test]
    fn incomplete_final_update_requests_once_after_progress_stops() {
        let now = Instant::now();
        let part = |a: &mut VideoAssembler, seq, at| {
            a.push(
                &Rtp {
                    ssrc: a.config.answer.video.ssrc,
                    seq,
                    timestamp: 0,
                    payload_type: VideoCodec::Hevc.payload_type(),
                    extension: &[0, 0, 0, 0, 0, 3, 0, 0],
                    payload: &[2, 1, 255, 254, 0x80],
                },
                at,
                MediaStamp::arrival(at),
            );
        };
        let mut a = running(now);
        part(&mut a, 0, now);
        part(&mut a, 2, now + REORDER);
        assert!(!a.request_refresh(now + a.stall_after));
        let due = now + REORDER + a.stall_after;
        assert!(a.request_refresh(due));
        assert!(!a.request_refresh(due + REORDER));
        // A reordered tail still decodes normally after requesting a refresh.
        part(&mut a, 1, due + REORDER);
        assert_eq!(a.ready.pop_front().unwrap().don, 65534);
        assert_eq!((a.stats.skipped, a.gate.repair_floor()), (0, 0));
        assert!(!a.request_refresh(due + IDLE));

        // Only an independently decodable, complete replacement ends the
        // wait. A partial reply must neither retire the tail nor fail early.
        let mut a = running(now);
        part(&mut a, 0, now);
        assert!(a.request_refresh(due));
        for i in [2, 0, 3] {
            put(&mut a, due, i, 1, i as u8, if i == 0 { 19 } else { 1 });
            assert!(a.ready.is_empty() && a.stall.is_none());
        }
        put(&mut a, due + REORDER, 1, 1, 1, 1);
        assert_eq!(
            a.ready.iter().map(|p| p.don).collect::<Vec<_>>(),
            [65536, 65537, 65538, 65539]
        );
        assert_eq!((a.stats.skipped, a.gate.repair_floor()), (1, 65536));

        for enabled in [false, true] {
            let mut a = running(now);
            a.config.feedback.full_intra = enabled;
            part(&mut a, 0, now);
            assert_eq!(a.request_refresh(due), enabled);
            a.tick(now + IDLE + Duration::from_millis(1));
            assert_eq!(a.stall.unwrap().expected_don, Some(65534));
        }
    }

    #[test]
    fn repair_only_after_a_required_fragment_expires_on_its_own_stream() {
        let now = Instant::now();
        let at = now + 3 * REORDER;
        let fragment = |a: &mut VideoAssembler, time, end| {
            a.push(
                &Rtp {
                    ssrc: a.config.answer.video.ssrc,
                    seq: if end { 65535 } else { 65534 },
                    timestamp: 0,
                    payload_type: VideoCodec::Hevc.payload_type(),
                    extension: &[0, 0, 0, 0, 0, 2, 0, 0],
                    payload: &[49 << 1, 1, if end { 0x41 } else { 0x81 }, 255, 254, 0x80],
                },
                time,
                MediaStamp::arrival(time),
            );
        };
        for late in [true, false] {
            let mut a = running(now);
            fragment(&mut a, now, false);
            put(&mut a, now, 65535, 0, 1, 1);
            assert!(a.request_refresh(now + 2 * REORDER));
            for i in 0..4 {
                put(&mut a, at, i, 1, i as u8, if i == 0 { 19 } else { 1 });
            }
            // RTP sequence wrap. A different SSRC cannot close the window.
            put(&mut a, at, 130, 3, 2, 1);
            put(&mut a, at, 126, 2, 0, 1);
            assert!(a.ready.is_empty() && a.stall.is_none());
            if late {
                fragment(&mut a, at, true);
                assert_eq!(a.ready.len(), 6);
                assert_eq!(a.gate.released(), 65539);
                assert_eq!((a.stats.skipped, a.gate.repair_floor()), (0, 0));
            } else {
                put(&mut a, at, 127, 3, 0, 1);
                assert_eq!(a.ready.len(), 4);
                assert_eq!((a.stats.skipped, a.gate.repair_floor()), (2, 65536));
            }
        }
    }

    #[test]
    fn single_picture_stream_requests_a_missing_restart_only_once() {
        let now = Instant::now();
        let mut config = StreamConfig {
            codec: VideoCodec::Hevc,
            ..Default::default()
        };
        config.answer.video.stripes = 1;
        for already_sent in [false, true] {
            let mut a = VideoAssembler::new(config, now);
            put(&mut a, now, 0, 0, 0, 19);
            assert_eq!(a.ready.pop_front().unwrap().don, 0);
            put(&mut a, now, 2, 2, 0, 1);
            if already_sent {
                put(&mut a, now + REORDER, 3, 3, 0, 19);
            }
            assert_eq!(a.request_refresh(now + 2 * REORDER), !already_sent);
            if !already_sent {
                put(&mut a, now + 3 * REORDER, 3, 3, 0, 19);
            }
            assert!(!a.request_refresh(now + 4 * REORDER));
            a.tick(now + a.stall_after + Duration::from_millis(1));
            assert_eq!(a.ready.pop_front().unwrap().don, 3);
            assert_eq!((a.stats.skipped, a.stall), (1, None));
        }
    }

    #[test]
    fn closing_a_hole_cancels_its_wake_and_does_not_hasten_the_next_one() {
        let now = Instant::now();
        let mut a = running(now);
        put(&mut a, now, 65535, 0, 1, 1);
        put(&mut a, now + REORDER, 1, 0, 3, 1);
        assert_eq!(a.refresh_at, Some(now + 2 * REORDER));
        put(&mut a, now + REORDER, 65534, 0, 0, 1);
        assert_eq!(a.refresh_at, Some(now + 3 * REORDER));
        assert!(!a.request_refresh(now + 2 * REORDER));
        put(&mut a, now + 2 * REORDER, 0, 0, 2, 1);
        assert_eq!(a.refresh_at, None);
        assert!(!a.request_refresh(now + IDLE));
        assert_eq!(a.ready.len(), 4);
    }

    #[test]
    fn sparse_mixed_repeated_old_or_dependent_captures_still_stall() {
        let now = Instant::now();
        for (last, frame, kind, enabled) in [
            (None, 1, 19, true),
            (Some(3), 2, 19, true),
            (Some(2), 1, 19, true),
            (Some(3), 1, 21, true),
            (Some(3), 1, 19, false),
            (Some(3), 65535, 19, true),
        ] {
            let mut a = running(now);
            a.config.feedback.full_intra = enabled;
            put(&mut a, now, 65535, 0, 1, 1);
            assert_eq!(a.request_refresh(now + 2 * REORDER), enabled);
            let first = if frame == 65535 { frame } else { 1 };
            let at = now + 3 * REORDER;
            put(&mut a, at, 0, first, 0, kind);
            put(&mut a, at, 1, first, 1, 1);
            put(&mut a, at, 2, first, 2, 1);
            if let Some(stripe) = last {
                put(&mut a, at, 3, frame, stripe, 1);
            }
            a.tick(now + a.stall_after + Duration::from_millis(1));
            assert_eq!(a.stall.unwrap().expected_don, Some(65534));
            assert!(a.ready.is_empty());
        }
    }
}
