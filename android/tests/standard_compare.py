"""Compare Hu standard desktop runs on a disposable offline Android emulator.

Use a persistent mac_fixture.py --motion-fps 60 --report FILE and reverse
tcp:15900 to tcp:15900. No installs, screen captures, or forwarding changes.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
import os
from pathlib import Path
import random
import re
import shlex
import statistics
import subprocess
import threading
import time

if __package__:
    from . import surface_rate
else:
    import surface_rate


DEBUG = "top.qyvega.hu.debug"
PACKAGES = (DEBUG, "top.qyvega.hu.preview", "top.qyvega.hu")
RUNNER = DEBUG + ".test/androidx.test.runner.AndroidJUnitRunner"
RATES = (60, 90, 120, 144)
COUNTERS = ("motionSent", "motionSlots", "motionSeconds", "motionGe25ms", "motionOver50ms",
            "motionSlowSends", "keys", "pointers", "gestures", "frames")


def schedule(seed, pairs=4):
    first = random.Random(seed).choice(("ABBA", "BAAB"))
    return (first + first.translate(str.maketrans("AB", "BA")))[:pairs*2]


def snapshot(path, fps=60):
    data = json.loads(path.read_text(encoding="utf-8"))
    if data.get("loopbackOnly") is not True or data.get("size") != [960, 600] or not data.get("sessions"):
        raise ValueError("expected a running loopback fixture")
    s = data["sessions"][-1]
    if not (s.get("authenticated") and s.get("encrypted") and s.get("motionId") and
            type(s.get("motionNumbered")) is bool and type(s.get("motionGrid", False)) is bool and
            not s.get("motionKeyEcho") and not (s["motionNumbered"] and s.get("motionGrid")) and
            fps in RATES and s.get("motionRate") == fps and s.get("virtual") is False and not s.get("closed") and
            (fps == 60 or "motionGe1_5T" in s) and
            not s.get("error") and s.get("phase") == "streaming" and all(k in s for k in COUNTERS)):
        raise ValueError(f"expected an encrypted shared {fps} Hz motion fixture")
    return s


def assess(a, b, sf, load, ceiling, pre, fps=60):
    if (fps not in RATES or a.get("motionRate") != fps or b.get("motionRate") != fps or
            a["motionId"] != b["motionId"] or a["motionNumbered"] != b["motionNumbered"] or
            a.get("motionGrid", False) != b.get("motionGrid", False)):
        raise ValueError("fixture changed during measurement")
    counters = COUNTERS if fps == 60 else COUNTERS + ("motionGe1_5T",)
    if any(key not in a or key not in b for key in counters):
        raise ValueError("missing source timing")
    delta = {k: b[k] - a[k] for k in counters}
    sent, elapsed = delta["motionSent"], delta["motionSeconds"]
    if (any(not math.isfinite(v) or v < 0 for v in delta.values()) or
            not elapsed or not sent or delta["motionSlots"] < sent):
        raise ValueError("stale or reset source counters")
    delta.update(fps=round(sent / elapsed, 3), skipped=delta["motionSlots"] - sent)
    flags = []
    if abs(elapsed - sf["seconds"]) > 1.2:  # fixture publishes once per second
        flags.append("source-window")
    if abs(sent / elapsed - fps) > .25 or delta["skipped"]:
        flags.append("source-slots")
    if (delta["motionGe25ms"] or delta["motionOver50ms"] or delta["motionSlowSends"] or
            delta.get("motionGe1_5T")):
        flags.append("source-jitter")
    if not sf["refreshHz"] or abs(sf["refreshHz"] - fps) > .6:
        flags.append("refresh")
    if any(delta[k] for k in ("keys", "pointers", "gestures", "frames")) or any(
            s["held"] or s["buttons"] for s in (a, b)):
        flags.append("interaction")
    if not load or len(load) < int(sf["seconds"]) - 1 or max(pre + load) > ceiling:
        flags.append("host")
    return dict(numbered=a["motionNumbered"], grid=a.get("motionGrid", False), source=delta, surface=sf,
                preCpuPct=pre, hostCpuPct=load, flags=flags)


def summary(rows):
    pairs = []
    for i in range(0, len(rows)-1, 2):
        a, b = sorted(rows[i:i+2], key=lambda row: row["variant"])
        if a["variant"] + b["variant"] != "AB":
            raise ValueError("unpaired variants")
        flags = sorted(set(a["flags"] + b["flags"]))
        pair = dict(first=i+1, flags=flags)
        if a["hostCpuPct"] and b["hostCpuPct"]:
            cpu = statistics.mean(b["hostCpuPct"]) - statistics.mean(a["hostCpuPct"])
            pair["hostCpuPct"] = round(cpu, 2)
            if abs(cpu) > 5:
                flags.append("load-imbalance")
        for k in ("fps", "p95Ms", "p99Ms", "over50ms", "ge1_5T"):
            av, bv = a["surface"][k], b["surface"][k]
            if av is not None and bv is not None:
                pair[k] = round(bv-av, 3)
        if "profile" in a and "profile" in b:
            pair["submitP99Ms"] = round(b["profile"]["submit"]["p99"] - a["profile"]["submit"]["p99"], 3)
        pairs.append(pair)
    clean = [p["p99Ms"] for p in pairs if not p["flags"]]
    return dict(pairsBminusA=pairs, cleanPairs=len(clean),
                allMedianP99DeltaMs=statistics.median(p["p99Ms"] for p in pairs) if pairs else None,
                cleanMedianP99DeltaMs=statistics.median(clean) if clean else None)


def host_times():
    """Machine-wide (idle, total), not app CPU. Windows kernel time includes idle."""
    if os.name == "nt":
        import ctypes
        idle, kernel, user = (ctypes.c_uint64() for _ in range(3))
        if not ctypes.windll.kernel32.GetSystemTimes(ctypes.byref(idle), ctypes.byref(kernel), ctypes.byref(user)):
            raise ctypes.WinError()
        return idle.value, kernel.value + user.value
    with open("/proc/stat", encoding="ascii") as source:
        ticks = list(map(int, source.readline().split()[1:9]))
    return ticks[3] + ticks[4], sum(ticks)


def cpu_samples(stop, load, limit=None):
    idle, total = host_times()
    while not stop.wait(1):
        i, t = host_times()
        if 0 <= i-idle <= t-total and t > total:
            load.append(round(100 * (1 - (i-idle) / (t-total)), 2))
        elif limit:
            raise RuntimeError("invalid host CPU counters")
        idle, total = i, t
        if limit and len(load) >= limit:
            return


def sample(args, layer, session, pre):
    fps = getattr(args, "fps", 60)
    start = snapshot(args.report, fps)
    if start["motionId"] != session:
        raise ValueError("fixture changed during warmup")
    stop, load = threading.Event(), []
    with ThreadPoolExecutor(max_workers=1) as pool:
        monitor = pool.submit(cpu_samples, stop, load)
        try:
            sf = surface_rate.measure(args.serial, layer, args.seconds, buckets=True)
            end = snapshot(args.report, fps)
        finally:
            stop.set()
        monitor.result()
    return assess(start, end, sf, load, args.ceiling, pre, fps)


def active_layer(listing, package):
    """Match the EGL producer by its parent chain, never the holder's BLAST layer."""
    name = re.escape(package + "/top.qyvega.hu.MainActivity")

    def records(label):
        return re.findall(r"(?:^|\{)(" + label + r")#([0-9]+)(?: parentId=([0-9]+))?(?=$|[} \t\r])",
                          listing, re.MULTILINE)

    holder = r"(?:[0-9a-fA-F]{1,16} )?SurfaceView\[" + name + r"\]"
    parents, raw = records(holder), records("HuRaw")
    if parents or raw or records(holder + r"\(BLAST\)"):
        if len(parents) != 1 or len(raw) != 1 or raw[0][2] != parents[0][1]:
            raise ValueError("no unique HuRaw parent for this activity")
        wrappers = records("bbq-wrapper")
        children = [tag for _, tag, parent in wrappers if parent == raw[0][1]]
        if len(children) != 1 or sum(tag == children[0] for _, tag, _ in wrappers) != 1:
            raise ValueError("no unique HuRaw buffer layer")
        return "surface", "bbq-wrapper#" + children[0]
    windows = records("(?:VRI-)?" + name)
    if len(windows) != 1:
        raise ValueError("no unique active Hu window")
    label, tag, _ = windows[0]
    return "window", label + "#" + tag


class Emulator:
    def __init__(self, serial):
        if not re.fullmatch(r"emulator-\d{4,5}", serial):
            raise ValueError("specify a disposable offline emulator")
        self.adb = ["adb", "-s", serial]

    def shell(self, *args, timeout=10):
        return subprocess.check_output(self.adb + ["shell", shlex.join(args)], encoding="utf-8",
                                       stderr=subprocess.DEVNULL, timeout=timeout).strip()

    def environment(self, port=15900):
        sh = self.shell
        if (sh("getprop", "ro.kernel.qemu") != "1" or sh("cmd", "connectivity", "airplane-mode") != "enabled"
                or sh("settings", "get", "global", "wifi_on") not in ("0", "3")):
            raise RuntimeError("use a disposable offline emulator with airplane mode on and Wi-Fi off")
        mappings = subprocess.check_output(self.adb + ["reverse", "--list"], encoding="utf-8", timeout=8)
        if not any(row.split()[-2:] == ["tcp:15900", f"tcp:{port}"] for row in mappings.splitlines()):
            raise RuntimeError("expected the loopback fixture reverse mapping on port 15900")
        version = re.search(r"Current WebView package.*?,\s*([\d.]+)", sh("dumpsys", "webviewupdate"))
        abi = sh("getprop", "ro.product.cpu.abi")
        return dict(api=int(sh("getprop", "ro.build.version.sdk")),
                    size=re.findall(r"\d+x\d+", sh("wm", "size"))[-1],
                    density=int(re.findall(r"\d+", sh("wm", "density"))[-1]),
                    abi=abi if abi in ("x86", "x86_64", "arm64-v8a", "armeabi-v7a") else None,
                    webview=version[1] if version else None)

    def digest(self, package):
        path = self.shell("pm", "path", package)
        if not re.fullmatch(r"package:/data/app/[A-Za-z0-9._~+/=-]+/base\.apk", path):
            raise ValueError("expected a standalone Hu APK")
        digest = self.shell("sha256sum", path[8:]).split()[0]
        if not re.fullmatch("[0-9a-f]{64}", digest):
            raise ValueError("APK hash unavailable")
        return digest

    def instrument(self, variant, seconds, runner=RUNNER):
        output = self.shell("am", "instrument", "-w", "-e", "class",
                            "top.qyvega.hu.ViewerAndroidTest#encryptedDesktop",
                            "-e", "huMacFixture", "true", "-e", "huStandardProfile", variant,
                            "-e", "huStandardSeconds", str(seconds), "-e", "huStandardAuto", "true",
                            runner, timeout=seconds + 60)
        if "OK (1 test)" not in output:
            # Keep the fixture's private URL and all instrumentation logs local.
            for reason in ("WebView profile modules unavailable", "Expected encrypted standard WebView fixture"):
                if reason in output:
                    raise RuntimeError(reason)
            raise RuntimeError("profile instrumentation failed")

    def profile(self, package=DEBUG):
        return json.loads(self.shell("run-as", package, "cat", "files/standard-profile.json"))


def stages(raw, variant):
    """Never pass through arbitrary debug fields."""
    def number(value):
        if type(value) not in (float, int) or not math.isfinite(value) or value < 0:
            raise ValueError("invalid profile field")
        return value

    report = {k: number(raw[k]) for k in ("ms", "direct", "frames")}
    frames, direct = report["frames"], report["direct"]
    if (raw["variant"] != variant or raw["overflow"] is not False or not 1 < frames <= 10000 or
            (direct > 0) != (variant == "B") or direct > frames):
        raise ValueError("wrong or incomplete WebView profile")
    for stage in ("beforeDecode", "decode", "blit", "flip", "submit", "updateGap"):
        values = raw[stage]
        if values["n"] != frames - int(stage in ("beforeDecode", "updateGap")):
            raise ValueError("incomplete WebView timings")
        report[stage] = {k: number(values[k]) for k in ("n", "p50", "p95", "p99", "max", "ge25", "over50")}
    return report


def wait_ready(future, read, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if future.done():
            future.result()
            break
        try:
            value = read()
            if value:
                return value
        except (ValueError, subprocess.CalledProcessError):
            pass  # neither the new fixture nor the armed marker is immediately available
        time.sleep(.2)
    raise RuntimeError("timed out waiting for a new instrumented fixture")


def collect(args, dev, variant, package, seen, layers):
    def current():
        s = snapshot(args.report)
        return s if s["motionId"] not in seen else None

    with ThreadPoolExecutor(max_workers=1) as pool:
        if args.instrument_profile:
            future = pool.submit(dev.instrument, variant, args.seconds)
            start = wait_ready(future, current, 25)
        else:
            start = current()
            if not start:
                raise ValueError("open a fresh fixture for each run")
        seen.add(start["motionId"])
        pre = []
        cpu_samples(threading.Event(), pre, 3 if args.instrument_profile else 5)
        if args.instrument_profile and future.done():
            future.result()  # report a failed fixture before checking its now-closed window
        kind, layer = active_layer(dev.shell("dumpsys", "SurfaceFlinger", "--list"), package)
        expected = "window" if args.instrument_profile or variant == "A" else "surface"
        if (args.same_apk and kind != expected) or layers.setdefault(variant, kind) != kind:
            raise ValueError("unexpected presentation layer for variant")
        if args.instrument_profile:
            wait_ready(future, lambda: dev.profile().get("armed") == variant, 12)
        row = sample(args, layer, start["motionId"], pre)
        if active_layer(dev.shell("dumpsys", "SurfaceFlinger", "--list"), package) != (kind, layer):
            raise ValueError("presentation layer changed")
        if args.instrument_profile:
            future.result()
            data = row["profile"] = stages(dev.profile(), variant)
            if abs(data["ms"] / 1000 - args.seconds) > .5:
                row["flags"].append("profile-window")
            if variant == "B" and data["direct"] != data["frames"]:
                row["flags"].append("partial-direct")
        return dict(variant=variant, layer=kind, **row)


def run(args):
    fixture = json.loads(args.report.read_text(encoding="utf-8"))
    if fixture.get("loopbackOnly") is not True or fixture.get("size") != [960, 600]:
        raise ValueError("start the isolated standard motion fixture first")
    if args.output.resolve() in (args.report.resolve(), args.report.with_suffix(".json.tmp").resolve()):
        raise ValueError("use a separate output path")
    dev = Emulator(args.serial)
    order = schedule(args.seed, args.pairs)
    rows, hashes, layers = [], {}, {}
    seen = {s.get("motionId") for s in fixture["sessions"]}
    meta = dict(seed=args.seed, order=order, seconds=args.seconds, ceiling=args.ceiling,
                instrumented=args.instrument_profile, apk=hashes, rows=rows, environment=dev.environment())
    if args.instrument_profile and RUNNER not in dev.shell("pm", "list", "instrumentation"):
        raise RuntimeError("install the matching Hu AndroidTest APK")
    print("Order", order, flush=True)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as stream:
        for index, variant in enumerate(order, 1):
            package = args.a if variant == "A" else args.b
            print(index, variant, package, flush=True)
            if not args.instrument_profile:
                input("Open a fresh fixture session, hide controls, then press Enter. ")
            if dev.environment() != meta["environment"]:
                raise ValueError("device or WebView environment changed")
            digest = dev.digest(package)
            if hashes.setdefault(variant, digest) != digest or (
                    len(hashes) == 2 and (hashes["A"] == hashes["B"]) != args.same_apk):
                raise ValueError("unexpected APK identity")
            row = collect(args, dev, variant, package, seen, layers)
            if dev.digest(package) != digest or dev.environment() != meta["environment"]:
                raise ValueError("APK or environment changed during measurement")
            if rows and any(row[k] != rows[0][k] for k in ("numbered", "grid")):
                raise ValueError("fixture workload changed")
            rows.append(row)
            meta["comparison"] = summary(rows)
            stream.seek(0)
            stream.write(json.dumps(meta, indent=2, allow_nan=False) + "\n")
            stream.truncate()
            stream.flush()
            print("P99", row["surface"]["p99Ms"], "flags", row["flags"], flush=True)
    print(json.dumps(meta["comparison"], indent=2))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("serial")
    p.add_argument("report", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--a", choices=PACKAGES, default=DEBUG)
    p.add_argument("--b", choices=PACKAGES, default=DEBUG)
    p.add_argument("--seed", type=int, default=1226)
    p.add_argument("--pairs", type=int, choices=range(1, 5), default=4)
    p.add_argument("--seconds", type=int, default=120)
    p.add_argument("--ceiling", type=float, default=40)
    p.add_argument("--same-apk", action="store_true", help="manually compare A WebView to B native surface")
    p.add_argument("--instrument-profile", action="store_true",
                   help="automate WebView legacy A vs direct B on the same debug APK")
    args = p.parse_args()
    if not 10 <= args.seconds <= 120 or not 0 < args.ceiling <= 100:
        p.error("require 10..120 seconds and CPU ceiling in (0,100]")
    if args.same_apk and args.a != args.b:
        p.error("--same-apk requires the same package")
    if args.instrument_profile and (not args.same_apk or args.a != DEBUG):
        p.error("--instrument-profile requires --same-apk on the Hu debug build")
    run(args)


if __name__ == "__main__":
    main()
