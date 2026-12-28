"""Alternate original and native Android debug APKs on one isolated emulator.

Separate instrumented warm-up sessions establish the ephemeral fixture identity
and time each engine's own stages. All actual paired measurements use normal
debug-app sessions and SurfaceFlinger. Never join samples across layers.
"""

import json
import math
import threading
import time
from argparse import ArgumentParser
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory

if __package__:
    from . import hp_surface, tablet
    from . import standard_compare as standard
    from .process_metrics import cpu, pss, task_time
else:
    import hp_surface
    import standard_compare as standard
    import tablet
    from process_metrics import cpu, pss, task_time


def native_stages(raw, seconds):
    if raw.get("variant") != "N" or raw.get("overflow") is not False:
        raise ValueError("Expected native profile")
    if (
        type(raw["frames"]) is not int
        or raw["frames"] != raw["direct"]
        or not 1 < raw["frames"] <= 10000
        or type(raw["ms"]) not in (int, float)
        or not math.isfinite(raw["ms"])
        or abs(raw["ms"] / 1000 - seconds) > 0.5
    ):
        raise ValueError("Invalid native sample")
    stages = {k: raw[k] for k in ("ms", "frames")}
    for name in ("uploadMs", "submitMs", "submitGapMs"):
        values = [raw[name][k] for k in ("p50", "p95", "p99", "p100")]
        if any(type(v) not in (float, int) or not math.isfinite(v) or v < 0 for v in values) or values != sorted(
            values
        ):
            raise ValueError("Invalid or unordered native timings")
        stages[name] = dict(zip(("p50", "p95", "p99", "max"), values))
    return stages


def producer(dev, app):
    listing = dev.shell("dumpsys", "SurfaceFlinger", "--list")
    if not app.native:
        return standard.active_layer(listing, app.package)
    layers = [s for s in hp_surface.layers(listing, True) if "(BLAST)" in s]
    if len(layers) != 1:
        raise ValueError("No unique native GLSurfaceView producer")
    return "gles", layers[0]


def wait_motion(path, seen, fps):
    timeout = time.monotonic() + 25
    while time.monotonic() < timeout:
        try:
            s = standard.snapshot(path, fps)
            if s["motionId"] not in seen:
                seen.add(s["motionId"])
                return s["motionId"]
        except ValueError:
            pass
        time.sleep(0.2)
    raise RuntimeError("Timed out waiting for an encrypted desktop session")


def measure(args, dev, app, seen, hz):
    package = app.package
    if package not in (tablet.DEBUG_PACKAGE, tablet.NATIVE_PACKAGE):
        raise ValueError("Expected one of the isolated debug APKs")
    dev.shell("am", "force-stop", package)
    # Invoke the existing loopback-only debug command. Refuse to replace
    # another test's pending action or edit any preferences.
    dev.shell("run-as", package, "sh", "-c", "test ! -e files/qa-mode && echo fixture >files/qa-mode")
    try:
        dev.shell("am", "start", "-W", "-n", package + "/top.qyvega.hu.MainActivity")
        session = wait_motion(args.report, seen, args.fps)
        pre = []
        standard.cpu_samples(threading.Event(), pre, 5)
        kind, layer = producer(dev, app)
        pid = dev.shell("pidof", package)
        before = pss(dev.shell("dumpsys", "meminfo", package))
        start = task_time(dev, package, pid)
        row = standard.sample(args, layer, session, pre)
        end = task_time(dev, package, pid)
        after = pss(dev.shell("dumpsys", "meminfo", package))
        if dev.shell("pidof", package) != pid or producer(dev, app) != (kind, layer):
            raise ValueError("Application process or producer changed")
        row.update(layer=kind, memoryBefore=before, memoryAfter=after, mainCpuPct=cpu(start, end, hz))
        return row
    finally:
        dev.shell("am", "force-stop", package)


def run(args):
    apps = {k: tablet.Tablet(args.serial, k == "B") for k in "AB"}
    dev = standard.Emulator(args.serial)
    with ExitStack() as stack:
        args.report = Path(stack.enter_context(TemporaryDirectory())) / "motion.json"
        port = tablet.fixture(stack, "mac", motion=args)["port"]
        apps["A"].map(stack, 15900, port)
        order = standard.schedule(args.seed, args.pairs)
        environment = dev.environment(port)
        digest = {k: dev.digest(app.package) for k, app in apps.items()}
        if digest["A"] == digest["B"]:
            raise ValueError("The clients must be independent APKs")
        hz = int(dev.shell("getconf", "CLK_TCK"))
        rows, profiles = [], {}
        report = {
            "seed": args.seed,
            "order": order,
            "environment": environment,
            "apk": digest,
            "seconds": args.seconds,
            "ceiling": args.ceiling,
            "grid": args.grid,
            "fps": args.fps,
            "profiles": profiles,
            "rows": rows,
            "complete": False,
        }
        args.output.parent.mkdir(parents=True, exist_ok=True)
        stream = stack.enter_context(args.output.open("x", encoding="utf-8"))

        def publish():
            stream.seek(0)
            stream.write(json.dumps(report, indent=2, allow_nan=False) + "\n")
            stream.truncate()
            stream.flush()

        publish()
        for variant, app in apps.items():
            # Both instrumentation cases temporarily suppress clipboard
            # sync, reset only the fixture's identity and restore settings.
            engine = "N" if app.native else "B"
            dev.instrument(engine, 10, app.runner)
            raw = dev.profile(app.package)
            profiles[variant] = native_stages(raw, 10) if app.native else standard.stages(raw, engine)
            print(variant, "warm-up", profiles[variant]["frames"], flush=True)
            publish()
        seen = {s.get("motionId") for s in json.loads(args.report.read_text(encoding="utf-8"))["sessions"]}
        layers = {}
        for variant in order:
            app = apps[variant]
            if dev.environment(port) != environment or dev.digest(app.package) != digest[variant]:
                raise ValueError("APK or environment changed")
            row = measure(args, dev, app, seen, hz)
            if row["grid"] != args.grid or layers.setdefault(variant, row["layer"]) != row["layer"]:
                raise ValueError("Workload or presentation path changed")
            if dev.environment(port) != environment or dev.digest(app.package) != digest[variant]:
                raise ValueError("APK or environment changed")
            rows.append(dict(variant=variant, **row))
            report["comparison"] = standard.summary(rows)
            publish()
            print(variant, row["layer"], row["surface"]["fps"], row["surface"]["p99Ms"], row["flags"], flush=True)
        report["complete"] = True
        publish()


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", dest="serial", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--pairs", type=int, choices=range(1, 5), default=4)
    parser.add_argument("--seconds", type=int, choices=range(10, 121), metavar="10..120", default=120)
    parser.add_argument(
        "--fps",
        type=int,
        choices=standard.RATES,
        default=60,
        help="Source rate, must match SurfaceFlinger refresh for a clean sample",
    )
    parser.add_argument("--grid", action="store_true")
    parser.add_argument("--seed", type=int, default=1226)
    parser.add_argument("--ceiling", type=float, default=40)
    args = parser.parse_args()
    if not 0 < args.ceiling <= 100:
        parser.error("Host CPU ceiling must be in (0,100]")
    run(args)


if __name__ == "__main__":
    main()
