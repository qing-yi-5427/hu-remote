"""Recompute the pair gates and export sanitized variant_compare runs to CSV."""

import argparse
import csv
import json
from pathlib import Path

if __package__:
    from . import hp_summary as hp
    from . import variant_compare as variants
else:
    import hp_summary as hp
    import variant_compare as variants

schema = hp.schema
check = schema.check


def replay(directory, batch):
    summary = json.loads((directory / "summary.json").read_bytes())
    schedule = summary["order"]
    check(
        summary["complete"] is True
        and summary["synthetic"] is True
        and len(schedule) in (2, 4, 6, 8)
        and schedule == variants.hp_compare.standard.schedule(summary["seed"], len(schedule) // 2)
        and len(summary["rows"]) == len(schedule)
        and summary["refreshHz"] in variants.hp_compare.standard.RATES
        and summary["a"] != summary["b"],
        "incomplete or invalid schedule",
    )
    source = hp.digest(summary["sourceSha256"])
    actual = []
    for n, kind in enumerate(schedule, 1):
        raw = (directory / f"run-{n}.json").read_bytes()
        row = schema.row(raw, n)
        fixture = json.loads(raw)["fixtureStats"]
        check(
            row["synthetic"] == 1
            and row["mode"] == summary["mode"]
            and row["size"] == summary["size"]
            and row["requestedSeconds"] == summary["seconds"]
            and row["variant"] == summary[kind.lower()],
            "unexpected condition",
        )
        row.update(
            flags=variants.assess(row, fixture, summary["refreshHz"]),
            peakFrameSendGapUs=schema.metric(fixture, "peakFrameSendGapUs"),
            peakAudioSendGapUs=schema.metric(fixture, "peakAudioSendGapUs"),
            variantId=kind,
        )
        check(row == summary["rows"][n - 1], "changed run")
        actual.append(row)
    pairs = [
        variants.pair(*sorted(actual[k : k + 2], key=lambda row: row["variantId"]))
        for k in range(0, len(schedule), 2)
    ]
    check(pairs == summary["pairsBminusA"], "changed comparison")
    check(
        summary["allPairsComparable"] is all(not pair["flags"] for pair in pairs),
        "changed gates",
    )
    for index, row in enumerate(actual):
        blocked = pairs[index // 2]["flags"]
        yield {
            "batch": batch,
            "pair": index // 2 + 1,
            "mediaSha256": source,
            "targetHz": summary["refreshHz"],
            "comparable": int(not blocked),
            "pairFlags": "|".join(blocked),
            **row,
            "flags": "|".join(row["flags"]),
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("directories", nargs="+", type=Path)
    args = parser.parse_args()
    rows = [
        row
        for batch, directory in enumerate(args.directories, 1)
        for row in replay(directory, batch)
    ]
    check(len({row["reportSha256"] for row in rows}) == len(rows), "duplicate run")
    columns = dict.fromkeys(key for row in rows for key in row)
    with args.output.open("x", encoding="utf-8", newline="") as fh:
        writer = csv.DictWriter(fh, columns, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    print(
        len(rows),
        "runs,",
        sum(row["comparable"] for row in rows),
        "in comparable pairs",
    )


if __name__ == "__main__":
    main()
