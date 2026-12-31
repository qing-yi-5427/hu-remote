use super::*;

fn reading(read: i64) -> Event {
    Event::Read {
        read,
        dispatch: read + 1,
    }
}

fn swap(next: u64) -> Event {
    let base = next as i64 * 100;
    let mut channels = [Channel::default(), Channel::default()];
    if next > 1 {
        channels[1] = Channel {
            count: 32,
            start: base - 4,
            end: base - 3,
        };
    }
    Event::Swap {
        previous: next - 1,
        worker: base + 3,
        activated: base + 5,
        channels,
    }
}

fn three() -> Probe {
    let mut p = Probe::Idle;
    assert!(p.begin());
    assert!(!p.begin());
    for next in 1..=3 {
        let events = if next % 2 == 0 {
            [reading(200), swap(next)]
        } else {
            [swap(next), reading(next as i64 * 100)]
        };
        for event in events {
            p.record(next, event);
        }
    }
    p
}

#[test]
fn guest_records_both_callback_orders_once() {
    let mut p = three();
    let r = p.take().unwrap();
    assert_eq!(&r[..12], &[0, 1, 100, 101, 103, 105, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        &r[12..24],
        &[1, 2, 200, 201, 203, 205, 0, 0, 0, 32, 196, 197]
    );
    assert_eq!(&r[24..], &[2, 3, 300, 301, 303, 305, 0, 0, 0, 32, 296, 297]);
    assert!(p.take().is_none());
    assert!(!p.begin());
}

#[test]
fn early_read_missing_duplicates_or_excess_never_form_a_transcript() {
    let mut p = Probe::Idle;
    assert!(p.begin());
    p.record(1, reading(100));
    assert!(p.take().is_none() && !p.begin());
    for (next, event) in [
        (0, reading(20)),
        (1, reading(100)),
        (2, swap(2)),
        (4, reading(400)),
        (u64::MAX, swap(2)),
    ] {
        let mut p = three();
        p.record(next, event);
        assert!(p.take().is_none());
    }
    let mut wrong = Probe::Idle;
    assert!(wrong.begin());
    wrong.record(2, swap(3));
    assert!(matches!(wrong, Probe::Closed));
}

#[test]
fn untrusted_clock_order_and_packet_intervals_are_rejected() {
    for (i, count, start, end) in [
        (0, 1, 1, 1),
        (1, 0, 120, 125),
        (1, 1, 104, 180),
        (2, 1, 295, 294),
        (2, 1, 300, 304),
        (2, u64::MAX, 225, 226),
    ] {
        let mut p = three();
        let Probe::Open(rows) = &mut p else {
            unreachable!()
        };
        rows[i].media.as_mut().unwrap().2[0] = Channel { count, start, end };
        assert!(p.take().is_none());
    }
    for pair in [[0, 125], [103, 104], [201, 200], [204, 205]] {
        let mut p = three();
        let Probe::Open(rows) = &mut p else {
            unreachable!()
        };
        rows[1].reader = Some(pair);
        assert!(p.take().is_none());
    }
}

// On this host the media stack uses the Windows logger even under test.
// The process-global guest probe therefore cannot see other tests' sessions.
#[cfg(windows)]
#[test]
fn guest_requires_explicit_one_shot_activation_and_excludes_non_loopback() {
    assert!(!active());
    assert!(begin_probe() && active());
    assert!(!begin_probe());
    assert!(!super::super::enabled("192.0.2.1:5900".parse().unwrap()));
    let mut expected = [0; 36];
    let now = ticks();
    assert!(now > 0 && ticks() >= now);
    for next in 1..=3 {
        let read = next as i64 * 100;
        let dispatch = read + 2;
        let worker = read + 3;
        let commit = read + 4;
        activated(next - 1, next, worker, commit, Default::default());
        received(next, read, dispatch);
        let at = (next as usize - 1) * 12;
        expected[at..at + 6].copy_from_slice(&[
            next as i64 - 1,
            next as i64,
            read,
            dispatch,
            worker,
            commit,
        ]);
    }
    assert_eq!(take_probe().unwrap(), expected);
    assert!(!active());
    assert!(!begin_probe());
    assert!(take_probe().is_none());
}
