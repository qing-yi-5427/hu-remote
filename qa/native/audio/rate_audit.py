"""Fail closed on silent stream demand, queuing, rate or recording gaps.

Each point is the last render observation in one 2 s interval. Check all
cumulative ledgers against each other, keeping an unfinished tail explicit.
The recorded amount of actual mixer demand never comes from a rate request.
"""
import argparse
import json
from pathlib import Path

import water

FIELDS = {
    "allocated", "logical", "requested_millihz", "applied_millihz", "changes",
    "learned", "resets", "low_stops", "prefetch", "extra", "expected", "max_residual",
    "pulls", "active_ticks", "active_minimum", "disarmed", "decoded", "undelivered",
    "dropped", "played", "queued", "rendered", "post_padding",
}
MONOTONIC = (
    "changes", "resets", "low_stops", "prefetch", "expected", "max_residual",
    "pulls", "active_ticks", "decoded", "played", "rendered",
)
SCALE = 100_000
FRAME = 480
MINIMUM = 1056 + FRAME + 48


def unpack(d):
    if (d["units_per_pair"] != SCALE or set(d["fields"]) != FIELDS
            or len(d["fields"]) != len(FIELDS)):
        raise ValueError("unrecognized rate journal")
    for values in d["samples"]:
        if values is None:
            yield None
            continue
        point = dict(zip(d["fields"], values, strict=True))
        for key, value in point.items():
            if key == "active_minimum" and value is None:
                continue
            if type(value) is not int or (key != "extra" and value < 0):
                raise ValueError("malformed rate point")
        yield point


def inspect(summary, require_active=True):
    w = summary["water"]
    water.check(w)
    if "drift" not in w:
        raise ValueError("no explicit muted rate trial")
    if (not summary["complete"] or not summary["clocks"]["continuous"]
            or w["overflow_rows"] or w["capacity_pairs"] != 1056
            or summary["triggers"] or summary["waits"] != summary["rescued"]):
        raise ValueError("incomplete trial, deadline miss, or interrupted PCM")
    previous = None
    first = None
    last_empty = False
    regular = maximum = 0
    initial_pulls = None
    for index, (b, p) in enumerate(zip(w["bins"], unpack(w["drift"]), strict=True)):
        if b["lost"] or b["generation_change"] or b["device_restart"] or b["abnormal"]:
            raise ValueError("lost, invalid, or restarted data")
        if p is None:
            if not b["partial"] or b["pulls"]:
                raise ValueError("missing mixer observation")
            last_empty = True
            continue
        if p["disarmed"] or p["undelivered"] or p["dropped"]:
            raise ValueError(f"rejected interval {index}, disarm mask {p['disarmed']}")
        if (p["allocated"] != 2238 or p["logical"] + p["prefetch"] != 1056
                or p["prefetch"] not in (0, 32) or not 0 < p["post_padding"] <= p["logical"]
                or p["learned"] > 30):
            raise ValueError("unexpected endpoint or fill")
        if p["decoded"] * FRAME != p["played"] + p["queued"]:
            raise ValueError("decoded PCM does not balance")
        if 1056 + p["rendered"] != p["pulls"] + p["post_padding"]:
            raise ValueError("client releases and pulls do not balance")
        nominal = p["pulls"] - p["prefetch"] - p["extra"]
        if nominal < 0 or nominal % FRAME or p["active_ticks"] * FRAME > nominal:
            raise ValueError("invalid demand phase")
        if initial_pulls is None:
            initial_pulls = p["pulls"] - b["consumed_pairs"]
            if initial_pulls < 0 or initial_pulls % FRAME:
                raise ValueError("invalid startup pull count")
        else:
            if any(p[f] < previous[f] for f in MONOTONIC):
                raise ValueError("non-monotonic stream counters")
            if p["pulls"] - previous["pulls"] != b["consumed_pairs"]:
                raise ValueError("raw bucket pulls disagree")
            if (p["rendered"] - p["played"]) != (previous["rendered"] - previous["played"]):
                raise ValueError("interrupted playout")
            if (previous["active_minimum"] is not None
                    and (p["active_minimum"] is None
                         or p["active_minimum"] > previous["active_minimum"])):
                raise ValueError("lost cumulative active minimum")
        for value in (p["requested_millihz"], p["applied_millihz"]):
            if value > 1750 or value % 250:
                raise ValueError("rate outside the tested steps")
            maximum = max(maximum, value)
        if p["active_ticks"] == 0:
            if p["active_minimum"] is not None or p["expected"] or p["extra"]:
                raise ValueError("unexpected nominal demand")
        else:
            if p["active_minimum"] is None or p["active_minimum"] < MINIMUM:
                raise ValueError("insufficient reserve")
            if p["expected"] % 250 or not 250 <= p["expected"] / p["active_ticks"] <= 1750:
                raise ValueError("rate integral outside the tested steps")
            if first is None:
                first = index
        if (p["changes"] or p["expected"] or maximum) and nominal < 8400 * FRAME:
            raise ValueError("activated before learning and first full dwell")
        if p["max_residual"] > SCALE:
            raise ValueError("phase residual exceeds one pair")
        regular += int(water.usable(b))
        previous = p

    if previous is None or previous["played"] != summary["played"] or (
            previous["rendered"] != summary["rendered"]
            or previous["decoded"] > summary["authorized_audio"]):
        raise ValueError("final snapshot mismatch")
    if require_active and (first is None or not previous["changes"]):
        raise ValueError("no rate change observed")
    residual = previous["extra"] * SCALE - previous["expected"]
    if abs(residual) > SCALE:
        raise ValueError("end residual exceeds one pair")
    return {
        "status": "active" if first is not None else "idle",
        "recorded_bins": len(w["bins"]), "clean_complete_bins": regular,
        "empty_partial_tail": last_empty, "initial_pulls": initial_pulls,
        "first_active_interval_s": None if first is None else [first * 2, first * 2 + 2],
        "max_observed_millihz": maximum, "last_request_millihz": previous["requested_millihz"],
        "last_applied_millihz": previous["applied_millihz"],
        "active_mixer_s": previous["active_ticks"] / 100,
        "min_active_pairs": previous["active_minimum"], "required_pairs": MINIMUM,
        "changes": previous["changes"], "resets": previous["resets"],
        "emergency_stops": previous["low_stops"],
        "expected_extra": previous["expected"] / SCALE, "extra": previous["extra"],
        "prefetch_pairs": previous["prefetch"], "residual": residual / SCALE,
        "max_phase_residual": previous["max_residual"] / SCALE,
        "source_debit_ms": previous["extra"] / 48,
        "authorized_after_last_observation": summary["authorized_audio"] - previous["decoded"],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("journal", type=Path, help="continuity-N.json")
    parser.add_argument("--allow-idle", action="store_true", help="smoke only, report inactive trial")
    args = parser.parse_args()
    validation = water.analyze(args.journal)
    if validation["validation"] == "shape_only_interrupted":
        parser.error("interrupted playback or unverified terminal ledger")
    journal = json.loads(args.journal.read_text(encoding="utf-8"))
    checked = inspect(journal, not args.allow_idle)
    print(json.dumps({"water": validation, "rate": checked}, indent=2))
