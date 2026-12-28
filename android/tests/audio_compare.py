"""Crossover of two start thresholds on the same native Android debug APK.

Strictly retain the HP fixture, continuity, presentation, resource and host
gates. Also require complete PCM timing and fresh output pairs per window.
The media is synthetic, and the audio is silent. No handset is supported.
"""

import argparse
import json
import math
import re
from pathlib import Path

if __package__:
    from . import hp_compare as hp
else:
    import hp_compare as hp

DELAY = tuple(
    name + rank + "Ms"
    for name in ("av", "pcmQueue", "pcmDevice", "pcmTotal", "packetToCommit")
    for rank in ("P50", "P95", "P99")
)


def environment(args):
    target = hp.standard.Emulator(args.serial)
    client = hp.tablet.Tablet(args.serial, native=True)
    if client.run("emu", "avd", "name").splitlines()[0] != "HuNativeQA" or client.run("reverse", "--list"):
        raise ValueError("Requires the dedicated idle test emulator")
    api = int(target.shell("getprop", "ro.build.version.sdk"))
    abi = target.shell("getprop", "ro.product.cpu.abi")
    if api < 31 or abi not in ("x86_64", "arm64-v8a"):
        raise ValueError("Need a 64-bit API 31 or later test emulator")
    actual = [target.digest(client.package + suffix) for suffix in ("", ".test")]
    root = hp.ANDROID / "app/build/native/outputs/apk"
    if actual != [hp.digest(root / name) for name in hp.APKS]:
        raise ValueError("Installed native application or tests changed")
    return {
        "api": api,
        "abi": abi,
        "viewport": re.findall(r"\d+x\d+", target.shell("wm", "size"))[-1],
        "density": int(re.findall(r"\d+", target.shell("wm", "density"))[-1]),
        "nativeApk": actual[0],
        "instrumentation": actual[1],
        "media": hp.digest(hp.fixture(args.size)),
        "sender": hp.digest(hp.tablet.HERE / "hp_fixture.py"),
    }


def track_failures(points, requested):
    """Independent readback after playback starts. Keep the original clock gates."""
    problems = set()
    first = None
    reads = offsets = 0
    for point in points:
        if any(type(point.get(k)) is not int or point[k] < 0 for k in hp.tablet.TRACK_COUNTS):
            problems.add("track-missing")
            continue
        config = tuple(point[k] for k in hp.tablet.TRACK_CONFIG)
        rate, mode, capacity, buffer = config
        if first is None:
            first = config
        if (config != first or rate != 48000 or mode not in (0, 1, 2)
                or point["trackThresholdFrames"] != 48 * requested or not 48 * requested <= buffer <= capacity
                or point["trackChanges"] or point["trackUnavailable"]):
            problems.add("track-config")
        if (point["trackReads"] <= reads or point["headDeltaSamples"] <= offsets
                or point["headDeltaSkipped"]):
            problems.add("track-clock")
        reads, offsets = point["trackReads"], point["headDeltaSamples"]
        values = [point.get(k) for k in hp.tablet.TRACK_DELTAS]
        if (any(type(v) not in (int, float) or not math.isfinite(v) or abs(v) > 1500 for v in values)
                or values != sorted(values)):
            problems.add("track-distribution")
    return sorted(problems)


def assess(report, requested, size, windows, refresh, *, require_track=True):
    flags = hp.assess(report, size, windows, refresh)
    if (report.get("audioStartMs") != requested or report.get("senderReports") is not True
            or report.get("requireOutputTimestamps") is not True):
        flags.append("clock-input")
    for session in report.get("sessions", []):
        sample = session["android"]
        failures = hp.tablet.audio_start_failures(sample, session["fixture"], requested)
        if session.get("clockFailures") or failures:
            flags.append("clock-output")
        if require_track:
            flags.extend(track_failures(sample.get("windows", []), requested))
        for window in sample.get("windows", []):
            if any(not hp.number(window.get(key)) for key in DELAY):
                flags.append("delay-missing")
            if (window.get("audioBackend") not in ("MediaCodec", "FFmpeg")
                    or type(window.get("audioHardware")) is not bool
                    or type(window.get("hardware")) is not bool):
                flags.append("codec-missing")
    return sorted(set(flags))


def paired(rows):
    results = hp.paired(rows)
    for pair in results:
        if pair["flags"]:
            continue
        first = pair["firstRun"] - 1
        a, b = sorted(rows[first : first + 2], key=lambda row: row["variant"])
        stages = [row["report"]["sessions"][0]["android"]["windows"] for row in (a, b)]
        if any(
            x[k] != y[k]
            for x, y in zip(*stages, strict=True)
            for k in ("hardware", "audioHardware", "audioBackend")
        ):
            pair["flags"].append("codec-changed")
            del pair["windows"], pair["resources"]
            continue
        if any(
            x.get(k) != y.get(k)
            for x, y in zip(*stages, strict=True)
            for k in hp.tablet.TRACK_CONFIG
        ):
            pair["flags"].append("track-changed")
            del pair["windows"], pair["resources"]
            continue
        for result, x, y in zip(pair["windows"], *stages, strict=True):
            result["delay"] = hp.differences(x, y, DELAY)
    return results


def run(args):
    baseline = environment(args)
    order = hp.standard.schedule(args.seed, args.pairs)
    thresholds = {"A": 100, "B": args.start_ms}
    report = {
        "scope": "emulator-native-audio",
        "trackReadback": True,
        "environment": baseline,
        "order": order,
        "seed": args.seed,
        "startMs": thresholds,
        "refreshHz": args.refresh,
        "windows": args.windows,
        "size": args.size,
        "rows": [],
        "pairsBminusA": [],
        "complete": False,
        "allPairsComparable": False,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as file:

        def save():
            file.seek(0)
            file.write(json.dumps(report, indent=2, allow_nan=False) + "\n")
            file.truncate()
            file.flush()

        save()
        for variant in order:
            if environment(args) != baseline:
                raise ValueError("Application, sender or emulator changed before trial")
            start = thresholds[variant]
            # B selects the native APK in hp_compare. Both trials run on it.
            result = hp.measure(args, "B", audio_start_ms=start)
            flags = assess(result, start, args.size, args.windows, args.refresh)
            report["rows"].append({"variant": variant, "flags": flags, "report": result})
            save()
            print(variant, start, "ms", flags, flush=True)
            if environment(args) != baseline:
                raise ValueError("Trial changed the environment or left an active tunnel")
            report["pairsBminusA"] = paired(report["rows"])
            save()
        report["complete"] = True
        report["allPairsComparable"] = all(not item["flags"] for item in report["pairsBminusA"])
        save()
    return report["allPairsComparable"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", dest="serial", required=True)
    parser.add_argument("--refresh", required=True, type=int, choices=hp.standard.RATES)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--size", choices=(hp.CLIENT_REQUEST, "3840x2160"), default=hp.CLIENT_REQUEST)
    parser.add_argument("--start-ms", type=int, choices=(40, 60, 80), required=True)
    parser.add_argument("--seed", type=int, default=1226)
    parser.add_argument("--pairs", type=int, choices=range(1, 5), default=2)
    parser.add_argument("--windows", type=int, choices=range(2, 13), default=2)
    if not run(parser.parse_args()):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
