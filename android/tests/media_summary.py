"""Export diagnostic tablet.py media trials in invocation order, including failures.

No input labels, filenames, identifiers or arbitrary strings enter the output.
Pairwise acceptance stays in hp_compare.py. An incomplete scheduled run or a
successful recovery check cannot establish sustained performance.
"""

import argparse
import hashlib
import json
import math
from pathlib import Path

if __package__:
    from . import tablet
else:
    import tablet


def fields(source, names):
    values = {k: source[k] for k in names.split() if k in source}
    if not all(v is None or type(v) is bool or type(v) in (int, float) and math.isfinite(v)
               for v in values.values()):
        raise ValueError("Non-numeric measurement")
    return values


def resources(run):
    data = fields(run, "partial samples attempts failedReads hostDecoderRequested")
    data["readFailures"] = fields(run.get("readFailures", {}), "pid stat restart ticks memory clock")
    if "guestClock" in run:
        data["guestClock"] = fields(run["guestClock"], "reads hostMinMs hostMaxMs guestMs ratioMin ratioMax")
    measures = run.get("measures", {})
    for key in ("mainCpuPct", "totalPssKiB", "graphicsPssKiB", "nativePssKiB", "hostGpuPct",
                "hostDecoderPct", "hostCpuPct", "hostUsedVRAMMiB"):
        if key in measures:
            data[key] = fields(measures[key], "n median max")
    return data


def window(point):
    result = fields(point, """
        checksPassed streaming sampleValid sampleVisible sampleMs commitsHz updatesHz decodedHz
        submittedDelta referenceOnlyDelta catchUpsDelta underrunsDelta audioUnderruns audioQueueDrops
        audioFramesHz assemblyP95Ms decoderP95Ms submitToCommitP95Ms peakPending packetToCommitP50Ms
        packetToCommitP95Ms packetToCommitP99Ms
    """)
    if "surface" in point:
        surface = point["surface"]
        result["surface"] = fields(surface, """
            valid fps medianMs p95Ms p99Ms maxMs presentations over50ms refreshHz windowMs
        """)
        if surface.get("reason") == "insufficient-coverage":
            result["surface"]["insufficientCoverage"] = True
    return result


def session(row):
    data = fields(row, "index reofferedAfterPause stableAfterReoffer reofferedAfter3sPause")
    data["fixture"] = fields(row["fixture"], """
        width height stripes videoHz frames videoPackets audioPackets offers videoFeedback audioFeedback
        rejectedFeedback workerStopped pauseMs pauseElapsedMs pauseInterrupted peakFrameSendGapUs peakAudioSendGapUs
    """)
    sample = row["android"]
    data["android"] = fields(sample, """
        hardware audioHardware lowLatency modeMilliHz appMilliHz sampleValid sampleVisible rendererConfirmed
        released decoderErrors audioErrors rejected videoRejected audioRejected commits decoded referenceOnly
        dropped catchUps audioUnderruns audioQueueDrops elapsedMs assemblyStalls reofferGeneration invalidWindows
        maxRejected
    """)
    for key, known in (("renderer", tablet.RENDERERS), ("decoder", ("MediaCodec",)), ("audioBackend", ("MediaCodec",))):
        if key in sample:
            data["android"][key] = sample[key] if sample[key] in known else "other"
    data["windows"] = [window(point) for point in sample.get("windows", [])]
    return data


def summary(raw):
    if not 0 < len(raw) <= 4 * 1024 * 1024:
        raise ValueError("Bad media report size")
    report = json.loads(raw)
    result = fields(report, """
        complete passed functionalPassed performancePassed vmUdpRcvbufErrorsDelta
        requestedCycles requestedWindows freshProcess
    """)
    rows = report["sessions"]
    if (not isinstance(rows, list) or any(type(report.get(k)) is not bool for k in ("complete", "passed"))
            or report["complete"] and not rows
            or report["passed"] and not report["complete"]
            or report["complete"] and len(rows) != report.get("requestedCycles", len(rows))):
        raise ValueError("Inconsistent media schedule")
    gate = {"performancePassed", "functionalPassed", "performanceLimits", "performanceFailures"}
    if gate.intersection(report):
        if (not gate.issubset(report) or type(report["functionalPassed"]) is not bool
                or report["functionalPassed"] and not report["complete"]):
            raise ValueError("Incomplete or inconsistent performance verdict")
        limits = report["performanceLimits"]
        result["performanceLimits"] = fields(limits, "minCommitHz minSurfaceHz maxSurfaceOver50ms requireContinuity")
        issues = tablet.performance_failures(rows, limits, report.get("vmUdpRcvbufErrorsDelta"))
        original = report["performanceFailures"]
        if (result["performanceLimits"] != limits or not isinstance(original, list)
                or not set(issues).issubset(original) or report["performancePassed"] is not (not original)
                or report["passed"] is not (report["functionalPassed"] and not original)):
            raise ValueError("Performance verdict does not match the recorded measurements")
        result["failureCount"] = len(original)
    result["reportSha256"] = hashlib.sha256(raw).hexdigest()
    result["sessions"] = [session(r) for r in rows]
    if "resourceRuns" in report:
        result["resourceRuns"] = [resources(r) for r in report["resourceRuns"]]
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("reports", nargs="+", type=Path)
    args = parser.parse_args()
    data = dict(emulator=True, synthetic=True, runs=[summary(p.read_bytes()) for p in args.reports])
    with args.output.open("x", encoding="utf-8", newline="\n") as out:
        json.dump(data, out, indent=2, allow_nan=False)
        print(file=out)


if __name__ == "__main__":
    main()
