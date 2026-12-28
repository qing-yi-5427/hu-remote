"""Replay a conservative, positive-only application-clock policy offline.

This is a demand envelope. It cannot predict SRC quality, API behavior, or
exact packet phases after a timing change. It never opens an audio endpoint.
"""
import argparse
import json
from collections import deque
from itertools import cycle, islice
from pathlib import Path

from demand import FRAME, SCALE
from timing import read
from water import WIDTH_US, check, load_prefix, replay, usable

LEARN = 30
RECENT = 3
SPARE = 48
STEP_PPM = 2
MAX_PPM = 40
SECOND = WIDTH_US // SCALE


def regular(b):
    # Two seconds of the current ten-millisecond engine. Allow a boundary
    # event and one normal AAC reserve of variation. A hole followed by a
    # large burst must not count as regular just because totals agree.
    return (usable(b) and 198 <= b["pulls"] <= 202
            and 190 <= b["arrivals"] <= 210
            and b["max_gap_us"] <= 100_000 and b["max_pull_us"] <= 20_000)


class Guard:
    def __init__(self, capacity):
        self.minimum = capacity + FRAME + SPARE
        self.baseline = []
        self.recent = deque(maxlen=RECENT)
        self.rate = 0

    def observe(self, b, change=0):
        """Select a rate for the *following* bucket using past evidence only."""
        if not regular(b):
            self.rate = 0
            self.baseline.clear()
            self.recent.clear()
            return self.rate
        low = b["min_pairs"] + change
        mean = b["sum_pairs"] // b["pulls"] + change
        if len(self.baseline) < LEARN:
            self.baseline.append((low, mean))
            return 0
        if low < self.minimum:
            self.recent.clear()
            self.rate = 0
            return self.rate

        self.recent.append((low, mean))
        if len(self.recent) < RECENT:
            return 0
        # A less bursty network can raise the minimum without raising the
        # typical occupancy. Require sustained growth of both quantities.
        base_low = min(lo for lo, _ in self.baseline)
        base_mean = sum(avg for _, avg in self.baseline) // LEARN
        headroom = min(
            min(lo for lo, _ in self.recent) - max(self.minimum, base_low + FRAME),
            min(avg for _, avg in self.recent) - base_mean - FRAME,
        )
        target = max(0, min(MAX_PPM, headroom * MAX_PPM // FRAME))
        self.rate += max(-STEP_PPM, min(STEP_PPM, target - self.rate))
        return self.rate



class QuarterGuard:
    """0.25 Hz source increments, one decision per twelve 2-second bins."""
    units_per_ppm = 48
    step = 250
    highest = 7 * step
    interval = 12
    prefetch = 32
    max_step_demand = highest * interval * SECOND // 1000

    def __init__(self, capacity):
        self.minimum = capacity + FRAME + SPARE
        self.baseline = []
        self.recent = []
        self.rate = 0

    def observe(self, b, change=0):
        if not regular(b):
            self.rate = 0
            self.baseline.clear()
            self.recent.clear()
            return self.rate
        low = b["min_pairs"] + change
        mean = b["sum_pairs"] // b["pulls"] + change
        if len(self.baseline) < LEARN:
            self.baseline.append((low, mean))
            return 0
        if low < self.minimum + self.max_step_demand:
            self.recent.clear()
            self.rate = 0
            return 0

        self.recent.append((low, mean))
        if len(self.recent) < self.interval:
            return self.rate
        base_low = min(lo for lo, _ in self.baseline)
        base_mean = sum(avg for _, avg in self.baseline) // LEARN
        # Budget the full worst-case step and the one-time reserved input.
        floor = max(self.minimum + self.max_step_demand + self.prefetch,
                    base_low + FRAME)
        headroom = min(min(lo for lo, _ in self.recent) - floor,
                       min(avg for _, avg in self.recent) - base_mean - FRAME)
        target = max(0, min(self.highest, headroom * 7 // FRAME * self.step))
        self.rate += max(-self.step, min(self.step, target - self.rate))
        self.recent.clear()
        return self.rate


def envelope(water, seconds, source_ppm):
    """Use measured watermarks or repeat a clean recorded envelope."""
    check(water)
    if water["overflow_rows"]:
        raise ValueError("incomplete watermark journal")
    capacity = water["capacity_pairs"]
    scenario = seconds is not None
    if scenario:
        if seconds < LEARN * SECOND or seconds % SECOND or seconds > 7200:
            raise ValueError("choose an even scenario duration from 60 to 7200 seconds")
        if type(source_ppm) not in (int, float) or not 0 <= source_ppm <= 100:
            raise ValueError("model positive drift from 0 to 100 ppm")
        pattern = [b for b in water["bins"] if not b["partial"]]
        while pattern and not regular(pattern[0]):
            pattern.pop(0)
        if len(pattern) < LEARN or not all(map(regular, pattern)):
            raise ValueError("scenario requires sixty continuous seconds of regular observations")
        buckets = islice(cycle(pattern), seconds // SECOND)
        millippm = round(source_ppm * 1000)
    else:
        if source_ppm is not None:
            raise ValueError("measured buckets already include actual source drift")
        buckets = (b for b in water["bins"] if not b["partial"])
        millippm = 0

    if "drift" in water:
        raise ValueError("rate-controlled demand cannot be used as an untreated source")
    return scenario, capacity, buckets, millippm


def project(water, *, seconds=None, source_ppm=None, quarter=False):
    """Debit all extra consumption by the start of the affected interval.

    Synthetic drift adds *whole* AAC units to the next interval only after
    the source has accrued them. This bounds margins conservatively.
    """
    scenario, capacity, buckets, millippm = envelope(water, seconds, source_ppm)
    guard = QuarterGuard(capacity) if quarter else Guard(capacity)
    scale = SCALE * (QuarterGuard.units_per_ppm if quarter else 1)
    consumed = paid = active = peak = unsafe = rejected = count = prefetch = 0
    first = minimum = over_limit = None
    unsafe_intervals = []
    for b in buckets:
        growth = consumed * millippm // (1000 * SCALE * FRAME) * FRAME
        # Never extrapolate through a possible 250 ms software overflow.
        # Padding is included in the upper bound. Test the least possible
        # rate debit and one extra arrival at the unknown block boundary.
        arrival = FRAME if millippm else 0
        if (b["max_pairs"] is not None
                and b["max_pairs"] + growth + arrival - paid // scale > 12_000):
            over_limit = count * SECOND
            break
        consumed += b["consumed_pairs"]
        applied = guard.rate
        paid += applied * b["consumed_pairs"]
        correction = (paid + scale - 1) // scale
        if applied and quarter:
            prefetch = QuarterGuard.prefetch
        change = growth - correction - prefetch
        if applied:
            if first is None:
                first = count * SECOND
            active += 1
            peak = max(peak, applied)
            low = None
            if regular(b):
                low = b["min_pairs"] + change
                minimum = low if minimum is None else min(minimum, low)
            if low is None or low < guard.minimum:
                unsafe += 1
                if len(unsafe_intervals) < 16:
                    unsafe_intervals.append({
                        "start_s": count * SECOND, "before_pairs": b["min_pairs"],
                        "projected_pairs": low, "max_gap_us": b["max_gap_us"],
                        "max_pull_us": b["max_pull_us"],
                    })
        rejected += int(not regular(b))
        guard.observe(b, change)
        count += 1
    return {
        "scope": "synthetic_repeated_envelope" if scenario else "measured_envelope_projection",
        "seconds": count * SECOND, "source_ppm": source_ppm,
        "possible_overflow_s": over_limit,
        "rejected_intervals": rejected,
        "first_active_s": first, "active_s": active * SECOND,
        "peak_ppm": peak * SCALE / scale, "minimum_required_pairs": guard.minimum,
        "step_unit": "250_millihz" if quarter else "2_ppm",
        "assumed_prefetch_pairs": prefetch,
        "minimum_active_pairs": minimum, "unverified_or_low_while_active": unsafe,
        "first_unsafe_intervals": unsafe_intervals,
        "projected_extra_consumption_pairs": paid / scale,
        "additional_demand_ms": paid / scale / 48,
        "simulated_growth_ms": ((consumed * millippm / 1000 / SCALE - paid / scale) / 48
                                if scenario and over_limit is None else None),
    }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("source", type=Path, help="audio-N.csv, *.water.csv or continuity-N.json")
    cli.add_argument("--seconds", type=int, help="synthetic repeat duration")
    cli.add_argument("--source-ppm", type=float, help="synthetic positive drift")
    cli.add_argument("--quarter", action="store_true", help="simulate 0.25 Hz changes every 24 s")
    args = cli.parse_args()
    if args.source.name.endswith(".water.csv"):
        water = load_prefix(args.source)
    elif args.source.suffix == ".csv":
        water = replay(read(args.source))
    else:
        from water import analyze

        info = analyze(args.source)
        if info["validation"] == "shape_only_interrupted":
            raise ValueError("interrupted audio precludes schedule projection")
        water = json.loads(args.source.read_text(encoding="utf-8"))["water"]
    print(json.dumps(project(water, seconds=args.seconds, source_ppm=args.source_ppm,
                             quarter=args.quarter), indent=2))
