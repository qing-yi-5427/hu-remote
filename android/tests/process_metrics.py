"""Optional, read-only observations on the disposable emulator and its host.

No app paths, serials, package list, PIDs or hardware identifiers are exported.
Samples cover the complete instrumentation process, including startup and exit.
"""

import re
import statistics
import subprocess
import threading
import time
from collections import Counter

if __package__:
    from . import standard_compare as standard
else:
    import standard_compare as standard


def pss(report):
    """Use App Summary PSS KiB only. Graphics PSS is not physical GPU memory."""
    result = {}
    for name, field in (
        ("TOTAL PSS", "totalPssKiB"),
        ("Native Heap", "nativePssKiB"),
        ("Java Heap", "javaPssKiB"),
        ("Graphics", "graphicsPssKiB"),
    ):
        match = re.search(r"(?m)^\s*" + name + r":\s*(\d+)\b", report)
        if match:
            result[field] = int(match[1])
    return result


def guest_interval(points):
    """Bounds on a relative clock interval, never a cross-device timestamp.

    Each guest uptime read falls somewhere in its host-side command interval.
    Account for one centisecond of guest quantization at each endpoint.
    """
    if len(points) < 2:
        return {"reads": len(points)}
    start, end = points[0], points[-1]
    shortest = end[0] - start[1]
    longest = end[1] - start[0]
    guest = end[2] - start[2]
    if not (0 < shortest <= longest and guest > 0):
        return {"reads": len(points)}
    return dict(reads=len(points), hostMinMs=round(shortest * 1e3, 3), hostMaxMs=round(longest * 1e3, 3),
                guestMs=round(guest * 1e3, 3), ratioMin=round(max(0, guest - .02) / longest, 5),
                ratioMax=round((guest + .02) / shortest, 5))


def sample_guest_clock(dev, clocks):
    # Use the emulator shell for its public uptime, independently of app
    # resource sampling. Android restricts the QA app to its own process.
    try:
        before = time.monotonic()
        uptime = dev.shell("cat", "/proc/uptime", timeout=2)
        now = time.monotonic()
    except (OSError, subprocess.SubprocessError):
        return False
    stamp = re.fullmatch(r"([0-9]{1,12}\.[0-9]{2})\s+[0-9]+\.[0-9]{2}", uptime)
    if not stamp or clocks and float(stamp[1]) < clocks[-1][2]:
        return False
    clocks.append((before, now, float(stamp[1])))
    return True


def task_time(dev, package, pid):
    if not re.fullmatch(r"[0-9]{1,9}", pid):
        raise ValueError("Expected one application PID")
    try:
        raw = dev.shell("run-as", package, "cat", "/proc/" + pid + "/stat", timeout=2)
        now = time.monotonic()
        if not raw.startswith(pid + " ("):
            return None
        stats = raw.rsplit(")", 1)[1].split()
        return int(stats[19]), now, int(stats[11]) + int(stats[12])
    except (IndexError, ValueError, subprocess.CalledProcessError):
        return None


def cpu(start, end, hz):
    if not start or not end or hz <= 0:
        return None
    if end[0] != start[0] or end[1] <= start[1] or end[2] < start[2]:
        raise ValueError("Application process changed during measurement")
    return round(100 * (end[2] - start[2]) / hz / (end[1] - start[1]), 3)


def gpu_metrics(output, *, decoder=False):
    # An unidentified multi-GPU configuration is ambiguous. Video engine
    # utilization is host-wide. An unavailable counter must never become 0.
    suffix = r",\s*(\d{1,3})" if decoder else ""
    row = re.fullmatch(r"\s*(\d{1,3}),\s*(\d{1,9})" + suffix + r"\s*", output)
    if not row or int(row[1]) > 100 or (decoder and int(row[3]) > 100):
        return {}
    values = {"hostGpuPct": int(row[1]), "hostUsedVRAMMiB": int(row[2])}
    if decoder:
        values["hostDecoderPct"] = int(row[3])
    return values


def aggregate(points):
    result = {}
    for key in sorted(set().union(*(s.keys() for s in points))):
        values = [s[key] for s in points if key in s]
        result[key] = {"n": len(values), "median": round(statistics.median(values), 3), "max": max(values)}
    return result


class ProcessSampler:
    def __init__(self, serial, package, *, udp_readback=False, host_decoder=False, guest_clock=False):
        self.dev = standard.Emulator(serial)
        self.package = package
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.points = []
        self.attempts = 0
        self.failed = []
        self.gpu = True
        self.host_decoder = host_decoder
        self.clocks = [] if guest_clock else None
        self.udp = None
        if udp_readback:
            if __package__:
                from .udp_readback import SocketCounters
            else:
                from udp_readback import SocketCounters
            self.udp = SocketCounters()

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join(timeout=10)

    def report(self):
        points = tuple(self.points)
        failed = tuple(self.failed)
        return {
            "scope": "instrumentation",
            "samples": len(points),
            "attempts": self.attempts,
            "partial": self.thread.is_alive() or bool(failed),
            "failedReads": len(failed),
            "firstFailedAttempt": failed[0][0] if failed else None,
            "lastFailedAttempt": failed[-1][0] if failed else None,
            "readFailures": dict(Counter(stage for _, stage in failed)),
            "measures": aggregate(points),
            **({"hostDecoderRequested": True} if self.host_decoder else {}),
            **({"guestClock": guest_interval(tuple(self.clocks))} if self.clocks is not None else {}),
            **({"socketCounters": self.udp.report()} if self.udp else {}),
        }

    def _application(self, previous, hz, row):
        # A missing or restarted target invalidates this run. Keep the
        # sampling position and a fixed code only, never a PID or stderr.
        self.attempts += 1
        stage = "pid"
        try:
            pid = self.dev.shell("pidof", self.package, timeout=2)
            if not re.fullmatch(r"[0-9]{1,9}", pid):
                raise ValueError
            stage = "stat"
            stamp = task_time(self.dev, self.package, pid)
            if stamp is None:
                raise ValueError
            if previous is not None:
                stage = "restart"
                old_pid, old = previous
                if old_pid != pid or old[0] != stamp[0]:
                    raise ValueError
                stage = "ticks"
                pct = cpu(old, stamp, hz)
                if pct is None:
                    raise ValueError
                row["mainCpuPct"] = pct
            stage = "memory"
            memory = pss(self.dev.shell("dumpsys", "meminfo", self.package, timeout=2))
            if "totalPssKiB" not in memory:
                raise ValueError
            row.update(memory)
            return pid, stamp
        except (OSError, ValueError, subprocess.SubprocessError):
            self.failed.append((self.attempts, stage))
            return None

    def _run(self):
        def host():
            try:
                return standard.host_times()
            except (OSError, ValueError):
                return None

        start = host()
        previous = None
        try:
            hz = int(self.dev.shell("getconf", "CLK_TCK", timeout=2))
        except (OSError, subprocess.SubprocessError, ValueError):
            hz = 0
        # Poll infrequently and avoid the instrumentation launch race.
        while not self.stop.wait(1.5):
            row = {}
            previous = self._application(previous, hz, row)
            if self.clocks is not None and not sample_guest_clock(self.dev, self.clocks):
                self.failed.append((self.attempts, "clock"))
            if previous and self.udp:
                self.udp.sample(self.dev, self.package)
            end = host()
            if start and end and 0 <= end[0] - start[0] <= end[1] - start[1] and end[1] > start[1]:
                row["hostCpuPct"] = round(100 * (1 - (end[0] - start[0]) / (end[1] - start[1])), 3)
            start = end
            if self.gpu:
                try:
                    row.update(
                        gpu_metrics(
                            subprocess.check_output(
                                [
                                    "nvidia-smi",
                                    "--query-gpu=utilization.gpu,memory.used"
                                    + (",utilization.decoder" if self.host_decoder else ""),
                                    "--format=csv,noheader,nounits",
                                ],
                                timeout=2,
                                stderr=subprocess.DEVNULL,
                                encoding="ascii",
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                            ),
                            decoder=self.host_decoder,
                        )
                    )
                except (OSError, UnicodeError, subprocess.SubprocessError):
                    self.gpu = False
            if row:
                self.points.append(row)
