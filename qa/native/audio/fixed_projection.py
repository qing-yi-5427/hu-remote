"""Offline single-hold projection for untreated two-second mixer envelopes.

Never opens a device. The observed run keeps its original rate. There is no
quality, clock-accuracy or transport acceptance result in this projection.
"""

import argparse
import json
from pathlib import Path

import occupancy
import water
from demand import FRAME, SCALE
from fixed_rate import BASE, LEVEL
from low_water import LEARN, SECOND, SPARE, QuarterGuard, envelope, regular

NUM, FRACTION = LEVEL.as_integer_ratio()
DEN = FRACTION * BASE
MAX_SECONDS = 3600
RESERVE = 1056 + FRAME + SPARE
WITHDRAW = RESERVE + QuarterGuard.max_step_demand
# Allow the next whole AAC arrival to lag behind continuous consumption.
ADMIT = WITHDRAW + QuarterGuard.prefetch + FRAME + 1


def rise(newer, older):
    return min(a - b for a, b in zip(newer, older, strict=True))


class Growth:
    """Require three different rises, never count one jump multiple times."""

    def __init__(self):
        self.minutes = self.rises = 0
        self.base = self.last = None
        self.block = []

    def observe(self, low, mean):
        self.block.append((low, mean))
        if len(self.block) < LEARN:
            return False
        current = (min(v[0] for v in self.block), sum(v[1] for v in self.block) // LEARN)
        self.block.clear()
        self.minutes += 1
        if self.base is None:
            self.base = self.last = current
            return False
        if rise(current, self.last) >= FRAME:
            self.rises += 1
            self.last = current
        elapsed = (self.minutes - 1) * LEARN * SECOND
        return (self.rises >= 3 and current[0] >= ADMIT
                and rise(current, self.base) * FRACTION >= elapsed * NUM)


def project(w, *, seconds=None, source_ppm=None):
    synthetic, capacity, bins, rate = envelope(w, seconds, source_ppm)
    if capacity != 1056:
        raise ValueError("unsupported ordinary endpoint capacity")
    growth = Growth()
    enabled = False
    first = stop = reason = overflow = minimum = None
    count = measured = rejected = held = uncertain = unsafe = 0
    for b in bins:
        # Known additional supply at the start of this bucket, in whole
        # packets. A later packet at the boundary can affect the upper limit.
        supplied = measured * rate // (1000 * SCALE * FRAME) * FRAME
        peak = b["max_pairs"]
        least_debit = max(0, (held - uncertain) * NUM // DEN - 1)
        if peak is not None and peak + supplied + (FRAME if rate else 0) - least_debit > 12_000:
            overflow = count * SECOND
            break
        valid = regular(b) and b["consumed_pairs"] == FRAME * b["pulls"]
        count += 1
        rejected += int(not valid)
        measured += b["consumed_pairs"]
        if stop is not None:
            continue
        if not enabled:
            if not valid:
                growth = Growth()
            elif growth.observe(b["min_pairs"] + supplied,
                                b["sum_pairs"] // b["pulls"] + supplied):
                enabled = True  # Only the NEXT full interval can use the command.
            continue
        if first is None:
            first = (count - 1) * SECOND
        held += b["consumed_pairs"]
        if not valid:
            reason = "unverified_mixer_or_arrivals"
            unsafe += 1
        else:
            # Charge the entire bucket's additional demand to its first
            # pull. Carry one pair for the error gate and 32 for prefetch.
            low = b["min_pairs"] + supplied - held * NUM // DEN - 1 - QuarterGuard.prefetch
            minimum = low if minimum is None else min(minimum, low)
            unsafe += int(low < RESERVE)
            if low < WITHDRAW:
                reason = "low_water"
            elif count * SECOND - first >= MAX_SECONDS:
                reason = "hold_limit"
        if reason:
            stop = count * SECOND
            # Inside a low or invalid bin the exact stop pull is unknown.
            # Never arm again, even when subsequent watermarks recover.
            if reason != "hold_limit":
                uncertain = b["consumed_pairs"]

    lower, upper = ((held - uncertain) * NUM / DEN, held * NUM / DEN)
    return {
        "scope": "synthetic_repeat_single_hold" if synthetic else "measured_envelope_single_hold",
        "seconds": count * SECOND, "source_ppm": source_ppm,
        "active_rate_ppm": NUM * SCALE / DEN,
        "required_pairs": RESERVE, "activation_threshold_pairs": ADMIT,
        "first_active_s": first, "withdraw_by_s": stop, "withdraw_reason": reason,
        "minimum_active_pairs": minimum, "rejected_intervals": rejected,
        "unverified_or_low_while_active": unsafe, "possible_overflow_s": overflow,
        "command_extra_pairs_range": [lower, upper],
        "command_additional_demand_ms_range": [lower / 48, upper / 48],
        "synthetic_growth_ms_range": (
            [(measured * rate / 1000 / SCALE - debit) / 48 for debit in (upper, lower)]
            if synthetic and overflow is None else None
        ),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="continuity-N.json or *.water.csv")
    parser.add_argument("--seconds", type=int, help="repeat a regular prefix for this duration")
    parser.add_argument("--source-ppm", type=float, help="additional drift in the synthetic repeat")
    args = parser.parse_args()
    if args.source.name.endswith(".water.csv"):
        data = water.load_prefix(args.source)
    else:
        if "ledger" not in occupancy.analyze(args.source):
            parser.error("not a continuous nominal-rate ledger")
        data = json.loads(args.source.read_text(encoding="utf-8"))["water"]
    print(json.dumps(project(data, seconds=args.seconds, source_ppm=args.source_ppm), indent=2))
