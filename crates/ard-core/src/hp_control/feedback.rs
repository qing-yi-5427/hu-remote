// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Plain RTCP packets. The media transport authenticates and protects them
//! in order on each output channel. Times are monotonic milliseconds.

const HISTORY: usize = 2048;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NetworkStats {
    pub received: u64,
    pub lost: u64,
    pub missing: u64,
    pub reordered: u64,
    pub duplicates: u64,
    pub expired: u64,
    pub jitter_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReportBlock {
    pub source_ssrc: u32,
    pub highest_seq: u32,
    pub cumulative_lost: u32,
    pub fraction_lost: u8,
    pub jitter: u32,
    pub lsr: u32,
    pub dlsr: u32,
    pub stats: NetworkStats,
}

/// Separate history for each audio/video SSRC. The signed 16-bit distance
/// also handles out-of-order delivery spanning a sequence number wrap.
pub struct Reception {
    ticks_per_ms: f64,
    seen: Box<[u64]>,
    highest: Option<u64>,
    base: u64,
    received: u64,
    prior_received: u64,
    prior_expected: u64,
    reordered: u64,
    duplicates: u64,
    expired: u64,
    jitter: f64,
    last: Option<(u32, f64)>,
    sender: Option<(u32, f64)>,
}

impl Reception {
    pub fn new(ticks_per_ms: f64) -> Self {
        Self {
            ticks_per_ms,
            seen: vec![u64::MAX; HISTORY].into_boxed_slice(),
            highest: None,
            base: 0,
            received: 0,
            prior_received: 0,
            prior_expected: 0,
            reordered: 0,
            duplicates: 0,
            expired: 0,
            jitter: 0.0,
            last: None,
            sender: None,
        }
    }

    /// Returns true if sparse presentation should wait for a possible gap.
    /// A late packet repairs cumulative loss, even after a receiver report.
    pub fn update(&mut self, seq: u16, timestamp: u32, now_ms: f64) -> bool {
        let highest = *self.highest.get_or_insert_with(|| {
            self.base = u64::from(seq);
            self.base
        });
        let delta = seq.wrapping_sub(highest as u16) as i16;
        let n = highest.checked_add_signed(i64::from(delta));
        let Some(n) = n.filter(|&n| n >= self.base && highest.saturating_sub(n) < HISTORY as u64)
        else {
            self.expired += 1;
            return true;
        };
        let slot = &mut self.seen[n as usize & (HISTORY - 1)];
        if *slot == n {
            self.duplicates += 1;
            return false;
        }
        *slot = n;
        self.received += 1;
        if delta < 0 {
            self.reordered += 1;
        } else {
            self.highest = Some(n);
        }
        if let Some((previous, arrival)) = self.last {
            let ticks = timestamp.wrapping_sub(previous) as i32;
            let deviation = ((now_ms - arrival) * self.ticks_per_ms - f64::from(ticks)).abs();
            self.jitter += (deviation - self.jitter) / 16.0;
        }
        self.last = Some((timestamp, now_ms));
        !(0..=1).contains(&delta)
    }

    pub fn sender_report(&mut self, middle: u32, now_ms: f64) {
        self.sender = Some((middle, now_ms));
    }

    pub fn report(&mut self, source_ssrc: u32, now_ms: f64) -> Option<ReportBlock> {
        let highest = self.highest?;
        let expected = highest - self.base + 1;
        let interval = expected - self.prior_expected;
        let received = self.received - self.prior_received;
        self.prior_expected = expected;
        self.prior_received = self.received;
        let lost = interval.saturating_sub(received);
        let missing = expected - self.received;
        let (lsr, dlsr) = self.sender.map_or((0, 0), |(middle, at)| {
            (middle, ((now_ms - at) * 65.536).round() as u32)
        });
        Some(ReportBlock {
            source_ssrc,
            highest_seq: highest as u32,
            cumulative_lost: missing.min(0x7fffff) as u32,
            fraction_lost: (lost * 256).checked_div(interval).unwrap_or(0).min(255) as u8,
            jitter: self.jitter.round() as u32,
            lsr,
            dlsr,
            stats: NetworkStats {
                received,
                lost,
                missing,
                reordered: self.reordered,
                duplicates: self.duplicates,
                expired: self.expired,
                jitter_ms: (self.jitter * 100.0 / self.ticks_per_ms).round() / 100.0,
            },
        })
    }
}

/// One compound RR + SDES for the channel. The CNAME is present but empty.
pub fn reception_report(ssrc: u32, blocks: &[ReportBlock]) -> Option<Vec<u8>> {
    if !(1..=4).contains(&blocks.len()) {
        return None;
    }
    let mut out = Vec::with_capacity(20 + blocks.len() * 24);
    out.extend_from_slice(&[
        0x80 | blocks.len() as u8,
        201,
        0,
        1 + blocks.len() as u8 * 6,
    ]);
    out.extend_from_slice(&ssrc.to_be_bytes());
    for b in blocks {
        let loss = u32::from(b.fraction_lost) << 24 | b.cumulative_lost.min(0x00ff_ffff);
        for word in [b.source_ssrc, loss, b.highest_seq, b.jitter, b.lsr, b.dlsr] {
            out.extend_from_slice(&word.to_be_bytes());
        }
    }
    for word in [0x81ca0002, ssrc, 0x01000000] {
        out.extend_from_slice(&word.to_be_bytes());
    }
    Some(out)
}

pub fn picture_ack(ssrc: u32, don: u16) -> [u8; 16] {
    let mut out = [0x80, 0xcc, 0, 3, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0];
    out[4..8].copy_from_slice(&ssrc.to_be_bytes());
    out[14..].copy_from_slice(&don.to_be_bytes());
    out
}

/// macOS uses the legacy RFC 2032 full INTRA-frame request.
pub fn full_intra_request(ssrc: u32) -> [u8; 8] {
    let mut out = [0x80, 0xc0, 0, 1, 0, 0, 0, 0];
    out[4..].copy_from_slice(&ssrc.to_be_bytes());
    out
}

/// RCTL uses one 24 kHz timeline across *all* video stripes. Recreate on
/// each offer, alongside the separate per-SSRC reception counters above.
#[derive(Default, Debug)]
pub struct VideoRateFeedback {
    received: u16,
    echo: u16,
    tick: Option<u32>,
    expected: f64,
    last_arrival: Option<f64>,
    delay_ms: f64,
    floor_ms: f64,
}

impl VideoRateFeedback {
    pub fn receive(&mut self, timestamp: u32, now_ms: f64) {
        if !now_ms.is_finite() {
            return;
        }
        self.received = (self.received + 1) & 0xfff;
        self.echo = (timestamp >> 8) as u16;
        self.last_arrival = Some(now_ms);
        if let Some(tick) = self.tick {
            let step = timestamp.wrapping_sub(tick) as i32;
            if step <= 0 {
                return;
            }
            self.expected += f64::from(step) / 24.0;
            let sample = now_ms - self.expected;
            if (sample - self.floor_ms).abs() <= 30_000.0
                && (sample - self.delay_ms).abs() <= 30_000.0
            {
                self.tick = Some(timestamp);
                self.delay_ms += (sample - self.delay_ms) * 0.1;
                self.floor_ms = self
                    .delay_ms
                    .min(self.floor_ms + (sample - self.floor_ms) * 0.0001);
                return;
            }
        }
        self.tick = Some(timestamp);
        self.expected = now_ms;
        self.delay_ms = 0.0;
        self.floor_ms = 0.0;
    }

    pub fn report(&self, ssrc: u32, now_ms: f64) -> Option<[u8; 32]> {
        let arrival = self.last_arrival?;
        if !now_ms.is_finite() {
            return None;
        }
        let mut out = [0; 32];
        let words = [0x80cc0007, ssrc, 0x5243544c, 0x85000004];
        for (chunk, word) in out[..16].as_chunks_mut::<4>().0.iter_mut().zip(words) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        let fields = [
            self.echo,
            0,
            0,
            (now_ms - arrival) as u16,
            ((now_ms * 1024.0 / 1000.0).floor() as i64) as u16,
            ((self.delay_ms - self.floor_ms) * 8192.0 / 1000.0) as u16,
            self.received,
            60_000,
        ];
        for (chunk, field) in out[16..].as_chunks_mut::<2>().0.iter_mut().zip(fields) {
            chunk.copy_from_slice(&field.to_be_bytes());
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_both_clocks_and_repairs_previous_loss_once() {
        let mut audio = Reception::new(24.0);
        assert!(audio.report(123, 0.0).is_none());
        assert!(!audio.update(65534, 0xffff_ff00, 0.0));
        assert!(audio.update(0, 224, 20.0));
        let first = audio.report(123, 20.0).unwrap();
        assert_eq!(
            (
                first.highest_seq,
                first.fraction_lost,
                first.cumulative_lost,
                first.jitter
            ),
            (65536, 85, 1, 0)
        );
        assert!(audio.update(65535, 0xffff_ff00, 30.0));
        assert!(!audio.update(65535, 0xffff_ff00, 31.0));
        audio.sender_report(0x1234_5678, 40.0);
        let next = audio.report(123, 50.0).unwrap();
        assert_eq!(
            (
                next.stats.reordered,
                next.stats.duplicates,
                next.stats.received
            ),
            (1, 1, 1)
        );
        assert_eq!(
            (next.jitter, next.cumulative_lost, next.fraction_lost),
            (45, 0, 0)
        );
        assert_eq!((next.lsr, next.dlsr), (0x1234_5678, 655));
    }

    #[test]
    fn history_stays_bounded_during_wrap_and_expiry() {
        let mut stream = Reception::new(48.0);
        for n in 5..70005 {
            stream.update(n as u16, n * 480, f64::from(n) * 10.0);
        }
        stream.update(500, 0, 700050.0);
        stream.update(70004u32 as u16, 0, 700051.0);
        let result = stream.report(1, 700060.0).unwrap();
        assert_eq!(result.highest_seq, 70004);
        assert_eq!(
            (
                result.stats.received,
                result.stats.duplicates,
                result.stats.expired
            ),
            (70000, 1, 1)
        );
        assert_eq!(result.stats.jitter_ms, 0.0);
        assert_eq!(stream.seen.len(), HISTORY);
    }

    #[test]
    fn compound_reports_are_one_to_four_blocks_with_one_sdes() {
        let block = ReportBlock {
            source_ssrc: 0x12671595,
            highest_seq: 0x6361,
            ..Default::default()
        };
        let sender = 0x73fd5806;
        let report = reception_report(sender, &[block]).unwrap();
        let raw = [
            0x81c90007u32,
            sender,
            0x12671595,
            0,
            0x6361,
            0,
            0,
            0,
            0x81ca0002,
            sender,
            0x01000000,
        ];
        assert_eq!(
            report,
            raw.into_iter()
                .flat_map(u32::to_be_bytes)
                .collect::<Vec<_>>()
        );
        let compound = reception_report(sender, &[block; 4]).unwrap();
        assert_eq!(compound.len(), 116);
        assert_eq!(&compound[..4], &[0x84, 201, 0, 25]);
        assert_eq!(&compound[104..], &report[32..]);
        assert!(reception_report(sender, &[]).is_none());
        assert!(reception_report(sender, &[block; 5]).is_none());
        assert_eq!(
            full_intra_request(sender),
            [0x80, 192, 0, 1, 0x73, 0xfd, 0x58, 6]
        );
        assert_eq!(
            picture_ack(sender, 0x3196),
            [
                0x80, 204, 0, 3, 0x73, 0xfd, 0x58, 6, 0, 0, 0, 5, 0, 0, 0x31, 0x96
            ]
        );
    }

    #[test]
    fn rate_reports_keep_arrivals_but_sample_new_pictures_only() {
        let mut leg = VideoRateFeedback::default();
        leg.receive(400, f64::NAN);
        assert!(leg.report(1, 0.0).is_none());
        for (timestamp, arrival) in [(0, 0.0), (2400, 200.0), (2400, 220.0), (2000, 235.0)] {
            leg.receive(timestamp, arrival);
        }
        let packet = leg.report(0xdeadbeef, 250.0).unwrap();
        assert_eq!(
            &packet[16..],
            &[0, 7, 0, 0, 0, 0, 0, 15, 1, 0, 0, 81, 0, 4, 0xea, 0x60]
        );
        let mut leg = VideoRateFeedback::default();
        for n in 0..=65536 {
            leg.receive(n * 24, f64::from(n));
        }
        assert_eq!(&leg.report(1, 65536.0).unwrap()[26..30], &[0, 0, 0, 1]);
    }
}
