"""Measure numbered synthetic desktop updates in one local, centered MP4 recording."""
import argparse
from bisect import bisect_right
from fractions import Fraction
from itertools import pairwise
import json
from pathlib import Path
import re
from statistics import median
import struct
import subprocess


class InvalidSample(ValueError):
    def __init__(self, reason, **counts):
        super().__init__(reason)
        self.details = dict(valid=False, reason=reason, **counts)


def region(width, height):
    """Centers of the cells when the entire 960x600 desktop fits the width."""
    if width < 120 or height * 960 < width * 600:
        raise InvalidSample("unsupported-layout")
    xs = [round(width * (360 + 16 * i) / 960) for i in range(16)]
    top, bottom = (round(height / 2 + width * offset / 960) for offset in (-56, 56))
    w, h = xs[-1] - xs[0] + 1, bottom - top + 1
    pairs = [(x - xs[0], x - xs[0] + (h - 1) * w) for x in xs]
    return (w, h, xs[0], top), pairs


def read_number(pixels, pairs):
    bits = []
    for top, bottom in pairs:
        if pixels[top] > 180 and pixels[bottom] < 75:
            bits.append(1)
        elif pixels[top] < 75 and pixels[bottom] > 180:
            bits.append(0)
        else:
            return None
    if bits[:2] != [1, 0] or bits[9:] != [1, 0, 1, 0, 1, 0, 1]:
        return None
    return sum(bit << n for n, bit in enumerate(bits[2:9]))


def summarize(pts, numbers, time_base, fps=60):
    """Keep presentation order and integer ticks, including exactly 50 ms."""
    if len(pts) != len(numbers) or len(pts) < 2:
        raise InvalidSample("frame-count")
    if time_base <= 0 or any(type(t) is not int for t in pts):
        raise InvalidSample("invalid-timestamps")
    invalid = sum(type(n) is not int or not 0 <= n < 128 for n in numbers)
    if invalid:
        # Don't bridge a hole by silently discarding unreadable frames.
        raise InvalidSample("invalid-markers", encoded=len(numbers), invalid=invalid)
    changes, capture_gaps = [], []
    observations = [pts[0]]
    previous_change = pts[0]
    missing = wraps = max_step = 0
    for (t0, a), (t1, b) in pairwise(zip(pts, numbers)):
        gap = t1 - t0
        if gap <= 0:
            raise InvalidSample("non-increasing-pts")
        step = (b - a) % 128
        # Beyond half the counter range, wrap and reversal are ambiguous.
        if step >= 64 or gap * time_base * fps >= 64:
            raise InvalidSample("ambiguous-sequence")
        capture_gaps.append(gap)
        if step:
            observations.append(t1)
            changes.append(t1 - previous_change)
            previous_change = t1
            missing += step - 1
            wraps += b < a
            max_step = max(max_step, step)

    def ms(ticks):
        return round(float(ticks * time_base * 1000), 3)

    def long_gaps(gaps):
        return sum(ticks * time_base * 20 > 1 for ticks in gaps)

    duration = (pts[-1] - pts[0]) * time_base
    steps = len(changes)
    # Count (t, t+1s] only for complete seconds of recorded time. The count
    # can only decrease when a change leaves the sliding window. Include
    # the first observation as a starting point, never as a new frame.
    worst = None
    right = 0
    for left, start in enumerate(observations):
        if (pts[-1] - start) * time_base < 1:
            break
        while right < len(observations) and (observations[right] - start) * time_base <= 1:
            right += 1
        count = right - left - 1
        worst = count if worst is None else min(worst, count)

    return dict(valid=True, seconds=round(float(duration), 5), encoded=len(pts), invalid=0,
                steps=steps, repeat=len(pts) - 1 - steps, missing=missing, wraps=wraps, maxStep=max_step,
                measuredHz=round(float(steps / duration), 3), expectedHz=round(float((steps + missing) / duration), 3),
                minChanges1s=worst, over50ms=long_gaps(changes), maxMs=ms(max(changes)) if changes else None,
                trailingHoldMs=ms(pts[-1] - previous_change),
                captureOver50ms=long_gaps(capture_gaps), maxCaptureMs=ms(max(capture_gaps)))


def local_file(filename):
    if str(filename).startswith(("//", "\\\\")) or "://" in str(filename):
        raise InvalidSample("local-file-required")
    path = Path(filename).resolve(strict=True)
    if str(path).startswith(("//", "\\\\")) or not path.is_file():
        raise InvalidSample("local-file-required")
    return path


def capture_times(blob, pts, time_base):
    """Android screenrecord V2 stores one guest CLOCK_BOOTTIME value per frame."""
    if len(blob) != 32 + 8 * len(pts) or blob[:16] != b"#VV1NSC0PET1ME2#":
        raise InvalidSample("invalid-v2-track")
    version, _, count = struct.unpack_from("<IQI", blob, 16)
    if version != 2 or count != len(pts):
        raise InvalidSample("invalid-v2-track")
    times = struct.unpack_from(f"<{count}Q", blob, 32)
    residual = max(abs(t - times[0] - round((p - pts[0]) * time_base * 10**9))
                   for t, p in zip(times, pts))
    if residual >= 1_000_000 or any(a >= b for a, b in pairwise(times)):
        raise InvalidSample("v2-pts-mismatch")
    return times, residual


def _timed_changes(times, numbers, sends):
    """Match every observation, but time only the first sighting of a change."""
    changes = []
    first = previous = None
    for ts, number in zip(times, numbers):
        matches = [(slot, ts - sent) for slot, sent in sends[number] if 0 <= ts - sent < 10**9]
        if len(matches) != 1:
            raise InvalidSample("unmatched-send")
        slot, age = matches[0]
        if previous is None:
            first = slot
        elif slot != previous + (number - previous) % 128:
            raise InvalidSample("ambiguous-wrap")
        elif slot != previous:
            changes.append((slot, ts, age))
        previous = slot
    if not changes:
        raise InvalidSample("no-timed-changes")
    return changes, first, previous


def measure_timing(times, numbers, fps, calibration):
    """Match first observations of changes to actual pre-send times, in ns."""
    def triples(rows):
        return isinstance(rows, list) and all(isinstance(row, list) and len(row) == 3 and
                                              all(type(n) is int for n in row) for row in rows)

    if not isinstance(calibration, list) or len(calibration) != 2:
        raise InvalidSample("invalid-calibration")
    source, probes = calibration
    if (not isinstance(source, dict) or source.get("fps") != fps or
            type(source.get("startNs")) is not int or not triples(source.get("tape"))):
        raise InvalidSample("invalid-send-log")
    sends = [[] for _ in range(128)]
    last, end = -1, source["startNs"]
    for slot, before, after in source["tape"]:
        if slot <= last or not 0 <= end <= before <= after:
            raise InvalidSample("invalid-send-log")
        sends[slot % 128].append((slot, before))
        last, end = slot, after

    if not triples(probes) or len(probes) != 3 or any(not 0 < p[2] < 4_000_000 for p in probes):
        raise InvalidSample("invalid-clock-probes")
    early, mid, late = probes
    if not early[1] < times[0] < mid[1] < times[-1] < late[1]:
        raise InvalidSample("clock-window")

    def offset(t, a, b):
        return a[0] + Fraction((t - a[1]) * (b[0] - a[0]), b[1] - a[1])

    drift = late[0] - early[0]
    error = mid[0] - offset(mid[1], early, late)
    if abs(error) >= 1_500_000 or abs(drift) >= 2_500_000:
        raise InvalidSample("clock-instability")

    host_times = (ts + round(offset(ts, early, mid) if ts < mid[1] else offset(ts, mid, late))
                  for ts in times)
    observations, _, _ = _timed_changes(host_times, numbers, sends)
    changes = sorted(age for _, _, age in observations)
    n = len(changes)
    return dict(changes=n, medianMs=round(median(changes) / 1e6, 2),
                p95Ms=round(changes[(95 * n - 1) // 100] / 1e6, 2),
                over50ms=sum(age > 50_000_000 for age in changes),
                clockRoundTripMs=round(max(p[2] for p in probes) / 1e6, 3),
                clockDriftMs=round(drift / 1e6, 3), clockResidualMs=round(error / 1e6, 3))


def read_arrivals(filename):
    """One successful final UDP packet per synthetic HP frame, guest CLOCK_BOOTTIME ns."""
    arrivals = []
    try:
        with local_file(filename).open(encoding="utf-8", newline="") as log:
            for line in log:
                match = re.fullmatch(r"M ([0-9]+) ([1-9][0-9]{0,19}) 0(?:\r?\n)?", line)
                if not match or match[1] != str(len(arrivals)):
                    raise InvalidSample("invalid-arrivals")
                ns = int(match[2])
                if ns >= 2**64 or (arrivals and ns <= arrivals[-1]):
                    raise InvalidSample("invalid-arrivals")
                arrivals.append(ns)
    except UnicodeError:
        raise InvalidSample("invalid-arrivals") from None
    if len(arrivals) < 2:
        raise InvalidSample("invalid-arrivals")
    return arrivals


def _recovery(arrivals, observations, index, resumed, recording_end):
    """Observe new IDs from this resume only, including both window endpoints."""
    start = arrivals[resumed]
    end, cutoff = start + 500_000_000, "500ms"
    if recording_end < end:
        end, cutoff = recording_end, "recording-end"
    # A later pause starts at the last packet before its gap, even when
    # none of the frames around that second gap made it to the recording.
    for i in range(resumed + 1, len(arrivals)):
        if arrivals[i - 1] >= end:
            break
        if arrivals[i] - arrivals[i - 1] > 90_000_000:
            end, cutoff = arrivals[i - 1], "next-gap"
            break

    def behind(slot, ts):
        # Include forwarded IDs never seen in the recording and arrivals
        # simultaneous with this observation. Slots are already unwrapped.
        return bisect_right(arrivals, ts) - 1 - slot

    point = start + 100_000_000
    visible = None
    updates = []
    # index is the first changed ID at or beyond the resumed source slot.
    for j in range(index, len(observations)):
        slot, ts, _ = observations[j]
        if ts > end:
            break
        if ts <= point:
            visible = slot
        updates.append((ts - start, behind(slot, ts)))

    def caught(limit):
        for (elapsed, first), (_, second) in pairwise(updates):
            if first <= limit and second <= limit:
                return round(elapsed / 1e6, 3)
        return None

    return dict(coverageMs=round((end - start) / 1e6, 3), cutoff=cutoff, updates=len(updates),
                firstMs=round(updates[0][0] / 1e6, 3) if updates else None,
                firstBehind=updates[0][1] if updates else None,
                meanBehind2to8=round(sum(n for _, n in updates[1:8]) / 7, 3) if len(updates) >= 8 else None,
                behindAt100Ms=behind(visible, point) if visible is not None and point <= end else None,
                within3Ms=caught(3), within2Ms=caught(2))


def measure_arrivals(times, numbers, arrivals):
    sends = [[] for _ in range(128)]
    for slot, ts in enumerate(arrivals):
        sends[slot % 128].append((slot, ts))
    observations, first, last = _timed_changes(times, numbers, sends)
    changes = sorted(age for _, _, age in observations)
    # Count all source intervals inside the observed span, even skipped IDs.
    gaps = sorted(arrivals[i] - arrivals[i-1] for i in range(first + 1, last + 1))

    def rank(values, percentile):
        return round(values[(percentile * len(values) - 1) // 100] / 1e6, 3)

    result = dict(changes=len(changes), medianMs=round(median(changes) / 1e6, 3),
                  p95Ms=rank(changes, 95), p99Ms=rank(changes, 99), maxMs=rank(changes, 100),
                  over50ms=sum(age > 50_000_000 for age in changes), sourceIntervals=len(gaps),
                  sourceP95Ms=rank(gaps, 95), sourceMaxMs=rank(gaps, 100))
    # A buffered picture can mask a pause. Separate the visible hold from
    # the time to the first newly observed ID after forwarding resumes.
    # The first ID in the recording may already have been held for a while.
    for index, ((prev, before, _), (slot, after, _)) in enumerate(pairwise(observations), 1):
        for i in range(prev + 1, slot + 1):
            gap = arrivals[i] - arrivals[i - 1]
            if gap > 90_000_000:
                result.setdefault("resumes", []).append(dict(
                    sourceGapMs=round(gap / 1e6, 3),
                    visibleGapMs=round((after - before) / 1e6, 3),
                    afterResumeMs=round((after - arrivals[i]) / 1e6, 3),
                    skippedBefore=i - 1 - prev, skippedAfter=slot - i))
                result.setdefault("recovery", []).append(
                    _recovery(arrivals, observations, index, i, times[-1]))
    return result


def analyze(filename, fps=60, timing=None, arrivals=None):
    if arrivals is not None and timing is not None:
        raise InvalidSample("conflicting-timing")
    if arrivals is not None and fps != 60:
        raise InvalidSample("arrivals-require-60hz")
    # Force the local MOV/MP4 demuxer and disable external track references.
    path = local_file(filename)
    if arrivals is not None:
        stamps = read_arrivals(arrivals)
    if timing is not None:
        try:
            calibration = json.loads(local_file(timing).read_bytes())
        except (json.JSONDecodeError, UnicodeError):
            raise InvalidSample("invalid-calibration") from None
    source = ["-threads", "1", "-err_detect", "explode", "-protocol_whitelist", "file",
              "-f", "mov", "-enable_drefs", "0", "-use_absolute_path", "0", "-i", str(path)]
    # Decoded frame PTS, not packet DTS or sorted values. The latter could
    # conceal broken timestamps or associate a B-frame with the wrong marker.
    probe = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v", "-show_entries",
                            "frame=pts,width,height:stream=width,height,nb_frames,time_base:stream_side_data=rotation",
                            "-of", "json", *source], capture_output=True, timeout=90)
    if probe.returncode or probe.stderr:
        raise InvalidSample("probe-failed")
    try:
        info = json.loads(probe.stdout)
        video, = info["streams"]
        width, height = video["width"], video["height"]
        time_base = Fraction(video["time_base"])
        frames = info["frames"]
        pts = [f["pts"] for f in frames]
        count = int(video["nb_frames"])
    except (KeyError, TypeError, ValueError, ZeroDivisionError):
        raise InvalidSample("invalid-metadata") from None
    if len(pts) < 2 or len(pts) != count:
        raise InvalidSample("frame-count")
    if (any(d.get("rotation") for d in video.get("side_data_list", [])) or
            any((f.get("width"), f.get("height")) != (width, height) for f in frames)):
        raise InvalidSample("unsupported-layout")
    (w, h, x, y), pairs = region(width, height)
    command = ["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-filter_threads", "1", "-noautorotate",
               *source, "-map", "0:v:0", "-an", "-sn", "-vf", f"format=gray,crop={w}:{h}:{x}:{y}",
               "-fps_mode", "passthrough", "-enc_time_base", "1/1000000", "-threads", "1",
               "-pix_fmt", "gray", "-f", "rawvideo", "pipe:1"]
    numbers = []
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as decoder:
        try:
            while pixels := decoder.stdout.read(w * h):
                if len(pixels) != w * h or len(numbers) >= count:
                    raise InvalidSample("frame-count")
                numbers.append(read_number(pixels, pairs))
        finally:
            decoder.stdout.close()
            if len(numbers) != count:
                decoder.kill()
        if decoder.wait() or len(numbers) != count:
            raise InvalidSample("decode-failed")
    result = summarize(pts, numbers, time_base, fps)
    if timing is not None or arrivals is not None:
        track = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", *source,
                                "-map", "0:2", "-c", "copy", "-f", "data", "pipe:1"],
                               capture_output=True, timeout=90)
        if track.returncode or track.stderr:
            raise InvalidSample("missing-v2-track")
        times, residual = capture_times(track.stdout, pts, time_base)
        if arrivals is not None:
            measurement = result["arrivals"] = measure_arrivals(times, numbers, stamps)
        else:
            measurement = result["timing"] = measure_timing(times, numbers, fps, calibration)
        measurement["ptsResidualMs"] = round(residual / 1e6, 3)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recording", help="An existing local MP4 containing only the synthetic desktop")
    parser.add_argument("--motion-fps", type=int, choices=(30, 59, 60), default=60)
    logs = parser.add_mutually_exclusive_group()
    logs.add_argument("--timing", help="Local JSON [source, probes] for a matching screenrecord V2 clip")
    logs.add_argument("--arrivals", help="Local final UDP packet timestamps for a 60 Hz numbered HP V2 clip")
    args = parser.parse_args()
    try:
        result = analyze(args.recording, args.motion_fps, args.timing, args.arrivals)
    except InvalidSample as exc:
        result = exc.details
    except (OSError, subprocess.SubprocessError):
        result = dict(valid=False, reason="file-or-tool-unavailable")
    print(json.dumps(result, allow_nan=False))
    return 0 if result["valid"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
