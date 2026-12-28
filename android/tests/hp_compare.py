"""Alternate v0.3.5 and native Android HP sessions on a dedicated offline AVD.

A and B receive the same generated H.264 access units and AAC-ELD silence.
A's frozen test APK always requests a 1920x1080 desktop. Issue that same
request from B. The local server can answer with a larger video raster,
which both clients must actually decode. This isolates media playback. A
real Mac's 4K negotiation is a separate test. Nothing is installed here.
--source-hz sets the cadence of the same encoded pictures. --refresh is
the independent panel rate checked from SurfaceFlinger in every window.
--native-panel-trial keeps the native APK fixed on both sides and only
changes B's Surface and View rate hints. It is not a release comparison.
"""

import argparse
import hashlib
import io
import json
import math
import re
from contextlib import ExitStack, redirect_stdout
from pathlib import Path
from tempfile import TemporaryDirectory

if __package__:
    from . import standard_compare as standard
    from . import tablet, udp_readback
else:
    import standard_compare as standard
    import tablet
    import udp_readback

ANDROID = Path(__file__).resolve().parents[1]


def limits_for(hz):
    """Keep the 60 Hz tolerances in absolute frames per second at higher rates."""
    if type(hz) is not int or hz not in standard.RATES:
        raise ValueError("Unknown source rate")
    return {"minCommitHz": hz - 2, "minSurfaceHz": hz - 5, "maxSurfaceOver50ms": 0, "requireContinuity": True}


LIMITS = limits_for(60)
CLIENT_REQUEST = "1920x1080"
APKS = ("debug/app-debug.apk", "androidTest/debug/app-debug-androidTest.apk")
RESOURCES = ("mainCpuPct", "totalPssKiB", "hostCpuPct", "hostGpuPct", "hostUsedVRAMMiB")
SURFACE = ("fps", "medianMs", "p95Ms", "p99Ms", "over50ms")
APPLICATION = ("commitsHz", "referenceOnlyDelta", "underrunsDelta", "audioFramesHz")
LEGACY_NATIVE = "legacy-native"
PANEL_TRIAL = "native-panel-vote"
RATE_METRICS = ("modeMilliHz", "appMilliHz", "surfaceVoteMilliHz", "surfaceVoteCount", "surfaceVoteErrors",
                "rateReads", "rateChanges")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def fixture(size):
    if size not in ("1920x1080", "3840x2160"):
        raise ValueError("Unsupported HP fixture size")
    suffix = "" if size == CLIENT_REQUEST else "-" + size
    return ANDROID / "app/build/generated/mediaFixtures" / f"media-full{suffix}.bin"


def environment(args):
    client = standard.Emulator(args.serial)
    app = tablet.Tablet(args.serial)
    if app.run("emu", "avd", "name").splitlines()[0] != "HuNativeQA" or app.run("reverse", "--list"):
        raise ValueError("Expected an isolated HuNativeQA emulator without existing test tunnels")
    abi = client.shell("getprop", "ro.product.cpu.abi")
    panel = getattr(args, "native_panel_trial", False)
    version = None if panel else re.search(
        r"Current WebView package.*?,\s*([\d.]+)", client.shell("dumpsys", "webviewupdate")
    )
    if (not panel and not version) or abi not in ("x86_64", "arm64-v8a", "armeabi-v7a"):
        raise ValueError("Cannot confirm the Android environment")
    api = int(client.shell("getprop", "ro.build.version.sdk"))
    if panel and api < 35:
        raise ValueError("Panel trial needs Android 15 or later")
    hashes = {}
    for variant, root in (("A", args.native if panel else args.legacy), ("B", args.native)):
        package = tablet.Tablet(args.serial, panel or variant == "B").package
        actual = [client.digest(package), client.digest(package + ".test")]
        if actual != [digest(root / name) for name in APKS]:
            raise ValueError(f"{variant} application or test APK changed")
        hashes[variant] = {"app": actual[0], "test": actual[1]}
    if any((hashes["A"][key] == hashes["B"][key]) != panel for key in ("app", "test")):
        raise ValueError("The application and test hashes do not match this type of trial")
    return {
        "api": api,
        "viewport": re.findall(r"\d+x\d+", client.shell("wm", "size"))[-1],
        "density": int(re.findall(r"\d+", client.shell("wm", "density"))[-1]),
        "abi": abi,
        "legacyWebView": version[1] if version else None,
        "apkSha256": hashes,
        "mediaSha256": digest(fixture(args.size)),
        "senderSha256": digest(tablet.HERE / "hp_fixture.py"),
    }


def measure(args, variant, *, audio_start_ms=None):
    if audio_start_ms is not None and (variant != "B" or audio_start_ms not in tablet.AUDIO_START_MS):
        raise ValueError("Native playback experiment only")
    panel = getattr(args, "native_panel_trial", False)
    app = tablet.Tablet(args.serial, panel or variant == "B")
    app.observe_process = True
    app.udp_readback = getattr(args, "socket_counters", False)
    with TemporaryDirectory() as work, ExitStack() as cleanup:
        log = tablet.MediaLog(
            Path(work) / "trial.json",
            limits=limits_for(getattr(args, "source_hz", 60)),
            video_hz=getattr(args, "source_hz", 60),
            panel_vote=panel and variant == "B",
            windows=args.windows,
            fresh_cycles=1,
            size=args.size,
            stripes=1,
            video_burst_us=getattr(args, "video_burst_us", 0),
            sender_reports=audio_start_ms is not None,
            require_timestamps=audio_start_ms is not None,
            audio_start_ms=audio_start_ms,
        )
        server = tablet.fixture(cleanup, "hp", log)
        app.map(cleanup, 15910, server["port"])
        app.map(cleanup, 15911, server["bridge"])
        # The frozen legacy instrument does not implement huHpSize.
        # Match that control request, then verify both answers independently.
        log.size = CLIENT_REQUEST
        app.run("shell", "am", "force-stop", app.package)
        failed = False
        try:
            with redirect_stdout(io.StringIO()):
                app.media(log, 1, measure_surface=True, measure_udp=True)
        except RuntimeError:
            # Preserve failed and partial diagnostics. Only an expected
            # instrumentation/performance failure can continue to the pair.
            failed = True
            if not log.path.is_file():
                raise
        finally:
            app.run("shell", "am", "force-stop", app.package)
        result = json.loads(log.path.read_bytes())
        if failed == (result.get("passed") is True):
            raise RuntimeError("Unexpected HP instrumentation status")
        return result


def number(value):
    return type(value) in (float, int) and math.isfinite(value) and value >= 0


def panel_vote(scope, variant):
    if scope == PANEL_TRIAL:
        return variant == "B"
    if scope == LEGACY_NATIVE and variant == "B":
        return False
    return None


def rate_failures(windows, refresh, vote):
    """Read back direct-layer hints independently of the measured presentation rate."""
    previous = 0
    for window in windows:
        if vote is None:
            if window.get("panelVote") is True:
                return ["unexpected-panel-vote"]
            continue
        if window.get("panelVote") is not vote or any(type(window.get(k)) is not int for k in RATE_METRICS):
            return ["rate-readback"]
        expected = refresh * 1_000 if vote else 60_000
        if (
            window["surfaceVoteCount"] != 1 or window["surfaceVoteErrors"] or window["rateChanges"]
            or abs(window["surfaceVoteMilliHz"] - expected) > 600
            or abs(window["modeMilliHz"] - refresh * 1_000) > 600
            or not 0 < window["appMilliHz"] <= window["modeMilliHz"] + 600
            or window["rateReads"] <= previous
        ):
            return ["rate-config"]
        previous = window["rateReads"]
    return []


def assess(report, size, windows, refresh, video_burst_us=0, source_hz=None, *, vote=None, sockets=False):
    """A failed threshold invalidates the run. Do not pool away a bad window."""
    # Before the fixture clock was exported the only supported cadence was 60 Hz.
    hz = 60 if source_hz is None else source_hz
    limits = limits_for(hz)
    flags = []
    if hz > refresh:
        flags.append("refresh-source")
    if not report.get("complete") or report.get("functionalPassed") is not True:
        flags.append("functional")
    sessions = report.get("sessions", [])
    if len(sessions) != 1:
        return [*flags, "session-count"]
    session = sessions[0]
    source, app = session["fixture"], session["android"]
    if (
        session.get("auditFailures")
        or tablet.audit_failures(app, source, windows)
        or report.get("freshProcess") is not True
        or report.get("requestedCycles") != 1
    ):
        flags.append("audit")
    if (
        report.get("performanceLimits") != limits
        or report.get("performancePassed") is not True
        or report.get("passed") is not True
        or tablet.performance_failures(sessions, limits, report.get("vmUdpRcvbufErrorsDelta"))
    ):
        flags.append("performance")
    geometry = (*map(int, size.split("x")), 1)
    if any(
        (row.get("width"), row.get("height"), row.get("stripes")) != geometry
        for row in [source, *app.get("windows", [])]
    ):
        flags.append("raster")
    if (
        source.get("videoBurstUs", 0) != video_burst_us
        or video_burst_us and (
            not number(source.get("videoBurstGroups"))
            or not number(source.get("frames"))
            or source["videoBurstGroups"] <= source["frames"]
        )
    ):
        flags.append("source-burst")
    if source.get("requestedStripes") != [1]:
        flags.append("offer")
    if source_hz is not None or "videoHz" in source or "videoClockHz" in source:
        clock = 24_000 if report.get("senderReports") is True else 90_000
        if type(source.get("videoHz")) is not int or source["videoHz"] != hz:
            flags.append("source-rate")
        if type(source.get("videoClockHz")) is not int or source["videoClockHz"] != clock:
            flags.append("source-clock")
    if any(
        not number(source.get(key)) or source[key] >= threshold
        for key, threshold in (("peakFrameSendGapUs", 1_500_000 / hz), ("peakAudioSendGapUs", 25_000))
    ):
        flags.append("source-jitter")
    if any(app.get("resources", {}).get(key) != 0 for key in ("codecErrors", "trackErrors", "finalUnderruns")):
        flags.append("decoder-or-audio")
    flags.extend(rate_failures(app.get("windows", []), refresh, vote))
    for window in app.get("windows", []):
        surface = window.get("surface", {})
        if not number(surface.get("refreshHz")) or abs(surface["refreshHz"] - refresh) > 0.6:
            flags.append("refresh")
        if window.get("renderer") != "SurfaceView" or surface.get("layer") != "surfaceview-blast":
            flags.append("producer")
        if window.get("underrunsDelta") != 0:
            flags.append("audio-underruns")
        if any(not number(surface.get(k)) for k in SURFACE) or any(not number(window.get(k)) for k in APPLICATION):
            flags.append("missing-window-metric")
    resources = report.get("resourceRuns", [])
    if len(resources) != 1:
        flags.append("resources")
    else:
        sample = resources[0]
        if sockets:
            flags.extend(udp_readback.issues(sample.get("socketCounters", {})))
        elif "socketCounters" in sample:
            flags.append("unexpected-udp-readback")
        metrics = sample.get("measures", {})
        if sample.get("partial") is not False or any(
            not number(metrics.get(key, {}).get("median"))
            or not number(metrics[key].get("max"))
            or not number(metrics[key].get("n"))
            or metrics[key]["n"] < 2
            for key in RESOURCES
        ):
            flags.append("resources")
        peak = metrics.get("hostCpuPct", {}).get("max")
        if not number(peak) or peak > 40:
            flags.append("host-cpu")
    return sorted(set(flags))


def differences(a, b, keys):
    return {key: round(b[key] - a[key], 3) for key in keys if number(a.get(key)) and number(b.get(key))}


def paired(rows):
    """Report signed B-minus-A deltas only for complete, comparable pairs."""
    pairs = []
    for index in range(0, len(rows) - 1, 2):
        a, b = sorted(rows[index : index + 2], key=lambda row: row["variant"])
        if a["variant"] != "A" or b["variant"] != "B":
            raise ValueError("Unpaired HP trials")
        flags = sorted(set(a["flags"] + b["flags"]))
        item = {"firstRun": index + 1, "flags": flags}
        pairs.append(item)
        if flags:
            continue
        windows = []
        metrics = []
        for row in (a, b):
            sample = row["report"]
            windows.append(sample["sessions"][0]["android"]["windows"])
            measures = sample["resourceRuns"][0]["measures"]
            metrics.append({k: measures[k]["median"] for k in RESOURCES})
        if abs(metrics[0]["hostCpuPct"] - metrics[1]["hostCpuPct"]) > 5:
            flags.append("load-imbalance")
            continue
        item["resources"] = differences(*metrics, RESOURCES)
        item["windows"] = [
            {
                "surface": differences(x["surface"], y["surface"], SURFACE),
                "application": differences(x, y, APPLICATION),
            }
            for x, y in zip(*windows, strict=True)
        ]
    return pairs


def run(args):
    hz = getattr(args, "source_hz", 60)
    limits_for(hz)
    if hz > args.refresh or getattr(args, "video_burst_us", 0) * hz >= 1_000_000:
        raise ValueError("The source rate must fit the display and the packet groups must fit one frame")
    scope = PANEL_TRIAL if getattr(args, "native_panel_trial", False) else LEGACY_NATIVE
    if scope == PANEL_TRIAL and args.refresh <= 60:
        raise ValueError("The panel experiment needs a display mode above 60 Hz")
    baseline = environment(args)
    order = standard.schedule(args.seed, args.pairs)
    report = {
        "scope": scope,
        "socketReadback": getattr(args, "socket_counters", False),
        "environment": baseline,
        "order": order,
        "seed": args.seed,
        "requested": CLIENT_REQUEST,
        "fixture": args.size,
        "refreshHz": args.refresh,
        "sourceHz": hz,
        "windows": args.windows,
        "videoBurstUs": getattr(args, "video_burst_us", 0),
        "rows": [],
        "pairsBminusA": [],
        "complete": False,
        "allPairsComparable": False,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as file:

        def write():
            file.seek(0)
            file.write(json.dumps(report, allow_nan=False, indent=2) + "\n")
            file.truncate()
            file.flush()

        write()
        for variant in order:
            if environment(args) != baseline:
                raise ValueError("HP environment changed")
            result = measure(args, variant)
            flags = assess(result, args.size, args.windows, args.refresh, report["videoBurstUs"], hz,
                           vote=panel_vote(scope, variant), sockets=report["socketReadback"])
            report["rows"].append({"variant": variant, "flags": flags, "report": result})
            write()
            print(variant, "flags", flags, flush=True)
            if environment(args) != baseline:
                raise ValueError("HP environment changed or a tunnel was not released")
            report["pairsBminusA"] = paired(report["rows"])
            write()
        report["complete"] = True
        report["allPairsComparable"] = all(not row["flags"] for row in report["pairsBminusA"])
        write()
    return report["allPairsComparable"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True, dest="serial")
    parser.add_argument("--legacy", type=Path, default=ANDROID / ".qa/baseline/android/app/build/outputs/apk")
    parser.add_argument("--native", type=Path, default=ANDROID / "app/build/native/outputs/apk")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--refresh", type=int, required=True, choices=standard.RATES)
    parser.add_argument("--socket-counters", action="store_true",
                        help="Diagnostic only. Sample owned audio/video receive queues and kernel drops")
    parser.add_argument("--native-panel-trial", action="store_true",
                        help="Diagnostic only. Same native APK, B requests the active panel rate")
    parser.add_argument("--source-hz", type=int, choices=standard.RATES, default=60,
                        help="Replay the same encoded pictures at this rate, up to --refresh")
    parser.add_argument("--video-burst-us", type=int, choices=range(12001), default=0, metavar="0..12000",
                        help="Diagnostic single-stream group pacing before each original frame deadline")
    parser.add_argument("--seed", type=int, default=1226)
    parser.add_argument("--pairs", type=int, choices=range(1, 5), default=2)
    parser.add_argument("--windows", type=int, choices=range(2, 13), default=2)
    parser.add_argument("--size", choices=(CLIENT_REQUEST, "3840x2160"), default=CLIENT_REQUEST)
    if not run(parser.parse_args()):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
