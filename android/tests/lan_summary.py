"""Export redacted, reproducible QA observations. Keep interrupted samples.

Reports must be from lan_observe.py with process and surface measurement.
Pass files in run order. No addresses, paths, serials, text fields from
the peer, layer IDs, exception messages or absolute timestamps go to CSV.
"""

import argparse
import csv
import hashlib
import json
import re
from pathlib import Path

if __package__:
    from . import lan_observe, probe
else:
    import lan_observe
    import probe

BOOLEANS = [
    "activeCadence",
    "directLayer",
    "encrypted",
    "forwardingFailed",
    "hardware",
    "lowLatency",
    "nativeSrtp",
    "parallelHevc",
    "passed",
    "planarHevc",
    "resizing",
    "sampleVisible",
    "streaming",
]
NUMBERS = [
    "assemblyMalformed",
    "assemblyP95Ms",
    "assemblySkipped",
    "assemblyStalls",
    "audioConcealed",
    "audioErrors",
    "audioFrames",
    "audioQueueDrops",
    "audioRejected",
    "audioRestarts",
    "authMs",
    "backlog",
    "beforeKey",
    "catchUps",
    "commits",
    "decoded",
    "decoderErrors",
    "decoderFailure",
    "decoderP95Ms",
    "displays",
    "drops",
    "failureCode",
    "failureMs",
    "firstMs",
    "height",
    "holdMs",
    "holdReason",
    "holds",
    "interruptedAfterMs",
    "keyPictures",
    "lateStripes",
    "lost",
    "mediaStops",
    "packetToCommitP50Ms",
    "packetToCommitP95Ms",
    "packetToCommitP99Ms",
    "payloadType",
    "peakPending",
    "pendingCommits",
    "processingQueueSize",
    "receiveRetries",
    "referenceOnly",
    "rejected",
    "relayErrors",
    "renders",
    "sampleMs",
    "sessionCode",
    "spreadCount",
    "spreadMaxUs",
    "stripes",
    "submitted",
    "supersededOutputs",
    "surfaceP95Ms",
    "updates",
    "videoChanges",
    "videoRejected",
    "videoState",
    "width",
]
FORWARD = [
    "tcpAccepted",
    "video",
    "audio",
    "videoFeedback",
    "audioFeedback",
    "failures",
    "unmatched",
    "malformed",
    "rejectedFeedback",
]
SURFACE = [
    "refreshHz",
    "presentations",
    "intervals",
    "seconds",
    "windowMs",
    "startGapMs",
    "endGapMs",
    "fps",
    "medianMs",
    "p95Ms",
    "p99Ms",
    "maxMs",
    "over50ms",
    "ge1_5T",
    "ge2_5T",
    "ge3_5T",
]
MEASURES = [
    "mainCpuPct",
    "totalPssKiB",
    "javaPssKiB",
    "nativePssKiB",
    "graphicsPssKiB",
    "hostCpuPct",
    "hostGpuPct",
    "hostUsedVRAMMiB",
]
check = probe.check


def category(record, name, allowed):
    value = record.get(name)
    check(isinstance(value, str) and value in allowed, "unknown metric category")
    return value


def flag(record, name, *, optional=False):
    if optional and name not in record:
        return None
    value = record.get(name)
    check(type(value) is bool, "invalid flag")
    return int(value)


def metric(record, name):
    if record.get(name) is None:
        return None
    value = record[name]
    check(probe.number(value) or value == -1, "invalid numeric metric")
    return value


def row(raw, index):
    check(type(index) is int and index > 0, "invalid index")
    check(len(raw) < 128 * 1024, "oversized report")
    report = json.loads(raw)
    check(isinstance(report, dict) and report.get("mismatchPin") is False, "expected stream report")
    app, observer = (report["apk"].get(pkg) for pkg in (lan_observe.TARGET, lan_observe.OBSERVER))
    check(all(re.fullmatch("[a-f0-9]{64}", digest) for digest in (app, observer)), "invalid APK hash")
    android = report["android"]
    resources = report["resources"]
    surface = report["surface"]
    result = {
        "run": index,
        "synthetic": flag(report, "synthetic"),
        "mode": category(report, "mode", ("hevc", "auto", "h264")),
        "size": category(report, "size", ("1920x1080", "3840x2160")),
        "variant": category(report, "variant", ("baseline", "cadence", "parallel", "combined", "planes"))
        if "variant" in report
        else "baseline",
        "requestedSeconds": metric(report, "seconds"),
        "elapsedMs": metric(report, "elapsedMs"),
        "passed": flag(report, "passed"),
        "mappingsRemoved": flag(report, "mappingsRemoved"),
        "temporaryRemoved": flag(report, "temporaryRemoved"),
        "stage": category(android, "stage", lan_observe.STAGES),
    }
    for key in BOOLEANS:
        result["android_" + key] = flag(android, key, optional=True)
    for key in NUMBERS:
        result["android_" + key] = metric(android, key)
    for key in FORWARD:
        result["forward_" + key] = metric(report["forward"], key)

    valid = flag(surface, "valid")
    result["surface_valid"] = valid
    result["surface_layer"] = category(surface, "layer", ("surfaceview-blast", "main-window")) if valid else None
    for key in SURFACE:
        result["surface_" + key] = metric(surface, key) if valid else None

    result["resources_partial"] = flag(resources, "partial")
    for key in ("samples", "failedReads"):
        result["resources_" + key] = metric(resources, key)
    for key in MEASURES:
        for value in ("n", "median", "max"):
            result[key + "_" + value] = metric(resources["measures"].get(key, {}), value)
    result.update(appSha256=app, observerSha256=observer, reportSha256=hashlib.sha256(raw).hexdigest())
    if "planeSlots" in android:
        result["android_planeSlots"] = flag(android, "planeSlots")
    for key in ("releaseMs", "mediaThreads", "releaseErrors", "videoStarts", "videoEnds"):
        if key in android:
            result["android_" + key] = metric(android, key)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--first", type=int, default=1)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("reports", nargs="+", type=Path)
    args = parser.parse_args()
    rows = [row(path.read_bytes(), index) for index, path in enumerate(args.reports, args.first)]
    check(len({r["reportSha256"] for r in rows}) == len(rows), "duplicate report")
    # Exclusive create keeps an earlier result immutable on reruns.
    with args.output.open("x", encoding="utf-8", newline="") as output:
        columns = dict.fromkeys(key for report in rows for key in report)
        writer = csv.DictWriter(output, columns, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    print(
        len(rows),
        "reports,",
        sum(r["passed"] for r in rows),
        "functional passes,",
        sum(r["surface_valid"] for r in rows),
        "valid surface windows",
    )


if __name__ == "__main__":
    main()
