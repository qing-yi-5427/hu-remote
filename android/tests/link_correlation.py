"""Offline only. Correlate video delivery gaps with independent Mac/PC probes.

All event times are relative to the first measurement window. Probe clocks
are compared by intervals. Only interface counters need approximate Mac clock
alignment. They include *all* traffic on that interface, not just video.
"""
from bisect import bisect_left, bisect_right
from collections import Counter, defaultdict
from itertools import pairwise
from math import ceil, isfinite
from statistics import median
from typing import NamedTuple

if __package__:
    from .hp_link import LIMIT, timing
else:
    from hp_link import LIMIT, timing

MS = 1_000_000
EDGE = 10 * MS
TOLERANCE = 25 * MS


class _Gap(NamedTuple):
    start: int
    end: int
    window: int
    drift: int
    suspend: int
    detail: dict


def _window(windows, start, end):
    for i, (a, b) in enumerate(windows, 1):
        if a <= start and end < b:
            return i
        if start < b and end >= a:
            return -1  # straddles a boundary
    return 0


def _stamp(row):
    return row[1] - row[2] + row[3]  # read - kernel age + realtime offset change


def _lane(windows, rows, sends, offset):
    if offset is None or not sends or len(sends) < 2 or not rows or len(rows) < 2:
        return {"available": False}, []
    if (any(len(r) != 5 or not all(type(v) is int for v in r) or not 0 <= r[0] <= 0xffffffff
            or r[1] < 0 or not -1 <= r[2] < 2_000 * MS for r in rows)
            or any(len(p) != 2 or not all(type(v) is int and v >= 0 for v in p) for p in sends)
            or any(b[1] <= a[1] for a, b in pairwise(sends))):
        raise ValueError("Invalid probe record")
    result = timing(rows, sends)
    stats = {k: result[k] for k in ("received", "missing", "duplicates", "discontinuities",
                                    "invalidIntervals", "matchedIntervals")}
    valid = {g["sequence"] for g in result["gaps"] if g["matched"]}
    sent = dict(sends)
    seen = Counter(r[0] for r in rows)
    gaps = []
    for i, (p, q) in enumerate(pairwise(rows), 1):
        n = q[0]
        if n not in valid or seen[n] != 1 or seen[n-1] != 1:
            continue
        kernel = _stamp(q) - _stamp(p)
        send = (sent[n] - sent[n-1]) * 1000
        if kernel <= LIMIT or send > LIMIT:
            continue
        end = offset + q[1] - q[2]
        first = rows[i:i+4]
        block_send = block_kernel = compressed = None
        if (len(first) == 4 and all(r[0] == n+j and seen[n+j] == 1 for j, r in enumerate(first))
                and timing(first, [(r[0], sent[r[0]]) for r in first])["matchedIntervals"] == 3):
            block_send = (sent[n+3] - sent[n]) / 1000
            block_kernel = (_stamp(first[-1]) - _stamp(q)) / MS
            compressed = block_send > LIMIT / MS and block_kernel < 1
        detail = dict(sequence=n, endMs=end/MS, sendMs=send/MS, kernelMs=kernel/MS, queueMs=q[2]/MS,
                      first4SendMs=block_send, first4KernelMs=block_kernel, compressed=compressed)
        gaps.append(_Gap(end-kernel, end, _window(windows, end-kernel, end), q[3], q[4], detail))
    stats.update(available=True, sent=len(sent), maxSendMs=max((b[1]-a[1])/1000 for a, b in pairwise(sends)),
                 inside=sum(g.window > 0 for g in gaps), outside=sum(g.window == 0 for g in gaps),
                 boundary=sum(g.window < 0 for g in gaps))
    return stats, gaps


def _interface(host, rows, offset):
    """Fit the low-delay envelope, not a one-way transit time or exact clock."""
    if (not rows or not host.get("tx") or host.get("txAvailable") != 1 or type(host.get("txStartUs")) is not int or
            host.get("txReadErrors") or host.get("txMissedSlots") or offset is None):
        return None
    sent = dict(host["probes"])
    bins = defaultdict(list)
    for n, t, age, _, _ in rows:
        if age >= 0:
            x = sent[n] * 1000
            bins[x // (10_000 * MS)].append((x, t - age + offset - x))
    points = [(median(x for x, _ in group), sorted(y for _, y in group)[ceil(.02*len(group))-1])
              for group in bins.values() if len(group) >= 25]
    if not points:
        return None
    slopes = [(d-b)/(c-a) for i, (a, b) in enumerate(points) for c, d in points[i+1:] if c-a > 10_000*MS]
    drift = median(slopes) if slopes else 0
    shift = median(y-drift*x for x, y in points)
    if abs(drift) > .0005 or any(abs(y-drift*x-shift) > EDGE/2 for x, y in points):
        return None
    times = [host["txStartUs"]]
    totals = [0]
    for t, size in host["tx"]:
        if type(size) is not int or size < 0 or type(t) is not int or t <= times[-1]:
            return None
        times.append(t)
        totals.append(totals[-1] + size)
    times = [round(t * 1000 * (1+drift) + shift) for t in times]

    def sample(a, b):
        # Use only whole counter intervals inside both kernel gaps. Do not
        # interpolate across missing history or the uncertain clock edges.
        start, end = a + EDGE, b - EDGE
        if times[0] > start or times[-1] < end:
            return None
        i, j = bisect_left(times, start), bisect_right(times, end)-1
        if (i >= j or times[i]-start > 2*EDGE or end-times[j] > 2*EDGE or
                any(v-u > 2*EDGE for u, v in pairwise(times[i:j+1]))):
            return None
        elapsed = times[j]-times[i]
        size = totals[j]-totals[i]
        return dict(samples=j-i, durationMs=elapsed/MS, bytes=size, MBps=round(size*1000/elapsed, 4))
    return sample


def _matches(g, start, end, window):
    overlap = min(g.end, end) - max(g.start, start)
    return (g.window == window and abs(g.end-end) <= TOLERANCE and
            2*overlap >= min(g.end-g.start, end-start))


def _paired(a, b):
    return (a is not None and b is not None and _matches(a, b.start, b.end, b.window)
            and abs(a.drift-b.drift) < MS and abs(a.suspend-b.suspend) < MS)


def analyze(report):
    """Return a JSON-ready allowlist. Only fully contained video gaps can match.

    Match one distinct kernel gap per lane, with at least half the shorter
    interval overlapping and ends within 25 ms. Require contiguous sequences
    and a real send interval <= 50 ms. Ranges cover paired video events only.
    """
    segments = report["segments"]
    windows = [(p["startNs"], p["endNs"]) for p in segments]
    if (any(type(a) is not int or type(b) is not int or b <= a for a, b in windows)
            or any(a[1] > b[0] for a, b in pairwise(windows))):
        raise ValueError("Invalid timing windows")
    control, host = report.get("control") or {}, report.get("hostTx") or {}
    offset = control.get("offsetNs")
    if offset is not None and type(offset) is not int:
        raise ValueError("Invalid tablet offset")
    lanes, gaps = {}, {}
    for lane, sends in (("pc", control.get("sent")), ("mac", host.get("probes"))):
        lanes[lane], gaps[lane] = _lane(windows, control.get(lane, []), sends, offset)
    interface = _interface(host, control.get("mac", []), offset) if lanes["mac"]["available"] else None
    outside = sum(g.window == 0 and sum(_paired(g, p) for p in gaps["pc"]) == 1 for g in gaps["mac"])
    events = []
    values = defaultdict(list)
    excluded = 0
    for window, p in enumerate(segments, 1):
        for kind, at, length in p.get("observedEvents", []):
            if kind != 1 or length <= LIMIT/MS:
                continue
            if not isfinite(at) or not isfinite(length):
                raise ValueError("Non-finite video timing")
            end, width = round(at*MS), round(length*MS)
            if _window(windows, end-width, end) != window:
                excluded += 1
                continue
            event = dict(window=window, endMs=at, videoGapMs=length, recoverySkewUs=None, interfaceTx=None)
            found = {}
            for lane, items in gaps.items():
                hits = [g for g in items if _matches(g, end-width, end, window)]
                event[lane] = None
                if len(hits) == 1:
                    found[lane] = g = hits[0]
                    event[lane] = g.detail
                    items.remove(g)
            a, b = found.get("mac"), found.get("pc")
            if _paired(a, b):
                skew = abs((a.end+a.drift) - (b.end+b.drift)) / 1000
                event["recoverySkewUs"] = skew
                values["recoverySkewUs"].append(skew)
                for lane in found:
                    for key in ("kernelMs", "sendMs", "queueMs", "first4SendMs", "first4KernelMs"):
                        if event[lane][key] is not None:
                            values[lane + key[0].upper() + key[1:]].append(event[lane][key])
                if interface:
                    tx = event["interfaceTx"] = interface(max(a.start, b.start), min(a.end, b.end))
                    if tx:
                        values["interfaceMBps"].append(tx["MBps"])
            events.append(event)
    ranges = {k: dict(count=len(v), minimum=min(v), median=round(median(v), 7), maximum=max(v))
              for k, v in values.items()}
    compressed = sum(e["recoverySkewUs"] is not None and e["mac"]["compressed"] is True
                     and e["pc"]["compressed"] is True for e in events)
    return dict(videoEvents=len(events), excludedVideoEvents=excluded, paired=len(values["recoverySkewUs"]),
                compressedPairs=compressed, pairedOutside=outside, lanes=lanes, events=events, ranges=ranges)


def scan_alignment(samples, gaps, windows, uncertainty_ms):
    """Compare radio counter deltas to gap recoveries, all times in relative ms.

    A counter at t describes (previous t, t]. Count whole bins only if both
    edges are observed within the same measurement window even at the clock
    bounds. A recovery may be unambiguous when the gap itself crosses a bin
    boundary. Do not infer a scan's start, duration or initiator from a bin.
    """
    def number(v):
        return type(v) in (int, float) and isfinite(v)

    gaps, windows = list(gaps), list(windows)
    stamps = [s["atMs"] for s in samples]
    if (not number(uncertainty_ms) or uncertainty_ms < 0 or
            not all(number(t) for t in stamps) or any(b <= a for a, b in pairwise(stamps)) or
            any(not number(a) or not number(b) or a >= b for a, b in [*windows, *gaps]) or
            any(a[1] > b[0] for a, b in pairwise(windows))):
        raise ValueError("Invalid radio clock or observation interval")

    bins = []
    for i, (left, right) in enumerate(pairwise(stamps), 1):
        changes = samples[i].get("scanDeltaMs")
        if changes is not None and (not isinstance(changes, list) or
                                    any(type(d) is not int or d < 0 for d in changes)):
            raise ValueError("Invalid scan counter delta")
        state = ("increased" if any(changes) else "unchanged") if changes else "unknown"
        full = any(a <= left-uncertainty_ms and right+uncertainty_ms <= b for a, b in windows)
        bins.append(dict(endMs=right, state=state, complete=full, ambiguous=False,
                         recoveries=0, contained=0))
    unmatched = 0
    for start, end in gaps:
        j = bisect_left(stamps, end)
        if (not 0 < j < len(stamps) or stamps[j-1]+uncertainty_ms >= end or
                end > stamps[j]-uncertainty_ms or
                not any(a <= start and end <= b for a, b in windows)):
            unmatched += 1
            # An uncertain endpoint is not a confirmed zero on either side.
            for left, interval in zip(stamps, bins):
                if left-uncertainty_ms < end <= interval["endMs"]+uncertainty_ms:
                    interval["ambiguous"] = True
            continue
        bins[j-1]["recoveries"] += 1
        bins[j-1]["contained"] += int(start > stamps[j-1]+uncertainty_ms)
    result = {}
    for state in ("increased", "unchanged", "unknown"):
        group = [b for b in bins if b["state"] == state]
        full = [b for b in group if b["complete"] and not b["ambiguous"]]
        result[state] = dict(complete=len(full), withRecovery=sum(b["recoveries"] > 0 for b in full),
                             inComplete=sum(b["recoveries"] for b in full),
                             allRecoveries=sum(b["recoveries"] for b in group),
                             wholeGaps=sum(b["contained"] for b in group))
    return dict(uncertaintyMs=uncertainty_ms, unmatched=unmatched, counts=result, bins=bins)


def compare_scans(report):
    """Offline use with a real two-source run or a PC-only Wi-Fi trial."""
    samples, margin = report["radio"], report["uncertaintyMs"]
    result = {}
    if "segments" in report:
        windows = [(p["startNs"]/MS, p["endNs"]/MS) for p in report["segments"]]
        if all(isinstance(p.get("observedEvents"), list) for p in report["segments"]):
            gaps = [(e["endMs"]-e["videoGapMs"], e["endMs"]) for e in analyze(report)["events"]]
            result["video"] = scan_alignment(samples, gaps, windows, margin)
        else:
            result["video"] = None
        control = report["control"]
        sources = [("pc", control["sent"]), ("mac", report["hostTx"]["probes"])]
        offset = control["offsetNs"]
    else:
        control = report
        sources = [("pc", report["sent"])]
        offset = 0
    for lane, sent in sources:
        rows = control[lane]
        stats, events = _lane([], rows, sent, offset)
        # No negative cases can be inferred through a hole in the probe trace.
        if (not stats["available"] or stats["matchedIntervals"] != len(sent)-1 or
                stats["missing"] or stats["duplicates"] or stats["invalidIntervals"] or
                stats["maxSendMs"] > LIMIT/MS):
            result[lane] = None
            continue
        coverage = [(rows[i][1]-rows[i][2]+offset)/MS for i in (0, -1)]
        result[lane] = scan_alignment(samples, [(g.start/MS, g.end/MS) for g in events],
                                      [coverage], margin)
    return result
