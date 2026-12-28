"""Crossover tests of two presentation variants on one pinned Android APK.

Only the offline, read-only observer and local encrypted fixture are used.
These results do not establish real Mac, handset or physical scanout timing.
"""

import argparse
import json
from pathlib import Path
from types import SimpleNamespace

if __package__:
    from . import hp_compare, lan_observe, lan_summary
else:
    import hp_compare
    import lan_observe
    import lan_summary

VARIANTS = ("baseline", "cadence", "parallel", "combined", "planes")
METRICS = (
    "surface_fps",
    "surface_medianMs",
    "surface_p95Ms",
    "surface_p99Ms",
    "surface_over50ms",
    "android_packetToCommitP50Ms",
    "android_packetToCommitP95Ms",
    "android_packetToCommitP99Ms",
    "android_firstMs",
    "android_decoderP95Ms",
    "android_drops",
    "android_referenceOnly",
    *(name + "_median" for name in hp_compare.RESOURCES),
)


def source_path(mode, size):
    path = hp_compare.fixture(size)
    return path.with_name(f"media-hevc444-{size}.bin") if mode == "hevc" else path


def assess(row, fixture, refresh):
    flags = []
    if not all(
        row.get(key) == 1
        for key in (
            "synthetic",
            "passed",
            "mappingsRemoved",
            "temporaryRemoved",
            "android_sampleVisible",
            "android_nativeSrtp",
            "android_encrypted",
            "android_streaming",
        )
    ):
        flags.append("session")
    hevc = row["mode"] == "hevc"
    width, height = map(int, row["size"].split("x"))
    geometry = (width, height, 4 if hevc else 1)
    if any(
        tuple(record.get(prefix + field) for field in ("width", "height", "stripes")) != geometry
        for record, prefix in ((fixture, ""), (row, "android_"))
    ):
        flags.append("raster")
    if (
        row.get("android_payloadType") != (100 if hevc else 123)
        or row.get("android_directLayer") != int(not hevc)
        or row.get("surface_layer") != ("main-window" if hevc else "surfaceview-blast")
    ):
        flags.append("path")
    if (
        any(
            row.get("android_" + field) != 0
            for field in (
                "rejected",
                "relayErrors",
                "audioErrors",
                "decoderErrors",
                "mediaThreads",
                "releaseErrors",
                "audioQueueDrops",
                "audioRestarts",
                "assemblyStalls",
                "assemblyMalformed",
                "lost",
            )
        )
        or fixture.get("offers") != 1
    ):
        flags.append("continuity")
    if any(
        not hp_compare.number(fixture.get(k)) or fixture[k] >= 25_000
        for k in ("peakFrameSendGapUs", "peakAudioSendGapUs")
    ):
        flags.append("source-jitter")
    if not row.get("surface_valid") or abs((row.get("surface_refreshHz") or 0) - refresh) > 0.6:
        flags.append("refresh")
    limits = hp_compare.LIMITS
    if (row.get("surface_fps") or 0) < limits["minSurfaceHz"] or row.get("surface_over50ms") != limits[
        "maxSurfaceOver50ms"
    ]:
        flags.append("presentation")
    if not all(hp_compare.number(row.get(k)) for k in METRICS):
        flags.append("missing-metric")
    if row.get("resources_partial") != 0 or any((row.get(k + "_n") or 0) < 2 for k in hp_compare.RESOURCES):
        flags.append("resources")
    if not hp_compare.number(row.get("hostCpuPct_max")) or row["hostCpuPct_max"] > 40:
        flags.append("host-load")
    return flags


def pair(a, b):
    blocked = sorted(set(a["flags"] + b["flags"]))
    if not blocked:
        if abs(a["hostCpuPct_median"] - b["hostCpuPct_median"]) > 5:
            blocked.append("load-imbalance")
        if any(
            a.get(field) != b.get(field)
            for field in (
                "appSha256",
                "observerSha256",
                "mode",
                "size",
                "requestedSeconds",
                "android_hardware",
                "android_lowLatency",
                "android_planarHevc",
                "surface_layer",
            )
        ):
            blocked.append("conditions")
    return {
        "runs": [a["run"], b["run"]],
        "flags": blocked,
        "changes": {} if blocked else hp_compare.differences(a, b, METRICS),
    }


def run(args):
    source = source_path(args.mode, args.size)
    order = hp_compare.standard.schedule(args.seed, args.pairs)
    device = lan_observe.Emulator(args.disposable_emulator)
    packages = device.verify()
    digest = hp_compare.digest(source)
    args.output.mkdir(parents=True, exist_ok=False)
    records, pairs = [], []
    summary = {
        "synthetic": True,
        "order": order,
        "seed": args.seed,
        "refreshHz": args.refresh,
        "mode": args.mode,
        "size": args.size,
        "sourceSha256": digest,
        "seconds": args.seconds,
        "a": args.a,
        "b": args.b,
        "rows": records,
        "pairsBminusA": pairs,
        "complete": False,
    }

    def save():
        (args.output / "summary.json").write_text(
            json.dumps(summary, allow_nan=False, indent=2) + "\n", encoding="utf-8"
        )

    save()
    for index, variant in enumerate(order, 1):
        if hp_compare.digest(source) != digest or device.verify() != packages:
            raise ValueError("Fixture or installed APK changed")
        selected = args.a if variant == "A" else args.b
        settings = SimpleNamespace(
            disposable_emulator=args.disposable_emulator,
            fixture=True,
            mode=args.mode,
            variant=selected,
            size=args.size,
            seconds=args.seconds,
            mismatch_pin=False,
            measure_surface=True,
            measure_process=True,
        )
        report = {k: getattr(settings, k) for k in ("mode", "variant", "size", "seconds")}
        report.update(synthetic=True, mismatchPin=False, passed=False)
        try:
            lan_observe.execute(settings, report)
        finally:
            raw = (json.dumps(report, indent=2, allow_nan=False) + "\n").encode()
            (args.output / f"run-{index}.json").write_bytes(raw)
        record = lan_summary.row(raw, index)
        fixture = report["fixtureStats"]
        flags = assess(record, fixture, args.refresh)
        if hp_compare.digest(source) != digest or device.verify() != packages or report["apk"] != packages:
            flags.append("changed-inputs")
        record.update(
            flags=flags,
            variantId=variant,
            peakFrameSendGapUs=fixture.get("peakFrameSendGapUs"),
            peakAudioSendGapUs=fixture.get("peakAudioSendGapUs"),
        )
        records.append(record)
        if index % 2 == 0:
            first, second = sorted(records[-2:], key=lambda r: r["variantId"])
            pairs.append(pair(first, second))
        print(
            index, selected, record["surface_fps"], record["android_packetToCommitP95Ms"], flags, flush=True
        )
        save()
        if "changed-inputs" in flags or not record["mappingsRemoved"] or not record["temporaryRemoved"]:
            raise ValueError("Stopped after invalid environment or cleanup")
    summary["complete"] = True
    summary["allPairsComparable"] = all(not item["flags"] for item in pairs)
    save()
    return all(row["passed"] for row in records)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--output", required=True, type=Path, help="New directory for reports")
    parser.add_argument("--mode", choices=("auto", "h264", "hevc"), required=True)
    parser.add_argument("--size", choices=("1920x1080", "3840x2160"), default="1920x1080")
    parser.add_argument("--a", choices=VARIANTS, default="baseline")
    parser.add_argument("--b", choices=VARIANTS, required=True)
    parser.add_argument("--seed", type=int, default=1226)
    parser.add_argument("--pairs", type=int, choices=range(1, 5), default=2)
    parser.add_argument("--refresh", type=int, choices=hp_compare.standard.RATES, required=True)
    parser.add_argument("--seconds", type=int, choices=range(5, 46), default=12, metavar="5..45")
    args = parser.parse_args()
    if args.a == args.b or args.mode != "hevc" and {args.a, args.b} != {"baseline", "cadence"}:
        parser.error("Choose different variants supported by the requested codec")
    if not run(args):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
