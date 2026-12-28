"""Recheck every synthetic Android resize report and export fixed counters only."""

import argparse
import csv
import hashlib
import json
from pathlib import Path

if __package__:
    from . import native_resize as qa
else:
    import native_resize as qa

COUNTERS = """
    viewportWidth viewportHeight requestCount offers initialFrames unchangedFrames finalFrames
    dragDown dragUp heldMs keyDown keyUp held otherKeys pendingPointers gestures clickDown clickUp
    buttons otherButtons outOfBounds audioFeedback videoFeedback rejectedFeedback
    rejectedAudioFeedback rejectedVideoFeedback rejectedBeforeRestartMedia rejectedPriorFeedback
    rejectedPriorBeforeMedia queuedAudioFeedback queuedVideoFeedback rejectedBeforeAnswer
    clipboardToMac clipboardFromMac workerStopTimeouts
""".split()
FLAGS = """
    authenticated encrypted virtualRequest requireDrag requireClick f8WhilePending retryAnswered
    centerClick workerStopped closed failed
""".split()


def check(value):
    if not value:
        raise ValueError("Contradictory or malformed resize report")


def trace(report):
    points = report["timing"]["handover"]
    check(isinstance(points, list) and len(points) <= 3)
    sample = report["sample"]
    check(len(points) <= sample["offers"] and (not report["passed"] or len(points) == 3))
    result = {}
    total = 0
    for position in range(3):
        values = dict.fromkeys(("sendUs", "rejectedOld", "firstObservedUs", "lastObservedUs"))
        if position < len(points):
            point = points[position]
            check(isinstance(point, dict) and type(point["offer"]) is int and point["offer"] == position + 1)
            for key in values:
                value = point.get(key)
                if value is not None:
                    check(type(value) is int and 0 <= value < 2**53)
                values[key] = value
            rejected, first, last = (values[k] for k in ("rejectedOld", "firstObservedUs", "lastObservedUs"))
            check(values["sendUs"] is not None and rejected is not None)
            if rejected:
                check(first is not None and last is not None and first <= last)
                check(rejected > 1 or first == last)
            else:
                check(first is None and last is None)
            total += rejected
        result.update({f"offer{position + 1}_{k}": v for k, v in values.items()})
    check(total == sample["rejectedPriorFeedback"])
    return result


ANDROID_STEPS = ("Open", "First", "Drag", "Release", "Pending", "F8", "Unchanged", "Switched", "Stable")


def diagnostics(report, *, quiet):
    reason = report["timing"].get("reason")
    check(reason in {None, "resize-order", "resize-geometry", "resize-during-drag", "unexpected-reoffer",
                     "resize-record", "resize-scale", "media-state", "media-worker-timeout", "other"})
    timeline = report["timing"].get("androidUs")
    check(isinstance(timeline, list) and len(timeline) <= len(ANDROID_STEPS)
          and all(type(t) is int and 0 <= t < 10**9 for t in timeline)
          and (not timeline or timeline[0] == 0) and sorted(timeline) == timeline)
    if report["complete"]:
        check(len(timeline) == len(ANDROID_STEPS))
    result = {f"android{name}Us": timeline[i] if i < len(timeline) else None
              for i, name in enumerate(ANDROID_STEPS)}
    result["reason"] = reason
    if quiet:
        pauses = report["quietUs"]
        check(isinstance(pauses, list) and len(pauses) <= 2
              and all(type(t) is int and 40_000 <= t < 10**9 for t in pauses))
        if report["complete"]:
            check(len(pauses) == 2)
        for i in range(2):
            result[f"quietBeforeOffer{i + 2}Us"] = pauses[i] if i < len(pauses) else None
    return result


def row(raw, run, *, timing=False, quiet=False):
    check(0 < len(raw) < 65536)
    report = json.loads(raw)
    check(report.get("emulator") is True and type(report.get("complete")) is bool)
    sample = report["sample"]
    fields = {name: sample.get(name) for name in COUNTERS}
    check(all(v is None or type(v) is int and 0 <= v < 2**53 for v in fields.values()))
    drain = sample.get("drainBeforeAnswer", False)
    check(type(drain) is bool)
    for name in FLAGS:
        value = sample.get(name)
        check(type(value) is bool or value is None)
        fields[name] = None if value is None else int(value)
    expected = qa.failures(sample)
    flags = report["failures"]
    check(isinstance(flags, list) and set(expected).issubset(flags)
          and set(flags).issubset({*expected, "transport", "unexpected-connection"}))
    checks_passed = report["complete"] and not flags
    if quiet:
        check(timing and drain and report.get("diagnostic") == "quiet40"
              and report.get("eligible") is False and report.get("passed") is False
              and report.get("observedChecksPassed") is checks_passed)
        fields.update(eligible=0, observedChecksPassed=int(checks_passed))
    else:
        check("diagnostic" not in report and report.get("eligible", True) is True)
        check(report.get("passed") is checks_passed)
    if "rejectedPriorFeedback" in sample:
        total = sample["rejectedFeedback"]
        check(sample["rejectedVideoFeedback"] + sample["rejectedAudioFeedback"] == total)
        check(sample["rejectedPriorBeforeMedia"] <= sample["rejectedBeforeRestartMedia"] <= total)
        check(sample["rejectedPriorBeforeMedia"] <= sample["rejectedPriorFeedback"] <= total)
    if "drainBeforeAnswer" in sample:
        check(sample["rejectedBeforeAnswer"] + sample["rejectedPriorFeedback"] <= sample["rejectedFeedback"])
        check(drain or all(sample[k] == 0 for k in (
            "queuedAudioFeedback", "queuedVideoFeedback", "rejectedBeforeAnswer",
        )))
    if timing:
        fields.update(trace(report))
        if quiet or "androidUs" in report["timing"]:
            fields.update(diagnostics(report, quiet=quiet))
    return dict(run=run, reportSha256=hashlib.sha256(raw).hexdigest(), drainBeforeAnswer=int(drain),
                complete=int(report["complete"]), passed=int(report["passed"]), issues="|".join(flags), **fields)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timing", action="store_true", help="Require and export the optional host trace")
    parser.add_argument("--quiet-only", action="store_true", help="Only the non-qualifying 40 ms probe")
    parser.add_argument("report", type=Path, nargs="+", help="All attempts in execution order")
    args = parser.parse_args()
    rows = [row(path.read_bytes(), i, timing=args.timing, quiet=args.quiet_only) for i, path in enumerate(args.report, 1)]
    with args.output.open("x", encoding="utf-8", newline="") as out:
        writer = csv.DictWriter(out, list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    main()
