// SPDX-License-Identifier: MPL-2.0
// Media scheduling ported from vendor/viewer/ard/hp/session.js.
// See vendor/viewer/LICENSE.

use std::{
    io,
    time::{Duration, Instant},
};

use crate::hp_control::feedback::{
    NetworkStats, Reception, VideoRateFeedback, full_intra_request, picture_ack, reception_report,
};

use super::{
    AssemblyStats, AudioFrame, AudioStats, StreamConfig, VideoPicture, audio::AudioReorder,
    rtp::Rtp, timing::Timeline, transport::Transport, video::VideoAssembler,
};

pub(super) const RATE_INTERVAL: Duration = Duration::from_millis(50);
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

pub enum MediaEvent {
    Video(VideoPicture),
    Audio(AudioFrame),
    Stalled {
        generation: u64,
        expected_don: Option<u64>,
        buffered: usize,
    },
    UnsupportedVideo {
        generation: u64,
        payload_type: u8,
    },
    Stats(Box<MediaStats>),
    TransportError(io::ErrorKind),
}

/// One report per second, never containing source addresses, key material or
/// image/audio bytes. Channel arrays use index 0 for audio and 1 for video.
/// Network blocks are interval reports. Other fields count this generation,
/// except transport counters which are cumulative for the socket pair.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MediaStats {
    pub generation: u64,
    pub packets: [u64; 2],
    pub bytes: [u64; 2],
    pub malformed: u64,
    pub foreign_ssrc: u64,
    pub rtcp: u64,
    /// Per-source totals. Index 0 is audio, indices 1..=4 are video stripes.
    /// Only nonzero, plausible sender reports with RTP time count.
    pub sender_reports: [u64; 5],
    /// Complete units delivered before the platform presentation gate.
    pub media_units: [u64; 5],
    /// Subset mapped using a sender report from that very source.
    pub correlated_units: [u64; 5],
    #[cfg(feature = "qa")]
    pub stripe_clocks: Option<super::StripeClockStats>,
    pub assembly: AssemblyStats,
    pub assembly_stalls: u64,
    pub audio: AudioStats,
    pub audio_network: Option<NetworkStats>,
    pub video_network: [Option<NetworkStats>; 4],
    pub last_media_at: Option<Instant>,
    pub last_picture_at: Option<Instant>,
    /// Three recent gaps in otherwise active A/V reception. These timestamps
    /// include receiver scheduling, so they do not establish loss or its cause.
    pub receive_pauses_until: Option<Instant>,
    pub feedback_sent: u64,
    pub rejected: [u64; 2],
    pub rejected_port: [u64; 2],
    pub foreign_peer: u64,
    pub retries: u64,
}

pub(super) struct Stream {
    pub config: StreamConfig,
    pub video: VideoAssembler,
    pub silent: bool,
    pub startup_overflow: bool,
    unsupported: bool,
    audio: AudioReorder,
    audio_seq: Reception,
    video_seq: [Reception; 4],
    rate: VideoRateFeedback,
    timeline: Timeline,
    #[cfg(feature = "qa")]
    stripe_clocks: Option<Box<super::stripe_clocks::StripeClocks>>,
    origin: Instant,
    next_rate: Instant,
    next_report: Instant,
    stats: MediaStats,
    last_audio_at: Option<Instant>,
    pauses: [Option<Instant>; 3],
}

impl Stream {
    pub fn new(config: StreamConfig, now: Instant) -> Self {
        Self {
            config,
            video: VideoAssembler::new(config, now),
            silent: false,
            startup_overflow: false,
            unsupported: false,
            audio: AudioReorder::new(config.generation, 4),
            audio_seq: Reception::new(48.0),
            video_seq: std::array::from_fn(|_| Reception::new(24.0)),
            rate: VideoRateFeedback::default(),
            timeline: Timeline::default(),
            #[cfg(feature = "qa")]
            stripe_clocks: (std::env::var("HU_QA_STRIPE_CLOCKS").as_deref() == Ok("1")).then(
                || {
                    let mut clocks = Box::new(super::stripe_clocks::StripeClocks::new());
                    if std::env::var("HU_QA_STRIPE_ESTIMATE").as_deref() == Ok("1") {
                        clocks.enable_estimates();
                    }
                    clocks
                },
            ),
            origin: now,
            next_rate: now + RATE_INTERVAL,
            next_report: now + REPORT_INTERVAL,
            last_audio_at: None,
            pauses: [None; 3],
            stats: MediaStats {
                generation: config.generation,
                ..Default::default()
            },
        }
    }

    pub fn deadline(&self) -> Instant {
        let periodic = self.next_rate.min(self.next_report);
        if self.silent {
            periodic
        } else {
            self.video
                .refresh_at
                .map_or(periodic, |at| at.min(periodic))
        }
    }

    fn ms(&self, now: Instant) -> f64 {
        // Account for pre-answer packets while preserving their spacing.
        (now.saturating_duration_since(self.origin).as_secs_f64()
            - self.origin.saturating_duration_since(now).as_secs_f64())
            * 1000.0
    }

    fn source(&self, channel: usize, ssrc: u32) -> Option<usize> {
        if channel == 0 {
            return (ssrc == self.config.answer.audio_ssrc).then_some(0);
        }
        let index = ssrc.wrapping_sub(self.config.answer.video.ssrc);
        (index < u32::from(self.config.answer.video.stripes)).then_some(index as usize + 1)
    }

    fn report_in(&mut self, channel: usize, mut packet: &[u8], now: Instant) {
        self.stats.rtcp += 1;
        let ms = self.ms(now);
        while let Some(h) = packet.first_chunk::<4>() {
            let size = (usize::from(u16::from_be_bytes([h[2], h[3]])) + 1) * 4;
            if h[0] >> 6 != 2 || size > packet.len() {
                self.stats.malformed += 1;
                return;
            }
            let (body, next) = packet.split_at(size);
            packet = next;
            if h[1] != 200 || size < 16 {
                continue;
            }
            let ssrc = u32::from_be_bytes(body[4..8].try_into().unwrap());
            let Some(source) = self.source(channel, ssrc) else {
                continue;
            };
            let ntp = u64::from_be_bytes(body[8..16].try_into().unwrap());
            let seq = if source == 0 {
                &mut self.audio_seq
            } else {
                &mut self.video_seq[source - 1]
            };
            seq.sender_report((ntp >> 16) as u32, ms);
            if size >= 20 {
                let stamp = u32::from_be_bytes(body[16..20].try_into().unwrap());
                let accepted = self.timeline.sender_report(source, ntp, stamp, now);
                self.stats.sender_reports[source] += u64::from(accepted);
                #[cfg(feature = "qa")]
                if let Some(clocks) = &mut self.stripe_clocks {
                    clocks.report(source, accepted, ntp, stamp, now);
                }
            } else {
                #[cfg(feature = "qa")]
                if let Some(clocks) = &mut self.stripe_clocks {
                    clocks.report(source, false, ntp, 0, now);
                }
            }
        }
    }

    fn received(&mut self, channel: usize, now: Instant) {
        if let Some(last) = self.stats.last_media_at.replace(now)
            && now.saturating_duration_since(last) > Duration::from_millis(50)
        {
            // An idle desktop or an audio-only stream is not enough. Require
            // both a picture and sound shortly before each short interruption.
            let active =
                |at: Instant| last.saturating_duration_since(at) <= Duration::from_millis(30);
            if now - last <= Duration::from_millis(250)
                && self.last_audio_at.is_some_and(active)
                && self.stats.last_picture_at.is_some_and(active)
            {
                self.pauses.rotate_left(1);
                self.pauses[2] = Some(now);
                self.stats.receive_pauses_until =
                    self.pauses[0].map(|at| at + Duration::from_secs(5));
            }
        }
        if channel == 0 {
            self.last_audio_at = Some(now);
        }
    }

    pub fn accept(
        &mut self,
        tr: &mut Transport,
        channel: usize,
        packet: &[u8],
        now: Instant,
        deliver: &mut dyn FnMut(MediaEvent),
    ) -> io::Result<()> {
        if matches!(packet.get(1), Some(192..=223)) {
            self.report_in(channel, packet, now);
            return Ok(());
        }
        let Some(rtp) = Rtp::parse(packet) else {
            self.stats.malformed += 1;
            return Ok(());
        };
        let Some(source) = self.source(channel, rtp.ssrc) else {
            self.stats.foreign_ssrc += 1;
            return Ok(());
        };
        if source != 0 && rtp.payload_type != self.config.codec.payload_type() {
            if !self.unsupported {
                self.unsupported = true;
                deliver(MediaEvent::UnsupportedVideo {
                    generation: self.config.generation,
                    payload_type: rtp.payload_type,
                });
            }
            return Ok(());
        }
        self.stats.packets[channel] += 1;
        self.stats.bytes[channel] += rtp.payload.len() as u64;
        self.received(channel, now);
        let ms = self.ms(now);
        let stamp = self.timeline.stamp(source, rtp.timestamp, now);
        if source == 0 {
            self.audio_seq.update(rtp.seq, rtp.timestamp, ms);
            self.audio.push(&rtp, now, stamp);
            for frame in self.audio.ready.drain(..) {
                self.stats.media_units[0] += 1;
                self.stats.correlated_units[0] += u64::from(frame.stamp.sender_ntp.is_some());
                deliver(MediaEvent::Audio(frame));
            }
            return Ok(());
        }
        if self.config.feedback.rate_control {
            self.rate.receive(rtp.timestamp, ms);
        }
        if self.video_seq[source - 1].update(rtp.seq, rtp.timestamp, ms) {
            self.video.gate.guard(now);
        }
        self.video.push(&rtp, now, stamp);
        self.deliver_video(tr, now, deliver)
    }

    fn deliver_video(
        &mut self,
        tr: &mut Transport,
        now: Instant,
        deliver: &mut dyn FnMut(MediaEvent),
    ) -> io::Result<()> {
        let id = self.config.generation;
        for picture in self.video.ready.drain(..) {
            self.stats.last_picture_at = Some(now);
            if !self.silent && self.config.feedback.acks {
                tr.feedback(
                    id,
                    1,
                    &picture_ack(self.config.video_ssrc, picture.don as u16),
                )?;
            }
            let source = usize::from(picture.stripe) + 1;
            self.stats.media_units[source] += 1;
            self.stats.correlated_units[source] += u64::from(picture.stamp.sender_ntp.is_some());
            #[cfg(feature = "qa")]
            let picture = {
                let mut picture = picture;
                if let Some(clocks) = &mut self.stripe_clocks {
                    picture.stamp.estimated_video_ntp = clocks.observe(
                        picture.frame,
                        picture.stripe,
                        picture.timestamp,
                        picture.stamp.sender_ntp.is_some(),
                        now,
                    );
                }
                picture
            };
            deliver(MediaEvent::Video(picture));
        }
        if let Some(stall) = self.video.stall.take() {
            self.stats.assembly_stalls += 1;
            deliver(MediaEvent::Stalled {
                generation: id,
                expected_don: stall.expected_don,
                buffered: stall.buffered,
            });
        }
        Ok(())
    }

    pub fn tick(
        &mut self,
        tr: &mut Transport,
        now: Instant,
        deliver: &mut dyn FnMut(MediaEvent),
    ) -> io::Result<()> {
        let id = self.config.generation;
        if std::mem::take(&mut self.startup_overflow) {
            self.stats.assembly_stalls += 1;
            deliver(MediaEvent::Stalled {
                generation: id,
                expected_don: None,
                buffered: self.video.stats.buffered,
            });
        }
        let rate_due = now >= self.next_rate;
        if rate_due {
            self.next_rate = now + RATE_INTERVAL;
            self.video.tick(now);
            self.deliver_video(tr, now, deliver)?;
        }
        if !self.silent && self.video.request_refresh(now) {
            tr.feedback(id, 1, &full_intra_request(self.config.video_ssrc))?;
        }
        if rate_due
            && !self.silent
            && self.config.feedback.rate_control
            && let Some(rate) = self.rate.report(self.config.video_ssrc, self.ms(now))
        {
            tr.feedback(id, 1, &rate)?;
        }
        if now >= self.next_report {
            self.next_report = now + REPORT_INTERVAL;
            self.reports(tr, self.ms(now))?;
            self.stats.assembly = self.video.stats;
            self.stats.audio = self.audio.stats;
            self.stats.feedback_sent = tr.sent;
            self.stats.rejected = tr.rejected;
            self.stats.rejected_port = tr.rejected_port;
            self.stats.foreign_peer = tr.foreign;
            self.stats.retries = tr.retries;
            #[cfg(feature = "qa")]
            if let Some(clocks) = &self.stripe_clocks {
                self.stats.stripe_clocks = Some(clocks.snapshot());
            }
            deliver(MediaEvent::Stats(Box::new(self.stats)));
        }
        Ok(())
    }

    fn reports(&mut self, tr: &mut Transport, ms: f64) -> io::Result<()> {
        let id = self.config.generation;
        let send = !self.silent && self.config.feedback.reports;
        if let Some(block) = self.audio_seq.report(self.config.answer.audio_ssrc, ms) {
            self.stats.audio_network = Some(block.stats);
            if send && let Some(report) = reception_report(self.config.audio_ssrc, &[block]) {
                tr.feedback(id, 0, &report)?;
            }
        }
        let mut video = Vec::with_capacity(4);
        for (i, seq) in self.video_seq.iter_mut().enumerate() {
            let ssrc = self.config.answer.video.ssrc.wrapping_add(i as u32);
            if let Some(block) = seq.report(ssrc, ms) {
                self.stats.video_network[i] = Some(block.stats);
                video.push(block);
            }
        }
        if send && let Some(report) = reception_report(self.config.video_ssrc, &video) {
            tr.feedback(id, 1, &report)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_require_repeated_joint_silence_and_expire() {
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        let mut stream = Stream::new(StreamConfig::default(), start);
        for at in [0, 70, 140, 210] {
            stream.received(0, t(at));
        }
        assert_eq!(stream.stats.receive_pauses_until, None);
        for (at, gap) in [(260, 50), (400, 300), (800, 80), (950, 70)] {
            stream.received(0, t(at));
            stream.received(1, t(at));
            stream.stats.last_picture_at = Some(t(at));
            stream.received(1, t(at + gap));
            assert_eq!(stream.stats.receive_pauses_until, None);
        }
        stream.received(0, t(1021));
        stream.stats.last_picture_at = Some(t(1022));
        stream.received(0, t(1100));
        assert_eq!(stream.stats.receive_pauses_until, Some(t(5880)));
    }

    #[test]
    fn report_coverage_requires_an_accepted_mapping_per_source() {
        let mut config = StreamConfig::default();
        config.answer.audio_ssrc = 7;
        config.answer.video.ssrc = u32::MAX;
        config.answer.video.stripes = 4;
        let now = Instant::now();
        let mut stream = Stream::new(config, now);
        let mut packet = [0u8; 28];
        packet[..4].copy_from_slice(&[0x80, 200, 0, 6]);
        let mut send = |channel, ssrc: u32, seconds: u32| {
            packet[4..8].copy_from_slice(&ssrc.to_be_bytes());
            packet[8..12].copy_from_slice(&seconds.to_be_bytes());
            packet[16..20].copy_from_slice(&123u32.to_be_bytes());
            stream.report_in(channel, &packet, now);
        };
        send(1, 7, 100); // An audio SSRC on the video channel is foreign.
        send(1, 0, 0); // Absent NTP.
        send(0, 7, 100);
        send(1, 0, 100); // The second stripe after SSRC wrap.
        send(1, 1, 200); // Clock discontinuity.
        send(1, 2, 101);
        assert_eq!(stream.stats.sender_reports, [1, 0, 1, 0, 1]);
        for (source, seconds) in [Some(100u64), None, Some(100), None, Some(101)]
            .into_iter()
            .enumerate()
        {
            let stamp = stream.timeline.stamp(source, 123, now);
            assert_eq!(stamp.sender_ntp, seconds.map(|s| s << 32));
        }
        assert_eq!(stream.stats.media_units, [0; 5]);
        assert_eq!(stream.stats.correlated_units, [0; 5]);
    }
}
