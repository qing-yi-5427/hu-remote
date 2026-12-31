"""Analyze muted Windows soak snapshots without assuming a physical latency."""

import argparse
import itertools
import json
import math
import statistics
from pathlib import Path


def summary(values):
    if not values:
        return None
    ordered = sorted(values)
    return {
        f"p{q}": ordered[math.ceil(len(values) * q / 100) - 1] for q in (50, 95, 99)
    }


def slope_ppm(time_s, value_s):
    if len(time_s) < 2 or time_s[-1] <= time_s[0]:
        return None
    return statistics.linear_regression(time_s, value_s).slope * 1e6


def interval(window, start, end):
    """Select a half-open interval on the original session clock."""
    if not 0 <= start < end:
        raise ValueError("invalid snapshot interval")
    return {**window, "samples": [r for r in window["samples"] if start * 1000 <= r["t"] < end * 1000]}


def analyze(window, seconds=180, *, terminal=None):
    """Fit trends only over a single continuous, fully muted generation."""
    if window.get("retries") != 0 or seconds <= 0:
        raise ValueError("require a single run without retries and a positive bin size")
    samples = [s for s in window["samples"] if s.get("audio", {}).get("decoded", 0)]
    if not samples or (len(samples) < 3 and terminal is None):
        raise ValueError("too few active snapshots")
    times = [s["t"] / 1000 for s in samples]
    short = len(samples) < 3 or times[-1] - times[0] < 60
    if (short and terminal is None) or any(b <= a for a, b in itertools.pairwise(times)):
        raise ValueError("need increasing times spanning at least one minute")
    generations = {(s.get("video") or {}).get("gen") for s in samples}
    if None in generations or len(generations) != 1:
        raise ValueError("missing or mixed video generations invalidate drift fit")
    errors = (
        "underflows",
        "decode_errors",
        "errors",
        "unavailable",
        "rejected",
        "concealed",
        "dropped",
        "queue_drops",
    )
    decoded, submitted, queue, pending = [], [], [], []
    paired_t, paired_skew = [], []
    bins = {}
    offset = None
    for t, row in zip(times, samples):
        a = row["audio"]
        pending.append(a["received"] - a["decoded"])
        if a["device"] != 1 or any(a[k] for k in errors) or not 0 <= pending[-1] <= 25:
            raise ValueError(
                "loss, interruption or endpoint restart invalidates drift fit"
            )
        if not 0 <= a["queue"] <= 12_000:
            raise ValueError("queue outside the 250 ms limit")
        # On a muted run all material is consumed by silent buffer releases.
        # A nonconstant residual implies active sound, startup, or dry slots.
        residual = a["silent"] + a["queue"] - a["decoded"] * 480
        if "trim" in a:
            from terminal_ledger import clock_trim

            trim = clock_trim(a, a["silent"])
            if trim["stopped"]:
                raise ValueError("application clock stopped")
            residual += trim["extra"]
        if offset is None:
            offset = residual
        if residual != offset or residual < 0:
            raise ValueError("not a continuous fully muted run")
        decoded.append(a["decoded"] / 100 - t)
        submitted.append(a["silent"] / 48000 - t)
        queue.append(a["queue"] / 48000)
        active = bins.setdefault(int(t // seconds), ([], []))
        active[0].append(queue[-1] * 1000)
        if a["skew_us"] is not None:
            paired_t.append(t)
            paired_skew.append(a["skew_us"] / 1e6)
            active[1].append(paired_skew[-1] * 1000)
    close = None
    if terminal is not None:
        from terminal_ledger import compare_snapshot

        close = compare_snapshot(terminal, samples[-1])
    elif pending[-1]:
        raise ValueError("last observation still has input awaiting decode")
    segments = []
    for i, (q, skew) in bins.items():
        segments.append(
            {
                "from_s": i * seconds,
                "samples": len(q),
                "mean_queue_ms": statistics.mean(q),
                "valid_skews": len(skew),
                "skew_ms": summary(skew),
            }
        )
    return {
        **({"window_to_terminal": close} if close is not None else {}),
        "active_samples": len(samples),
        "elapsed_s": times[-1] - times[0],
        "mute_offset_samples": offset,
        "decoded_units": samples[-1]["audio"]["decoded"],
        "in_flight_observations": sum(x > 0 for x in pending),
        "peak_in_flight": max(pending),
        "observed_queue_ms": summary([q * 1000 for q in queue]),
        "decoded_vs_wall_ppm": None if short else slope_ppm(times, decoded),
        "submitted_vs_wall_ppm": None if short else slope_ppm(times, submitted),
        "queue_ppm": None if short else slope_ppm(times, queue),
        "valid_skews": len(paired_skew),
        "skew_ms": summary([v * 1000 for v in paired_skew]),
        "abs_skew_ms": summary([abs(v) * 1000 for v in paired_skew]),
        "skew_ppm": None if short else slope_ppm(paired_t, paired_skew),
        "bins": segments,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("window", type=Path, help="muted QA window.json")
    parser.add_argument("--bin-seconds", type=int, default=180)
    parser.add_argument("--interval", nargs=2, type=int, metavar=("START_S", "END_S"))
    args = parser.parse_args()
    data = json.loads(args.window.read_text("utf-8"))
    if args.interval:
        data = interval(data, *args.interval)
    print(
        json.dumps(
            analyze(data, args.bin_seconds),
            indent=2,
        )
    )
