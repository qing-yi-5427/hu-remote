"""Short-lived Mac half of mac_timing.py. Only the private test probe has a socket."""
import ctypes as C
import ipaddress
import json
import re
import select
import socket
import struct
import sys
import time

PORT = 15931
MAX_SECONDS = 210
SEND_NS = 20_000_000
SAMPLE_NS = 10_000_000


def configuration(peer, token, seconds):
    try:
        ip = ipaddress.IPv4Address(peer)
        allowed = isinstance(peer, str) and str(ip) == peer and any(
            ip in ipaddress.IPv4Network(net) for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"))
    except ValueError:
        allowed = False
    if (not allowed or type(seconds) is not int or not 1 <= seconds <= MAX_SECONDS or
            not isinstance(token, str) or not re.fullmatch("[0-9a-fA-F]{32}", token)):
        raise ValueError("Invalid private timing test configuration")
    return b"HUT1" + bytes.fromhex(token)


class IfAddr(C.Structure):
    pass


# Prefix of Darwin's struct ifaddrs. Never dereference ifa_data or enumerate
# other interfaces' counters. Only resolve our connected socket's source IP.
IfAddr._fields_ = [("next", C.POINTER(IfAddr)), ("name", C.c_char_p),
                   ("flags", C.c_uint), ("addr", C.c_void_p)]


def interface_index(lib, sock):
    local = socket.inet_aton(sock.getsockname()[0])
    head = C.POINTER(IfAddr)()
    if lib.getifaddrs(C.byref(head)):
        return None
    indices = set()
    try:
        node = head
        while node:
            item = node.contents
            if (item.addr and C.string_at(item.addr, 2) == b"\x10\x02" and
                    C.string_at(item.addr + 4, 4) == local and item.name):
                indices.add(socket.if_nametoindex(item.name.decode("ascii")))
            node = item.next
    finally:
        lib.freeifaddrs(head)
    return indices.pop() if len(indices) == 1 else None


def counter(lib, index):
    # XNU bsd/net/if_mib.h and if_var.h: one IFDATA_GENERAL record for
    # this interface. ifmibdata starts with IFNAMSIZ + nine uint32s.
    # if_data64 is packed to 4; ifi_obytes follows 8 bytes, 2 u32s, 7 u64s.
    mib = (C.c_int * 6)(4, 18, 0, 2, index, 1)  # CTL_NET, PF_LINK, NETLINK_GENERIC, IFMIB_IFDATA
    data = C.create_string_buffer(512)
    length = C.c_size_t()
    offset = struct.calcsize("=16s9I8x2I7Q")

    def read():
        length.value = len(data)
        if lib.sysctl(mib, len(mib), data, C.byref(length), None, 0) or length.value < offset + 8:
            return None
        try:
            same = socket.if_nametoindex(data.value.decode("ascii")) == index
        except (OSError, ValueError):
            return None
        if not same:
            return None
        return struct.unpack_from("=Q", data, offset)[0]

    return read


def run(sock, prefix, seconds, read_tx, ready, cancelled, clock=time.monotonic_ns):
    """Schedule against absolute deadlines. A late wake never replays old slots."""
    probes, samples = [], []
    sent_slots = skipped = send_errors = sample_missed = sample_errors = 0
    send_cost = sample_cost = 0
    origin = clock()
    previous = read_tx() if read_tx else None
    if read_tx and previous is None:
        sample_errors += 1
    baseline = (clock() - origin) // 1000
    sample_slot = 1
    limit = seconds * 1_000_000_000
    while True:
        due = min(limit, sent_slots * SEND_NS)
        if previous is not None:
            due = min(due, sample_slot * SAMPLE_NS)
        if cancelled(max(0, due - (clock() - origin)) / 1e9):
            break
        elapsed = clock() - origin
        if elapsed >= limit:
            skipped += seconds * 50 - sent_slots
            if previous is not None:
                sample_missed += seconds * 100 - sample_slot
            break
        if elapsed >= sent_slots * SEND_NS:
            slot = elapsed // SEND_NS
            skipped += slot - sent_slots
            sent_slots = slot + 1
            packet = prefix + struct.pack("!I", len(probes))
            try:
                sent = sock.send(packet)
            except OSError:
                sent = 0
            after = clock() - origin
            send_cost = max(send_cost, after - elapsed)
            if sent != len(packet):
                send_errors += 1
                if not probes or send_errors >= 5:
                    raise RuntimeError("Timing probe send failed")
            else:
                probes.append([len(probes), after // 1000])
                if len(probes) == 1:
                    ready()
        before = clock()
        if previous is not None and sample_slot * SAMPLE_NS <= before - origin < limit:
            slot = (before - origin) // SAMPLE_NS
            sample_missed += slot - sample_slot
            sample_slot = slot + 1
            current = read_tx()
            after = clock()
            sample_cost = max(sample_cost, after - before)
            if current is None or current < previous:
                sample_errors += 1
                previous = None
            else:
                samples.append([(after - origin) // 1000, current - previous])
                previous = current
    return dict(durationUs=(clock() - origin) // 1000, probes=probes, skippedSlots=skipped,
                sendErrors=send_errors, maxSendCostUs=send_cost // 1000, tx=samples,
                txAvailable=int(previous is not None), txStartUs=baseline, txMissedSlots=sample_missed,
                txReadErrors=sample_errors, maxTxReadCostUs=sample_cost // 1000)


def main():
    if sys.platform != "darwin":
        raise RuntimeError("Mac test only")
    peer, token, duration = sys.stdin.readline(96).split()
    seconds = int(duration)
    prefix = configuration(peer, token, seconds)
    lib = C.CDLL(None)
    lib.sysctl.argtypes = (C.POINTER(C.c_int), C.c_uint, C.c_void_p, C.POINTER(C.c_size_t),
                           C.c_void_p, C.c_size_t)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.connect((peer, PORT))
        sock.setblocking(False)
        index = interface_index(lib, sock)
        read = counter(lib, index) if index else None
        print("HUT_ARMED", flush=True)
        if sys.stdin.readline(8) != "go\n":
            return
        report = run(sock, prefix, seconds, read, lambda: print("HUT_READY", flush=True),
                     lambda timeout: bool(select.select([sys.stdin], [], [], timeout)[0]))
        if index and index != interface_index(lib, sock):
            report.update(tx=[], txAvailable=0, txReadErrors=report["txReadErrors"] + 1)
    print(json.dumps(report, separators=(",", ":")))


if __name__ == "__main__":
    try:
        main()
    finally:
        print("HUT_CLEANED", flush=True)
