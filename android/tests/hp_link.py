"""One-device timing experiment, not part of the client.

The receiver accepts only bounded, tagged probe datagrams. The destination must
be the already authorized, connected Android tablet. No discovery, network
enumeration, packet capture or Mac session is performed by this module.
"""

import argparse
import collections
import hashlib
import ipaddress
import json
import math
import re
import secrets
import select
import socket
import struct
import subprocess
import threading
import time
from bisect import bisect_left, bisect_right
from contextlib import ExitStack, contextmanager
from pathlib import Path

SECOND = 1_000_000_000
LIMIT = 50_000_000
MAX_UPLINK = 360 * 50


def private_address(value):
    ip = ipaddress.IPv4Address(value)
    if not any(ip in ipaddress.IPv4Network(cidr)
               for cidr in ("192.168.0.0/16", "172.16.0.0/12", "10.0.0.0/8")):
        raise ValueError("Only the authorized private network is supported")
    return str(ip)


def read_trace(body, *, duplex=False):
    """Return relative Android times in ns. The third timestamp is a duration."""
    records = [[], []]
    sent, errors, started = [], [], []
    has_starts = None
    last = -1
    skipped = None
    end = None
    for line in body.splitlines():
        parts = line.split()
        if not parts or end is not None:
            raise ValueError("Unexpected trailing data")
        if parts[0] == "R" and len(parts) == 7 and last == -1 and skipped is None:
            lane, seq, read, age, wall_drift, suspend = map(int, parts[1:])
            if (lane not in (0, 1) or not 0 <= seq <= 0xffffffff or read < 0
                    or age < -1 or age >= 2 * SECOND):
                raise ValueError("Invalid marker")
            records[lane].append([seq, read, age, wall_drift, suspend])
        elif duplex and parts[0] == "U" and len(parts) in (4, 5) and skipped is None:
            seq, when, error = map(int, parts[1:4])
            if (seq != len(sent)+len(errors) or seq >= MAX_UPLINK or when <= last or
                    when > 360*SECOND or not 0 <= error <= 4095):
                raise ValueError("Invalid uplink marker")
            # Legacy U records omit the pre-send stamp. Do not mix formats.
            if has_starts is not None and has_starts != (len(parts) == 5):
                raise ValueError("Mixed uplink timestamp formats")
            has_starts = len(parts) == 5
            if has_starts:
                before = int(parts[4])
                if not max(0, last) <= before <= when:
                    raise ValueError("Invalid uplink send interval")
                if not error:
                    started.append([seq, before])
            last = when
            if error:
                errors.append([seq, when, error])
            else:
                sent.append([seq, when])
        elif duplex and parts[0] == "UP" and len(parts) == 3 and skipped is None:
            attempts, skipped = map(int, parts[1:])
            if (not records[0] or records[1] or attempts != len(sent)+len(errors)
                    or skipped < 0 or attempts+skipped > MAX_UPLINK):
                raise ValueError("Invalid uplink counters")
        elif parts[0] == "END" and len(parts) == 6:
            end = list(map(int, parts[1:]))
        else:
            raise ValueError("Unexpected probe output")
    if end is None or end[0] != sum(map(len, records)) or not end[-1]:
        raise ValueError("Incomplete probe")
    if end[2] or end[3] != sum(row[2] == -1 for rows in records for row in rows):
        raise ValueError("Unexpected input or timing metadata")
    report = dict(pc=records[0], mac=records[1], loadPackets=end[1], invalid=end[3])
    if duplex:
        if skipped is None:
            raise ValueError("Incomplete uplink")
        report["uplink"] = dict(sent=sent, errors=errors, skippedSlots=skipped)
        if has_starts:
            report["uplink"]["sendStartedNs"] = started
    return report


def span_ms(value_ns):
    return round(value_ns / 1e6, 3)


def distribution(values):
    if not values:
        return None
    values = sorted(values)
    return dict(median=span_ms(values[(len(values)-1)//2]),
                p95=span_ms(values[math.ceil(.95*len(values))-1]),
                p99=span_ms(values[math.ceil(.99*len(values))-1]),
                maximum=span_ms(values[-1]), over50=sum(x > LIMIT for x in values))


def timing(rows, transmissions, start=None, end=None):
    """Match contiguous sequence numbers before attributing any interval.

    Use actual send timestamps (microseconds), not nominal rate. An input
    gap with missing packets remains visible but is not a matched stall.
    A clock step or Android suspend invalidates the affected interval.
    """
    sent = dict(transmissions)
    if len(sent) != len(transmissions):
        raise ValueError("Duplicate sequence numbers in sender")
    # A second copy just outside a trimmed window also makes the endpoint
    # ambiguous. Preserve it for raw read/queue stats, not gap attribution.
    occurrences = collections.Counter(r[0] for r in rows)
    if start is not None or end is not None:
        if start is None or end is None or start >= end:
            raise ValueError("Missing or reversed clock bounds")
        rows = [r for r in rows if start <= r[1] < end]
    if len(rows) < 2:
        raise ValueError("Not enough observations")
    seqs = [row[0] for row in rows]
    if any(seq not in sent for seq in seqs):
        raise ValueError("Missing sender timings")
    total = len(sent) if start is None else max(seqs)-min(seqs)+1
    samples = collections.defaultdict(list)
    gaps = []
    invalid = discontinuities = 0
    last_read = None
    for seq, read, age, _, _ in rows:
        if last_read is not None and read < last_read:
            raise ValueError("Non-monotonic read time")
        last_read = read
        if age >= 0:
            samples["queue"].append(age)
    for p, q in zip(rows, rows[1:]):
        seq, t1, age1, drift1, sleep1 = p
        nxt, t2, age2, drift2, sleep2 = q
        send_ns = (sent[nxt] - sent[seq]) * 1000
        elapsed = t2 - t1
        samples["reads"].append(elapsed)
        ordered = nxt == seq+1 and send_ns > 0
        discontinuities += int(not ordered)
        unique = ordered and occurrences[seq] == occurrences[nxt] == 1
        # SO_TIMESTAMPNS is in wall time, not boot time. Check the delta
        # before converting the stamp rather than mixing the two clocks.
        valid = min(age1, age2) >= 0 and abs(drift2-drift1) < 1_000_000 and abs(sleep2-sleep1) < 1_000_000
        # Retain tiny reversals as invalid (GRO/driver stamp reordering).
        k = elapsed + drift2-drift1 + age1-age2
        valid = valid and k >= 0
        if not valid:
            invalid += 1
        if unique:
            samples["sends"].append(send_ns)
        if valid and unique:
            samples["kernel"].append(k)
            samples["excess"].append(max(0, k-send_ns))
        if elapsed > LIMIT or (valid and k > LIMIT) or (ordered and send_ns > LIMIT):
            gaps.append(dict(sequence=nxt, endMs=span_ms(t2), readMs=span_ms(elapsed),
                             kernelMs=span_ms(k) if valid else None,
                             sendMs=span_ms(send_ns) if ordered else None,
                             queueMs=span_ms(age2) if valid else None,
                             matched=valid and unique,
                             excessMs=span_ms(k-send_ns) if valid and unique else None))
    return dict(seconds=round((rows[-1][1]-rows[0][1])/SECOND, 4), received=len(rows),
                missing=total-len(set(seqs)), duplicates=len(seqs)-len(set(seqs)),
                discontinuities=discontinuities, invalidIntervals=invalid,
                matchedIntervals=len(samples["kernel"]), gaps=gaps,
                **{k+"Ms": distribution(samples[k]) for k in ("reads","sends","kernel","queue","excess")})


def _send_starts(lane, unit):
    """Validate serial send windows. PC completion times are floored to us."""
    rows = lane.get("sendStartedNs", [])
    if not isinstance(rows, list) or len(rows) != len(lane["sent"]):
        raise ValueError("Incomplete send windows")
    starts = {}
    previous = 0
    for (seq, after), (n, before) in zip(lane["sent"], rows):
        if (n != seq or n in starts or type(before) is not int or type(after) is not int
                or not previous <= before <= after*unit + unit-1):
            raise ValueError("Invalid send window")
        starts[n] = before
        previous = max(before, after*unit)
    return starts


def duplex_timing(report):
    """Compare Android kernel gaps with PC *user-space* receive gaps.

    Only the pre-send stamp is guaranteed to precede the peer's read. Use
    both directions to constrain the local PC-minus-Android clock offset.
    A pair must overlap by at least half the shorter gap at both extremes.
    Legacy captures retain the original estimate: a send may have returned
    after delivery, so that offset range is not a guaranteed bound.
    """
    up = report["uplink"]
    sent, received = dict(up["sent"]), up["received"]
    bounded = "sendStartedNs" in report or "sendStartedNs" in up
    if bounded:
        down_start = _send_starts(report, 1000)
        up_start = _send_starts(up, 1)
    else:
        up_start = sent
    if (len(sent) != len(up["sent"]) or any(n not in sent for n, _ in received)
            or any(b <= a for (_, a), (_, b) in zip(up["sent"], up["sent"][1:]))):
        raise ValueError("Invalid uplink timing")
    reads = [t for _, t in received]
    counts = collections.Counter(n for n, _ in received)
    gaps, intervals, valid = [], [], []
    for (i, a), (j, b) in zip(received, received[1:]):
        if b < a:
            raise ValueError("Reversed uplink read")
        intervals.append(b-a)
        ordered = j == i+1 and counts[i] == counts[j] == 1
        delta = sent[j]-sent[i] if ordered else None
        # The actual handoff can be anywhere inside each send call.
        valid.append(ordered and 0 < delta and sent[j]-up_start[i] <= LIMIT)
        if b-a > LIMIT or not valid[-1]:
            gaps.append(dict(sequence=j, endMs=span_ms(b), readMs=span_ms(b-a), matched=valid[-1],
                             sendMs=span_ms(delta) if ordered else None))

    pc, tx = report["pc"], dict(report["sent"])
    down = timing(pc, report["sent"])
    candidates = {g["sequence"] for g in down["gaps"] if g["matched"]}
    seen = collections.Counter(r[0] for r in pc)
    # Android read is causally after receipt. Its estimated kernel time
    # (read - age) is useful for gaps but mixes two separately read clocks.
    lower = [(t, down_start[n]-t if bounded else tx[n]*1000 - (t-age))
             for n, t, age, _, _ in pc if age >= 0 and seen[n] == 1]
    upper = [(up_start[n], t-up_start[n]) for n, t in received if counts[n] == 1]
    events = []
    for p, q in zip(pc, pc[1:]):
        n = q[0]
        if n not in candidates or seen[n] != 1 or seen[p[0]] != 1:
            continue
        start, end = p[1]-p[2], q[1]-q[2]
        kernel = end-start + q[3]-p[3]
        # PC completion stamps are truncated, so allow the full remaining
        # 999 ns in both interval bounds. Uncertain attribution stays null.
        min_send = (down_start[n]-tx[p[0]]*1000-999 if bounded else (tx[n]-tx[p[0]])*1000)
        if kernel <= LIMIT or min_send > LIMIT:
            continue
        event = dict(sequence=n, endMs=span_ms(end), kernelMs=span_ms(kernel), paired=None)
        events.append(event)
        if bounded and tx[n]*1000+999-down_start[p[0]] > LIMIT:
            event["sendUncertain"] = True
            continue
        floors = [v for t, v in lower if abs(t-end) <= 2*SECOND]
        ceilings = [v for t, v in upper if abs(t-end) <= 2*SECOND]
        if min(len(floors), len(ceilings)) < 4:
            continue
        lo, hi = max(floors), min(ceilings)
        if not 0 <= hi-lo <= 20_000_000:
            continue
        event["offsetWidthMs"] = span_ms(hi-lo)
        first, last = bisect_right(reads, start+lo)-1, bisect_left(reads, end+hi)
        if first < 0 or last >= len(reads) or not all(valid[first:last]):
            continue
        event["maxReadMs"] = span_ms(max(intervals[first:last]))
        event["paired"] = False
        for k in range(first, last):
            if intervals[k] <= LIMIT:
                continue
            # A marginal overlap or ambiguous offset cannot establish a pair.
            event["paired"] = None
            if all(2*(min(reads[k+1], end+d)-max(reads[k], start+d)) >= min(intervals[k], kernel)
                   for d in (lo, hi)):
                event.update(paired=True, upSequence=received[k+1][0],
                             readMs=span_ms(intervals[k]), sendMs=span_ms(
                                 sent[received[k+1][0]]-sent[received[k][0]]))
                break
    return dict(offsetBasis="send-start-and-read" if bounded else "legacy-send-return-estimate",
                sent=len(sent), received=len(reads), missing=len(sent)-len(counts),
                duplicates=len(reads)-len(counts), sendErrors=len(up["errors"]),
                skippedSlots=up["skippedSlots"], invalid=up["invalid"], gaps=gaps,
                sendsMs=distribution([b-a for (_, a), (_, b) in zip(up["sent"], up["sent"][1:])]),
                readsMs=distribution(intervals), downlinkGaps=len(events),
                paired=sum(e["paired"] is True for e in events),
                inconclusive=sum(e["paired"] is None for e in events), events=events)


def adb_step(operation, *args, **kwargs):
    # TimeoutExpired includes the entire command, including addresses and trial tag.
    try:
        return operation(*args, **kwargs)
    except subprocess.TimeoutExpired:
        raise RuntimeError("Targeted ADB operation timed out") from None
    except (OSError, subprocess.SubprocessError):
        raise RuntimeError("Targeted ADB operation failed") from None


def adb_call(adb, *args, timeout=12):
    proc = adb_step(subprocess.run, [*adb, *args], capture_output=True, timeout=timeout)
    if proc.returncode:
        raise RuntimeError("Targeted ADB operation failed")
    return proc.stdout.decode("utf-8", errors="replace").strip()


@contextmanager
def adb_process(command, **options):
    """Stop only our local ADB client. Device probes have their own deadlines."""
    proc = adb_step(subprocess.Popen, command, stdout=subprocess.PIPE, **options)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            try:
                proc.terminate()
                proc.wait(timeout=5)
            except (OSError, subprocess.TimeoutExpired):
                adb_step(proc.kill)
                adb_step(proc.wait, timeout=5)


def _ready(stream, timeout=12):
    # Windows pipes do not support select(). Terminating ADB unblocks this reader.
    lines = []
    def read():
        try:
            lines.append(stream.readline(96))
        except (OSError, ValueError):
            pass
    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    reader.join(timeout)
    if reader.is_alive():
        raise RuntimeError("NDK timing receiver startup timed out")
    match = re.fullmatch(rb"READY (\d+) (\d+) (\d+)\r?\n", lines[0]) if lines else None
    if not match:
        raise RuntimeError("NDK timing receiver failed to start")
    origin, pc, mac = map(int, match.groups())
    return origin, [pc, mac]


def _remove_receiver(adb, program):
    try:
        adb_call(adb, "shell", "rm -f "+program+" && test ! -e "+program)
    except RuntimeError:
        raise RuntimeError("Could not confirm removal of temporary receiver") from None


def tablet(adb, *, phone=False):
    if len(adb)!=3 or adb[1]!="-s" or not re.fullmatch(r"(?:\d{1,3}\.){3}\d{1,3}:\d{1,5}",adb[2]):
        raise ValueError("Supply one connected wireless ADB transport")
    host = private_address(adb[2].split(":")[0])
    if adb_call(adb, "get-state") != "device":
        raise RuntimeError("Tablet not connected")
    # Verify the local address on this authorized device instead of
    # treating an arbitrary command-line address as a destination.
    expected = ("madrid", "M154FF") if phone else ("yingtian", "M367FC")
    if (adb_call(adb, "shell", "getprop ro.product.device"),
            adb_call(adb, "shell", "getprop ro.product.model")) != expected:
        raise RuntimeError("Unexpected lab device")
    if adb_call(adb, "shell", "ip -4 -o addr show | grep -F ' "+host+"/' | wc -l") != "1":
        raise RuntimeError("Wireless ADB address not verified on tablet")
    return host


class Sender:
    def __init__(self, host, tag, loaded, duration, *, duplex=False):
        self.stop = threading.Event()
        self.sock = socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
        self.sock.connect((host,15932))
        self.pc = private_address(self.sock.getsockname()[0])
        self.tag = tag
        self.sent = []
        self.send_started_ns = []
        self.loaded = loaded
        self.bulks = 0
        self.bulk_times = []
        self.duration = duration
        self.origin_ns = None
        self.worker = threading.Thread(target=self._run,daemon=True)
        self.problem = None
        self.reader = threading.Thread(target=self._read, daemon=True) if duplex else None
        self.read_stop = threading.Event()
        self.received = []
        self.invalid = 0

    def _read(self):
        # The connected UDP socket filters the device IP and source port.
        head = b"HUU1" + self.tag
        try:
            while not self.read_stop.is_set():
                if not select.select([self.sock], [], [], .05)[0]:
                    continue
                packet = self.sock.recv(65535)
                now = time.perf_counter_ns()
                if (len(packet) != 24 or packet[:20] != head or self.origin_ns is None
                        or (seq := struct.unpack_from("!I", packet, 20)[0]) >= MAX_UPLINK):
                    self.invalid += 1
                else:
                    self.received.append([seq, now-self.origin_ns])
                if len(self.received) > MAX_UPLINK or self.invalid >= 4096:
                    raise RuntimeError("Excess uplink traffic")
        except Exception as problem:
            self.problem = problem

    def _run(self):
        try:
            stamp = time.perf_counter_ns
            begin = stamp()
            self.origin_ns = begin
            expiry = begin+self.duration*SECOND
            marker = begin
            burst = begin+4_000_000 if self.loaded else expiry
            head = b"HUT1"+self.tag
            payload = b"HUB1"+self.tag+bytes(1132)
            while not self.stop.is_set():
                now = stamp()
                if now >= expiry:
                    break
                due = min(marker,burst)
                if now < due:
                    time.sleep((due-now)/SECOND)
                    continue
                if now >= marker:
                    seq = len(self.sent)
                    packet = head + struct.pack("!I", seq)
                    before = stamp()-begin if self.reader is not None else None
                    self.sock.send(packet)
                    self.sent.append([seq, (stamp()-begin)//1000])
                    if before is not None:
                        self.send_started_ns.append([seq, before])
                    marker += ((now-marker)//20_000_000+1)*20_000_000
                if self.loaded and now >= burst:
                    # Bounded synthetic flow: 30 datagrams at 60 Hz (~16.6 Mbps).
                    for _ in range(30):
                        self.sock.send(payload)
                        self.bulks += 1
                    self.bulk_times.append((stamp()-begin)//1000)
                    burst += ((now-burst)//16_666_667+1)*16_666_667
        except Exception as problem:
            self.problem = problem

    def finish(self):
        self.stop.set()
        try:
            if self.worker.ident is not None:
                self.worker.join(3)
                if self.worker.is_alive():
                    raise RuntimeError("Control sender did not stop")
                time.sleep(.15)
                self.sock.send(b"HUE1"+self.tag+bytes(4))
                if self.reader:
                    time.sleep(.15)  # drain the final in-flight uplink probes
        finally:
            self.read_stop.set()
            if self.reader and self.reader.ident is not None:
                self.reader.join(2)
            self.sock.close()
            if self.reader and self.reader.is_alive():
                raise RuntimeError("Control reader did not stop")


@contextmanager
def link_trace(adb, binary, seconds, *, mac=None, loaded=False, phone=False, duplex=False):
    """For an approved device only. Duplex is limited to single-PC tests."""
    if not 2<=seconds<=330 or (loaded and seconds>225):
        raise ValueError("Invalid duration")
    if duplex and mac is not None:
        raise ValueError("Duplex requires the synthetic PC lane only")
    host = tablet(adb, phone=phone)
    if mac is not None:
        mac = private_address(mac)
        if loaded:
            raise ValueError("Do not add test load to a real session")
    binary = Path(binary)
    if binary.name!="hp-link" or not binary.is_file() or binary.is_symlink() or binary.stat().st_size>1_000_000:
        raise ValueError("Expected lab receiver")
    tag = secrets.token_bytes(16)
    program = "/data/local/tmp/hu-link-" + secrets.token_hex(9)
    report = {}
    with ExitStack() as cleanup:
        adb_call(adb,"shell","test ! -e "+program)
        # A failed push may still have created the target. Remove it even if
        # stopping the host process fails, but never touch a pre-existing path.
        cleanup.callback(_remove_receiver, adb, program)
        adb_call(adb,"push",str(binary),program)
        if adb_call(adb,"shell","sha256sum "+program).split()[0]!=hashlib.sha256(binary.read_bytes()).hexdigest():
            raise RuntimeError("Receiver verification failed")
        adb_call(adb,"shell","chmod 700 "+program)
        sender = Sender(host,tag,loaded,seconds,duplex=duplex)
        try:
            cmd=[*adb,"shell","-T",program,str(seconds+10),tag.hex(),host,sender.pc]
            if mac is not None:
                cmd.append(mac)
            if duplex:
                cmd.extend(["--duplex", str(sender.sock.getsockname()[1])])
            proc = cleanup.enter_context(adb_process(cmd, stderr=subprocess.PIPE, bufsize=0))
            report["originNs"], report["mode"] = _ready(proc.stdout)
            sender.worker.start()
            if sender.reader:
                sender.reader.start()
            yield report,host,tag.hex()
        finally:
            sender.finish()
        output,_ = adb_step(proc.communicate, timeout=16)
        if proc.returncode or sender.problem is not None:
            raise RuntimeError("Incomplete sender or receiver")
        report.update(read_trace(output.decode("ascii"), duplex=duplex))
        report["sent"]=sender.sent
        report["senderOriginNs"]=sender.origin_ns
        report["sentLoadPackets"]=sender.bulks
        report["burstUs"]=sender.bulk_times
        if sender.bulks<report["loadPackets"]:
            raise ValueError("Load count exceeds sender total")
        if duplex:
            if isinstance(sender.send_started_ns, list):
                report["sendStartedNs"] = sender.send_started_ns
            up = report["uplink"]
            up.update(received=sender.received, invalid=sender.invalid)
            up["summary"] = duplex_timing(report)


if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb",required=True)
    parser.add_argument("--tablet",required=True)
    parser.add_argument("--phone",action="store_true",help="Require the lab phone instead of the tablet")
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--seconds",type=int,default=60,choices=range(5,151),metavar="5..150")
    parser.add_argument("--load",action="store_true",help="Add a 60 Hz synthetic UDP video workload")
    parser.add_argument("--duplex",action="store_true",help="Also send independent 50 Hz markers to this PC")
    parser.add_argument("--out",type=Path,required=True)
    args=parser.parse_args()
    if args.out.exists():
        parser.error("Output already exists")
    device=[args.adb,"-s",args.tablet]
    with link_trace(device,args.binary,args.seconds+2,loaded=args.load,phone=args.phone,
                    duplex=args.duplex) as (report,_,_):
        print("Timing receiver ready",flush=True)
        time.sleep(args.seconds)
    result=timing(report["pc"],report["sent"])
    report.pop("originNs")
    report.pop("senderOriginNs")
    report["summary"]=result
    with args.out.open("x",encoding="utf-8") as stream:
        json.dump(report,stream,allow_nan=False)
    print(json.dumps({k:v for k,v in result.items() if k!="gaps"}))
    if args.duplex:
        print(json.dumps({"uplink": {k:v for k,v in report["uplink"]["summary"].items()
                                     if k not in ("gaps", "events")}}))
