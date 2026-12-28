"""Cross-check QA mixer watermarks against original timing rows, without audio."""

import argparse
import csv
import json
import sys
from pathlib import Path

from demand import FRAME, ledger
from timing import read

WIDTH_US = 2_000_000
MAX_BINS = 4096
COUNTS = ("arrivals", "lost", "pulls", "consumed_pairs", "sum_pairs",
          "missing_clock", "abnormal", "max_gap_us", "max_pull_us")
FLAGS = ("partial", "device_restart", "generation_change")


def new_bin(start):
    return {
        **dict.fromkeys(COUNTS, 0),
        **dict.fromkeys(FLAGS, False),
        "from_us": start, "min_pairs": None, "max_pairs": None,
    }


def replay(rows):
    """Independent reduction. Count dispatched samples and subtract pulls.

    The runtime uses the software queue plus padding and the last PCM release.
    This equality needs lossless playback, so reject interrupted input here.
    """
    capacity, priming, _ = ledger(rows)
    bins = []
    start = last = clock = arrival = None
    before = capacity
    dispatched = pulled = written = 0
    for row in rows:
        kind = row["kind"]
        if kind == "V":
            continue
        if kind == "A":
            dispatched += FRAME
        else:
            padding = row["padding"]
            consumed = before - padding
            pulled += consumed
            before = padding + row["rendered"] - written
            written = row["rendered"]
            if start is None and row["played"]:
                start = row["at_us"]
        if start is None:
            continue
        last = row["at_us"]
        index = (last - start) // WIDTH_US
        if index >= MAX_BINS:
            raise ValueError("replay exceeds QA capacity")
        while len(bins) <= index:
            bins.append(new_bin(start + len(bins) * WIDTH_US))
        b = bins[index]
        if kind == "A":
            b["arrivals"] += 1
            if arrival is not None:
                if row["reference_us"] < arrival:
                    b["abnormal"] += 1
                b["max_gap_us"] = max(b["max_gap_us"], row["reference_us"] - arrival)
            arrival = row["reference_us"]
            continue
        if not consumed:
            continue
        if (not row["position"] or not row["clock_us"]
                or (clock is not None and row["clock_us"] <= clock)):
            b["missing_clock"] += 1
        if clock is not None:
            b["max_pull_us"] = max(b["max_pull_us"], row["clock_us"] - clock)
        clock = row["clock_us"]
        available = dispatched + priming - pulled
        if not b["pulls"]:
            b["min_pairs"] = b["max_pairs"] = available
        b["min_pairs"] = min(b["min_pairs"], available)
        b["max_pairs"] = max(b["max_pairs"], available)
        b["sum_pairs"] += available
        b["consumed_pairs"] += consumed
        b["pulls"] += 1
    bins[-1]["partial"] = True
    return {
        "width_us": WIDTH_US, "capacity_pairs": capacity,
        "overflow_bins": 0, "overflow_rows": 0,
        "last_at_us": last, "partial_tail": True, "bins": bins,
    }


def count(value):
    if type(value) is not int or value < 0:
        raise ValueError("invalid watermark count")
    return value


def check(water):
    """Validate shape even for a run with missing or interrupted evidence."""
    bins = water["bins"]
    last = water["last_at_us"]
    if (water["width_us"] != WIDTH_US or not 0 < len(bins) <= MAX_BINS
            or water["partial_tail"] is not True or not count(water["capacity_pairs"])):
        raise ValueError("invalid watermark header")
    start = count(bins[0]["from_us"])
    final = (count(last) - start) // WIDTH_US
    overflow = count(water["overflow_bins"])
    if (overflow != max(0, final + 1 - MAX_BINS)
            or bool(count(water["overflow_rows"])) != bool(overflow)
            or (not overflow and len(bins) != final + 1)):
        raise ValueError("incompatible overflow or coverage")
    for index, b in enumerate(bins):
        if (count(b["from_us"]) != start + index * WIDTH_US
                or any(type(b[key]) is not bool for key in FLAGS)
                or b["partial"] != (index == final)):
            raise ValueError("invalid bucket boundary")
        for key in COUNTS:
            count(b[key])
        n = b["pulls"]
        if not n:
            if (b["min_pairs"] is not None or b["max_pairs"] is not None
                    or b["sum_pairs"] or b["consumed_pairs"] or b["missing_clock"]):
                raise ValueError("empty bucket with inferred observations")
            continue
        if (b["missing_clock"] > n or b["consumed_pairs"] < n
                or not count(b["min_pairs"]) * n <= b["sum_pairs"] <= count(b["max_pairs"]) * n):
            raise ValueError("invalid bucket range or count")


def verify(water, rows, complete):
    check(water)
    prefix = replay(rows)
    if complete:
        if {k: v for k, v in water.items() if k != "drift"} != prefix:
            raise ValueError("complete CSV disagrees with mixer observations")
        return "full_csv"
    if (water["capacity_pairs"] != prefix["capacity_pairs"]
            or water["last_at_us"] < prefix["last_at_us"]
            or water["bins"][:len(prefix["bins"]) - 1] != prefix["bins"][:-1]
            or len(water["bins"]) < len(prefix["bins"])):
        raise ValueError("inconsistent watermark prefix")
    known = prefix["bins"][-1]
    actual = water["bins"][len(prefix["bins"]) - 1]
    if (actual["from_us"] != known["from_us"]
            or any(actual[k] < known[k] for k in COUNTS)
            or (known["pulls"] and (actual["min_pairs"] > known["min_pairs"]
                                    or actual["max_pairs"] < known["max_pairs"]))):
        raise ValueError("inconsistent partial watermark prefix")
    return "full_prefix_bins_and_tail_bounds"


def usable(b):
    return (b["pulls"] > 0 and not any(b[k] for k in
            (*FLAGS, "missing_clock", "lost", "abnormal")))


FIELDS = ("index", "capacity_pairs", "coverage_us", *COUNTS, "min_pairs", "max_pairs", *FLAGS)


def export_prefix(rows, output):
    """Write only counters, no capture times, source IDs or device fields."""
    w = replay(rows)
    writer = csv.DictWriter(output, fieldnames=FIELDS, lineterminator="\n")
    writer.writeheader()
    for index, b in enumerate(w["bins"]):
        writer.writerow({
            "index": index, "capacity_pairs": w["capacity_pairs"],
            "coverage_us": min(w["last_at_us"] - b["from_us"], WIDTH_US),
            **{k: b[k] for k in (*COUNTS, "min_pairs", "max_pairs")},
            **{k: int(b[k]) for k in FLAGS},
        })


def load_prefix(path):
    bins = []
    capacity = last = None
    with path.open(encoding="utf-8-sig", newline="") as stream:
        data = csv.DictReader(stream)
        if tuple(data.fieldnames or []) != FIELDS:
            raise ValueError("unexpected envelope fields")
        for index, row in enumerate(data):
            cap = int(row["capacity_pairs"])
            span = int(row["coverage_us"])
            if (int(row["index"]) != index or index >= MAX_BINS
                    or capacity not in (None, cap) or not 0 <= span <= WIDTH_US
                    or any(row[k] not in ("0", "1") for k in FLAGS)
                    or (row["partial"] == "1") != (span < WIDTH_US)):
                raise ValueError("invalid envelope boundary")
            capacity = cap
            last = index * WIDTH_US + span
            bins.append({
                "from_us": index * WIDTH_US,
                **{k: int(row[k]) for k in COUNTS},
                **{k: int(row[k]) if row[k] else None for k in ("min_pairs", "max_pairs")},
                **{k: row[k] == "1" for k in FLAGS},
            })
    w = {
        "width_us": WIDTH_US, "capacity_pairs": capacity,
        "overflow_bins": 0, "overflow_rows": 0,
        "last_at_us": last, "partial_tail": True, "bins": bins,
    }
    check(w)
    return w


def analyze(path):
    from continuity import analyze as continuity

    record = continuity(path)
    summary = record["summary"]
    water = summary.get("water")
    if water is None:
        raise ValueError("run QA with HU_QA_AUDIO_WATER=1")
    check(water)
    status = "shape_only_interrupted"
    terminal = record.get("terminal")
    if summary["clocks"]["continuous"] and (terminal is None or terminal["closed_muted_ledger"]):
        rows = read(path.with_name(path.name.replace("continuity-", "audio-")).with_suffix(".csv"))
        status = verify(water, rows, record["prefix_covers_entire_session"])
    clean = [b for b in water["bins"] if usable(b)]
    return {
        "validation": status,
        "recorded_bins": len(water["bins"]),
        "clean_complete_bins": len(clean),
        "minimum_pairs": min((b["min_pairs"] for b in clean), default=None),
        "missing_clock": sum(b["missing_clock"] for b in water["bins"]),
        "overflow_bins": water["overflow_bins"],
        "partial_tail": water["partial_tail"],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="continuity-N.json, or CSV with --export-prefix")
    parser.add_argument("--export-prefix", action="store_true", help="export anonymous 2 s bins")
    args = parser.parse_args()
    if args.export_prefix:
        export_prefix(read(args.source), sys.stdout)
    else:
        print(json.dumps(analyze(args.source), indent=2))
