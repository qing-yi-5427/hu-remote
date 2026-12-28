"""Read-only, pinned Mac comparison on Windows private desktops.

Time the same post-Present hook on both QA executables. A five-second
CoreGraphics sample is bracketed by the host clock in each live session.
Only compare working intervals between the first and last submissions.
Never infer source losses or end-to-end latency from sparse updates.
"""

import argparse
import hashlib
import itertools
import json
import logging
import math
import os
import statistics
import struct
import subprocess
import sys
import time
from pathlib import Path

import host_pin
import mac_modes
from lan_present import presentation
from paired import ORDER, RESOURCE
from submissions import quantiles

NS = 1_000_000_000
HERE = Path(__file__).resolve().parent
SCHEDULE = (
    "source",
    "mode",
    "seconds",
    "requested_size",
    "theme",
    "language",
    "driver_enabled",
    "initial_codec",
    "requested_codec",
    "keep_awake",
    "discovery_hint_provided",
    "separate_sampler",
)
COUNTERS = (
    "decoded",
    "silent",
    "underflows",
    "dropped",
    "errors",
    "decode_errors",
    "queue_drops",
    "concealed",
    "unavailable",
)


def read(path):
    return json.loads(path.read_text(encoding="utf8"))


def save(path, data):
    with path.open("x", encoding="utf8", newline="\n") as stream:
        json.dump(data, stream, indent=2, allow_nan=False)
        stream.write("\n")


def resource_window(rows, start, end):
    groups = {key: [] for key in RESOURCE}
    for earlier, later in itertools.pairwise(rows):
        a, b = earlier["sampled_ns"], later["sampled_ns"]
        if b <= a:
            raise ValueError("resource clock did not advance")
        if start <= a < b <= end:
            for name, values in groups.items():
                if name in later:
                    value = later[name]
                    if not math.isfinite(value):
                        raise ValueError("non-finite resource value")
                    values.append(value)
    return {
        key: dict(quantiles(v), mean=round(statistics.mean(v), 5)) if v else {}
        for key, v in groups.items()
    }


def display_signature(report):
    if (
        report.get("samples") != 51
        or report["inactive_samples"]
        or report["unknown_refresh"]
        or len(report["modes"]) != 1
    ):
        return None
    mode = report["modes"][0]
    displays = sorted(tuple(row[k] for k in mac_modes.KEYS) for row in mode["displays"].values())
    if not any((w, h) == (3840, 2160) and hz > 0 for _, _, w, h, hz in displays):
        return None
    return mode["online"], displays


def native_summary(path, mode, lease, errors):
    data = read(path / "window.json") if (path / "window.json").exists() else {}
    samples = data.get("samples") or [{}]
    video = samples[-1].get("video", {})
    audio = samples[-1].get("audio", {})
    active = [s["video"] for s in samples if s.get("video", {}).get("commits")]
    if (
        not data.get("first_ready_ms")
        or data.get("ended")
        or data.get("retries")
        or not video.get("commits")
        or not active
        or any(
            v.get("backend") != "nvdec-d3d11"
            or v.get("stripes") != 4
            or v.get("pixels") != [3840, 2160]
            or str(v.get("codec")).lower() != mode
            for v in active
        )
    ):
        errors.append("incomplete or changed native media path")
    if (
        not audio.get("decoded")
        or not audio.get("silent")
        or any(s.get("audio", {}).get(k) for s in samples for k in COUNTERS[2:])
    ):
        errors.append("native silent audio continuity")
    if lease and (
        samples[-1].get("awake") != "active" or any(s.get("awake") == "failed" for s in samples)
    ):
        errors.append("native display lease")
    return {
        "first_ready_ms": data.get("first_ready_ms"),
        "video": {k: video.get(k) for k in ("backend", "pixels", "codec", "stripes", "commits")},
        "audio": {k: audio.get(k) for k in COUNTERS},
    }


def run_summary(path):
    data = read(path / "result.json")
    errors = list(data["errors"])
    if data["source"] != "LAN":
        raise ValueError("requires LAN sessions")
    launch, hz = data["started_ns"], data["qpc_hz"]
    record = path / "present.bin"
    rows = list(struct.iter_unpack("<5q", record.read_bytes())) if record.exists() else []
    result = presentation(rows, hz, launch)
    first, last = tuple(rows[i][0] * NS // hz for i in (0, -1)) if rows else (launch, launch)
    probe = read(path / "displays.json") if (path / "displays.json").is_file() else {}
    report = probe.get("report", {})
    if not (first < probe.get("begin_ns", 0) < probe.get("end_ns", 0) < last):
        errors.append("CoreGraphics probe outside submission window")
    if not data["requested"] or last - first < (data["seconds"] - 10) * NS:
        errors.append("short media session")
    if not rows or not all(all(row[1:]) for row in rows):
        errors.append("incomplete stripe tokens")
    resources = resource_window(read(path / "resources.json"), first + 3 * NS, last - NS)
    native = None
    if data["build"] == "native":
        native = native_summary(path, data["mode"], data["keep_awake"], errors)
    return {
        "build": data["build"],
        "sha256": data["sha256"],
        "probe": data["probe"],
        "schedule": {k: data[k] for k in SCHEDULE},
        "errors": errors,
        "capture_ns": [launch, last],
        "live_observation_ms": [(probe[k] - first) / 1e6 for k in ("begin_ns", "end_ns")]
        if report
        else None,
        "span_s": (last - first) / NS,
        "display": report,
        "presentation": result,
        "browser_mute_requested": data["browser_mute_requested"],
        "native": native,
        "steady_resources": resources,
    }


def compare(runs):
    if len(runs) != 4:
        raise ValueError("expected four sessions")
    errors = []
    end = 0
    for i, (row, build) in enumerate(zip(runs, ORDER, strict=True)):
        tag = f"session {i + 1} "
        errors.extend(tag + e for e in row["errors"])
        start, last = row["capture_ns"]
        if not end < start < last or row["build"] != build:
            errors.append(tag + "out of order or overlapping")
        end = last
        settings = row["schedule"]
        if (
            settings != runs[0]["schedule"]
            or settings["requested_size"] != "3840x2160"
            or not settings["driver_enabled"]
            or settings["mode"] not in ("h264", "hevc")
            or settings["mode"] != settings["initial_codec"]
            or settings["mode"] != settings["requested_codec"]
            or row["browser_mute_requested"] != (build == "reference")
        ):
            errors.append(tag + "unexpected session settings")
        if display_signature(row["display"]) is None:
            errors.append(tag + "no stable active 4K display with known refresh")
        elif display_signature(row["display"]) != display_signature(runs[0]["display"]):
            errors.append(tag + "display mode changed")
        if (
            row["probe"].get("qa_environment") != {}
            or row["probe"].get("disable_nvdec_set") is not False
        ):
            errors.append(tag + "non-default QA flags")
        for key in RESOURCE:
            r = row["steady_resources"][key]
            if r.get("n", 0) < 2:
                errors.append(tag + "missing samples for " + key)
            elif key in ("web_runtime", "nvdec"):
                expected = int(key == "nvdec" or build == "reference")
                if r["min"] != expected or r["max"] != expected:
                    errors.append(tag + "unexpected " + key)
    for i, j in ((0, 3), (1, 2)):
        if any(runs[i][k] != runs[j][k] for k in ("sha256", "probe")):
            errors.append("binary or decoder changed within " + ORDER[i])
    if runs[0]["sha256"] == runs[1]["sha256"]:
        errors.append("same binary in both arms")
    return {
        "order": ORDER,
        "errors": errors,
        "runs": [{k: v for k, v in r.items() if k != "capture_ns"} for r in runs],
        "limits": [
            "Different live Mac sessions. Pixels, encoded frames and network load can differ.",
            "No source frame count, packet loss estimate, optical latency or scanout measurement.",
            "Resources cover intervals from first submission +3 s through final submission -1 s.",
            "The display observation spans five seconds only. It does not identify the captured display.",
            "Only the native client provides decoder identity and audio continuity telemetry.",
        ],
    }


def capture(args, build, path, env):
    from paramiko import SSHException

    exe = getattr(args, build).resolve(strict=True)
    argv = [
        sys.executable,
        "-X",
        "utf8",
        "-B",
        str(HERE / "windows_ab.py"),
        "--build",
        build,
        "--exe",
        str(exe),
        "--host",
        args.host,
        "--account",
        str(args.account),
        "--discovery-ip",
        args.discovery_ip,
        "--mode",
        args.mode,
        "--seconds",
        str(args.seconds),
        "--output",
        str(path),
    ]
    if args.keep_awake:
        argv.append("--keep-awake")
    with subprocess.Popen(
        argv, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    ) as child:
        record = path / "present.bin"
        while child.poll() is None:
            if record.exists() and record.stat().st_size >= 40:
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    begin = time.perf_counter_ns()
                    try:
                        modes = mac_modes.read(args.host, args.discovery_ip, args.account)
                    except (
                        OSError,
                        ValueError,
                        TypeError,
                        KeyError,
                        EOFError,
                        SSHException,
                        argparse.ArgumentTypeError,
                    ) as e:
                        # Do not copy account paths, host names or authentication details.
                        save(path / "probe-error.json", {"error": type(e).__name__})
                    else:
                        save(
                            path / "displays.json",
                            {
                                "report": modes,
                                "begin_ns": begin,
                                "end_ns": time.perf_counter_ns(),
                            },
                        )
                break
            time.sleep(0.1)
        code = child.wait()
    if not (path / "result.json").exists():
        raise RuntimeError(f"client runner failed to finish with status {code}")
    status = read(path / "result.json")
    if code or status["errors"] or not (path / "displays.json").exists():
        raise RuntimeError("inspect the failed session locally before starting another connection")
    return run_summary(path)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--output", type=Path, required=True, help="new directory for the four runs")
    ap.add_argument(
        "--report-only", action="store_true", help="read four existing runs, no network"
    )
    ap.add_argument("--host")
    ap.add_argument("--discovery-ip", type=host_pin.discovery_ip)
    ap.add_argument("--account", type=Path)
    ap.add_argument("--native", type=Path)
    ap.add_argument(
        "--reference",
        type=Path,
        default=HERE.parents[1] / ".work/reference/hu-remote.exe",
    )
    ap.add_argument("--keep-awake", action="store_true")
    ap.add_argument("--mode", choices=("h264", "hevc"), default="hevc")
    ap.add_argument("--seconds", type=int, default=60)
    args = ap.parse_args()
    paths = [args.output / str(i + 1) for i in range(4)]
    if args.report_only:
        result = compare([run_summary(p) for p in paths])
        print(json.dumps(result, allow_nan=False))
        return int(bool(result["errors"]))
    if not (args.host and args.account and args.discovery_ip and args.native):
        ap.error("provide pinned --host, --discovery-ip, --account and --native for a live run")
    host_pin.check_hint(ap, args.host, args.discovery_ip)
    if not 30 <= args.seconds <= 600:
        ap.error("use 30 to 600 seconds per session")
    logging.getLogger("paramiko").setLevel(logging.CRITICAL)
    import paramiko  # noqa: F401 -- fail before opening a session if unavailable

    host_pin.pinned_key(args.host, 5900)
    host_pin.pinned_key(args.host, 22, ssh=True)
    if not args.account.is_file():
        ap.error("missing account file")
    ids = set()
    for path in (args.reference, args.native):
        blob = path.read_bytes()
        if b"HU_QA_PRESENT_LOG" not in blob:
            ap.error("use instrumented clients with the matching QA submission hook")
        ids.add(hashlib.sha256(blob).hexdigest())
    if len(ids) != 2:
        ap.error("the two clients must be different")
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith("HU_QA_") and k != "HU_REMOTE_DISABLE_NVDEC"
    }
    args.output.mkdir(parents=True, exist_ok=False)
    runs = []
    for i, (build, path) in enumerate(zip(ORDER, paths, strict=True)):
        print("Starting session", i + 1, build, flush=True)
        runs.append(capture(args, build, path, env))
        print("Session observations", runs[-1]["errors"], flush=True)
        if i != 3:
            time.sleep(8)
    result = compare(runs)
    save(args.output / "summary.json", result)
    print(json.dumps(result["errors"]))
    return int(bool(result["errors"]))


if __name__ == "__main__":
    raise SystemExit(main())
