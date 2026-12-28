//! Map the independent 48 kHz audio and 24 kHz video RTP clocks onto one
//! monotonic timeline for this negotiation. Never compare raw RTP timestamps
//! across SSRCs or generations.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct MediaStamp {
    /// Stable sender time projected to the receiver timeline. The offset
    /// includes path delay and must not be presented as end-to-end latency.
    pub media_at: Instant,
    /// NTP with 32 fractional bits, only after the source has sent a real SR.
    pub sender_ntp: Option<u64>,
    /// A separate, opt-in diagnostic for video without its own SR. Never
    /// feed this into the normal media timeline or treat it as a direct SR.
    #[cfg(feature = "qa")]
    pub estimated_video_ntp: Option<u64>,
}

impl MediaStamp {
    pub fn arrival(now: Instant) -> Self {
        Self {
            media_at: now,
            sender_ntp: None,
            #[cfg(feature = "qa")]
            estimated_video_ntp: None,
        }
    }
}

#[derive(Clone, Copy)]
struct Anchor {
    timestamp: u32,
    stamp: MediaStamp,
}

#[derive(Default)]
pub(super) struct Timeline {
    origin: Option<(u64, Instant)>,
    anchors: [Option<Anchor>; 5],
}

fn shift(now: Instant, delta_ns: i64) -> Option<Instant> {
    let offset = Duration::from_nanos(delta_ns.unsigned_abs());
    if delta_ns < 0 {
        now.checked_sub(offset)
    } else {
        now.checked_add(offset)
    }
}

fn ntp_ns(ticks: i64) -> i64 {
    ((i128::from(ticks) * 1_000_000_000) >> 32) as i64
}

fn plausible(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at)
        .max(at.saturating_duration_since(now))
        < Duration::from_secs(30)
}

impl Timeline {
    pub fn sender_report(&mut self, stream: usize, ntp: u64, timestamp: u32, now: Instant) -> bool {
        if ntp == 0 {
            return false;
        }
        let (base, at) = *self.origin.get_or_insert((ntp, now));
        let offset_ns = ntp_ns(ntp.wrapping_sub(base) as i64);
        let Some(media_at) = shift(at, offset_ns).filter(|&time| plausible(time, now)) else {
            // A discontinuous SR must never schedule playback far in the future.
            // Keep the previous anchor until the sender's time is plausible.
            return false;
        };
        self.anchors[stream] = Some(Anchor {
            timestamp,
            stamp: MediaStamp {
                sender_ntp: Some(ntp),
                ..MediaStamp::arrival(media_at)
            },
        });
        true
    }

    pub fn stamp(&mut self, stream: usize, timestamp: u32, now: Instant) -> MediaStamp {
        let rate = if stream == 0 { 48_000 } else { 24_000 };
        let at = &mut self.anchors[stream];
        let mut stamp = MediaStamp::arrival(now);
        if let Some(anchor) = *at {
            let step = i64::from(timestamp.wrapping_sub(anchor.timestamp) as i32);
            let offset_ns = step * 1_000_000_000 / rate;
            if let Some(predicted) =
                shift(anchor.stamp.media_at, offset_ns).filter(|&t| plausible(t, now))
            {
                stamp = MediaStamp {
                    sender_ntp: anchor.stamp.sender_ntp.map(|ntp| {
                        ntp.wrapping_add_signed(
                            ((i128::from(step) << 32) / i128::from(rate)) as i64,
                        )
                    }),
                    ..MediaStamp::arrival(predicted)
                };
                // Keep long sessions inside the signed half-range even when
                // an endpoint sends no SRs. Never move backward on reordering.
                if step < rate * 60 {
                    return stamp;
                }
            }
        }
        *at = Some(Anchor { timestamp, stamp });
        stamp
    }
}

/// Audio/video output observations at the *same* stage on both platforms.
/// Positive means the picture trails the audio. No fabricated skew is
/// available before both SSRC clocks have been correlated by RTCP.
#[derive(Default)]
pub struct AvSync {
    heard: Option<(u64, Instant)>,
    shown: Option<(u64, Instant)>,
    #[cfg(feature = "qa")]
    estimated: Option<(u64, Instant)>,
}

impl AvSync {
    pub fn heard(&mut self, stamp: MediaStamp, at: Instant) {
        self.heard = stamp.sender_ntp.map(|ntp| (ntp, at));
    }

    pub fn shown(&mut self, stamp: MediaStamp, at: Instant) {
        self.shown = stamp.sender_ntp.map(|ntp| (ntp, at));
        #[cfg(feature = "qa")]
        {
            self.estimated = stamp
                .estimated_video_ntp
                .filter(|_| self.shown.is_none())
                .map(|ntp| (ntp, at));
        }
    }

    pub fn skew_micros(&self) -> Option<i64> {
        self.skew(self.shown?)
    }

    #[cfg(feature = "qa")]
    pub fn estimated_skew_micros(&self) -> Option<i64> {
        self.skew(self.estimated?)
    }

    fn skew(&self, (video, shown): (u64, Instant)) -> Option<i64> {
        let (audio, heard) = self.heard?;
        let skew = shown.saturating_duration_since(heard).as_nanos() as i64
            - heard.saturating_duration_since(shown).as_nanos() as i64;
        if skew.unsigned_abs() > 1_000_000_000 {
            return None;
        }
        Some((skew - ntp_ns(video.wrapping_sub(audio) as i64)) / 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_correlates_distinct_sources_across_rtp_and_ntp_wrap() {
        let now = Instant::now();
        let mut map = Timeline::default();
        let mut measured = AvSync::default();
        let ntp = u64::MAX - (1 << 30);
        let first = map.stamp(0, 100, now);
        measured.heard(first, now);
        assert!(measured.skew_micros().is_none());
        map.sender_report(0, ntp, u32::MAX - 99, now);
        map.sender_report(
            1,
            ntp.wrapping_add(1 << 31),
            17,
            now + Duration::from_millis(502),
        );
        let audio = map.stamp(0, 23900, now + Duration::from_millis(506));
        let video = map.stamp(1, 17, now + Duration::from_millis(508));
        assert_eq!(audio.sender_ntp, video.sender_ntp);
        assert_eq!(audio.media_at, video.media_at);
        measured.heard(audio, now + Duration::from_millis(540));
        measured.shown(video, now + Duration::from_millis(548));
        assert_eq!(measured.skew_micros(), Some(8000));
        measured.shown(video, now + Duration::from_millis(1600));
        assert_eq!(measured.skew_micros(), None);
    }

    #[cfg(feature = "qa")]
    #[test]
    fn estimate_cannot_replace_direct_timing_or_survive_an_unmapped_frame() {
        let now = Instant::now();
        let mut sync = AvSync::default();
        let mut video = MediaStamp::arrival(now);
        video.estimated_video_ntp = Some(8 << 32);
        sync.shown(video, now);
        assert_eq!(sync.estimated_skew_micros(), None);
        let mut audio = MediaStamp::arrival(now);
        audio.sender_ntp = Some(8 << 32);
        sync.heard(audio, now);
        assert_eq!(sync.estimated_skew_micros(), Some(0));
        assert_eq!(sync.skew_micros(), None);
        video.sender_ntp = Some((8 << 32) + (1 << 30));
        sync.shown(video, now);
        assert_eq!(sync.estimated_skew_micros(), None);
        assert_eq!(sync.skew_micros(), Some(-250_000));
        sync.shown(MediaStamp::arrival(now), now);
        assert_eq!(sync.skew_micros(), None);
        assert_eq!(sync.estimated_skew_micros(), None);
    }

    #[test]
    fn discontinuities_reanchor_to_arrival_instead_of_stalling() {
        let mut map = Timeline::default();
        let now = Instant::now();
        map.sender_report(1, 1 << 32, 300, now);
        map.sender_report(1, 300 << 32, 301, now);
        assert_eq!(map.stamp(1, 300, now).sender_ntp, Some(1 << 32));
        let reset = map.stamp(1, 1 << 30, now);
        assert_eq!(reset.sender_ntp, None);
        assert_eq!(reset.media_at, now);
    }
}
