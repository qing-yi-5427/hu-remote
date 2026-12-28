"""Explain an isolated fixed-rate trial without changing its pass criteria.

Input is the original combined log or its numeric fixed_* rows bracketed by
both plain controls. The exit status always follows the original full gate.
"""

import argparse
import csv
import json
import sys
from collections import Counter
from fractions import Fraction
from itertools import groupby
from math import ceil, floor
from pathlib import Path
from typing import NamedTuple

import fixed_rate as gate

D = gate.DENOMINATOR
STEP = 13  # 13/1600 additional stereo pairs per 10 ms
FIRST = gate.NEUTRAL * gate.CYCLES


class Pull(NamedTuple):
    n: int  # one-based in the private stream
    k: int  # one-based relative to activation, including subsequent withdrawal
    raw: int
    pad: int
    release: int
    extra: int
    target_1600: int
    error_1600: int


def replay(windows, capacity):
    """Reconstruct demand from *prior* occupancy, never from the write size."""
    previous = capacity
    extra = target = 0
    prefetch = False
    for i, row in enumerate(windows):
        for tick, (pad, release) in enumerate(gate.unpack(row["ledger"])):
            n = i * gate.CYCLES + tick + 1
            k = n - FIRST
            raw = previous - pad
            previous = pad + release
            if 1 <= k <= 3 and raw == 513 and not prefetch:
                extra -= 32  # same disclosed hypothesis as fixed_rate
                prefetch = True
            extra += raw - gate.PERIOD
            if gate.NEUTRAL <= i < len(windows) - gate.NEUTRAL:
                target += STEP
            yield Pull(n, k, raw, pad, release, extra, target, extra * D - target)


def scalar_bounds(active):
    """Necessary and sufficient bounds if only the target slope were changed."""
    # |extra(k) - k * delta / 100| <= 1 for every k, with no phase offset.
    low = max(((p.extra - 1) * 100 / p.k, p.k) for p in active)
    high = min(((p.extra + 1) * 100 / p.k, p.k) for p in active)
    return {"min_hz_k": low, "max_hz_k": high, "feasible": low[0] <= high[0]}


def precision(active, delta):
    """Counterfactuals only. The actual pass/fail calculation stays integral."""
    number, scale = delta.as_integer_ratio()
    scale *= 100
    errors = [p.extra * scale - p.k * number for p in active]
    # For E(k) = 1 + floor(k * delta / 100 + phi), intersect every phi range.
    low, high = max(errors) - scale, min(errors)
    return {
        "delta_hz": delta,
        "target_shift_pairs": (delta - gate.LEVEL) * len(active) / 100,
        "excess_count": sum(abs(x) > scale for x in errors),
        "peak_abs_pairs": max(map(abs, errors)) / scale,
        "phase_bounds_pairs": [low / scale, high / scale],
        "constant_phase_possible": low < high,
    }


def forecasts(low, high):
    """Conditional predictions, not recordings. Upper phase bound is exclusive."""
    if not 0 <= low < high <= D:
        return None
    out = {}
    for hz in (Fraction(1, 2), Fraction(3, 2)):
        step = hz / 100
        period = step.denominator
        entry = {}
        for model, scale in (("fixed_phase", 1), ("fixed_time", hz / Fraction(13, 16))):
            # Coprime increments visit each residue once. Of these, floor(q*phi)
            # cross early; at the exact threshold the first early pull counts.
            a = floor(Fraction(low * period, D) * scale)
            b = ceil(Fraction(high * period, D) * scale) - 1
            if b >= period:
                return None
            entry[model] = {
                "excess_count_range": [count * 4800 // period for count in (a, b)],
                "peak_pairs_range": [1 + count / period for count in (a, b)],
                "unique_first_cycle_excess_k": [
                    k for k in range(1, period + 1)
                    if step.numerator * k % period >= period - a
                ] if a == b else None,
            }
        out[str(float(hz))] = entry
    return out


def episodes(rows):
    return [list(group) for outside, group in groupby(rows, key=lambda p: abs(p.error_1600) > D)
            if outside]


def audit(log):
    result = gate.analyze(log)
    lines = [line for line in log.splitlines() if line.startswith("fixed_")]
    header = gate.fields(lines[0], 0)
    windows = [gate.fields(line, 1) for line in lines[1:-1]]
    rows = list(replay(windows, header["capacity"]))
    active = rows[FIRST:-FIRST]
    peak = max(abs(p.error_1600) for p in rows)
    if (peak / D != result["peak_abs_residual_by_pull"]
            or rows[-1].extra != result["observed_extra"]
            or [p.error_1600 / D for p in rows[gate.CYCLES - 1::gate.CYCLES]]
            != result["cumulative_residual_24s"]):
        raise ValueError("independent pull reconstruction disagrees with fixed_rate")

    runs = episodes(rows)
    excess = [p for run in runs for p in run]
    errors = [p.error_1600 for p in active]
    low, high = max(errors) - D, min(errors)
    repeats = len(active) % D == 0 and all(e == errors[i % D] for i, e in enumerate(errors))
    before = windows[gate.NEUTRAL - 1]
    last = windows[-gate.NEUTRAL - 1]
    summary = {
        "original_gate": result,
        "all_pulls": len(rows),
        "active_pulls": len(active),
        "active_raw_histogram": Counter(p.raw for p in active),
        "first_restored_pull": rows[-FIRST].raw,
        "ack_on_off": [windows[gate.NEUTRAL]["ack"], windows[-gate.NEUTRAL]["ack"]],
        "active_qpc_seconds": (last["elapsed"] - before["elapsed"]) / 1e7,
        "active_position_seconds": (last["position"] - before["position"]) / header["clock_hz"],
        "positive_excess": sum(p.error_1600 > D for p in excess),
        "negative_excess": sum(p.error_1600 < -D for p in excess),
        "outside_active_excess": sum(not 1 <= p.k <= len(active) for p in excess),
        "episode_count": len(runs),
        "episode_lengths": Counter(map(len, runs)),
        "episode_first_raw": Counter(run[0].raw for run in runs),
        "episodes_without_defer_or_catchup": sum(
            all(p.release == p.raw for p in run) for run in runs
        ),
        "excess_release_histogram": Counter(p.release for p in excess),
        "identical_cycles_of_1600": len(active) // D if repeats else None,
        "first_cycle_episodes_k": [[g[0].k, g[-1].k] for g in episodes(active[:D])],
        "first_cycle_peak_k": [p.k for p in active[:D] if abs(p.error_1600) == peak],
        "active_phase_bounds_1600": [low, high],
        "timing_diagnostics_active_only": {
            "one_period_earlier_count": sum(abs(e - STEP) > D for e in errors),
            "one_period_later_count": sum(abs(e + STEP) > D for e in errors),
            "implied_advance_ms_bounds": (
                [10 * low / STEP, 10 * high / STEP] if 0 <= low < high <= D else None
            ),
        },
        "scalar_only_diagnostic": scalar_bounds(active),
        "precision_diagnostics": {
            name: precision(active, delta) for name, delta in gate.rates(gate.LEVEL).items()
        },
        "hypothetical_48s_predictions": (
            forecasts(low, high) if result["passed_continuity_and_one_pair_boundaries"] else None
        ),
    }
    return summary, excess


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--excess-csv", action="store_true", help="list every violation instead")
    args = parser.parse_args()
    try:
        report, violations = audit(args.log.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    if args.excess_csv:
        writer = csv.writer(sys.stdout, lineterminator="\n")
        writer.writerow(Pull._fields)
        writer.writerows(violations)
    else:
        print(json.dumps(report, indent=2))
    if not report["original_gate"]["passed_full_transcript"]:
        raise SystemExit(1)
