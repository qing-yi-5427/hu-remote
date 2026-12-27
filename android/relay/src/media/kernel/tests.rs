use super::*;
use serde_json::json;

#[test]
fn stats_are_session_local_and_only_expose_durations_and_counts_on_request() {
    let stats = Stats::default();
    let old = json!({"audioReceiveGaps": 5});
    assert_eq!(stats.report(old.clone(), false), old);
    let report = stats.report(old.clone(), true);
    assert_eq!(report["audioReceiveGaps"], 5);
    assert_eq!(report.as_object().unwrap().len(), 17);
    assert_eq!(report, stats.report(old.clone(), false));
    assert_eq!(Stats::default().report(old.clone(), false), old);
}

#[test]
fn late_arrival_and_reader_backlog_are_paired_per_packet() {
    let stats = Stats::default();
    let mut timing = Timing::default();
    let start = Instant::now();
    let c = &stats.channels[1];
    // (read, kernel arrival) in ms. The third packet waited 100ms before
    // the application ran. The next long kernel gap is drained immediately.
    for (read, stamp) in [(1, 0), (101, 100), (211, 111), (212, 212)] {
        let elapsed = Duration::from_millis(read);
        timing.record(
            c,
            start + elapsed,
            Some(elapsed),
            Some(Duration::from_millis(stamp)),
        );
    }
    let report = stats.report(json!({}), true);
    assert_eq!(report["videoKernelPackets"], 4);
    assert_eq!(report["videoKernelGaps"], 2);
    assert_eq!(report["videoKernelGapPeakUs"], 101_000);
    assert_eq!(report["videoReceiveGapsTimed"], 2);
    assert_eq!(report["videoReceiveGapsAtKernel"], 1);
    assert_eq!(report["videoReceiveGapQueuePeakUs"], 100_000);
    assert_eq!(report["audioReceiveGapQueuePeakUs"], 0);
}

#[test]
fn compare_nanoseconds_before_rounding_and_never_pair_across_reconnects() {
    let c = Counts::default();
    let mut timing = Timing::default();
    let start = Instant::now();
    for ns in [0, 50_000_000, 100_000_001] {
        let d = Duration::from_nanos(ns);
        timing.record(&c, start + d, Some(d), Some(d));
    }
    let d = Duration::from_secs(1);
    Timing::default().record(&c, start + d, Some(d), Some(d));
    assert_eq!(c.peak_us.load(Relaxed), 50_000);
    assert_eq!(c.gaps.load(Relaxed), 1);
    assert_eq!(c.timed.load(Relaxed), 1);
    assert_eq!(c.at_kernel.load(Relaxed), 1);
}

#[test]
fn missing_stamps_clock_steps_and_reversals_break_both_adjacent_pairs() {
    for (read, wall, stamp) in [
        (200, Some(200), None),
        (200, None, Some(200)),
        (200, Some(200), Some(201)),
        (200, Some(200), Some(99)),
        (200, Some(210), Some(200)),
        (200, Some(90), Some(89)),
        (99, Some(100), Some(100)),
    ] {
        let c = Counts::default();
        let mut timing = Timing::default();
        let start = Instant::now();
        let ms = Duration::from_millis;
        timing.record(&c, start + ms(100), Some(ms(100)), Some(ms(100)));
        timing.record(&c, start + ms(read), wall.map(ms), stamp.map(ms));
        timing.record(&c, start + ms(500), Some(ms(500)), Some(ms(500)));
        assert_eq!(c.invalid.load(Relaxed), 1);
        assert_eq!(c.packets.load(Relaxed), 2);
        assert_eq!(c.timed.load(Relaxed), 0);
        assert_eq!(c.gaps.load(Relaxed), 0);
    }
}

fn control(word: usize, kind: i32, payload: &[u8]) -> Vec<u8> {
    let len = word + 8 + payload.len();
    let mut bytes = match word {
        4 => (len as u32).to_ne_bytes().to_vec(),
        8 => (len as u64).to_ne_bytes().to_vec(),
        _ => unreachable!(),
    };
    bytes.extend(1_i32.to_ne_bytes());
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(payload);
    bytes.resize(len.next_multiple_of(word), 0);
    bytes
}

#[test]
fn native_32_and_64_bit_headers_with_time64_payload_and_padding() {
    for word in [4, 8] {
        let parse = |bytes: &[u8]| timestamp(bytes, word, 1, 64);
        let make =
            |s: i64, ns: i64| control(word, 64, &[s.to_ne_bytes(), ns.to_ne_bytes()].concat());
        let mut data = control(word, 35, &[1, 2, 3]);
        data.extend(make(4_500_000_000, 999_999_999));
        assert_eq!(
            parse(&data),
            Some(Duration::new(4_500_000_000, 999_999_999))
        );
        assert_eq!(timestamp(&data, word, 0, 64), None);
        for n in 0..data.len() {
            assert_eq!(parse(&data[..n]), None);
        }
        assert_eq!(parse(&make(-1, 0)), None);
        assert_eq!(parse(&make(1, -1)), None);
        assert_eq!(parse(&make(1, 1_000_000_000)), None);
        assert_eq!(parse(&control(word, 64, &[0; 8])), None);
        assert_eq!(parse(&control(word, 64, &[0; 17])), None);
        data[..word].fill(0);
        assert_eq!(parse(&data), None);
        data[..word].fill(255);
        assert_eq!(parse(&data), None);
    }
}
