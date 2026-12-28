"""Independently check the 15-step silent WASAPI test, including failures.

Reads its text counters without any session identifiers or captured audio.
An accounting mismatch and a failed rate criterion are separate outcomes.
"""
import argparse
import json
import re
from itertools import accumulate
from pathlib import Path

PERIOD = 480
CYCLES = 2400
LEVELS = (*range(8), *range(6, -1, -1))


def count_rows(log, pattern):
    return [tuple(map(int, m)) for m in re.findall(pattern, log)]


def analyze(log):
    plain = count_rows(log, (
        r"probe_ppm=None requested=48000 nominal=480 size=(\d+) min_pad=(\d+) "
        r"events=(\d+) periods=(\d+) nonstandard=(\d+) frames=(\d+)"
    ))
    if len(plain) != 2 or any(
            size != 1056 or pad <= 0 or events != 400 or periods != events
            or unusual or samples != periods * PERIOD
            for size, pad, events, periods, unusual, samples in plain):
        raise ValueError("missing nominal endpoint controls")
    stages = count_rows(log, (
        r"live_step=(\d+) applied_millihz=(\d+) samples=(\d+) nominal=(\d+) extra=(-?\d+)"
    ))
    if len(stages) != len(LEVELS):
        raise ValueError("incomplete step schedule")
    for n, ((step, rate, samples, nominal, extra), expected) in enumerate(
            zip(stages, LEVELS, strict=True)):
        if (step != n or rate != expected * 250 or nominal != CYCLES * PERIOD
                or samples != nominal + extra):
            raise ValueError("wrong stage, merged callback or count imbalance")

    [(cap, minimum, observed)] = count_rows(
        log, r"live_cap=(\d+) min_padding=(\d+) observed_extra=(-?\d+)")
    [prefill] = re.findall(
        r"live_unexpected=\[\] prefetch=(None|Some\(\(1, [012], 513\)\))", log)
    [(logical, raw, written, holds)] = count_rows(
        log, r"logical=(\d+) pulled=(\d+) released=(\d+) holds=(\d+)")
    prefetch = 32 if prefill != "None" else 0
    effective = sum(s[2] for s in stages)
    nominal = sum(s[3] for s in stages)
    expected = [n * 6 for n in LEVELS]
    extra = [s[4] for s in stages]
    residual = list(accumulate(a - b for a, b in zip(extra, expected, strict=True)))
    if (cap != 1056 or cap - logical != prefetch or minimum < 48
            or holds != len(LEVELS) * len(range(25, CYCLES, 53))
            or raw - written != prefetch or raw - prefetch != effective
            or observed != effective - nominal):
        raise ValueError("reserve, release or prefetch imbalance")
    peak = max(map(abs, residual))
    return {
        "scope": "private_silent_shared_client",
        "control_samples": [p[-1] for p in plain],
        "levels_millihz": [n * 250 for n in LEVELS],
        "elapsed_nominal_periods_per_level": CYCLES,
        "raw_pulled": raw, "written_excluding_prefill": written,
        "logical_prefill": cap, "logical_after_activation": logical,
        "assumed_prefetch_pairs": prefetch, "deferred_writes": holds,
        "min_padding": minimum,
        "extra_by_level": extra, "expected_by_level": expected,
        "cumulative_residual": residual,
        "observed_total_extra": observed, "expected_total_extra": sum(expected),
        "peak_abs_residual": peak, "passed_one_pair_boundary": peak <= 1,
        # The application checked a successful service call by the third
        # callback. This bound does not describe the mixer's internal phase.
        "three_period_command_shift_pairs": (len(LEVELS) - 1) * 3 * 250 / 100_000,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="stdout and stderr of muted_live_rate_changes")
    args = parser.parse_args()
    try:
        report = analyze(args.log.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2))
    if not report["passed_one_pair_boundary"]:
        raise SystemExit(1)
