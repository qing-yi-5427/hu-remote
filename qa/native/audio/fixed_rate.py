"""Recompute every padding and release in an isolated muted single-rate trial.

A failed rate criterion is a valid measurement with exit status 1. An
incomplete or inconsistent transcript is an error with exit status 2.
"""

import argparse
import json
import struct
from itertools import pairwise, repeat
from pathlib import Path

from phase_audit import CYCLES, PERIOD, plain_controls, rates

BASE = 48_000
LEVEL = 13 / 16
NEUTRAL = 2
DENOMINATOR = 1600  # 1 / 100 s times the exact offset of 13 / 16 Hz.
KEYS = (
    "fixed_schema hold capacity allocated period clock_hz",
    "fixed_window ack bits changes position elapsed ledger",
    ("fixed_pulled written logical prefetch holds min_pad boundary_1600 tick_1600 "
     "startup_missing invalid gap restored valid"),
)


def frequency_bits(active):
    hz = BASE + (LEVEL if active else 0)
    return struct.unpack("!I", struct.pack("!f", hz))[0]


def fields(line, kind):
    parts = [item.split("=", 1) for item in line.split()]
    if ([part[0] for part in parts] != KEYS[kind].split()
            or any(len(part) != 2 for part in parts)):
        raise ValueError("missing, mixed or unrecognized fixed-rate evidence")
    if any(k != "ledger" and not v.isdecimal() for k, v in parts):
        raise ValueError("invalid checkpoint field")
    return {k: v if k == "ledger" else int(v) for k, v in parts}


def unpack(text):
    count = 0
    for entry in text.split(","):
        n, padding, written = map(int, entry.split(":"))
        count += n
        if n <= 0 or count > CYCLES or min(padding, written) < 0:
            raise ValueError("invalid mixer run")
        yield from repeat((padding, written), n)
    if count != CYCLES:
        raise ValueError("incomplete checkpoint")


def analyze(log):
    controls = plain_controls(log)
    text_lines = log.splitlines()
    bracket = [i for i, line in enumerate(text_lines) if "probe_ppm=None requested=48000" in line]
    if len(bracket) != 2 or any(line.startswith("fixed_") and not bracket[0] < i < bracket[1]
                                for i, line in enumerate(text_lines)):
        raise ValueError("ordinary controls do not bracket the whole trial")
    lines = [line for line in text_lines if line.startswith("fixed_")]
    if len(lines) < 2:
        raise ValueError("missing single-hold evidence")
    header = fields(lines[0], 0)
    final = fields(lines[-1], 2)
    hold = header["hold"]
    capacity = header["capacity"]
    hz = header["clock_hz"]
    if (header["fixed_schema"] != 1 or not 2 <= hold <= 150 or capacity != 1056
            or header["allocated"] != 2238 or header["period"] != 100_000
            or not hz or len(lines) != hold + NEUTRAL * 2 + 2):
        raise ValueError("invalid stream geometry, duration or clock")

    previous = logical = minimum = capacity
    expected = holds = pulled = written = prefetch = 0
    worst_tick = invalid = wrong_ack = 0
    boundaries = []
    clocks = []
    for i, line in enumerate(lines[1:-1]):
        row = fields(line, 1)
        active = NEUTRAL <= i < NEUTRAL + hold
        changes = int(i >= NEUTRAL) + int(i >= NEUTRAL + hold)
        if row["fixed_window"] != i:
            raise ValueError("missing or out-of-order checkpoint")
        wrong_ack += int(not 1 <= row["ack"] <= 3 or row["changes"] != changes
                         or row["bits"] != frequency_bits(active))
        clocks.append((row["position"], row["elapsed"]))
        for tick, (pad, release) in enumerate(unpack(row["ledger"])):
            raw = previous - pad
            if raw <= 0:
                raise ValueError("padding must decrease at every recorded pull")
            if i == NEUTRAL and tick < 3 and raw == 513 and not prefetch:
                prefetch = 32
                logical -= prefetch
                count = raw - prefetch
            else:
                count = raw
            unchanged = i < NEUTRAL or i == hold + 2 * NEUTRAL - 1
            invalid += int(not pad or abs(count - PERIOD) > 1 or (unchanged and raw != PERIOD))
            defer = tick % 53 == 25 and pad >= 529
            if release != (0 if defer else logical - pad):
                raise ValueError("inconsistent hold or release")
            holds += int(defer)
            pulled += raw
            written += release
            minimum = min(minimum, pad)
            previous = pad + release
            if previous > logical or capacity + written != pulled + previous:
                raise ValueError("PCM balance mismatch")
            expected += 13 if active else 0
            extra = pulled - prefetch - (i * CYCLES + tick + 1) * PERIOD
            residual = extra * DENOMINATOR - expected
            worst_tick = max(worst_tick, abs(residual))
        boundaries.append(residual)
    worst = max(map(abs, boundaries))
    if (final["fixed_pulled"] != pulled or final["written"] != written
            or final["logical"] != logical or final["prefetch"] != prefetch
            or final["holds"] != holds or final["min_pad"] != minimum
            or final["boundary_1600"] != worst or final["tick_1600"] != worst_tick
            or previous != logical or pulled - written != prefetch):
        raise ValueError("inconsistent totals or terminal release")
    clock_ok = (not final["invalid"] and final["startup_missing"] <= 20
                and 0 < final["gap"] <= 200_000 and min(clocks[0]) > 0
                and all(abs(c - a - 24 * hz) <= hz / 25 and abs(d - b - 240_000_000) <= 400_000
                        for (a, b), (c, d) in pairwise(clocks)))
    intact = (clock_ok and not invalid and not wrong_ack and minimum >= 48
              and final["valid"] == final["restored"] == 1
              and holds == len(boundaries) * len(range(25, CYCLES, 53)))
    p0, t0 = clocks[NEUTRAL - 1]
    p1, t1 = clocks[NEUTRAL + hold - 1]
    return {
        "scope": "isolated_muted_single_hold",
        "control_samples": [p[-1] for p in controls],
        "neutral_seconds_each_side": NEUTRAL * 24,
        "hold_seconds": hold * 24,
        "rate_hz": BASE + LEVEL,
        "raw_pulled": pulled, "written_excluding_prefill": written,
        "logical_after_activation": logical, "assumed_prefetch_pairs": prefetch,
        "min_padding": minimum, "deferred_writes": holds, "invalid_pulls": invalid,
        "wrong_acknowledgements": wrong_ack, "continuous_device_clock": clock_ok,
        "endpoint_ppm": (((p1 - p0) * 1e7 / hz / (t1 - t0) - 1) * 1e6 if clock_ok else None),
        "expected_extra": expected / DENOMINATOR, "observed_extra": extra,
        "cumulative_residual_24s": [n / DENOMINATOR for n in boundaries],
        "peak_abs_residual_24s": worst / DENOMINATOR,
        "peak_abs_residual_by_pull": worst_tick / DENOMINATOR,
        "all_pulls_within_one_pair": worst_tick <= DENOMINATOR,
        "f32_model_shift_pairs": {
            k: round((delta - LEVEL) * hold * 24, 6) for k, delta in rates(LEVEL).items()
        },
        "passed_continuity_and_one_pair_boundaries": intact and worst <= DENOMINATOR,
        "passed_full_transcript": intact and worst_tick <= DENOMINATOR,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="complete combined output of muted_single_hold")
    args = parser.parse_args()
    try:
        report = analyze(args.log.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2))
    if not report["passed_full_transcript"]:
        raise SystemExit(1)
