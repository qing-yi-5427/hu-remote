"""Codec preflight and explicit/automatic choices on a private Windows desktop.

Requires two directories with the same native QA executable and different DLLs,
one with AAC only and one with AAC plus HEVC. No account or LAN target is used.
"""

import argparse
import hashlib
import json
import os
import select
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

from lan import ROOT
from process_tree import run
from submissions import report
from windows_ab import write


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def checks(log):
    return [
        x.removeprefix("HU:DECODER_CHECK:")
        for x in log.read_text(encoding="utf8", errors="replace").splitlines()
        if x.startswith("HU:DECODER_CHECK:")
    ]


def negative(exe, path):
    # Reject disabled hardware + missing HEVC exports before opening *any*
    # TCP connection. Keep a listener open for the entire child lifetime.
    path.mkdir()
    trace = path / "process.log"
    with socket.socket() as listener, tempfile.TemporaryDirectory(prefix="hu-codec-") as temp:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        command = [
            str(exe),
            "--studio",
            "--session",
            "highperf",
            "--codec",
            "hevc",
            "--host",
            "127.0.0.1",
            "--port",
            str(listener.getsockname()[1]),
            "--native-gpu",
            "0",
            "--clipboard",
            "0",
            "--view-only",
            "1",
            "--login-report",
            "1",
            "--credentials-stdin",
            "1",
            "--autostart",
            "1",
        ]
        result, rows = run(
            command,
            dict(
                os.environ,
                LOCALAPPDATA=temp,
                HU_QA_NATIVE_OUTPUT=str(path),
                HU_QA_NATIVE_SECONDS="12",
            ),
            json.dumps({"username": "fixture", "password": "fixture-pass"}).encode(),
            15,
            trace,
            lambda events, t: any(name == "MANUAL" for name, _ in events),
        )
        contacted = bool(select.select([listener], [], [], 0)[0])
    problems = []
    if contacted or [x for x, _ in result["events"]] != ["WINDOW", "MANUAL"]:
        problems.append("unsupported hardware or DLL caused a network attempt or retry")
    if (
        checks(trace) != ["Software"]
        or trace.read_bytes().splitlines().count(b"HU:DECODER:Unavailable") != 1
    ):
        problems.append("unsupported explicit HEVC was not rejected by the software probe")
    if not result["requested"] or any(
        result[k] for k in ("code", "timed_out", "worker_failed", "forced", "children_left")
    ):
        problems.append("unverified shutdown")
    if not any(row.get("web_runtime") == 0 for row in rows) or any(
        row.get("web_runtime") or row.get("nvdec") for row in rows
    ):
        problems.append("uncertain or unexpected runtime")
    summary = {**result, "contacted": contacted, "checks": checks(trace), "errors": problems}
    write(path / "result.json", summary)
    return summary


def positive(exe, path, seconds, mode, options, expected):
    command = [
        sys.executable,
        "-B",
        str(ROOT / "qa/native/windows_ab.py"),
        "--build",
        "native",
        "--exe",
        str(exe),
        "--mode",
        mode,
        "--seconds",
        str(seconds),
        "--output",
        str(path),
        *options,
    ]
    result = subprocess.run(command, cwd=ROOT, check=False)
    if not (path / "result.json").exists():
        return {"errors": ["missing run result"]}
    summary = json.loads((path / "result.json").read_text(encoding="utf8"))
    problems = summary["errors"]
    if result.returncode:
        problems.append("nonzero fixture exit")
    actual = checks(path / "process.log")
    if actual != expected:
        problems.append(f"unexpected probes {actual!r}, expected {expected!r}")
    if not problems:
        value = report(path)
        problems.extend(value["errors"])
        if mode == "hevc":
            backend = "ffmpeg-hevc444-d3d11" if "Software" in expected else "nvdec-d3d11"
            if value["backends"] != [backend]:
                problems.append("unexpected HEVC backend")
        summary.update(
            {
                k: value[k]
                for k in (
                    "unique",
                    "missing",
                    "invalid",
                    "reversed",
                    "acks",
                    "media_sha256",
                    "launch_to_submit_ms",
                )
            }
        )
    summary["checks"] = actual
    return summary


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--aac", required=True, type=Path, help="QA exe with only the AAC DLL")
    ap.add_argument("--compat", required=True, type=Path, help="same exe with AAC + HEVC DLL")
    ap.add_argument("--hardware-hevc", required=True, choices=("yes", "no"))
    ap.add_argument("--seconds", default=5, type=int)
    ap.add_argument("--output", type=Path, required=True)
    args = ap.parse_args()
    aac, compat = [exe.resolve(strict=True) for exe in (args.aac, args.compat)]
    if not 3 <= args.seconds <= 60 or digest(aac) != digest(compat):
        ap.error("use the same QA executable for 3–60 seconds per case")
    dlls = {
        name: digest(exe.with_name("hu-avcodec-aac.dll"))
        for name, exe in (("aac", aac), ("compat", compat))
    }
    if dlls["aac"] == dlls["compat"]:
        ap.error("use different DLLs")
    if "HU_REMOTE_DISABLE_NVDEC" in os.environ:
        ap.error("the parent must allow native capability discovery")
    out = args.output.resolve()
    out.mkdir(parents=True)
    auto = "hevc" if args.hardware_hevc == "yes" else "h264"
    runs = {"unavailable": negative(aac, out / "unavailable")}
    for name, exe, mode, options, expected in [
        ("avc", aac, "h264", [], []),
        ("explicit", compat, "hevc", [], ["Hardware"] + ([] if auto == "hevc" else ["Software"])),
        ("software", compat, "hevc", ["--no-nvdec"], ["Software"]),
        ("auto", compat, auto, ["--auto-codec"], ["Hardware"]),
        ("auto-disabled", compat, "h264", ["--auto-codec", "--no-nvdec"], []),
        (
            "avc-to-auto",
            compat,
            auto,
            ["--interactive", "--initial-codec", "h264", "--auto-codec"],
            ["Hardware"],
        ),
        ("hevc-to-avc", compat, "h264", ["--interactive", "--initial-codec", "hevc"], []),
        (
            "avc-to-hevc-disabled",
            compat,
            "hevc",
            ["--interactive", "--initial-codec", "h264", "--no-nvdec"],
            ["Software"],
        ),
    ]:
        runs[name] = positive(exe, out / name, args.seconds, mode, options, expected)
    write(out / "report.json", {"exe_sha256": digest(aac), "dll_sha256": dlls, "runs": runs})
    print(json.dumps({k: r["errors"] for k, r in runs.items()}))
    return int(any(r["errors"] for r in runs.values()))


if __name__ == "__main__":
    raise SystemExit(main())
