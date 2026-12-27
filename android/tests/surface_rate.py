"""Count unique Android SurfaceFlinger presentation timestamps, without capturing pixels."""

import argparse
import json
import shlex
import statistics
import subprocess
import time


SECOND = 1_000_000_000
BUCKET = 10 * SECOND
POLL_SECONDS = .45


def parse_sample(output):
    lines = output.strip().splitlines()
    header = lines[0].strip() if lines else ""
    period = int(header) if header.isdecimal() else 0
    # Invalid/absent headers must never be treated as 60 Hz. A missing
    # header can also mean the first row is itself a presentation.
    if not 1_000_000 <= period <= 100_000_000:
        period = None
    present = set()
    for row in lines:
        columns = row.split()
        if len(columns) == 3 and columns[1].isdecimal():
            timestamp = int(columns[1])
            if 0 < timestamp < 2**63 - 1:
                present.add(timestamp)
    return period, present


def interval_stats(gaps, duration, period):
    gaps = sorted(gaps)
    n = len(gaps)

    def rank(p):
        return round(gaps[(n * p - 1) // 100] / 1e6, 3) if n else None

    result = dict(seconds=round(duration / SECOND, 3), intervals=n,
                  fps=round(n * SECOND / duration, 2),
                  medianMs=round(statistics.median(gaps) / 1e6, 3) if n else None,
                  p95Ms=rank(95), over50ms=sum(gap > 50_000_000 for gap in gaps),
                  p99Ms=rank(99), maxMs=rank(100))
    # Include equality and avoid rounding half-period thresholds in ms.
    for half, key in ((3, "ge1_5T"), (5, "ge2_5T"), (7, "ge3_5T")):
        result[key] = None if period is None else sum(2 * gap >= half * period for gap in gaps)
    return result


def summarize(observed, periods, buckets=False, *, long_gaps=False):
    times = sorted(set(observed))
    if len(times) < 3:
        raise ValueError("no motion in the sample")
    # Rate switches cannot be assigned precisely to historical timestamps.
    # Retain absolute intervals, but withhold multiples of an unknown period.
    period = None
    if periods and None not in periods and (max(periods) - min(periods)) * 100 <= min(periods):
        period = statistics.median_low(periods)
    duration = times[-1] - times[0]
    gaps = [b - a for a, b in zip(times, times[1:])]
    result = interval_stats(gaps, duration, period)
    result.update(refreshPeriodNs=period, refreshHz=round(SECOND / period, 3) if period else None)
    if long_gaps:
        # Preserve strict thresholds before rounding. The trace is relative to
        # the first present, never the wall clock or a previous session.
        pauses = [(a - times[0], b - a) for a, b in zip(times, times[1:]) if b - a > 50_000_000]
        spacing = [b[0] - a[0] for a, b in zip(pauses, pauses[1:])]
        result.update(over90ms=sum(gap > 90_000_000 for _, gap in pauses),
                      over100ms=sum(gap > 100_000_000 for _, gap in pauses),
                      medianLongGapSpacingMs=round(statistics.median(spacing) / 1e6, 3) if spacing else None,
                      longGaps=[dict(startMs=round(t / 1e6, 3), durationMs=round(gap / 1e6, 3))
                                for t, gap in pauses])
    if buckets:
        # Count each completed interval once, in (start, end]. Keep empty
        # windows and use the actual duration of the final partial window.
        windows = [[] for _ in range(0, duration, BUCKET)]
        for end, gap in zip(times[1:], gaps):
            windows[(end - times[0] - 1) // BUCKET].append(gap)
        result["buckets"] = [
            dict(startSeconds=start // SECOND, **interval_stats(window, min(BUCKET, duration - start), period))
            for start, window in zip(range(0, duration, BUCKET), windows)
        ]
    return result


def measure(serial, layer, seconds, buckets=False, *, long_gaps=False):
    def shell(*args, timeout=5):
        return subprocess.check_output(["adb", "-s", serial, "shell", shlex.join(args)],
                                       encoding="utf-8", timeout=timeout)

    if layer not in shell("dumpsys", "SurfaceFlinger", "--list"):
        raise ValueError("select an active layer using dumpsys SurfaceFlinger --list")

    periods = []

    def sample(timeout=5):
        period, present = parse_sample(shell("dumpsys", "SurfaceFlinger", "--latency", layer, timeout=timeout))
        periods.append(period)
        return present

    previous = sample()
    if not previous:
        raise ValueError("no timestamps, check layer name and presentation support")
    start = max(previous)
    observed = {start}
    timeouts = 0
    begin = time.monotonic()
    while time.monotonic() - begin < seconds:
        # A typical 128-entry history lasts just 0.89 s at 144 Hz. Budget
        # the sleep and two reads within 120 periods, leaving some headroom.
        # The budget never substitutes for actual overlap, even on retry.
        period = periods[-1]
        timeout = min(.75, max(.05, (120 * period / SECOND - POLL_SECONDS) / 2)) if period else .2
        time.sleep(POLL_SECONDS)
        try:
            current = sample(timeout)
        except subprocess.TimeoutExpired:
            # Discard partial stdout. Retry once against the same last good snapshot.
            timeouts += 1
            current = sample(timeout)
        if not current.intersection(previous):
            raise RuntimeError("lost frame history or layer changed")
        observed.update(t for t in current if t > start)
        previous = current
    elapsed = time.monotonic() - begin
    if len(observed) < 3:
        raise ValueError("no motion in the sample")
    duration = (max(observed) - start) / SECOND
    if abs(duration - elapsed) > 0.5:
        raise RuntimeError("motion did not cover the sample")
    result = summarize(observed, periods, buckets, long_gaps=long_gaps)
    if timeouts:
        result["pollTimeouts"] = timeouts
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("serial")
    parser.add_argument("layer")
    parser.add_argument("--seconds", type=int, default=12)
    parser.add_argument("--buckets", action="store_true", help="Also report 10-second windows")
    parser.add_argument("--long-gaps", action="store_true",
                        help="Include relative timing and cadence of presentation gaps over 50 ms")
    args = parser.parse_args()
    print(json.dumps(measure(args.serial, args.layer, args.seconds, args.buckets, long_gaps=args.long_gaps)))
