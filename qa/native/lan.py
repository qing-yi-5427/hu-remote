"""Read-only Mac probe on a private Win32 desktop.

Requires Python 3.11+ and pywin32. Pin the server in the normal client first.
Provide a two-line UTF-8 credentials file outside the repository. No account
data is passed on argv, copied to disk or included in the result.
"""

from __future__ import annotations

import argparse
import hashlib
import itertools
import json
import math
import msvcrt
import os
import shutil
import socket
import statistics
import subprocess
import tempfile
import time
import uuid
from contextlib import closing
from pathlib import Path

import pywintypes
import win32event
import win32pdh as pdh
import win32process as process
import win32service

ROOT = Path(__file__).resolve().parents[2]
MIB = 1024 * 1024


def summary(samples):
    if not samples:
        return None
    ordered = sorted(samples)
    result = {
        f"p{n}": round(ordered[math.ceil(len(ordered) * n / 100) - 1], 4) for n in (50, 95, 99)
    }
    return dict(n=len(samples), mean=round(statistics.mean(samples), 4), **result)


class Sampler:
    def __init__(self, handle, pid):
        self.handle = handle
        self.pid = pid
        self.gpu = {}
        self.q = pdh.OpenQuery()
        try:
            for label, path in {
                "engine": r"\GPU Engine(*)\Utilization Percentage",
                "vram": r"\GPU Process Memory(*)\Dedicated Usage",
                "shared": r"\GPU Process Memory(*)\Shared Usage",
            }.items():
                self.gpu[label] = pdh.AddEnglishCounter(self.q, path)
            pdh.CollectQueryData(self.q)
        except pywintypes.error:
            self.gpu.clear()
        self.previous = self.times()
        self.start = self.previous[0]

    def times(self):
        cpu = process.GetProcessTimes(self.handle)
        return time.monotonic(), (cpu["KernelTime"] + cpu["UserTime"]) / 1e7

    def read(self):
        now, cpu = self.times()
        before, old = self.previous
        self.previous = now, cpu
        mem = process.GetProcessMemoryInfo(self.handle)
        values = {
            "elapsed_s": now - self.start,
            "cpu_cores": (cpu - old) / max(0.000001, now - before),
            "working_set_mib": mem["WorkingSetSize"] / MIB,
            "private_mib": mem["PagefileUsage"] / MIB,
        }
        try:
            pdh.CollectQueryData(self.q)
            for label, counter in self.gpu.items():
                raw = pdh.GetFormattedCounterArray(counter, pdh.PDH_FMT_DOUBLE)
                data = [(key, v) for key, v in raw.items() if key.startswith(f"pid_{self.pid}_")]
                if not data:
                    continue
                if label != "engine":
                    values[label + "_mib"] = sum(v for _, v in data) / MIB
                else:
                    for key, v in data:
                        name = "gpu_" + key.split("_engtype_")[-1] + "_pct"
                        values[name] = max(values.get(name, 0), v)
        except pywintypes.error:
            pass  # A missing counter never counts as a zero measurement.
        try:
            modules = [
                Path(process.GetModuleFileNameEx(self.handle, h)).name.lower()
                for h in process.EnumProcessModules(self.handle)
            ]
            values["web_runtime"] = int(
                any(
                    "webview" in name
                    or name in {"msedge.dll", "libcef.dll", "chakra.dll", "node.dll", "v8.dll"}
                    for name in modules
                )
            )
            values["nvdec"] = int("nvcuvid.dll" in modules)
            values["native_aac"] = int("hu-avcodec-aac.dll" in modules)
        except pywintypes.error:
            pass
        return {k: round(v, 5) for k, v in values.items()}

    def close(self):
        pdh.CloseQuery(self.q)


def private_run(argv, env, credentials, timeout, logfile, sample=True):
    """Run only the probe in a new desktop, no switch or focus changes."""
    name = "HuProbe_" + uuid.uuid4().hex
    desktop = win32service.CreateDesktop(name, 0, 0x1FF, None)
    try:
        rd, wr = os.pipe()
        try:
            with logfile.open("wb") as log:
                start = process.STARTUPINFO()
                start.lpDesktop = name
                start.dwFlags = 0x100  # STARTF_USESTDHANDLES
                start.hStdInput = msvcrt.get_osfhandle(rd)
                start.hStdOutput = start.hStdError = msvcrt.get_osfhandle(log.fileno())
                os.set_inheritable(rd, True)
                os.set_inheritable(log.fileno(), True)
                ph, th, pid, _ = process.CreateProcess(
                    str(argv[0]),
                    subprocess.list2cmdline(argv),
                    None,
                    None,
                    True,
                    0x08000000,
                    dict(env, HU_QA_PRIVATE_DESKTOP=name),
                    str(ROOT),
                    start,
                )
                th.Close()
        finally:
            os.close(rd)
        with closing_handle(ph), os.fdopen(wr, "wb") as writer:
            try:
                writer.write(credentials)
                writer.close()
                deadline = time.monotonic() + timeout
                if not sample:
                    if (
                        win32event.WaitForSingleObject(ph, int(timeout * 1000))
                        == win32event.WAIT_TIMEOUT
                    ):
                        raise TimeoutError("probe deadline exceeded")
                    return process.GetExitCodeProcess(ph), []
                with closing(Sampler(ph, pid)) as sampler:
                    samples = []
                    while win32event.WaitForSingleObject(ph, 500) == win32event.WAIT_TIMEOUT:
                        if time.monotonic() > deadline:
                            raise TimeoutError("probe deadline exceeded")
                        samples.append(sampler.read())
                return process.GetExitCodeProcess(ph), samples
            finally:
                if win32event.WaitForSingleObject(ph, 0) == win32event.WAIT_TIMEOUT:
                    process.TerminateProcess(ph, 127)
                    win32event.WaitForSingleObject(ph, 3000)
    finally:
        desktop.CloseDesktop()


class closing_handle:
    def __init__(self, handle):
        self.handle = handle

    def __enter__(self):
        return self.handle

    def __exit__(self, *_):
        self.handle.Close()


def summarize(lines, samples):
    frames = [[int(v) for v in line.split()[1:]] for line in lines if line.startswith("frame ")]
    spans = [(b[2] - a[2]) / 1000 for a, b in itertools.pairwise(frames) if a[0] == b[0]]
    resources = sorted({k for row in samples for k in row if k not in ("elapsed_s", "sampled_ns")})
    return {
        "commits": len(frames),
        "commit_interval_ms": summary(spans),
        "first_packet_to_commit_ms": summary([row[3] / 1000 for row in frames]),
        "resources": {k: summary([row[k] for row in samples if k in row]) for k in resources},
    }


def resolve(host):
    for attempt in range(4):
        try:
            return socket.gethostbyname(host)
        except socket.gaierror:
            if attempt == 3 or not host.lower().rstrip(".").endswith(".local"):
                raise
            time.sleep(0.15 * (attempt + 1))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, default=5900)
    parser.add_argument("--account", type=Path, required=True)
    parser.add_argument("--mode", choices=["original", "standard", "hevc", "h264"], required=True)
    parser.add_argument("--no-sampling", action="store_true", help="measure probe overhead")
    parser.add_argument("--all-gpu-calls", action="store_true")
    parser.add_argument("--wire-only", action="store_true")
    parser.add_argument("--seconds", type=int, default=15)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not 1 <= args.seconds <= 86400 or not 0 < args.port <= 65535:
        parser.error("duration or port outside limits")
    args.output.mkdir(parents=True, exist_ok=False)
    out = args.output.resolve()
    name = "observe" if args.wire_only or args.mode in ("standard", "original") else "gpu_observe"
    exe = ROOT / "target" / "release" / "examples" / (name + ".exe")
    key = args.host.rstrip(".").lower() + "\n" + str(args.port)
    rel = Path("PerchDesk/trusted-hosts") / hashlib.sha256(key.encode()).hexdigest()
    src = Path(os.environ["LOCALAPPDATA"]) / rel
    if not src.is_file():
        parser.error("missing pre-existing host pin")
    with tempfile.TemporaryDirectory(prefix="hu-lan-") as tmp:
        (Path(tmp) / rel).parent.mkdir(parents=True)
        shutil.copyfile(src, Path(tmp) / rel)
        argv = [
            str(exe),
            args.host,
            str(args.seconds),
            str(args.port),
            resolve(args.host),
            args.mode,
        ]
        env = dict(os.environ, LOCALAPPDATA=tmp, PERCHDESK_QA_HEVC_TIMINGS=str(out / "gpu.jsonl"))
        if args.all_gpu_calls:
            env["HU_QA_ALL_GPU_CALLS"] = "1"
        code, samples = private_run(
            argv,
            env,
            args.account.read_bytes(),
            args.seconds + 45,
            out / "probe.log",
            not args.no_sampling,
        )
    lines = (out / "probe.log").read_text(encoding="utf8").splitlines()
    result = dict(
        mode=args.mode,
        exe=name,
        sha256=hashlib.sha256(exe.read_bytes()).hexdigest(),
        seconds=args.seconds,
        exit=code,
        **summarize(lines, samples),
    )
    for filename, data in [("resources", samples), ("result", result)]:
        (out / (filename + ".json")).write_text(json.dumps(data, indent=2) + "\n", encoding="utf8")
    print(json.dumps({k: v for k, v in result.items() if k != "resources"}))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
