"""Re-check native audio threshold trials and export every measured or missing window.

Only fixed labels, numeric observations and digests may be written. Both
thresholds in a report must use the same application, sender and fixture.
"""

import argparse
import csv
import hashlib
import json
import math
from pathlib import Path

if __package__:
    from . import audio_compare as audio, hp_summary as hp
else:
    import audio_compare as audio
    import hp_summary as hp

schema = hp.schema
METRICS = (
    *audio.DELAY, "audioStartFrames", "audioBaseMs", "audioTargetMs",
    "audioQueueMs", "audioClockAdjustedMs", "audioExpandedMs", "audioStartupTrimMs",
    "audioDroppedSamples", "audioQueueDrops", "audioUnderruns", "audioErrors",
    "audioConcealed", "audioRestarts", "audioSenderReports", "videoSenderReports",
    "correlatedAudio", "correlatedVideo", "pcmSamples", "pcmExcluded", "renderTimes",
    "trackTimes", "avPairs", "elapsedMs", "audioFramesHz", "commitsHz",
)


def validate(record):
    schema.check(
        record["complete"] is True and record["scope"] == "emulator-native-audio",
        "unfinished audio schedule",
    )
    order, runs, thresholds = record["order"], record["rows"], record["startMs"]
    schema.check(
        len(order) == len(runs) and len(order) in (2, 4, 6, 8)
        and type(record["seed"]) is int
        and order == audio.hp.standard.schedule(record["seed"], len(order) // 2)
        and set(thresholds) == {"A", "B"} and all(type(v) is int for v in thresholds.values())
        and thresholds["A"] == 100 and thresholds["B"] in (40, 60, 80),
        "invalid trial order or thresholds",
    )
    windows, refresh = record["windows"], record["refreshHz"]
    size = schema.category(record, "size", (audio.hp.CLIENT_REQUEST, "3840x2160"))
    schema.check(
        type(windows) is int and 2 <= windows <= 12
        and type(refresh) is int and refresh in audio.hp.standard.RATES,
        "invalid trial conditions",
    )
    # Only the first two archived series predate the readback fields.
    # Every new capture requests validation, including missing-window runs.
    require_track = "trackReadback" in record
    if require_track:
        schema.check(record["trackReadback"] is True, "invalid readback marker")
    else:
        schema.check(not any(
            field in point
            for trial in runs for session in trial["report"].get("sessions", [])
            for point in session["android"].get("windows", [])
            for field in audio.hp.tablet.TRACK_COUNTS + audio.hp.tablet.TRACK_DELTAS
        ), "readback marker removed")
    for role, trial in zip(order, runs, strict=True):
        schema.check(role == trial["variant"], "wrong run order")
        expected = audio.assess(trial["report"], thresholds[role], size, windows, refresh,
                                require_track=require_track)
        schema.check(expected == trial["flags"], "changed trial flags")
    pairs = audio.paired(runs)
    schema.check(
        pairs == record["pairsBminusA"]
        and record["allPairsComparable"] is all(not pair["flags"] for pair in pairs),
        "changed paired result",
    )
    return pairs


def signed(window, key):
    value = window.get(key)
    if value is not None:
        schema.check(type(value) in (int, float) and math.isfinite(value), "invalid signed metric")
    return value


def rows(raw, batch=1):
    schema.check(len(raw) < 4 * 1024 * 1024, "oversized report")
    record = json.loads(raw)
    pairs = validate(record)
    meta = {
        "batch": batch,
        "raster": record["size"],
        "refreshHz": record["refreshHz"],
        "reportSha256": hashlib.sha256(raw).hexdigest(),
    }
    for key in ("media", "sender", "nativeApk", "instrumentation"):
        meta[key + "Sha256"] = hp.digest(record["environment"][key])
    for index, trial in enumerate(record["rows"]):
        report = trial["report"]
        session = (report.get("sessions") or [{}])[0]
        source = session.get("fixture", {})
        points = session.get("android", {}).get("windows") or []
        measures = (report.get("resourceRuns") or [{}])[0].get("measures", {})
        pair = index // 2
        common = dict(
            meta, run=index + 1, pair=pair + 1, variant=trial["variant"],
            requestedStartMs=record["startMs"][trial["variant"]],
            trialFlags="|".join(trial["flags"]),
            pairFlags="|".join(pairs[pair]["flags"]),
            comparable=int(not pairs[pair]["flags"]),
            functional=schema.flag(report, "functionalPassed", optional=True),
            performance=schema.flag(report, "performancePassed", optional=True),
            vmUdpRcvbufErrorsDelta=schema.metric(report, "vmUdpRcvbufErrorsDelta"),
        )
        for field in (*hp.SOURCE, "audioSenderReports", "videoSenderReports"):
            common["source_" + field] = schema.metric(source, field)
        for key in schema.MEASURES:
            for label in ("median", "max", "n"):
                common[key + "_" + label] = schema.metric(measures.get(key, {}), label)
        for window in range(max(len(points), record["windows"])):
            point = points[window] if window < len(points) else {}
            output = dict(common, window=window + 1, observed=int(bool(point)))
            output["audioBackend"] = (
                schema.category(point, "audioBackend", ("FFmpeg", "MediaCodec"))
                if point.get("audioBackend") else None
            )
            for key in ("hardware", "audioHardware", "rendererConfirmed"):
                output[key] = schema.flag(point, key, optional=True)
            output["avSignedP50Ms"] = signed(point, "avSignedP50Ms")
            for key in METRICS:
                output[key] = schema.metric(point, key)
            if record.get("trackReadback"):
                for key in audio.hp.tablet.TRACK_COUNTS:
                    output[key] = schema.metric(point, key)
                for key in audio.hp.tablet.TRACK_DELTAS:
                    output[key] = signed(point, key)
            surface = point.get("surface", {})
            for key in schema.SURFACE:
                output["surface_" + key] = schema.metric(surface, key)
            output["surface_valid"] = schema.flag(surface, "valid", optional=True)
            yield output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("reports", nargs="+", type=Path)
    args = parser.parse_args()
    data = [row for i, path in enumerate(args.reports, 1) for row in rows(path.read_bytes(), i)]
    schema.check(len({row["reportSha256"] for row in data}) == len(args.reports), "duplicate report")
    with args.output.open("x", encoding="utf-8", newline="") as output:
        fields = tuple(dict.fromkeys(key for row in data for key in row))
        writer = csv.DictWriter(output, fields, lineterminator="\n")
        writer.writeheader()
        writer.writerows(data)
    print(len(data), "windows,", sum(row["comparable"] for row in data), "in comparable pairs")


if __name__ == "__main__":
    main()
