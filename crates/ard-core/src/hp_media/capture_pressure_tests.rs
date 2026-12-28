//! The native worker peeks at the compressed FIFO, then drains every input
//! through the same decoder. Never count an omitted presentation as visible.
use super::*;

impl Fixture {
    fn waiting(&self, first: u64, base: u16, n: usize, sparse: bool) -> Vec<VideoPicture> {
        (0..n)
            .map(|i| {
                let offset = if sparse && i < 4 {
                    i + 1
                } else {
                    1 + 3 * usize::from(sparse) + i / 4
                };
                VideoPicture {
                    generation: self.config.generation,
                    don: first + i as u64,
                    frame: base.wrapping_add(offset as u16),
                    stripe: (i % 4) as u8,
                    key: false,
                    random_access: false,
                    codec: self.config.codec,
                    data: Vec::new(),
                    first_at: self.now,
                    stamp: MediaStamp::arrival(self.now),
                    timestamp: 0,
                    assembly: self.gate.clone(),
                }
            })
            .collect()
    }
}

#[test]
fn reference_boundary_requires_a_visible_base_and_an_accepted_complete_successor() {
    let mut f = Fixture::new(VideoCodec::Hevc);
    let mut waiting = f.waiting(4, 0, 52, false);
    assert!(
        !f.queue
            .catch_up_waiting(waiting.iter(), f.zero, f.now, |_| panic!())
    );
    f.full(0, 0);
    for end in [20, 23, 24, 25, 27, 28, 44, 48, 51] {
        assert!(
            !f.queue
                .catch_up_waiting(waiting[..end].iter(), f.zero, f.now, |_| panic!())
        );
    }
    f.now += Duration::from_millis(110);
    for end in [20, 23, 25, 27, 51] {
        assert!(
            !f.queue
                .catch_up_waiting(waiting[..end].iter(), f.zero, f.now, |_| panic!())
        );
    }
    assert!(
        !f.queue
            .catch_up_waiting(waiting.iter(), f.zero, f.now, |_| false)
    );
    assert!(!f.queue.catching_up());
    for bad in 0..7 {
        let p = &mut waiting[4];
        match bad {
            0 => p.generation += 1,
            1 => p.codec = VideoCodec::H264,
            2 => p.don += 1,
            3 => p.stripe = 4,
            4 => p.stripe = 1,
            5 => p.frame = 0,
            6 => p.frame += 1,
            _ => unreachable!(),
        }
        assert!(
            !f.queue
                .catch_up_waiting(waiting.iter(), f.zero, f.now, |_| panic!())
        );
        waiting = f.waiting(4, 0, 52, false);
    }
    assert_eq!(f.queue.stats.submitted, 4);
    assert_eq!(f.queue.stats.catch_ups, 0);
    assert_eq!(f.queue.backlog(), 0);
    f.queue.hold();
    assert!(
        !f.queue
            .catch_up_waiting(waiting.iter(), f.zero, f.now, |_| panic!())
    );
}

#[test]
fn compressed_lookahead_crosses_wrap_and_keeps_one_complete_target_until_ack() {
    for (n, age) in [(24, 110), (52, 0)] {
        let mut f = Fixture::new(VideoCodec::H264);
        let initial = 65533;
        f.full(initial, 0);
        let waiting = f.waiting(4, initial, n, true);
        f.now += Duration::from_millis(age);
        let mut range = 0..0;
        assert!(
            f.queue
                .catch_up_waiting(waiting.iter(), f.zero, f.now, |omit| {
                    range = omit;
                    true
                })
        );
        assert_eq!(range, 4..n as u64);
        assert_eq!(f.queue.stats.submitted, 4);
        assert_eq!(f.queue.backlog(), 0);
        for picture in &waiting {
            f.queue.submit(picture).unwrap();
            if range.contains(&picture.don) {
                assert!(f.queue.retire(picture.don));
                assert!(f.queue.poll(f.now).is_none());
            } else {
                f.decode(picture.don);
            }
        }
        let next = f.waiting(4 + n as u64, waiting.last().unwrap().frame, 64, false);
        assert!(
            !f.queue
                .catch_up_waiting(next.iter(), f.zero, f.now, |_| panic!())
        );
        let kept = f.queue.poll(f.now).unwrap();
        assert_eq!(kept.stripes.len(), 4);
        assert_eq!(kept.source, i64::from(initial) + 3 + n as i64 / 4);
        assert!(f.queue.catching_up());
        assert!(!f.queue.acknowledge(kept.source - 1, f.now));
        assert!(f.queue.catching_up());
        assert!(f.queue.acknowledge(kept.source, f.now));
        assert!(!f.queue.catching_up());
        assert_eq!(f.queue.stats.submitted, 4 + n as u64);
        assert_eq!(f.queue.stats.retired, n as u64 - 4);
        assert_eq!(f.queue.stats.decoded, 8);
        assert_eq!(f.queue.stats.commits, 2);
        assert_eq!(f.queue.stats.catch_ups, 1);
        assert_eq!(f.queue.backlog(), 0);
        assert!(
            f.queue
                .catch_up_waiting(next.iter(), f.zero, f.now, |_| true)
        );
    }
}

#[test]
#[ignore = "requires Node and the v0.3.5 video sink"]
fn legacy_desktop_pressure_thresholds_and_omitted_dons() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../qa/native/hp_media/pressure.mjs");
    let trace = tempfile::NamedTempFile::new().unwrap();
    let output = std::process::Command::new("node")
        .arg(script)
        .arg(trace.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::fs::read_to_string(trace.path()).unwrap();
    let mut marked = 0;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let mut f = Fixture::new(match fields.next().unwrap() {
            "avc" => VideoCodec::H264,
            "hevc" => VideoCodec::Hevc,
            _ => unreachable!(),
        });
        f.full(0, 0);
        let sparse = fields.next() == Some("1");
        let n = fields.next().unwrap().parse().unwrap();
        let age = fields.next().unwrap().parse().unwrap();
        let expected: Vec<u64> = fields.map(|field| field.parse().unwrap()).collect();
        let pictures = f.waiting(4, 0, n, sparse);
        let mut actual = Vec::new();
        let now = f.zero + Duration::from_millis(age);
        let accepted = f
            .queue
            .catch_up_waiting(pictures.iter(), f.zero, now, |range| {
                actual.extend(range);
                true
            });
        marked += usize::from(accepted);
        assert_eq!(accepted, !expected.is_empty(), "{line}");
        assert_eq!(actual, expected, "{line}");
    }
    assert_eq!(text.lines().count(), 176);
    assert!(marked > 0);
    println!("176 pressure decisions, {marked} accepted");
}
