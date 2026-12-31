"""Check recurring stalls across presentation, authenticated AAC arrivals and device wakes.

The ~0.5 s hypothesis comes from observations. Fits are descriptive, not an
acceptance threshold. Only compare events that share a clock origin. No gaps
are removed from the reported frame-time or resource measurements.
"""

import argparse
import bisect
import csv
import itertools
import json
import statistics
import struct
from pathlib import Path

from submissions import quantiles


def summary(values):
    result = quantiles(values)
    return {k: round(v, 5) for k, v in result.items()} if result else None


def fit(endpoints_ms):
    """Estimate the recurring period, allowing missing or duplicate observations.

    Look for periods between 400 and 650 ms. Estimate an initial period
    from adjacent peaks, count the nearest whole cycles in each interval,
    then regress all peak times on cumulative cycle count without trimming.
    """
    deltas = [b - a for a, b in itertools.pairwise(endpoints_ms)]
    if any(d < 0 for d in deltas):
        raise ValueError("backward observation time")
    near = [d for d in deltas if 400 <= d <= 650]
    if len(near) < 3:
        return None
    seed = statistics.median(near)
    steps = [round(d / seed) for d in deltas]
    x = [0, *itertools.accumulate(steps)]
    slope, offset = statistics.linear_regression(x, endpoints_ms)
    residual = [abs(y - (offset + i * slope)) for i, y in zip(x, endpoints_ms, strict=True)]
    return {
        "observations": len(endpoints_ms),
        "seed_ms": round(seed, 6),
        "period_ms": round(slope, 6),
        "abs_residual_ms": summary(residual),
        "one_cycle": steps.count(1),
        "two_cycles": steps.count(2),
        "other": len(steps) - steps.count(1) - steps.count(2),
    }


def gaps(times, threshold_ms):
    spans = [b - a for a, b in itertools.pairwise(times)]
    if any(d < 0 for d in spans):
        raise ValueError("reversed clock")
    indices = [i + 1 for i, d in enumerate(spans) if d > threshold_ms]
    ends = [times[i] for i in indices]
    return {
        "observations": len(times),
        "interval_ms": summary(spans),
        "threshold_ms": threshold_ms,
        "long_gaps": len(indices),
        "long_gap_ms": summary(spans[i - 1] for i in indices),
        "followed_within_5ms": sum(i < len(spans) and spans[i] < 5 for i in indices),
        "end_time_fit": fit(ends),
    }, ends


def nearest_deltas(events, other):
    if not events or not other:
        return None
    values = []
    for point in events:
        i = bisect.bisect_left(other, point)
        values.append(point - min(other[max(0, i - 1) : i + 1], key=lambda t: abs(t - point)))
    return {
        "signed_ms": summary(values),
        "absolute_ms": summary(abs(d) for d in values),
        "within_one_60hz_interval": sum(abs(d) <= 1000 / 60 for d in values),
    }


def prefix(rows):
    if not rows or len({row["revision"] for row in rows}) != 1:
        raise ValueError("expected one audio revision")
    observed = {}
    ends = {}
    for key, kind, clock, threshold in (
        ("audio_arrival", "A", "reference_us", 35),
        ("video_observation", "V", "at_us", 50),
        ("device_render", "R", "at_us", 20),
    ):
        times = [int(row[clock]) / 1000 for row in rows if row["kind"] == kind]
        if len(times) < 2:
            raise ValueError("incomplete journal")
        observed[key], ends[key] = gaps(times, threshold)
    return {
        "rows": len(rows),
        "span_s": (max(int(r["at_us"]) for r in rows) - min(int(r["at_us"]) for r in rows)) / 1e6,
        **observed,
        "video_minus_nearest_audio_gap_end": nearest_deltas(
            ends["video_observation"], ends["audio_arrival"]
        ),
    }


def run(path):
    data = json.loads((path / "result.json").read_bytes())
    clock = data["process"]["qpc_hz"]
    if clock <= 0:
        raise ValueError("missing host clock")
    rows = struct.iter_unpack("<5q", (path / "present.bin").read_bytes())
    times, prev = [], None
    for t, *tokens in rows:
        if not any(tokens):
            raise ValueError("empty presentation")
        if tokens != prev:
            times.append(t * 1000 / clock)
            prev = tokens
    if len(times) < 2:
        raise ValueError("no presentation intervals")
    video, ends = gaps(times, 50)
    sampled = [r["sampled_ns"] / 1e6 for r in json.loads((path / "resources.json").read_bytes())]
    with (path / "audio-0.csv").open(encoding="utf8", newline="") as fp:
        short = prefix(list(csv.DictReader(fp)))
    return {
        "sha256": data["sha256"],
        "requested_s": data["seconds"],
        "changed_submissions": video,
        "resource_interval_ms": summary(b - a for a, b in itertools.pairwise(sampled)),
        "submit_gap_end_minus_nearest_resource_sample": nearest_deltas(ends, sampled),
        "audio_worker_prefix": short,
    }


def echo(path):
    rows = json.loads(path.read_bytes())
    times = [r["end_ms"] for r in rows]
    if not times or any(b <= a for a, b in itertools.pairwise(times)):
        raise ValueError("missing or non-increasing echo clock")
    success = [row for row in rows if row["rtt_ms"] is not None]
    peaks = [row["end_ms"] for row in success if row["rtt_ms"] > 35]
    return {
        "sent": len(rows),
        "failed": len(rows) - len(success),
        "rtt_ms": summary(row["rtt_ms"] for row in success),
        "over_35_ms": len(peaks),
        "end_time_fit": fit(peaks),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="+", type=Path)
    parser.add_argument("--echo", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    data = {"sessions": [run(path) for path in args.runs]}
    if args.echo:
        data["independent_echo"] = echo(args.echo)
    with args.output.open("x", encoding="utf-8") as out:
        json.dump(data, out, indent=2)
        out.write("\n")


if __name__ == "__main__":
    main()
