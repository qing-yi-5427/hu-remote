"""Rebuild an ordered guest-clock archive from the original trial directories.

Validate each fixed field again, including all failed interactions. Write
only counters, input digests and closed-set diagnostic codes. Never serialize
an arbitrary field, command argument or path supplied by a report.
"""

import argparse
import json
import re
from pathlib import Path

if __package__:
    from . import clock_build as build, clock_summary
else:
    import clock_build as build
    import clock_summary


def group(directory, expected, slot):
    report = directory / "summary.json"
    data = json.loads(report.read_bytes())
    order = data["order"]
    build.check(data.get("slot", "baseline") == slot, "wrong diagnostic slot")
    build.check(order in ("ABBA", "BAAB") and data["diagnostic"] == "guest-clock"
                and data["eligible"] is False and data["emulator"] is True and data["synthetic"] is True,
                "unexpected diagnostic")
    build.check(all(data.get(k) is True for k in ("complete", "removed", "unchanged", "avdUnchanged"))
                and "cleanupWarning" not in data, "incomplete run or ownership checks")
    build.check(set(data["inputs"]) == set(expected)
                and all(isinstance(v, str) and re.fullmatch("[0-9a-f]{64}", v) for v in data["inputs"].values()),
                "unexpected input hashes")
    rows = []
    for index, mode in enumerate(order, 1):
        raw = (directory / f"{index}.json").read_bytes()
        build.check(len(raw) <= 65536 and isinstance(json.loads(raw).get("failures"), list), "bad sample")
        rows.append(clock_summary.analyze(raw, mode))
    build.check(data["runs"] == rows, "guest records changed")
    return dict(order=order, reportSha256=build.digest(report), runs=rows), data["inputs"], data["protected"]


def archive(directories, slot="baseline"):
    build.Slot(slot)
    keys = """
        native_resize.py resize_fixture.py hp_fixture.py mac_fixture.py clock_summary.py resize_summary.py
        tablet.py clock_build.py feedback_trial.py isolated.gradle ResizeClock.kt feedback_clock.rs guest.rs
        resize_clock.rs NativeResizeAndroidTest.kt media-full.bin media-full-1280x720.bin
        app-debug.apk app-debug-androidTest.apk libhurelay.so silenceSha256
    """.split()
    protected = dict(q35=build.evidence("validation-q35")["apkAndSourceSha256"],
                     q36=build.evidence("validation-q36b")["apkAndSourceSha256"],
                     delivery=build.evidence("delivery-q36")["sha256Sums"])
    groups = []
    inputs = None
    for directory in directories:
        batch, hashes, actual = group(directory, keys, slot)
        build.check(actual == protected and (inputs is None or inputs == hashes), "changed candidate or stimulus")
        build.check(not any(b["reportSha256"] == batch["reportSha256"] for b in groups), "duplicate group")
        inputs = hashes
        groups.append(batch)
    build.check(bool(groups), "empty experiment")
    return dict(schema=1, diagnostic="guest-clock", eligible=False, emulator=True, synthetic=True,
                **({"slot": slot} if slot != "baseline" else {}),
                inputs=inputs, protected=protected, unchanged=True, removed=True, avdUnchanged=True, groups=groups)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("directories", nargs="+", type=Path)
    parser.add_argument("--slot", choices=("baseline", "candidate"), default="baseline")
    args = parser.parse_args()
    result = archive(args.directories, args.slot)
    with args.output.open("x", encoding="utf-8", newline="\n") as out:
        json.dump(result, out, indent=2, allow_nan=False)
        print(file=out)
