"""QA-only QPC comparison across a native client and the local resize fixture.

The peer still rejects every stale packet. Never infer a send time from a
receive timestamp. The final send per socket bounds all earlier sends,
because a single worker owns both sockets through a transition.
"""

import ctypes
import re
from dataclasses import dataclass, field


def counter(function="QueryPerformanceCounter"):
    value = ctypes.c_int64()
    if not getattr(ctypes.windll.kernel32, function)(ctypes.byref(value)) or value.value <= 0:
        raise OSError("QPC unavailable")
    return value.value


@dataclass
class Answer:
    start: int
    end: int
    # Cumulative number of successfully validated packets processed before this answer.
    valid: tuple[int, int]
    prior: list[int] = field(default_factory=lambda: [0, 0])
    first: int | None = None
    last: int | None = None

    def rejected(self, channel, when):
        self.prior[channel] += 1
        if self.first is None:
            self.first = when
        self.last = when


def _events(log, label, fields):
    rows = []
    for line in log.splitlines():
        if not line.startswith(label):
            continue
        if not re.fullmatch(label + rb"(?: [0-9]{1,20}){" + str(fields).encode() + rb"}", line):
            raise ValueError("invalid event")
        rows.append(tuple(map(int, line.split()[1:])))
    if len(rows) != 3:
        raise ValueError("missing or extra events")
    return rows


def last_send(start, end, answer, read):
    """Intervals that touch a boundary remain ambiguous."""
    if end < answer.start:
        return "before-write"
    if start > read:
        return "after-read"
    if start > answer.end and end < read:
        return "between-write-and-read"
    return "overlap"


def summarize(log, answers, peer, hz):
    reads = _events(log, b"HU:RESIZE_READ", 3)
    swaps = _events(log, b"HU:RESIZE_SWAP", 9)
    if len(answers) != 3 or not 1 <= hz <= 1_000_000_000:
        raise ValueError("incomplete timing")
    if sum(sum(a.prior) for a in answers) != peer["rejectedPriorFeedback"]:
        raise ValueError("missing prior feedback")
    if answers[0].valid != (0, 0) or any(answers[0].prior):
        raise ValueError("prior to first stream")
    results = []
    previous_commit = 0
    for index, (answer, reading, swap) in enumerate(zip(answers, reads, swaps, strict=True)):
        old, new, commit, *channels = swap
        generation, read, dispatch = reading
        if old != index or new != index + 1 or generation != new:
            raise ValueError("generation sequence")
        if not (
            previous_commit < answer.start <= read <= dispatch <= commit
            and answer.start <= answer.end
        ):
            raise ValueError("control sequence")
        if not index:
            if any(channels):
                raise ValueError("unexpected feedback before activation")
            previous_commit = commit
            continue

        def offset(t, origin=answer.end):
            return round((t - origin) * 1_000_000 / hz, 3)

        item = {
            "offer": new,
            "writeUs": -offset(answer.start),
            "readUs": offset(read),
            "dispatchUs": offset(dispatch),
            "activatedUs": offset(commit),
        }
        if sum(answer.prior):
            if (
                answer.first is None
                or answer.last is None
                or not answer.end <= answer.first <= answer.last
            ):
                raise ValueError("invalid observation order")
            item.update(firstOldUs=offset(answer.first), lastOldUs=offset(answer.last))
        for channel, name in enumerate(("audio", "video")):
            count, begin, end = channels[channel * 3 : channel * 3 + 3]
            received = answer.valid[channel] - answers[index - 1].valid[channel]
            late = answer.prior[channel]
            if count != received + late or received < 0:
                raise ValueError("feedback accounting")
            record = {"sent": count, "valid": received, "rejectedPrior": late}
            if count:
                if not previous_commit <= begin <= end <= commit:
                    raise ValueError("invalid send interval")
                record.update(
                    lastBeginUs=offset(begin),
                    lastEndUs=offset(end),
                    interval=last_send(begin, end, answer, read),
                )
            elif begin or end:
                raise ValueError("time without send")
            item[name] = record

        results.append(item)
        previous_commit = commit
    return results
