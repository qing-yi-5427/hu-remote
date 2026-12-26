"""Count unique Android SurfaceFlinger presentation timestamps, without capturing pixels."""

import argparse
import json
import math
import shlex
import statistics
import subprocess
import time


def measure(serial, layer, seconds):
    def shell(*args):
        return subprocess.check_output(["adb", "-s", serial, "shell", shlex.join(args)],
                                       encoding="utf-8", timeout=5)

    if layer not in shell("dumpsys", "SurfaceFlinger", "--list"):
        raise ValueError("select an active layer using dumpsys SurfaceFlinger --list")

    def sample():
        output = shell("dumpsys", "SurfaceFlinger", "--latency", layer)
        present = set()
        for row in output.splitlines():
            columns = row.split()
            if len(columns) == 3 and columns[1].isdigit():
                timestamp = int(columns[1])
                if 0 < timestamp < 2**63 - 1:
                    present.add(timestamp)
        return present

    previous = sample()
    if not previous:
        raise ValueError("no timestamps, check layer name and presentation support")
    start = max(previous)
    observed = {start}
    begin = time.monotonic()
    while time.monotonic() - begin < seconds:
        # A layer typically retains 128 timestamps. Require overlap on every read.
        time.sleep(.45)
        current = sample()
        if not current.intersection(previous):
            raise RuntimeError("lost frame history or layer changed")
        observed.update(t for t in current if t > start)
        previous = current
    elapsed = time.monotonic() - begin
    times = sorted(observed)
    intervals = sorted((b - a) / 1e6 for a, b in zip(times, times[1:]))
    if len(intervals) < 2:
        raise ValueError("no motion in the sample")
    duration = (times[-1] - times[0]) / 1e9
    if abs(duration - elapsed) > 0.5:
        raise RuntimeError("motion did not cover the sample")
    return dict(seconds=round(duration, 3), intervals=len(intervals),
                fps=round(len(intervals) / duration, 2),
                medianMs=round(statistics.median(intervals), 3),
                p95Ms=round(intervals[math.ceil(.95 * len(intervals)) - 1], 3),
                over50ms=sum(i > 50 for i in intervals))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("serial")
    parser.add_argument("layer")
    parser.add_argument("--seconds", type=int, default=12)
    args = parser.parse_args()
    print(json.dumps(measure(args.serial, args.layer, args.seconds)))
