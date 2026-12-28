"""Deterministic, timing-only outage and phase sweep.

Model a receiver's measured arrival times; no socket or audio device is used.
A stall releases delayed RTP units in order, retaining every original sample.
"""
import argparse
import json
from statistics import mean

from timing import replay


def arrivals(block_us, phase_us, duration_us, period_us=524_000):
    first = 0
    low = high = excursion = gap = 0
    previous = None
    for n in range(duration_us // 10_000):
        source = n * 10_000
        position = (source - phase_us) % period_us
        delay = max(0, block_us - position)
        at = source + delay + 1100 + (n * 137 % 429)
        if previous is None:
            first = at
        else:
            at = max(previous + 12, at)
            gap = max(gap, at - previous)
        offset = at - first - source
        low, high = min(offset, low), max(offset, high)
        excursion = max(excursion, high - low)
        yield {"kind": "A", "at_us": at, "reference_us": at, "max_gap_us": gap,
               "variation_us": excursion, "revision": 1, "lost": 0, "packets": n + 1}
        previous = at


def schedule(block_us, phase_us, pre_gate_us, engine_phase_us, duration_us=3_000_000):
    limit = duration_us + pre_gate_us
    rows = [r for r in arrivals(block_us, phase_us, limit) if r["reference_us"] >= pre_gate_us]
    first = rows[0]["at_us"]
    for n, t in enumerate(range(first + 20_000 + engine_phase_us, limit, 10_000), 1):
        rows.append({"kind": "R", "at_us": t, "rendered": n * 480, "revision": 1})
    return sorted(rows, key=lambda row: row["at_us"])


def sweep(block, gate):
    results = []
    for offset in range(0, 524_000, 10_000):
        for phase in [1_000, 5_000, 9_000]:
            rows = schedule(block * 1000, offset, gate * 1000, phase)
            probes = {n: replay(rows, n * 48) for n in [60, 80, 100]}
            adaptive = replay(rows, adaptive=True)
            if adaptive["dropped"] or any(p["dropped"] for p in probes.values()):
                raise ValueError("a model discarded samples")
            results.append({
                "stage": adaptive["initial_ms"], "adaptive": adaptive["underflows"],
                "old": probes[60]["underflows"], "at80": probes[80]["underflows"],
                "at100": probes[100]["underflows"],
                "additional_us": adaptive["first_submit_us"] - probes[60]["first_submit_us"],
            })
    return {
        "block_ms": block, "gate_ms": gate, "cases": len(results),
        "choice": {n: sum(r["stage"] == n for r in results) for n in (60, 80, 100)},
        "cases_with_underrun": {k: sum(r[k] > 0 for r in results)
                                for k in ["old", "at80", "at100", "adaptive"]},
        "added_us": round(mean(r["additional_us"] for r in results)),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gates", nargs="+", type=int, default=[0, 100, 250, 500])
    parser.add_argument("--blocks", nargs="+", type=int, default=[0, 48, 72, 110])
    args = parser.parse_args()
    if any(not 0 <= w <= 5000 for w in args.gates) or any(not 0 <= n <= 250 for n in args.blocks):
        parser.error("gates must be 0..5000 ms and blocks 0..250 ms")
    for window in args.gates:
        for length in args.blocks:
            print(json.dumps(sweep(length, window)))
