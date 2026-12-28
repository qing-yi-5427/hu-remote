"""Offline PCM demand bounds for one uninterrupted timing CSV.

Keep every recorded packet dispatch, device pull, buffer capacity and first
effective release. Count the extra demand of a hypothetical fractional rate
with integer arithmetic. No device calls and no extrapolation beyond the CSV.
A negative margin rules out that schedule. A positive margin cannot prove
that a different mixer, timer or resampler would meet its deadlines.
"""
import argparse
import json
from dataclasses import dataclass
from itertools import pairwise
from pathlib import Path

from clock_report import reduce_rows
from timing import replay

FRAME = 480
SCALE = 1_000_000


@dataclass(frozen=True)
class Moment:
    elapsed_us: int
    consumed: int
    pull_margin: int | None
    release_margin: int | None
    nominal_event: bool


def ledger(rows):
    """Check conservation independently at every real device observation."""
    if len({r["revision"] for r in rows}) != 1:
        raise ValueError("one revision required")
    observed = [r for r in rows if r["kind"] in ("R", "D", "T")]
    if sum(r["decoder_us"] is not None for r in observed) != 1:
        raise ValueError("one audio device start required")
    capacity = observed[0]["buffer"]
    previous = capacity
    previous_at = written = dispatched = consumed = 0
    started = initial_silence = origin = None
    moments = []
    for row in rows:
        kind = row["kind"]
        if kind == "V":
            # Video observation time need not match the audio worker's clock.
            continue
        if row["at_us"] < previous_at:
            raise ValueError("out of order audio observations")
        previous_at = row["at_us"]
        if kind == "A":
            if row["lost"]:
                raise ValueError("concealed audio invalidates demand bounds")
            dispatched += FRAME
            continue
        if kind not in ("R", "D", "T"):
            raise ValueError("unknown timing row")
        before = row["padding"]
        pulled = previous - before
        released = row["rendered"] - written
        if (row["buffer"] != capacity or not 0 < before <= previous
                or released not in (0, capacity - before)):
            raise ValueError("inconsistent padding or incomplete release")
        previous = before + released
        written += released
        consumed += pulled
        played = row["played"]
        if (row["underflows"] or played < 0 or played > written or row["queued"] < 0
                or played + row["queued"] != dispatched):
            raise ValueError("interrupted playback or sample count mismatch")
        if started is None:
            if played == 0:
                continue
            # Include the prefilled buffer and any initial dry submissions.
            initial_silence = capacity + written - played
            started = previous_at
            origin = consumed
        if capacity + written - played != initial_silence:
            raise ValueError("dry release after playback started")
        # 'before' is the pre-release padding. Even if every dispatched AU
        # could be made available to the mixer in time, no more samples than
        # 'dispatched' could have passed into its output by this observation.
        demand = consumed - initial_silence
        moments.append(Moment(
            previous_at - started, consumed - origin,
            dispatched - demand if pulled and demand > 0 else None,
            dispatched - played if released else None,
            kind == "R" and capacity - before in (FRAME, 2 * FRAME),
        ))
    if not any(m.pull_margin is not None for m in moments):
        raise ValueError("no post-start mixer consumption")
    # Check all baseline counters with the independent legacy replay as well.
    replay(rows, match=True, adaptive=True)
    return capacity, initial_silence, moments


def project(moments, ppm, *, ceiling):
    """Test fixed demand with either endpoint of the unknown sample phase."""
    if type(ppm) is not int or abs(ppm) > 100:
        raise ValueError("use integer ppm inside the isolated probe range")
    lowest_pull = lowest_release = None
    first_pull = first_release = None
    previous_adjustment = off_cadence = 0
    for point in moments:
        adjustment = (point.consumed * ppm + (SCALE - 1 if ceiling else 0)) // SCALE
        if point.nominal_event and adjustment != previous_adjustment:
            off_cadence += 1
        if point.pull_margin is not None:
            margin = point.pull_margin - adjustment
            if lowest_pull is None or margin < lowest_pull:
                lowest_pull = margin
            if first_pull is None and margin < 0:
                first_pull = point.elapsed_us
        if point.release_margin is not None:
            previous_adjustment = adjustment
            margin = point.release_margin - adjustment
            if lowest_release is None or margin < lowest_release:
                lowest_release = margin
            if first_release is None and margin < 0:
                first_release = point.elapsed_us
    return {
        "ppm": ppm,
        "phase": "ceil" if ceiling else "floor",
        "min_pull_margin": lowest_pull,
        "min_release_margin": lowest_release,
        "first_pull_deficit_us": first_pull,
        "first_release_deficit_us": first_release,
        "changed_period_requests": off_cadence,
    }


def margins(values):
    ordered = sorted(values)
    return {
        "minimum": ordered[0],
        "p05": ordered[(len(ordered) * 5 - 1) // 100],
        "p50": ordered[(len(ordered) * 50 - 1) // 100],
        "p95": ordered[(len(ordered) * 95 - 1) // 100],
        "maximum": ordered[-1],
    }


def cycle_summary(rows, moments, rates, gap_us):
    """Group observed troughs by consecutive gap ends, not a fitted phase.

    Only full intervals with observations on both sides are included. Keep
    cumulative consumption referenced to the original first effective write.
    Resetting the fractional phase every period would hide long-term drift.
    """
    if gap_us <= 0:
        raise ValueError("use a positive gap threshold")
    start = next(r["at_us"] for r in rows if r["kind"] in ("R", "D", "T") and r["played"])
    arrivals = [r["reference_us"] - start for r in rows if r["kind"] == "A"]
    gaps = []
    for a, b in pairwise(arrivals):
        if b < a:
            raise ValueError("reordered arrival times preclude gap segmentation")
        if b - a > gap_us:
            gaps.append((b, b - a))
    index = 0
    groups = []
    for (left, _), (right, gap) in pairwise(gaps):
        period = []
        while index < len(moments) and moments[index].elapsed_us < right:
            if moments[index].elapsed_us >= left:
                period.append(moments[index])
            index += 1
        if (left >= 0 and right <= moments[-1].elapsed_us
                and any(p.pull_margin is not None for p in period)
                and any(p.release_margin is not None for p in period)):
            groups.append((right - left, gap, period))
    result = {
        "gap_threshold_us_exclusive": gap_us,
        "gaps": len(gaps),
        "complete_intervals": len(groups),
    }
    if not groups:
        return result
    result["interval_us"] = margins(period for period, _, _ in groups)
    result["closing_gap_us"] = margins(gap for _, gap, _ in groups)
    result["low_water"] = []
    for ppm in rates:
        for upper in ([False, True] if ppm else [False]):
            metrics = [project(group, ppm, ceiling=upper) for _, _, group in groups]
            pulls = [m["min_pull_margin"] for m in metrics]
            releases = [m["min_release_margin"] for m in metrics]
            result["low_water"].append({
                "ppm": ppm,
                "phase": metrics[0]["phase"],
                "pull_pairs": margins(pulls),
                "release_pairs": margins(releases),
                "pull_below_48": sum(n < 48 for n in pulls),
                "pull_deficits": sum(n < 0 for n in pulls),
                "release_at_zero": releases.count(0),
                "release_deficits": sum(n < 0 for n in releases),
            })
    return result


def analyze(rows, rates, gap_us=None):
    capacity, silence, moments = ledger(rows)
    clocks = reduce_rows(rows, True)
    source, device = clocks["input_ppm"], clocks["endpoint_ppm"]
    result = {
        "scope": "recorded_csv_only",
        "rows": len(rows),
        "post_start_us": moments[-1].elapsed_us,
        "capacity_pairs": capacity,
        "initial_silence_pairs": silence,
        "clocks": clocks,
        "input_minus_endpoint_ppm": (source - device
                                     if source is not None and device is not None else None),
        "fixed_demand": [project(moments, ppm, ceiling=upper)
                         for ppm in rates for upper in ([False, True] if ppm else [False])],
    }
    if gap_us is not None:
        result["arrival_cycles"] = cycle_summary(rows, moments, rates, gap_us)
    return result


if __name__ == "__main__":
    from timing import read

    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("csv", type=Path, help="QA audio-N.csv prefix")
    cli.add_argument("--ppm", type=int, nargs="+", default=[0, 20, 50, -20])
    cli.add_argument("--gap-us", type=int, help="split at successive larger interarrival gaps")
    args = cli.parse_args()
    print(json.dumps(analyze(read(args.csv), args.ppm, args.gap_us), indent=2))
