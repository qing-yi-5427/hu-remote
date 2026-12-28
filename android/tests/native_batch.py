"""Require 32 ordered uploads on a dedicated offline Android emulator.

For --compare use native_upgrade.py --build-only first. Both archived and
native APKs run the same Kotlin callback and byte pattern. Peer batchUs
spans the first upload start through the last response. It excludes picker
preparation, dialog presentation and activity teardown.
"""

import argparse
import json
import queue
from contextlib import ExitStack, contextmanager
from pathlib import Path

if __package__:
    from . import tablet
else:
    import tablet

TEST = "top.qyvega.hu.PickedBatchAndroidTest#uploadAllPickedItems"
SIZES = list(range(4096, 4096 + 32))
REJECTED = "Synthetic ordered upload audit failed"


def audit(line):
    try:
        session = json.loads(line)
        sizes = [entry["bytes"] for entry in session["uploads"]]
        exact = bool(sizes) and all(entry.get("matchesBatch") is True for entry in session["uploads"])
        valid = (
            all(session[field] is True for field in ("authenticated", "encrypted", "closed"))
            and not session.get("error") and session["frames"] > 0
            and session["downloads"] == [] and all(session[field] == 0 for field in (
                "clipboardToMac", "clipboardFromMac", "imageToMac", "imageFromMac", "finderCopies",
            ))
        )
        if any(type(size) is not int or not 0 <= size <= 134217728 for size in sizes):
            raise ValueError()
        elapsed = session.get("batchUs")
        if type(elapsed) is not int or elapsed <= 0:
            elapsed = None
        return dict(count=len(sizes), bytes=sum(sizes), ordered=sizes == SIZES, exact=exact,
                    sessionOk=valid, batchUs=elapsed,
                    passed=valid and sizes == SIZES and exact and elapsed is not None)
    except (TypeError, KeyError, ValueError, UnicodeError):
        return {"passed": False}


@contextmanager
def fixture(device, record=None):
    if not device.native:
        raise ValueError("Use the isolated QA app")
    sessions = queue.SimpleQueue()
    with ExitStack() as stack:
        server = tablet.fixture(stack, "mac", observe=lambda line: sessions.put(audit(line)))
        device.map(stack, 15936, server["port"])
        completed = False
        try:
            yield
            completed = True
        finally:
            try:
                result = sessions.get(timeout=5)
            except queue.Empty:
                result = {"passed": False}
            if not completed or not sessions.empty():
                result["passed"] = False
            if record is not None:
                record.update(result)
        if not result["passed"]:
            raise RuntimeError(REJECTED)


def trial(device, record):
    with fixture(device, record):
        device.test(["-e", "huMacFixture", "true", "-e", "class", TEST], 1, timeout=70)


def deltas(rows):
    results = []
    for index in range(0, len(rows), 2):
        a, b = sorted(rows[index:index+2], key=lambda row: row["variant"])
        if a["variant"] != "A" or b["variant"] != "B":
            raise ValueError("unequal pair")
        results.append(b["batchUs"] - a["batchUs"] if a["passed"] and b["passed"] else None)
    return results


def compare(serial, record, seed, pairs):
    if __package__:
        from . import native_upgrade, standard_compare
    else:
        import native_upgrade
        import standard_compare
    order = standard_compare.schedule(seed, pairs)
    record.update(emulator=True, synthetic=True, complete=False, seed=seed, order=order, trials=[])
    with native_upgrade.isolated_apps(serial, record) as (device, install):
        for variant in order:
            row = dict(variant=variant, passed=False)
            record["trials"].append(row)
            install(variant)
            try:
                trial(device, row)
            except RuntimeError as exc:
                if str(exc) not in (REJECTED, "Android suite failed or skipped a case"):
                    raise
                row["passed"] = False
            print(variant, row.get("count"), row.get("batchUs"), row["passed"], flush=True)
    record["bMinusAUs"] = deltas(record["trials"])
    record["complete"] = True
    record["passed"] = all(row["passed"] for row in record["trials"])
    if not record["passed"]:
        raise RuntimeError(REJECTED)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--compare", action="store_true")
    parser.add_argument("--pairs", type=int, choices=(1, 2, 3, 4), default=2)
    parser.add_argument("--seed", type=int, default=1226)
    args = parser.parse_args()
    args.report.parent.mkdir(exist_ok=True, parents=True)
    record = {"passed": False}
    with args.report.open("x", encoding="utf-8") as output:
        try:
            if args.compare:
                compare(args.disposable_emulator, record, args.seed, args.pairs)
            else:
                trial(tablet.Tablet(args.disposable_emulator, native=True), record)
        finally:
            json.dump(record, output, indent=2, allow_nan=False)


if __name__ == "__main__":
    main()
