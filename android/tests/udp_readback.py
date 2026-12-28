"""Optional socket counters on the disposable loopback emulator only.

The UDP test endpoints are IPv4 loopback ports 5900 and 5901. Restrict
the shell read to those entries plus the column header, then validate
ownership. Never export a row, address, UID, socket id or kernel pointer.
"""

import re
import subprocess

CHANNELS = {"0100007F:170C": "audio", "0100007F:170D": "video"}
FILTER = r"^[[:space:]]*(sl[[:space:]]|[0-9]+:[[:space:]]+0100007F:170[CD][[:space:]])"
FIELDS = ("reads", "idle", "errors", "changes", "audioDrops", "videoDrops", "audioPeakRx", "videoPeakRx")
HEADER = "sl local_address rem_address st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode ref pointer drops"


def table(text, uid):
    """Parse the Linux /proc/net/udp format with grouped tx:rx and tr:tm fields."""
    lines = text.splitlines()
    if not lines or lines[0].split() != HEADER.split() or len(lines) > 3:
        raise ValueError("unavailable UDP counters")
    sample = {}
    for line in lines[1:]:
        cols = line.split()
        if (
            len(cols) != 13 or cols[1] not in CHANNELS or cols[7] != uid
            or not re.fullmatch(r"(00000000:0000|0100007F:[0-9A-F]{4})", cols[2])
            or not re.fullmatch(r"[0-9A-Fa-f]{8}:[0-9A-Fa-f]{8}", cols[4])
            or not re.fullmatch(r"[1-9][0-9]{0,19}", cols[9])
            or not re.fullmatch(r"[0-9]{1,10}", cols[12]) or int(cols[12]) >= 2**32
        ):
            raise ValueError("unexpected UDP row")
        channel = CHANNELS[cols[1]]
        if channel in sample:
            raise ValueError("ambiguous UDP counter")
        sample[channel] = (cols[9], int(cols[12]), int(cols[4][9:], 16))
    if sample and (len(sample) != 2 or sample["audio"][0] == sample["video"][0]):
        raise ValueError("incomplete UDP pair")
    return sample


class SocketCounters:
    def __init__(self):
        self.uid = None
        self.last = None
        self.interrupted = False
        self.record = dict(reads=0, idle=0, errors=0, changes=0)

    def sample(self, device, package):
        if self.record["errors"]:
            return
        try:
            if self.uid is None:
                uid = device.shell("run-as", package, "id", "-u", timeout=2)
                if not re.fullmatch(r"[1-9][0-9]{4,9}", uid):
                    raise ValueError("unconfirmed UID")
                self.uid = uid
            current = table(device.shell("grep", "-E", FILTER, "/proc/net/udp", timeout=2), self.uid)
            if not current:
                self.record["idle"] += 1
                self.interrupted = self.last is not None
                return
            changed = self.interrupted
            for channel, (identity, drops, queue) in current.items():
                if self.last is not None:
                    previous, count, _ = self.last[channel]
                    if previous != identity or drops < count:
                        changed = True
                # A snapshot is a lower bound, including any drops before
                # the first poll on this newly launched test app's socket.
                for label, value in (("Drops", drops), ("PeakRx", queue)):
                    key = channel + label
                    self.record[key] = max(value, self.record.get(key, 0))
            self.record["changes"] += int(changed)
            self.record["reads"] += 1
            self.interrupted = False
            self.last = current
        except (OSError, UnicodeError, ValueError, subprocess.SubprocessError):
            self.record["errors"] += 1

    def report(self):
        return self.record.copy()


def issues(record):
    if (not isinstance(record, dict)
            or any(type(record.get(key)) is not int or record[key] < 0 for key in FIELDS)
            or record["reads"] < 2 or record["errors"] or record["changes"]):
        return ["udp-readback"]
    return ["udp-drops"] if record["videoDrops"] or record["audioDrops"] else []
