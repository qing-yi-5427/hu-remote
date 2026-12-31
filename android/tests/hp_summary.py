"""Audit and export hp_compare.json with one row per Android media window.

Checks the original A/B gates again and preserves failed and missing windows.
Only controlled labels, numeric fields and content digests can reach the CSV.
Pass each hp_compare file in order. No local filenames are included.
"""

import argparse
import csv
import hashlib
import json
import re
from pathlib import Path

if __package__:
    from . import hp_compare as hp
    from . import lan_summary as schema
else:
    import hp_compare as hp
    import lan_summary as schema

WINDOW = [
    "elapsedMs",
    "picturesHz",
    "decodedHz",
    "commitsHz",
    "updatesHz",
    "submittedDelta",
    "referenceOnlyDelta",
    "catchUpsDelta",
    "supersededOutputsDelta",
    "underrunsDelta",
    "audioFramesHz",
    "audioQueueDrops",
    "packetToCommitP50Ms",
    "packetToCommitP95Ms",
    "packetToCommitP99Ms",
    "dropped",
    "decoderErrors",
]
SOURCE = ["width", "height", "stripes", "peakFrameSendGapUs", "peakAudioSendGapUs", "videoBurstUs", "videoBurstGroups"]


def digest(value):
    schema.check(
        isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value), "invalid digest"
    )
    return value


def rows(raw, batch=1):
    schema.check(len(raw) < 4 * 1024 * 1024, "oversized trial")
    summary = json.loads(raw)
    schema.check(summary["complete"] is True, "unfinished schedule")
    order = summary["order"]
    count = len(order)
    schema.check(
        count in (2, 4, 6, 8)
        and order == hp.standard.schedule(summary["seed"], count // 2)
        and len(summary["rows"]) == count,
        "invalid trial order",
    )
    windows = summary["windows"]
    size = schema.category(summary, "fixture", ("1920x1080", "3840x2160"))
    refresh = summary["refreshHz"]
    burst = summary.get("videoBurstUs", 0)
    hz = summary.get("sourceHz", 60)
    schema.check(
        type(burst) is int
        and 0 <= burst <= 12000
        and type(refresh) is int
        and refresh in hp.standard.RATES
        and type(hz) is int
        and hz in hp.standard.RATES
        and hz <= refresh
        and burst * hz < 1_000_000
        and type(windows) is int
        and 2 <= windows <= 12
        and summary["requested"] == hp.CLIENT_REQUEST,
        "invalid trial conditions",
    )
    env = summary["environment"]
    scope = summary.get("scope")
    sockets = summary.get("socketReadback", False)
    schema.check(type(sockets) is bool and (not sockets or scope), "unlabelled socket probe")
    if "scope" in summary:
        schema.check(scope in (hp.LEGACY_NATIVE, hp.PANEL_TRIAL) and "sourceHz" in summary,
                     "invalid test scope")
        if scope == hp.PANEL_TRIAL:
            schema.check(refresh > 60 and type(env.get("api")) is int and env["api"] >= 35,
                         "panel experiment requires Android 15 and a high refresh panel")
    for key in ("app", "test"):
        apk = env["apkSha256"]
        schema.check((apk["A"][key] == apk["B"][key]) == (scope == hp.PANEL_TRIAL),
                     "APK identities conflict with the test scope")
    meta = {
        "batch": batch,
        "raster": size,
        "requested": hp.CLIENT_REQUEST,
        "targetHz": refresh,
        "requestedBurstUs": burst,
        "mediaSha256": digest(env["mediaSha256"]),
        "senderSha256": digest(env["senderSha256"]),
        "reportSha256": hashlib.sha256(raw).hexdigest(),
    }
    if scope:
        meta["scope"] = scope
        meta["socketReadback"] = int(sockets)
    if "sourceHz" in summary:
        meta["sourceHz"] = hz
    for kind, row in zip(order, summary["rows"], strict=True):
        schema.check(kind == row["variant"], "trial order mismatch")
        expected = hp.assess(row["report"], size, windows, refresh, burst, summary.get("sourceHz"),
                             vote=hp.panel_vote(scope, kind), sockets=sockets)
        schema.check(expected == row["flags"], "changed trial flags")
    pairs = hp.paired(summary["rows"])
    schema.check(pairs == summary["pairsBminusA"], "changed paired results")
    schema.check(
        summary["allPairsComparable"] is all(not item["flags"] for item in pairs),
        "changed comparable status",
    )
    for number, row in enumerate(summary["rows"]):
        app = env["apkSha256"][row["variant"]]
        report = row["report"]
        session = (report.get("sessions") or [{}])[0]
        source = session.get("fixture", {})
        android = session.get("android", {})
        points = android.get("windows") or []
        metrics = (report.get("resourceRuns") or [{}])[0].get("measures", {})
        pair = number // 2
        common = {
            **meta,
            "run": number + 1,
            "pair": pair + 1,
            "variant": row["variant"],
            "appSha256": digest(app["app"]),
            "testSha256": digest(app["test"]),
            "functional": schema.flag(report, "functionalPassed", optional=True),
            "performance": schema.flag(report, "performancePassed", optional=True),
            "trialFlags": "|".join(row["flags"]),
            "pairFlags": "|".join(pairs[pair]["flags"]),
            "comparable": int(not pairs[pair]["flags"]),
            "vmUdpRcvbufErrorsDelta": schema.metric(report, "vmUdpRcvbufErrorsDelta"),
        }
        if sockets:
            counters = (report.get("resourceRuns") or [{}])[0].get("socketCounters", {})
            for key in hp.udp_readback.FIELDS:
                common["socket_" + key] = schema.metric(counters, key)
        if "sourceHz" in summary:
            for key in ("videoHz", "videoClockHz"):
                common["source_" + key] = schema.metric(source, key)
        for key in SOURCE:
            common["source_" + key] = schema.metric(source, key)
        for key in schema.MEASURES:
            for label in ("median", "max", "n"):
                common[key + "_" + label] = schema.metric(metrics.get(key, {}), label)
        for index in range(max(len(points), windows)):
            point = points[index] if index < len(points) else {}
            surface = point.get("surface", {})
            result = dict(common, window=index + 1, observed=int(bool(point)))
            if scope:
                result["android_panelVote"] = schema.flag(point, "panelVote", optional=True)
                for key in hp.RATE_METRICS:
                    result["android_" + key] = schema.metric(point, key)
            for key in WINDOW:
                result["android_" + key] = schema.metric(point, key)
            for key in schema.SURFACE:
                result["surface_" + key] = schema.metric(surface, key)
            result["surface_valid"] = schema.flag(surface, "valid", optional=True)
            yield result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("reports", nargs="+", type=Path)
    args = parser.parse_args()
    data = [
        row
        for i, path in enumerate(args.reports, 1)
        for row in rows(path.read_bytes(), i)
    ]
    schema.check(
        len({row["reportSha256"] for row in data}) == len(args.reports),
        "duplicate report",
    )
    with args.output.open("x", encoding="utf-8", newline="") as output:
        # Preserve historic columns. Mixed runs leave unavailable values empty.
        columns = tuple(dict.fromkeys(key for row in data for key in row))
        writer = csv.DictWriter(output, columns, lineterminator="\n")
        writer.writeheader()
        writer.writerows(data)
    print(
        len(data),
        "windows,",
        sum(row["comparable"] for row in data),
        "in comparable pairs",
    )


if __name__ == "__main__":
    main()
