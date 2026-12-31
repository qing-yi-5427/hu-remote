use super::*;
use crate::hp_control::Video;
use std::time::{Duration, Instant};

struct Fixture {
    queue: CaptureQueue<u64>,
    gate: AssemblyGate,
    config: StreamConfig,
    zero: Instant,
    now: Instant,
    last: [u64; 4],
}

impl Fixture {
    fn new(codec: VideoCodec) -> Self {
        let mut config = StreamConfig {
            generation: 9,
            codec,
            ..Default::default()
        };
        config.answer.video = Video {
            ssrc: 10,
            width: 3840,
            height: 2160,
            stripes: 4,
        };
        let now = Instant::now();
        Self {
            queue: CaptureQueue::new(config).unwrap(),
            gate: AssemblyGate::new(now),
            config,
            zero: now,
            now,
            last: [0; 4],
        }
    }

    fn submit(&mut self, don: u64, frame: u16, stripe: u8) {
        self.submit_stamp(don, frame, stripe, None);
    }

    fn submit_stamp(&mut self, don: u64, frame: u16, stripe: u8, sender_ntp: Option<u64>) {
        let mut p = self.unit(don, frame, stripe);
        p.stamp.sender_ntp = sender_ntp;
        self.queue.submit(&p).unwrap();
    }

    fn unit(&self, don: u64, frame: u16, stripe: u8) -> VideoPicture {
        VideoPicture {
            generation: self.config.generation,
            don,
            frame,
            stripe,
            key: don == 0,
            random_access: don == 0,
            codec: self.config.codec,
            data: Vec::new(),
            timestamp: 0,
            first_at: self.now,
            stamp: MediaStamp::arrival(self.now),
            assembly: self.gate.clone(),
        }
    }

    fn decode(&mut self, don: u64) {
        self.queue.decoded(don, 3840, 544, don, self.now).unwrap();
    }

    fn drain(&mut self) {
        while let Some(capture) = self.queue.poll(self.now) {
            assert_eq!(capture.generation, self.config.generation);
            assert!(capture.complete);
            assert_eq!(capture.stripe_height, 544);
            let mask = capture.stripes.iter().fold(0u64, |m, (s, _)| m | (1 << s));
            self.last = [
                self.last[0] + 1,
                capture.source as u64,
                mask,
                (self.now - self.zero).as_millis() as u64,
            ];
        }
    }

    fn full(&mut self, n: u16, don: u64) {
        for i in 0..4 {
            self.submit(don + i, n, i as u8);
            self.decode(don + i);
            self.drain();
        }
        assert_eq!(self.last[2], 15);
        assert!(self.queue.acknowledge(self.last[1] as i64, self.now));
    }
}

#[test]
fn late_batch_cannot_publish_half_a_capture_during_handoff() {
    let mut f = Fixture::new(VideoCodec::H264);
    f.full(10, 0);
    f.submit(4, 11, 0);
    f.decode(4);
    f.now += Duration::from_millis(130);
    // The missing packet released the remaining stripes at once, but
    // platform callbacks and input submissions can alternate.
    f.gate.release_through(7);
    for i in 1..4 {
        assert!(f.queue.poll(f.now).is_none());
        f.submit(4 + i, 11, i as u8);
        f.decode(4 + i);
    }
    f.drain();
    assert_eq!(&f.last[..3], &[2, 11, 15]);
    assert!(f.queue.acknowledge(11, f.now));

    // Real sparse captures are still eligible behind a newer submission.
    f.gate.release_through(12);
    f.submit(8, 12, 0);
    f.decode(8);
    f.submit(9, 13, 1);
    f.decode(9);
    f.drain();
    assert_eq!(&f.last[..3], &[3, 12, 1]);
}

#[test]
fn decoder_restart_needs_a_whole_newer_capture_and_cannot_undo_a_network_repair() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    f.full(65534, 0);
    f.submit(4, 65535, 0);
    f.decode(4);
    let mut pending =
        std::collections::VecDeque::from_iter((0..4).map(|i| f.unit(20 + u64::from(i), 0, i)));
    assert!(!f.queue.mark_restart(&pending));
    pending[0].random_access = true;
    pending[3].frame = 1;
    assert!(!f.queue.mark_restart(&pending));
    pending[3].frame = 0;
    pending[2].stripe = 1;
    assert!(!f.queue.mark_restart(&pending));
    pending[2].stripe = 2;
    pending[2].don += 1;
    assert!(!f.queue.mark_restart(&pending));
    pending[2].don -= 1;
    assert_eq!(f.gate.repair_floor(), 0);
    assert!(f.queue.mark_restart(&pending));
    assert_eq!(f.gate.repair_floor(), 20);
    f.gate.repair_at(40);
    assert!(!f.queue.mark_restart(&pending));
    assert_eq!(f.gate.repair_floor(), 40);
}

#[test]
fn repair_holds_old_fragments_until_a_complete_desktop_decodes() {
    let mut f = Fixture::new(VideoCodec::H264);
    f.full(10, 0);
    f.submit(4, 11, 0);
    f.decode(4);
    f.gate.repair_at(20);
    f.now += Duration::from_millis(220);
    assert!(f.queue.poll(f.now).is_none());
    f.submit(5, 11, 1);
    f.submit(20, 15, 0);
    f.decode(5); // Late callback from before the gap.
    f.decode(20);
    f.now += Duration::from_millis(50);
    assert!(f.queue.poll(f.now).is_none());
    for stripe in 1..4 {
        f.submit(20 + stripe, 15, stripe as u8);
        f.decode(20 + stripe);
    }
    f.drain();
    assert_eq!(&f.last[..3], &[2, 15, 15]);
    assert_eq!(f.queue.stats.superseded, 2);
}

#[test]
fn correlation_follows_current_stripes_in_screen_order_not_callback_or_clock_order() {
    for codec in [VideoCodec::Hevc, VideoCodec::H264] {
        for order in [[0, 1, 2, 3], [3, 2, 0, 1], [2, 1, 3, 0]] {
            let mut f = Fixture::new(codec);
            for (stripe, ntp) in [None, Some(777), Some(999), Some(1)]
                .into_iter()
                .enumerate()
            {
                f.submit_stamp(stripe as u64, 1, stripe as u8, ntp);
                f.now += Duration::from_micros(1);
            }
            for don in order {
                f.decode(don);
            }
            let capture = f.queue.poll(f.now).unwrap();
            assert_eq!(capture.stamp.sender_ntp, Some(777));
            assert_eq!(capture.stamp.media_at, f.zero + Duration::from_micros(1));
            assert_eq!(capture.first_at, f.zero);
            assert!(!f.queue.acknowledge(capture.source + 1, f.now));
            assert_eq!(f.queue.stats.correlated_commits, 0);
            assert!(f.queue.acknowledge(capture.source, f.now));
            assert_eq!(f.queue.stats.correlated_commits, 1);
            assert_eq!(
                f.queue.stats.first_correlated_commits,
                u64::from(order[0] != 0)
            );
            // A static, already visible stripe cannot stamp a later update.
            f.submit(4, 2, 3);
            f.decode(4);
            f.now += Duration::from_millis(121);
            let later = f.queue.poll(f.now).unwrap();
            assert_eq!(later.stripes, [(3, 4)]);
            assert!(later.stamp.sender_ntp.is_none());
            assert!(f.queue.acknowledge(later.source, f.now));
            assert_eq!(f.queue.stats.commits, 2);
            assert_eq!(f.queue.stats.correlated_commits, 1);
        }
    }
}

#[test]
fn replacement_cannot_keep_a_timestamp_from_a_discarded_output() {
    for latest in [None, Some(55)] {
        let mut f = Fixture::new(VideoCodec::Hevc);
        f.submit_stamp(0, 7, 0, Some(33));
        f.decode(0);
        f.now += Duration::from_millis(1);
        f.submit_stamp(1, 7, 0, latest);
        f.decode(1);
        for i in 1..=3 {
            f.submit(i + 1, 7, i as u8);
            f.decode(i + 1);
        }
        let current = f.queue.poll(f.now).unwrap();
        assert_eq!(current.stripes, [(0, 1), (1, 2), (2, 3), (3, 4)]);
        assert_eq!(current.stamp.sender_ntp, latest);
        assert_eq!(current.stamp.media_at, f.now);
        assert!(f.queue.acknowledge(current.source, f.now));
        assert_eq!(f.queue.stats.first_correlated_commits, 1);
        assert_eq!(
            f.queue.stats.correlated_commits,
            u64::from(latest.is_some())
        );
    }
}

#[test]
fn first_desktop_uses_actual_stride_and_clips_only_tail_padding() {
    for (width, height, stride) in [(3840, 2160, 544), (3840, 2104, 528), (2542, 1310, 336)] {
        let mut f = Fixture::new(VideoCodec::Hevc);
        f.config.answer.video.width = width;
        f.config.answer.video.height = height;
        f.queue = CaptureQueue::new(f.config).unwrap();
        for i in 0..4 {
            f.submit(i, 1, i as u8);
        }
        let tail = u32::from(height) - 3 * stride;
        for i in [3, 2, 1, 0] {
            f.queue
                .decoded(
                    i,
                    u32::from(width),
                    if i == 3 { tail } else { stride },
                    i,
                    f.now,
                )
                .unwrap();
            if i != 0 {
                assert!(f.queue.poll(f.now + Duration::from_secs(1)).is_none());
            }
        }
        let c = f.queue.poll(f.now).unwrap();
        assert_eq!(c.stripe_height, stride);
        assert_eq!(c.stripes, [(0, 0), (1, 1), (2, 2), (3, 3)]);
        assert_eq!(c.stripe_height * 3 + tail, u32::from(height));
    }
    let mut f = Fixture::new(VideoCodec::H264);
    f.submit(0, 1, 0);
    f.decode(0);
    f.submit(1, 1, 1);
    assert_eq!(
        f.queue.decoded(1, 3840, 543, 1, f.now),
        Err(CaptureError::Geometry)
    );
    assert!(f.queue.holding());
}

#[test]
fn superseded_callback_and_capture_wrap_cannot_repaint_older_rows() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    f.submit(1, 65535, 0);
    f.full(0, 2);
    assert_eq!(f.last[1], 65536);
    f.decode(1);
    f.drain();
    assert_eq!(f.queue.stats.late, 1);
    f.submit(6, 1, 0);
    f.submit(7, 1, 0);
    f.decode(7);
    f.decode(6);
    f.now += Duration::from_millis(121);
    assert_eq!(f.queue.poll(f.now).unwrap().stripes, [(0, 7)]);
}

#[test]
fn skipping_pending_avc_keeps_in_flight_and_catch_up_accounting_separate() {
    let mut f = Fixture::new(VideoCodec::H264);
    f.submit(0, 0, 0);
    assert!(!f.queue.skip_before_decode(0)); // Other stripes can still need it.
    f.config.answer.video.stripes = 1;
    f.queue = CaptureQueue::new(f.config).unwrap();
    f.submit(0, 0, 0);
    f.queue.decoded(0, 3840, 2160, 0, f.now).unwrap();
    let first = f.queue.poll(f.now).unwrap();
    assert!(f.queue.acknowledge(first.source, f.now));
    for don in 1..=15 {
        f.submit(don, don as u16, 0);
    }
    f.now += Duration::from_millis(250);
    assert!(f.queue.commit_reference_only(f.now, true, &[1, 2]));
    assert!(f.queue.retire(1));
    for don in 2..15 {
        assert!(f.queue.skip_before_decode(don));
    }
    assert!(!f.queue.skip_before_decode(2));
    assert_eq!(f.queue.backlog(), 1);
    f.queue.decoded(15, 3840, 2160, 15, f.now).unwrap();
    let next = f.queue.poll(f.now).unwrap();
    assert!(f.queue.acknowledge(next.source, f.now));
    assert!(!f.queue.catching_up());
    let s = f.queue.stats;
    assert_eq!(
        (s.submitted, s.retired, s.decoded, s.commits),
        (16, 1, 2, 2)
    );
    assert_eq!(s.submitted - s.retired - s.decoded, 13);
}

#[test]
fn catch_up_uses_only_a_complete_newer_desktop() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    f.full(0, 0);
    for don in 4..29 {
        f.submit(don, (don / 4) as u16, (don % 4) as u8);
    }
    let later = f.now + Duration::from_millis(120);
    assert!(f.queue.reference_only(later, false).is_empty());
    for don in 29..32 {
        f.submit(don, 7, (don % 4) as u8);
    }
    assert!(f.queue.reference_only(f.now, false).is_empty());
    assert_eq!(
        f.queue.reference_only(later, false),
        (4..28).collect::<Vec<_>>()
    );
    assert_eq!(
        f.queue.reference_only(later, true),
        (4..8).collect::<Vec<_>>()
    );
    f.queue.hold();
    assert_eq!(f.queue.backlog(), 0);
    assert!(f.queue.deadline(later).is_none());
}

#[test]
fn catch_up_target_survives_sustained_overload_and_frame_wrap() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    let initial = 65500u16;
    f.full(initial, 0);
    let enqueue = |f: &mut Fixture, don: u64| {
        f.submit(don, initial.wrapping_add((don / 4) as u16), (don % 4) as u8);
    };
    for don in 4..68 {
        enqueue(&mut f, don);
    }
    for round in 0..10 {
        let base = 4 + round * 64;
        let keep = base + 60;
        let omit = f.queue.reference_only(f.now, true);
        assert_eq!(omit, (base..keep).collect::<Vec<_>>());
        assert!(!f.queue.commit_reference_only(f.now, true, &[]));
        assert!(!f.queue.commit_reference_only(f.now, true, &[keep]));
        assert!(!f.queue.catching_up());
        assert!(f.queue.commit_reference_only(f.now, true, &omit));
        assert!(f.queue.catching_up());
        // Newer full sets keep arriving faster than the decoder. Losing
        // the fixed target here would mark every remaining output obsolete.
        for don in base + 64..base + 128 {
            enqueue(&mut f, don);
            assert!(f.queue.reference_only(f.now, true).is_empty());
        }
        for don in omit {
            assert!(f.queue.retire(don));
        }
        for don in keep..keep + 4 {
            f.decode(don);
        }
        let capture = f.queue.poll(f.now).unwrap();
        assert_eq!(capture.source, i64::from(initial) + (keep / 4) as i64);
        assert_eq!(capture.stripes.len(), 4);
        assert!(!f.queue.acknowledge(capture.source + 1, f.now));
        assert!(f.queue.catching_up());
        assert!(f.queue.acknowledge(capture.source, f.now));
        assert!(!f.queue.catching_up());
        f.now += Duration::from_millis(16);
    }
    assert_eq!(f.queue.stats.catch_ups, 10);
    assert_eq!(f.queue.stats.commits, 11);
    assert_eq!(f.queue.stats.retired, 600);
    assert_eq!(f.queue.backlog(), 64);
}

#[test]
fn catch_up_releases_old_layers_and_ignores_preceding_ack() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    f.full(0, 0);
    for don in 4..8 {
        f.submit(don, 1, (don % 4) as u8);
        f.decode(don);
    }
    let previous = f.queue.poll(f.now).unwrap();
    f.submit(8, 2, 0);
    f.decode(8);
    for don in 9..76 {
        f.submit(don, (don / 4) as u16, (don % 4) as u8);
    }
    let omit = f.queue.reference_only(f.now, true);
    // A nonempty subset of accepted requests is sufficient to commit.
    assert!(f.queue.commit_reference_only(f.now, true, &omit[..1]));
    assert_eq!(f.queue.stats.superseded, 1);
    assert!(f.queue.acknowledge(previous.source, f.now));
    assert!(f.queue.catching_up());
    f.decode(10);
    assert_eq!(f.queue.stats.superseded, 2);
    assert!(f.queue.poll(f.now + Duration::from_secs(1)).is_none());
    for don in 72..76 {
        f.decode(don);
    }
    let target = f.queue.poll(f.now).unwrap();
    assert_eq!(target.source, 18);
    assert!(f.queue.acknowledge(target.source, f.now));
    assert!(!f.queue.catching_up());
    f.decode(11);
    assert!(f.queue.poll(f.now).is_none());
    assert_eq!(f.queue.stats.superseded, 3);
    f.queue.hold();
    assert_eq!(f.queue.backlog(), 0);
}

#[test]
fn stripe_sets_count_the_slowest_stripe_even_across_sparse_refreshes() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    f.full(0, 0);
    for (i, stripe) in [0, 0, 2, 1, 3].into_iter().enumerate() {
        f.now += Duration::from_millis(130);
        f.submit(4 + i as u64, 1 + i as u16, stripe);
        f.decode(4 + i as u64);
        f.now += Duration::from_millis(130);
        f.drain();
        assert!(f.queue.acknowledge(1 + i as i64, f.now));
        assert_eq!(f.queue.stats.stripe_sets, if i == 4 { 2 } else { 1 });
    }
    assert_eq!(f.queue.stats.commits, 6);
    assert_eq!(f.queue.stats.decoded, 9);
}

#[test]
fn desktop_sparse_deadlines_ease_in_and_reset_on_a_row_change() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    f.queue = f.queue.smooth_transitions();
    f.full(0, 0);
    for n in 1..=20u16 {
        f.now += Duration::from_millis(2);
        f.queue.note_desktop_input(f.now, (10..=13).contains(&n));
        for i in 0..2 {
            let don = 2 + 2 * u64::from(n) + i;
            f.submit(don, n, i as u8 + if n >= 19 { 2 } else { 1 });
            f.decode(don);
        }
        let at = f.queue.deadline(f.now).unwrap();
        if n >= 7 {
            let expected = match n {
                10..=13 => 14, // active drag
                7..=9 | 14..=17 => 21 - n,
                18 | 19 => 4,
                _ => 16,
            };
            assert_eq!(at - f.now, Duration::from_millis(u64::from(expected)));
        }
        f.now = if n == 19 {
            f.now + Duration::from_millis(16)
        } else {
            at
        };
        f.drain();
        assert!(f.queue.acknowledge(i64::from(n), f.now));
    }
}

#[test]
fn only_a_rearmed_early_probe_is_counted_as_a_guarded_wait() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    for source in 0..=6 {
        f.full(source, 4 * u64::from(source));
        f.now += Duration::from_millis(16);
    }
    // A lone bottom stripe is not a prefix of the expected full picture.
    f.submit(28, 7, 3);
    f.decode(28);
    let early = f.now + Duration::from_millis(16);
    assert_eq!(f.queue.deadline(f.now), Some(early));
    f.gate.guard(f.now);
    assert!(f.queue.poll(early).is_none());
    assert_eq!(f.queue.stats.guarded_waits, 1);
    assert_eq!(f.queue.stats.adaptive_waits, 0);
    assert!(f.queue.poll(early).is_none());
    let normal = f.now + Duration::from_millis(36);
    assert_eq!(f.queue.deadline(early), Some(normal));
    assert_eq!(f.queue.poll(normal).unwrap().source, 7);
    assert_eq!(f.queue.stats.guarded_waits, 1);
}

#[test]
fn deadline_is_anchored_to_first_stripe_and_timer_never_crosses_generations() {
    for codec in [VideoCodec::Hevc, VideoCodec::H264] {
        for boundary in [119, 120, 121] {
            let mut f = Fixture::new(codec);
            for source in 0..=6 {
                f.full(source, 4 * u64::from(source));
                f.now += Duration::from_millis(16);
            }
            for i in 0..3 {
                f.submit(28 + i, 7, i as u8);
                f.decode(28 + i);
            }
            assert_eq!(
                f.queue.deadline(f.now),
                Some(
                    f.now + Duration::from_millis(if codec == VideoCodec::H264 { 36 } else { 16 })
                )
            );
            let at = f.now + Duration::from_millis(boundary);
            let shown = f.queue.poll(at);
            assert_eq!(f.queue.stats.guarded_waits, 0);
            assert_eq!(shown.is_some(), boundary >= 120);
            if shown.is_none() {
                assert_eq!(
                    f.queue.deadline(at),
                    Some(f.now + Duration::from_millis(120))
                );
                f.now = at;
                f.submit(31, 7, 3);
                f.decode(31);
                assert_eq!(f.queue.poll(at).unwrap().stripes.len(), 4);
            }
            f.queue.hold();
            assert!(f.queue.deadline(at).is_none());
            assert!(f.queue.poll(at).is_none());
        }
    }
}

#[test]
#[ignore = "requires Node and vendor/viewer test sources"]
fn legacy_capture_oracle() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../qa/native/hp_media/sparse.mjs");
    let trace = tempfile::NamedTempFile::new().unwrap();
    let node = std::process::Command::new("node")
        .arg(path)
        .arg(trace.path())
        .output()
        .unwrap();
    assert!(
        node.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node.stdout),
        String::from_utf8_lossy(&node.stderr)
    );
    let text = std::fs::read_to_string(trace.path()).unwrap();
    let mut f = Fixture::new(VideoCodec::Hevc);
    let mut case = "";
    let (mut scenarios, mut operations) = (0, 0);
    for (i, line) in text.lines().enumerate() {
        let v: Vec<_> = line.split_whitespace().collect();
        let num = |n: usize| v[n].parse::<u64>().unwrap();
        match v[0] {
            "run" => {
                scenarios += 1;
                case = v[2];
                f = Fixture::new(if v[1] == "avc" {
                    VideoCodec::H264
                } else {
                    VideoCodec::Hevc
                });
                f.full(0, 0);
                continue;
            }
            "submit" => f.submit(num(1), num(2) as u16, num(3) as u8),
            "decoded" => f.decode(num(1)),
            "wait" => f.now += Duration::from_millis(num(1)),
            "input" => f.queue.note_input(f.now),
            "ack" => assert!(f.queue.acknowledge(num(1) as i64, f.now)),
            _ => unreachable!(),
        }
        f.drain();
        let n = v.len() - 4;
        assert_eq!(
            f.last,
            [num(n), num(n + 1), num(n + 2), num(n + 3)],
            "line {i} {case} {line}"
        );
        operations += 1;
    }
    assert!(scenarios >= 34 && operations >= 2000);
    println!("{scenarios} scheduler runs, {operations} ordered virtual-clock checks");
}

#[path = "capture_pressure_tests.rs"]
mod pressure;
