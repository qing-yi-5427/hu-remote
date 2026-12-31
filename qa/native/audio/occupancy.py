"""Reconcile a passive muted WASAPI run and summarize the 2-second lows.

This works in units of stereo pairs after a mixer pull and before a write.
A PCM write transfers material between two queues, leaving their sum intact.
Real measurements, post-run projections, and partial logs are kept separate.
"""
import argparse
import json
import statistics
from pathlib import Path

import water
from demand import FRAME
from low_water import QuarterGuard, regular
from timing import read

RATE = 48_000
WIDTH = water.WIDTH_US // 1_000_000
GROUP = 180 // WIDTH
LIMIT = 12_000


def first_valid(rows):
    dispatched = 0
    for r in rows:
        if r["kind"] == "A":
            dispatched += 1
        elif r["kind"] != "V" and r["played"]:
            if (r["played"] + r["queued"] != dispatched * FRAME
                    or r["played"] > r["rendered"]):
                raise ValueError("invalid first valid PCM observation")
            return dispatched, r["rendered"] - r["played"]
    raise ValueError("no valid PCM observation")


def reconcile(rows, w, totals):
    """Check every bucket boundary and both ledgers, including the partial tail.

    Only a single, uninterrupted 10 ms nominal stream allows a whole-frame
    residue check. Do not apply this to a rate experiment, rebuffer or seek.
    """
    water.check(w)
    if "drift" in w or w["overflow_rows"]:
        raise ValueError("need complete passive watermarks")
    capacity = w["capacity_pairs"]
    units, startup = first_valid(rows)
    if (not totals["clocks"]["continuous"] or totals["starts"] != 1
            or totals["rendered"] != totals["played"] + startup
            or totals["played"] % FRAME or totals["triggers"]):
        raise ValueError("not uninterrupted nominal PCM")
    residue = capacity % FRAME
    initial = balance = units * FRAME + capacity
    pulls = events = arrivals = 0
    edges = []
    for b in w["bins"]:
        if (b["abnormal"] or b["lost"] or b["generation_change"] or b["device_restart"]
                or b["consumed_pairs"] % FRAME or b["consumed_pairs"] < b["pulls"] * FRAME):
            raise ValueError("interrupted, non-integral or restarted bucket")
        inflow = b["arrivals"] * FRAME
        previous = balance
        balance += inflow - b["consumed_pairs"]
        if not 0 <= balance <= capacity + LIMIT:
            raise ValueError("passive boundary exceeds total storage")
        if b["pulls"]:
            # Each released pair moves from software to device. The sum
            # changes only on a pull or the dispatch of a whole AAC unit.
            if (b["min_pairs"] % FRAME != residue or b["max_pairs"] % FRAME != residue
                    or (b["sum_pairs"] - residue * b["pulls"]) % FRAME):
                raise ValueError("inconsistent integral sample phase")
            if (balance < b["min_pairs"] or b["min_pairs"] < previous - b["consumed_pairs"]
                    or b["max_pairs"] > min(capacity + LIMIT, previous + inflow)):
                raise ValueError("bucket extremes contradict the sample ledger")
        elif not b["partial"]:
            raise ValueError("no mixer observation for a complete interval")
        edges.append(balance)
        arrivals += b["arrivals"]
        pulls += b["consumed_pairs"]
        events += b["pulls"]

    if units + arrivals != totals["authorized_audio"]:
        raise ValueError("authorized total does not equal captured arrivals")
    # First observed pull begins with the ordinary capacity fully primed.
    # All post-start writes in this scope are real (muted) PCM.
    remaining = (arrivals + units) * FRAME - totals["played"]
    padding = capacity + totals["played"] - pulls
    if (not 0 <= remaining <= LIMIT or not 0 < padding <= capacity
            or balance != remaining + padding
            or (totals["waits"] == totals["rescued"] and padding != capacity)):
        raise ValueError("inconsistent terminal software or endpoint balance")
    return {
        "initial_authorized": units,
        "initial_pairs": initial,
        "additional_authorized": arrivals,
        "pulls": events,
        "extra_nominal_periods": pulls // FRAME - events,
        "consumed_pairs": pulls,
        "released_pairs": totals["played"],
        "final_pairs": balance,
        "final_pending_pairs_including_unobserved_tail": remaining,
        "final_post_padding": padding,
    }, edges


def ranks(values):
    values = sorted(values)
    if not values:
        return None
    return {f"p{n:02}": values[(len(values) * n - 1) // 100] for n in (5, 50, 95)}


def fit(series):
    # Each point is one complete bin. Never use an abbreviated final bin
    # as a full observation or estimate the time of an individual minimum.
    if len(series) < 60 // WIDTH:
        return None
    times, pairs = zip(*series, strict=True)
    return round(statistics.linear_regression(times, pairs).slope / RATE * 1e6, 3)


def distribution(bins):
    clean = [b for b in bins if water.usable(b)]
    return {
        "total": len(bins),
        "clean": len(clean),
        "regular": sum(map(regular, bins)),
        "lowest_pairs": min((b["min_pairs"] for b in clean), default=None),
        "peak_pairs": max((b["max_pairs"] for b in clean), default=None),
        "low_pairs": ranks(b["min_pairs"] for b in clean),
        "mean_pairs": (round(sum(b["sum_pairs"] for b in clean) /
                             sum(b["pulls"] for b in clean), 2) if clean else None),
    }


def summarize(w, edges=None):
    water.check(w)
    if "drift" in w:
        raise ValueError("active rate trial needs rate_audit.py")
    bins = w["bins"]
    full = [b for b in bins if not b["partial"]]
    if edges is not None and (w["overflow_rows"] or len(edges) != len(bins)):
        raise ValueError("missing or truncated ledger")
    floor = w["capacity_pairs"] + FRAME + 48
    longest = streak = count = 0
    first = None
    for index, b in enumerate(full):
        if regular(b) and b["min_pairs"] >= floor:
            count += 1
            streak += 1
            longest = max(longest, streak)
            if first is None and streak == QuarterGuard.interval:
                first = (index + 1 - streak) * WIDTH
        else:
            streak = 0
    result = {
        "scope": "passive_mixer_observations",
        "complete_intervals": distribution(full),
        "partial_tail": len(full) < len(bins),
        "overflow_bins": w["overflow_bins"],
        "missing_clock": sum(b["missing_clock"] for b in bins),
        "floor_pairs": floor,
        "regular_at_or_above_floor_s": count * WIDTH,
        "first_24s_at_or_above_floor_s": first,
        "longest_at_or_above_floor_s": longest * WIDTH,
        "segments": [
            {"start_s": i * WIDTH, **distribution(full[i:i + GROUP])}
            for i in range(0, len(full), GROUP)
        ],
    }
    if edges is not None:
        # Incomplete clock intervals still contribute to the ledger. Exclude
        # them only from timing fits and the clean distribution.
        clean = [(i, b) for i, b in enumerate(full) if water.usable(b)]
        result["fits_ppm"] = {
            "low": fit([(i * WIDTH, b["min_pairs"]) for i, b in clean]),
            "mean": fit([(i * WIDTH, b["sum_pairs"] / b["pulls"]) for i, b in clean]),
            "boundary": fit([(i * WIDTH, edges[i]) for i, _ in clean]),
        }
    return result


def replay_prefix(rows):
    # water.replay verifies full post-start release and input balances at
    # every device row, and requires a single revision and a single start.
    w = water.replay(rows)
    device = [r for r in rows if r["kind"] in ("R", "D", "T")]
    last = device[-1]
    totals = {
        "clocks": {"continuous": not last["underflows"]},
        "starts": sum(r.get("decoder_us") is not None for r in device),
        "triggers": last["expired"] + last["empty"] + last["over_budget"],
        "waits": last["waits"],
        "rescued": last["rescued"],
        "authorized_audio": sum(r["kind"] == "A" for r in rows),
        "played": last["played"],
        "rendered": last["rendered"],
    }
    ledger, edges = reconcile(rows, w, totals)
    previous = device[-2]["rendered"] if len(device) > 1 else 0
    if ledger["final_post_padding"] != last["padding"] + last["rendered"] - previous:
        raise ValueError("final release disagrees with passive balance")
    return {"validation": "observed_csv_prefix_only", "ledger": ledger, **summarize(w, edges)}


def analyze(path):
    from continuity import analyze as continuous

    verified = continuous(path)
    s = verified["summary"]
    w = s.get("water")
    if not w:
        raise ValueError("enable passive QA watermarks")
    tail = verified.get("terminal")
    if tail is not None and not tail["closed_muted_ledger"]:
        return {"validation": "shape_only_unverified_terminal", **summarize(w)}
    if w["overflow_rows"] or s["triggers"] or not s["clocks"]["continuous"]:
        return {"validation": "shape_only_interrupted", **summarize(w)}
    rows = read(path.with_name(f"audio-{path.stem[11:]}.csv"))
    validation = water.verify(w, rows, verified["prefix_covers_entire_session"])
    ledger, edges = reconcile(rows, w, s)
    if tail is not None and ledger["final_pending_pairs_including_unobserved_tail"] != tail["pcm"]["queued"]:
        raise ValueError("terminal queue disagrees with mixer ledger")
    return {"validation": validation, "ledger": ledger, **summarize(w, edges)}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("journal", type=Path, help="continuity-N.json, audio-N.csv or *.water.csv")
    args = parser.parse_args()
    if args.journal.name.endswith(".water.csv"):
        report = {"validation": "anonymous_prefix_only", **summarize(water.load_prefix(args.journal))}
    elif args.journal.suffix == ".csv":
        report = replay_prefix(read(args.journal))
    else:
        report = analyze(args.journal)
    print(json.dumps(report, indent=2))
