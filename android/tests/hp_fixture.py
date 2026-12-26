"""Synthetic encrypted ARD high-performance peer, strictly on IPv4 loopback.

python -B android/tests/media-fixtures.py
python -B android/tests/hp_fixture.py --report android/.qa/hp-fixture.json

For tablet streams generate media-fixtures.py --tablet, then add e.g.
--size 2728x1818 --stripes 4. Four stripes use the viewer's real retry path.

The default bridge uses adb reverse of TCP 15910 and 15911. The Android debug
helper relays encrypted datagrams to its own 127.0.0.1:5900/5901 and returns
RTCP. --direct is for the host Rust/Node test and uses actual local UDP.
No external addresses, real media, account files or screen capture.
"""

import argparse
import hmac
import json
from pathlib import Path
import plistlib
import re
import select
import socket
import struct
import threading
import time
import zlib

from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

from mac_fixture import PIXEL_FORMAT, ProtocolError, Session, check, number, u16, u32, update

LOCAL = "127.0.0.1"
VIDEO = 0x290101
AUDIO = 0x290109
SILENCE = b"\0\x68\x34\0"  # one silent stereo AAC-ELD frame, 48 kHz
PREFIX = re.compile(rb"\x00\x00(?:\x00)?\x01")
MEDIA = Path(__file__).resolve().parents[1] / "app/build/generated/mediaFixtures"
BLOB = "avcMediaStreamNegotiatorMediaBlob"


def stream_units(size, stripes):
    suffix = "" if size == (1920, 1080) else f"-{size[0]}x{size[1]}"
    path = MEDIA / ("media-" + ("full" if stripes == 1 else "stripes") + suffix + ".bin")
    if not path.is_file():
        raise SystemExit("Generate the synthetic media with android/tests/media-fixtures.py first.")
    data = path.read_bytes()
    frames, offset = [], 0
    while offset < len(data):
        length = number(data[offset:offset+4])
        offset += 4
        check(0 < length <= len(data)-offset, "test-access-unit")
        units = [p for p in PREFIX.split(data[offset:offset+length]) if p and p[0] & 31 in (1, 5, 7, 8)]
        check(units, "empty-access-unit")
        frames.append(units)
        offset += length
    check(len(frames) == 60 * stripes, "test-duration")
    return frames


def varint(n):
    parts = bytearray()
    while n >= 128:
        parts.append((n & 127) | 128)
        n >>= 7
    parts.append(n)
    return bytes(parts)


def encoded(field, data):
    return varint((field << 3) | 2) + varint(len(data)) + data


def fields(data):
    off = 0

    def read_varint():
        nonlocal off
        value = 0
        for shift in range(0, 64, 7):
            check(off < len(data), "truncated-varint")
            b = data[off]
            off += 1
            value |= (b & 127) << shift
            if b < 128:
                return value
        raise ProtocolError("invalid-varint")

    result = {}
    while off < len(data):
        key = read_varint()
        if key & 7 == 0:
            value = read_varint()
        else:
            check(key & 7 == 2, "offer-wire-type")
            n = read_varint()
            check(n <= len(data)-off, "offer-size")
            value = data[off:off+n]
            off += n
        result.setdefault(key >> 3, []).append(value)
    return result


def offer(message):
    check(len(message) >= 220 and number(message[4:6]) == 3, "media-version")
    n, m = struct.unpack_from(">HH", message, 10)
    check(len(message) == 220 + n + m, "media-key-blocks")
    audio_keys = message[36:128]
    video_keys = message[128+n:220+n]
    try:
        audio = plistlib.loads(message[128:128+n], fmt=plistlib.FMT_BINARY)
        video = plistlib.loads(message[220+n:], fmt=plistlib.FMT_BINARY)
        check(audio["avcMediaStreamNegotiatorMode"] == 8, "audio-mode")
        check(video["avcMediaStreamNegotiatorMode"] == 7, "video-mode")
        info = fields(zlib.decompressobj().decompress(video[BLOB], 65536))
        params = fields(info[5][0])
        check(any(fields(payload)[1] == [123] for payload in params[3]), "requires-h264")
        stripes = params[6][0]
        check(stripes in (1, 4), "stripe-count")
    except (ValueError, IndexError, TypeError, KeyError, plistlib.InvalidFileException) as exc:
        raise ProtocolError("invalid-media-offer") from exc
    return audio_keys, video_keys, stripes


def media_rect(kind, data):
    return struct.pack(">HHHHiH", 0, 0, 0, 0, kind, len(data)) + data


def introduction(size, ports):
    w, h = size
    display = struct.pack(">5HIIH", 5, w, h, w, h, 1, 1, 1)
    display += struct.pack(">ddI8hI", 1, 1, 1, 0, 0, h, w, 0, 0, h, w, 1) + PIXEL_FORMAT
    port_info = struct.pack(">HHIHIHI16x", 1, 1, 0, ports[0], 1, ports[1], 1)
    model = b"HuLab\0"
    initial = struct.pack(">10xHHH", len(model), 0, 0) + model
    return update(media_rect(1105, display), media_rect(1010, port_info), media_rect(1110, initial))


def answer(size, stripes, base):
    def blob(field, *pairs):
        params = b"".join(varint(k << 3) + varint(v) for k, v in pairs)
        return plistlib.dumps({BLOB: zlib.compress(encoded(field, params))}, fmt=plistlib.FMT_BINARY)

    a = blob(3, (1, AUDIO + base))
    v = blob(5, (1, VIDEO + base), (4, size[0]), (5, size[1]), (6, stripes))
    header = struct.pack(">HHIHH6x", 2, 2, 1, len(a), len(v))
    return update(media_rect(1010, header + a + v))


def aes_ctr(key, iv, data):
    enc = Cipher(algorithms.AES(key), modes.CTR(iv.to_bytes(16, "big"))).encryptor()
    return enc.update(data) + enc.finalize()


def derive(material, label, size):
    return aes_ctr(material[:32], number(material[32:]) << 16 ^ (label << 64), bytes(size))


class Sender:
    """Generate test traffic from fresh, client-negotiated SRTP keys."""

    def __init__(self, material):
        outgoing = material[46:]
        self.key = derive(outgoing, 0, 32)
        self.auth = derive(outgoing, 1, 20)
        self.salt = number(derive(outgoing, 2, 14)) << 16
        self.reports = derive(material[:46], 4, 20)
        self.seq = {}

    def packet(self, ssrc, timestamp, pt, data, extension=b""):
        seq = self.seq.get(ssrc, 0)
        self.seq[ssrc] = seq + 1
        header = struct.pack(">BBHII", 0x90 if extension else 0x80, pt, seq & 65535, timestamp, ssrc)
        iv = self.salt ^ (ssrc << 64) ^ (seq << 16)
        body = header + extension + aes_ctr(self.key, iv, data)
        return body + hmac.digest(self.auth, body + u32(seq >> 16), "sha1")[:10]

    def valid_feedback(self, packet):
        return len(packet) >= 22 and hmac.compare_digest(
            packet[-10:], hmac.digest(self.reports, packet[:-10], "sha1")[:10])


def payloads(nals, don):
    for nal in nals:
        if len(nal) <= 1200:
            yield struct.pack(">BHH", 0x79, don, len(nal)) + nal
        else:
            for offset in range(1, len(nal), 1200):
                kind = (nal[0] & 31) | (0x80 if offset == 1 else 0)
                if offset + 1200 >= len(nal):
                    kind |= 0x40
                yield struct.pack(">BBH", (nal[0] & 0xe0) | 29, kind, don) + nal[offset:offset+1200]


def read_exact(stream, n):
    data = bytearray()
    while len(data) < n:
        chunk = stream.recv(n-len(data))
        if not chunk:
            raise EOFError
        data.extend(chunk)
    return bytes(data)


class Link:
    """Direct UDP or a bounded test tunnel over adb reverse, never both."""

    def __init__(self, bridge):
        self.bridge = bridge
        self.udp = []
        self.pending = bytearray()
        if bridge:
            bridge.settimeout(4)
            bridge.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            check(read_exact(bridge, 6) == b"HUHP/1", "bridge-handshake")
            self.ports = struct.unpack(">HH", read_exact(bridge, 4))
            check(min(self.ports) >= 1024, "bridge-ports")
            bridge.sendall(b"READY\n")
        else:
            for _ in range(2):
                source = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                source.bind((LOCAL, 0))
                self.udp.append(source)
            self.ports = [sock.getsockname()[1] for sock in self.udp]

    def send(self, channel, packets):
        if self.bridge:
            self.bridge.sendall(b"".join(struct.pack(">BH", channel, len(p)) + p for p in packets))
        else:
            for packet in packets:
                self.udp[channel].sendto(packet, (LOCAL, 5900 + channel))

    def feedback(self):
        sockets = [self.bridge] if self.bridge else self.udp
        for src in select.select(sockets, [], [], 0)[0]:
            if not self.bridge:
                # Four stripes can generate four picture ACKs at once.
                for _ in range(256):
                    data, where = src.recvfrom(4096)
                    if data and where[0] == LOCAL:
                        yield self.udp.index(src), data
                    if not select.select([src], [], [], 0)[0]:
                        break
                continue
            chunk = src.recv(65536)
            if not chunk:
                raise EOFError
            self.pending.extend(chunk)
            while len(self.pending) >= 3:
                channel, size = struct.unpack_from(">BH", self.pending)
                check(channel in (0, 1) and 0 < size <= 4096, "feedback-frame")
                if len(self.pending) < 3 + size:
                    break
                yield channel, bytes(self.pending[3:3+size])
                del self.pending[:3+size]

    def close(self):
        if self.bridge:
            self.bridge.close()
        for sock in self.udp:
            sock.close()


class HighPerformance(Session):
    high_performance = True

    def __init__(self, client, key, report, link, size, streams, seconds, stripes):
        super().__init__(client, key, report)
        self.size, self.streams, self.link, self.seconds = size, streams, link, seconds
        self.stripes = stripes
        self.started = False
        self.stop = threading.Event()
        self.worker = None
        self.stats.update(offers=0, videoPackets=0, audioPackets=0, videoBytes=0, audioFeedback=0,
                          videoFeedback=0, rejectedFeedback=0, acks=0, rateReports=0,
                          width=size[0], height=size[1], requestedStripes=[])

    def frame(self):
        if self.started:
            return
        check(self.stats.get("hpEncodings") and self.stats.get("virtualRequest"), "hp-not-selected")
        self.started = True
        self.send(introduction(self.size, self.link.ports))
        self.stats.update(phase="waiting-offer")

    def dispatch(self, message):
        if message[0] != 28:
            return super().dispatch(message)
        check(self.stats["encrypted"] and self.stats["offers"] < 8, "media-state")
        self.stop_worker()
        audio, video, requested = offer(message)
        base = self.stats["offers"] * 16
        self.stats["offers"] += 1
        self.stats["requestedStripes"].append(requested)
        accepted = self.stripes or requested
        self.send(answer(self.size, accepted, base))
        if accepted > requested:
            # A Mac requiring four stripes cannot honour a one-stream offer.
            # The client rejects this answer and generates fresh media keys.
            self.stats["phase"] = "waiting-four-stripes"
            return
        channels = [Sender(audio), Sender(video)]
        self.stats.update(stripes=accepted, phase="media")
        self.stop.clear()
        self.worker = threading.Thread(target=self.feed, args=(channels, accepted, base), daemon=True)
        self.worker.start()

    def feed(self, channels, stripes, base):
        try:
            origin = time.monotonic() + .12
            a, v = 0, 0
            while not self.stop.is_set():
                for ch, packet in self.link.feedback():
                    if channels[ch].valid_feedback(packet):
                        self.stats["videoFeedback" if ch else "audioFeedback"] += 1
                        if ch == 1 and packet[:4] == b"\x80\xcc\0\x03":
                            self.stats["acks"] += 1
                        elif ch == 1 and packet[:4] == b"\x80\xcc\0\x07":
                            self.stats["rateReports"] += 1
                    else:
                        self.stats["rejectedFeedback"] += 1
                elapsed = time.monotonic() - origin
                if elapsed > self.seconds:
                    self.stats["phase"] = "media-complete"
                    break
                if elapsed >= a / 100:
                    self.link.send(0, [channels[0].packet(AUDIO+base, a*480, 96, SILENCE)])
                    a += 1
                    self.stats["audioPackets"] += 1
                if elapsed >= v / 60:
                    for stripe in range(stripes):
                        don = v * stripes + stripe
                        parts = list(payloads(self.streams[stripes][don % (60*stripes)], don))
                        ext = struct.pack(">HHHH", 0x9311, 1, len(parts), v)
                        packets = [channels[1].packet(VIDEO+base+stripe, v*1500,
                                                       123 | (128 if i == len(parts)-1 else 0), part, ext)
                                   for i, part in enumerate(parts)]
                        self.link.send(1, packets)
                        self.stats["videoPackets"] += len(packets)
                        self.stats["videoBytes"] += sum(map(len, packets))
                    v += 1
                    self.stats["frames"] += 1
                    if v % 60 == 0:
                        self.report()
                due = origin + min(a/100, v/60)
                self.stop.wait(max(0, min(.01, due-time.monotonic())))
        except (OSError, EOFError, ProtocolError):
            if not self.stop.is_set():
                self.stats["mediaClosed"] = True

    def stop_worker(self):
        self.stop.set()
        if self.worker:
            self.worker.join(timeout=5)
            self.worker = None

    def run(self):
        try:
            super().run()
        finally:
            self.stop_worker()
            self.report()


def listen(port):
    sock = socket.socket()
    sock.bind((LOCAL, port))
    sock.listen(2)
    return sock


def serve(options):
    size = tuple(map(int, options.size.split("x")))
    counts = [options.stripes] if options.stripes else [1, 4]
    streams = {n: stream_units(size, n) for n in counts}
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    results = {"loopbackOnly": True, "bridge": not options.direct, "sessions": []}
    path = options.report
    lock = threading.Lock()

    def report():
        if path:
            with lock:
                temp = path.with_suffix(".json.tmp")
                temp.write_text(json.dumps(results, indent=2)+"\n", encoding="utf-8")
                for attempt in range(5):
                    try:
                        temp.replace(path)
                        break
                    except PermissionError:
                        if attempt == 4:
                            raise
                        time.sleep(.01)

    if path:
        path.parent.mkdir(parents=True, exist_ok=True)
    report()
    with listen(0 if options.ephemeral else 15910) as listener:
        bridge = None if options.direct else listen(0 if options.ephemeral else 15911)
        try:
            print(json.dumps({"ready": True, "port": listener.getsockname()[1],
                              "bridge": bridge.getsockname()[1] if bridge else 0}), flush=True)
            while True:
                tunnel = bridge.accept()[0] if bridge else None
                try:
                    link = Link(tunnel)
                    try:
                        listener.settimeout(15 if tunnel else None)
                        client, _ = listener.accept()
                        with client:
                            client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                            session = HighPerformance(client, key, report, link, size, streams,
                                                      options.seconds, options.stripes)
                            results["sessions"].append(session.stats)
                            report()
                            session.run()
                            print(json.dumps(session.stats), flush=True)
                    finally:
                        link.close()
                except (OSError, EOFError, ProtocolError):
                    if tunnel:
                        tunnel.close()
                if options.once:
                    return
        finally:
            if bridge:
                bridge.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--direct", action="store_true", help="Host loopback tests only")
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--ephemeral", action="store_true")
    parser.add_argument("--seconds", type=int, default=30, choices=range(2, 121), metavar="2..120")
    parser.add_argument("--size", choices=("1920x1080", "2728x1818", "3408x2272"), default="1920x1080")
    parser.add_argument("--stripes", type=int, choices=(1, 4), help="Require this H.264 stream count")
    args = parser.parse_args()
    try:
        serve(args)
    except KeyboardInterrupt:
        pass
