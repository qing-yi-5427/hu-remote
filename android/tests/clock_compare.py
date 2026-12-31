"""Compare isolated Android baseline and candidate feedback trials.

Presentation quality is outside this diagnostic. Keep unsuccessful runs
and the number of unresolved measurements. No cross-device subtraction.
"""

import argparse
import hashlib
import json
import statistics
from pathlib import Path

ORDER = ("ABBA", "BAAB", "ABBA", "BAAB")
CONSTANT = (
    "resize_fixture.py", "hp_fixture.py", "mac_fixture.py", "clock_summary.py", "resize_summary.py",
    "feedback_clock.rs", "guest.rs", "resize_clock.rs", "media-full.bin", "media-full-1280x720.bin",
    "silenceSha256",
)


def check(condition):
    if not condition:
        raise ValueError("Inconsistent feedback clock comparison")


def rows(data, slot):
    check(data.get("slot", "baseline") == slot and data["diagnostic"] == "guest-clock"
          and data["eligible"] is False and all(data[k] is True for k in
                                               ("emulator", "synthetic", "unchanged", "removed", "avdUnchanged")))
    check(tuple(batch["order"] for batch in data["groups"]) == ORDER)
    for group in data["groups"]:
        check("".join(r["mode"] for r in group["runs"]) == group["order"])
        for run in group["runs"]:
            # clock_summary checks drainBeforeAnswer against this slot when
            # reading each raw report. The archive retains the A/B code only.
            if run["mode"] == "B":
                check(run["peer"]["queuedAudioFeedback"] == run["peer"]["queuedVideoFeedback"] == 0)
            check(run["observedChecksPassed"] is (run["complete"] and not run["failures"]))
            check(not run["peer"]["rejectedFeedback"] or "feedback" in run["failures"])
            if run["matched"]:
                check([r["next"] for r in run["epochs"]] == [1, 2, 3])
                check(sum(e[ch]["rejectedPrior"] for e in run["epochs"] for ch in ("audio", "video"))
                      == run["peer"]["rejectedPriorFeedback"])
            yield run


def channel(records, key):
    result = dict(sent=0, valid=0, rejectedPrior=0, noSend=0, beforeRead=0, touchesRead=0,
                  afterRead=0, rejectedBoundedBeforeRead=0, rejectedWithLaterLastSend=0)
    early = []
    for row in records:
        data = row[key]
        check(data["sent"] == data["valid"] + data["rejectedPrior"])
        for field in ("sent", "valid", "rejectedPrior"):
            check(type(data[field]) is int and data[field] >= 0)
            result[field] += data[field]
        if not data["sent"]:
            result["noSend"] += 1
            continue
        begin, end = data["lastBeginNs"], data["lastEndNs"]
        check(0 < begin <= end <= row["workerNs"])
        if end < row["readNs"]:
            result["beforeRead"] += 1
            result["rejectedBoundedBeforeRead"] += data["rejectedPrior"]
            if data["rejectedPrior"]:
                early.append(row["readNs"] - end)
        elif begin > row["readNs"]:
            result["afterRead"] += 1
            # One later send cannot establish when the other packets went out.
            result["rejectedWithLaterLastSend"] += data["rejectedPrior"]
        else:
            result["touchesRead"] += 1
    if early:
        result.update(minRejectedLeadNs=min(early), maxRejectedLeadNs=max(early))
    return result


def totals(data, slot):
    result = {}
    items = list(rows(data, slot))
    for mode in ("A", "B"):
        runs = [r for r in items if r["mode"] == mode]
        changes = [e for r in runs if r["matched"] for e in r["epochs"][1:]]
        check(all(e["readNs"] <= e["dispatchNs"] <= e["workerNs"] <= e["activatedNs"] for e in changes))
        stats = dict(attempts=len(runs), matched=sum(r["matched"] for r in runs), transitions=len(changes),
                     observedChecksPassed=sum(r["observedChecksPassed"] for r in runs),
                     byRun=[r["peer"]["rejectedFeedback"] for r in runs],
                     rejected=sum(r["peer"]["rejectedFeedback"] for r in runs),
                     queuedAudio=sum(r["peer"]["queuedAudioFeedback"] for r in runs),
                     queuedVideo=sum(r["peer"]["queuedVideoFeedback"] for r in runs),
                     audio=channel(changes, "audio"), video=channel(changes, "video"))
        if changes:
            stats["medianAfterReadNs"] = {k: statistics.median(e[k] - e["readNs"] for e in changes)
                                          for k in ("dispatchNs", "workerNs", "activatedNs")}
        result[mode] = stats
    return result


def compare(old, new):
    first, second = json.loads(old), json.loads(new)
    check(first["protected"] == second["protected"])
    check(all(first["inputs"][key] == second["inputs"][key] for key in CONSTANT))
    check(first["inputs"]["libhurelay.so"] != second["inputs"]["libhurelay.so"])
    return dict(diagnostic="guest-clock", emulator=True, synthetic=True, eligible=False, order=ORDER,
                baselineSha256=hashlib.sha256(old).hexdigest(), candidateSha256=hashlib.sha256(new).hexdigest(),
                baseline=totals(first, "baseline"), candidate=totals(second, "candidate"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    summary = compare(args.baseline.read_bytes(), args.candidate.read_bytes())
    with args.output.open("x", encoding="utf-8", newline="\n") as out:
        json.dump(summary, out, indent=2, allow_nan=False)
        print(file=out)
