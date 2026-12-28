"""Optional read-only SurfaceFlinger sampler for tablet.py's verified offline emulator.

Collect only expected debug activity/BLAST presentation times. Layer names, IDs and
absolute monotonic times stay in memory. The window is supplied by the app,
never inferred from the host clock or the time needed to run ADB.
"""
import re
import shlex
import threading

if __package__:
    from .surface_rate import SECOND, parse_sample, summarize
else:
    from surface_rate import SECOND, parse_sample, summarize


def layer_pattern(component):
    activity = re.escape(component)
    return re.compile(
        r"(?:^|\{)((?:(?:[0-9a-fA-F]{1,16} )?SurfaceView\[" + activity +
        r"\]\(BLAST\)|(?:VRI-)?" + activity + r")#\d+)(?=$|[} \t\r])",
        re.MULTILINE,
    )


_LAYER = layer_pattern("top.qyvega.hu.debug/top.qyvega.hu.MainActivity")
_NATIVE_LAYER = layer_pattern("top.qyvega.hu.nativeqa.debug/top.qyvega.hu.MainActivity")
_WINDOW = "main-window"
_BLAST = "surfaceview-blast"


def layers(output, native=False):
    return (_NATIVE_LAYER if native else _LAYER).findall(output)


def invalid(reason):
    return dict(valid=False, reason=reason)


def adjacent(previous, sample):
    # A new baseline after a reoffer or invalid window cannot share the
    # preceding window's final poll. Caller also scopes the pair to one cycle.
    generation = ("hpGeneration", "reofferGeneration", "sinkGeneration", "audioGeneration",
                  "videoChanges", "audioChanges")
    return (type(previous.get("window")) is int and sample.get("window") == previous["window"] + 1
            and previous.get("renderer") == sample.get("renderer")
            and type(previous.get("cycle")) is int and previous["cycle"] == sample.get("cycle")
            and previous.get("failed") == sample.get("failed") == []
            and type(previous.get("elapsedPollMs")) is int
            and previous["elapsedPollMs"] == sample.get("sampleStartMs")
            and all(type(previous.get(k)) is int and previous[k] == sample.get(k) for k in generation))


def history_span(snapshots, start, end):
    previous = None
    times, periods = set(), []
    lost = duplicate = False
    for period, stamps, ambiguous in snapshots:
        if stamps[-1] < start or stamps[0] > end:
            continue
        current = {t for t in stamps if start <= t <= end}
        # A retained layer can keep reporting its previous session's final
        # timestamps. Do not assign a later refresh mode to them.
        if not current or current.issubset(times):
            continue
        if previous is not None and previous.isdisjoint(current):
            lost = True
        previous = current
        duplicate |= ambiguous
        times.update(current)
        periods.append(period)
    return times, periods, lost, duplicate


class SurfaceSampler:
    """No standalone ADB entry point. The caller owns the checked tablet."""
    def __init__(self, shell, native=False):
        self.shell = shell
        self.native = native
        self.stop = threading.Event()
        self.worker = threading.Thread(target=self._run, daemon=True)
        self.history = {}

    def __enter__(self):
        self.worker.start()
        return self

    def __exit__(self, *args):
        self.stop.set()
        self.worker.join()

    max_seconds = 6

    def _layers(self, output):
        return layers(output, self.native)

    def _run(self):
        while not self.stop.is_set():
            try:
                names = self._layers(self.shell("dumpsys SurfaceFlinger --list"))
            except Exception:
                names = []
            for name in dict.fromkeys(names):
                if self.stop.is_set():
                    return
                try:
                    output = self.shell(shlex.join(["dumpsys", "SurfaceFlinger", "--latency", name]))
                    self.observe(name, output, names.count(name) > 1)
                except Exception:
                    # A retiring layer may vanish between calls. Still sample
                    # its replacement and require overlapping histories.
                    continue
            self.stop.wait(.18)

    def observe(self, name, output, ambiguous=False):
        period, times = parse_sample(output)
        if times:
            # A long run can contain 240 independent windows. Store one
            # compact sorted snapshot and skip unrelated windows in O(1).
            self.history.setdefault(name, []).append((period, sorted(times), ambiguous))

    def _select(self, sample):
        if not (sample.get("sampleValid") is True and sample.get("sampleVisible") is True and
                sample.get("rendererConfirmed") is True and not sample.get("error")):
            return "no-stable-sample"
        renderer = sample.get("renderer")
        if renderer not in ("SurfaceView", "TextureView", "OpenGL ES · TextureView"):
            return "unknown-renderer"
        kind = _BLAST if renderer == "SurfaceView" else _WINDOW
        start, end = sample.get("sampleStartNs"), sample.get("sampleEndNs")
        ms = sample.get("sampleMs")
        if (not all(type(n) is int for n in (start, end, ms)) or start <= 0 or ms < 5000 or
                not 4_750_000_000 <= end - start <= self.max_seconds * SECOND or
                abs(end - start - ms * 1_000_000) > SECOND // 4):
            return "invalid-window"
        candidates = []
        seen = False
        for name, snapshots in self.history.items():
            if ("SurfaceView[" in name) != (kind == _BLAST):
                continue
            times, periods, lost, duplicate = history_span(snapshots, start, end)
            seen |= bool(times)
            # No stitching between layer IDs. A stale/held predecessor does
            # not qualify merely because it still has a frame in history.
            if len(times) >= 3 and end - start - (max(times) - min(times)) <= SECOND // 2:
                candidates.append((name, times, periods, lost, duplicate))
        if not candidates:
            return "insufficient-coverage" if seen else "no-layer-data"
        if len(candidates) != 1 or candidates[0][4]:
            return "ambiguous-layer"
        name, times, periods, lost, _ = candidates[0]
        if lost:
            return "history-gap"
        return name, times, periods

    def result(self, sample, previous=None):
        selected = self._select(sample)
        if isinstance(selected, str):
            return invalid(selected)
        name, times, periods = selected
        start, end = sample["sampleStartNs"], sample["sampleEndNs"]
        kind = _BLAST if sample["renderer"] == "SurfaceView" else _WINDOW
        result = dict(valid=True, layer=kind, windowMs=round((end-start)/1e6, 3),
                      startGapMs=round((min(times)-start)/1e6, 3), endGapMs=round((end-max(times))/1e6, 3))
        if previous and adjacent(previous, sample):
            prior = self._select(previous)
            if not isinstance(prior, str) and prior[0] == name and previous["sampleEndNs"] <= start:
                # Include every actual presentation during the poll round trip.
                # A gap crossing the boundary belongs to the later window once.
                left, right = max(prior[1]), min(times)
                bridge, modes, lost, duplicate = history_span(self.history[name], left, right)
                if left < right and left in bridge and right in bridge and not lost and not duplicate:
                    result["boundaryIntervals"] = len(bridge) - 1
                    times.update(bridge)
                    periods.extend(modes)
        return dict(result, presentations=len(times), **summarize(times, periods))
