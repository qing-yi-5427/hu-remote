"""Synthetic encrypted ARD high-performance peer, strictly on IPv4 loopback.

python -B android/tests/media-fixtures.py
python -B android/tests/hp_fixture.py --report android/.qa/hp-fixture.json

For tablet streams generate media-fixtures.py --tablet, then add e.g.
--size 2728x1818 --stripes 4. Four stripes use the viewer's real retry path.
For 4K run media-fixtures.py --uhd and use --size 3840x2160.
For numbered 1080p run media-fixtures.py --numbered and use --numbered --stripes 1.

The default bridge uses adb reverse of TCP 15910 and 15911. The Android debug
helper relays encrypted datagrams to its own 127.0.0.1:5900/5901 and returns
RTCP. --direct is for the host Rust/Node test and uses actual local UDP.
No external addresses, real media, account files or screen capture.
"""

import argparse
import collections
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

if __package__:
    from .mac_fixture import PIXEL_FORMAT, ProtocolError, Session, check, number, u32, update
else:
    from mac_fixture import PIXEL_FORMAT, ProtocolError, Session, check, number, u32, update

LOCAL = "127.0.0.1"
VIDEO = 0x290101
AUDIO = 0x290109
SILENCE = b"\0\x68\x34\0"  # one silent stereo AAC-ELD frame, 48 kHz
PREFIX = re.compile(rb"\x00\x00(?:\x00)?\x01")
MEDIA = Path(__file__).resolve().parents[1] / "app/build/generated/mediaFixtures"
BLOB = "avcMediaStreamNegotiatorMediaBlob"


def stream_units(size, stripes, numbered=False, *, hevc=False):
    suffix = "" if size == (1920, 1080) else f"-{size[0]}x{size[1]}"
    kind = "full" if stripes == 1 else "stripes"
    if numbered:
        check(not suffix and stripes == 1, "numbered-requires-1080p-single-stream")
        kind = "numbered"
    path = MEDIA / f"media-{kind}{suffix}.bin"
    if hevc:
        check(not numbered and stripes == 4, "hevc-four-stripes")
        path = MEDIA / f"media-hevc444-{size[0]}x{size[1]}.bin"
    if not path.is_file():
        mode = " --numbered" if numbered else ""
        if suffix:
            mode = " --uhd" if size == (3840, 2160) else " --tablet"
        if size == (1280, 720) and stripes == 1:
            mode = " --resize"
        if size == (1536, 864) and stripes == 1:
            mode = " --resize-aligned"
        if hevc:
            mode = " --hevc"
        raise SystemExit(f"Generate the synthetic media with android/tests/media-fixtures.py{mode} first.")
    data = path.read_bytes()
    frames, offset = [], 0
    while offset < len(data):
        length = number(data[offset:offset+4])
        offset += 4
        check(0 < length <= len(data)-offset, "test-access-unit")
        nals = PREFIX.split(data[offset:offset+length])
        if hevc:
            units = [p for p in nals if len(p) >= 2 and (p[0] >> 1) & 63 <= 34]
        else:
            units = [p for p in nals if p and p[0] & 31 in (1, 5, 7, 8)]
        check(units, "empty-access-unit")
        frames.append(units)
        offset += length
    check(len(frames) == (128 if numbered else 60 * stripes), "test-duration")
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


def offer(message, payload_type=123):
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
        check(any(fields(payload)[1] == [payload_type] for payload in params[3]), "requires-selected-codec")
        stripes = params[6][0]
        check(stripes in (1, 4), "stripe-count")
    except (ValueError, IndexError, TypeError, KeyError, plistlib.InvalidFileException) as exc:
        raise ProtocolError("invalid-media-offer") from exc
    return audio_keys, video_keys, stripes


def media_rect(kind, data):
    return struct.pack(">HHHHiH", 0, 0, 0, 0, kind, len(data)) + data


def display_info(size):
    w, h = size
    display = struct.pack(">5HIIH", 5, w, h, w, h, 1, 1, 1)
    display += struct.pack(">ddI8hI", 1, 1, 1, 0, 0, h, w, 0, 0, h, w, 1) + PIXEL_FORMAT
    return media_rect(1105, display)


def introduction(size, ports):
    port_info = struct.pack(">HHIHIHI16x", 1, 1, 0, ports[0], 1, ports[1], 1)
    model = b"HuLab\0"
    initial = struct.pack(">10xHHH", len(model), 0, 0) + model
    return update(display_info(size), media_rect(1010, port_info), media_rect(1110, initial))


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


class ClockedSender(Sender):
    """Opt-in 48/24 kHz source with authenticated SRTCP Sender Reports.

    Use one synthetic NTP epoch for both sources. No wall clock, microphone
    or system audio is read. Each new negotiation has fresh media keys.
    """
    EPOCH = 3_900_000_000

    def __init__(self, material):
        super().__init__(material)
        outgoing = material[46:]
        self.control_key = derive(outgoing, 3, 32)
        self.control_auth = derive(outgoing, 4, 20)
        self.control_salt = number(derive(outgoing, 5, 14)) << 16
        self.octets = {}
        self.report_index = 0

    def packet(self, ssrc, timestamp, pt, data, extension=b""):
        self.octets[ssrc] = self.octets.get(ssrc, 0) + len(data)
        return super().packet(ssrc, timestamp, pt, data, extension)

    def sender_report(self, ssrc, seconds, rate):
        self.report_index += 1
        header = struct.pack(">BBHI", 0x80, 200, 6, ssrc)
        fields = struct.pack(">5I", self.EPOCH + seconds, 0, seconds * rate,
                             self.seq.get(ssrc, 0), self.octets.get(ssrc, 0))
        iv = self.control_salt ^ (ssrc << 64) ^ (self.report_index << 16)
        body = header + aes_ctr(self.control_key, iv, fields) + u32(0x80000000 | self.report_index)
        return body + hmac.digest(self.control_auth, body, "sha1")[:10]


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


def hevc_payloads(nals, don):
    """Synthetic HEVC packets with ARD's per-fragment decode order number."""
    for nal in nals:
        check(len(nal) >= 2, "missing-hevc-header")
        if len(nal) <= 1200:
            yield nal[:2] + struct.pack(">H", don & 65535) + nal[2:]
            continue
        for offset in range(2, len(nal), 1200):
            kind = ((nal[0] >> 1) & 63) | (0x80 if offset == 2 else 0)
            if offset + 1200 >= len(nal):
                kind |= 0x40
            header = struct.pack(">BBBH", (nal[0] & 0x81) | (49 << 1), nal[1], kind, don & 65535)
            yield header + nal[offset:offset+1200]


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

    def __init__(self, bridge, *, destinations=(5900, 5901)):
        check(len(destinations) == 2 and all(1024 <= n <= 65535 for n in destinations), "invalid-local-ports")
        self.destinations = destinations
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
                self.udp[channel].sendto(packet, (LOCAL, self.destinations[channel]))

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


VIDEO_RATES = (30, 60, 90, 120, 144)


def video_batches(packets, deadline, budget_us):
    """Evenly distribute consecutive groups, preserving the final packet deadline.

    This optional diagnostic is limited to the single-stream Android bridge.
    Keep all bytes and order. Small pictures that fit one burst are unchanged.
    """
    check(packets and 0 < budget_us <= 12_000, "invalid-video-batches")
    count = min(12, (len(packets) + 15) // 16)
    return collections.deque(
        (
            deadline - (count - 1 - index) * budget_us / max(1, count - 1) / 1_000_000,
            packets[index * len(packets) // count : (index + 1) * len(packets) // count],
        )
        for index in range(count)
    )


class HighPerformance(Session):
    high_performance = True
    payload_type = 123
    sender_reports = False
    video_hz = 60
    video_burst_us = 0
    pack = staticmethod(payloads)

    def __init__(self, client, key, report, link, size, streams, seconds, stripes, pause_ms=0, *,
                 hevc=False, sender_reports=False, video_hz=60, video_burst_us=0):
        super().__init__(client, key, report)
        self.size, self.streams, self.link, self.seconds = size, streams, link, seconds
        self.stripes = stripes
        check(type(video_hz) is int and video_hz in VIDEO_RATES, "unsupported-video-rate")
        self.video_hz = video_hz
        check(type(video_burst_us) is int and (video_burst_us == 0 or
              (stripes == 1 and 0 < video_burst_us <= 12_000 and video_burst_us * video_hz < 1_000_000)),
              "unsupported-video-burst")
        self.video_burst_us = video_burst_us
        if video_burst_us:
            self.stats.update(videoBurstUs=video_burst_us, videoBurstGroups=0)
        self.sender_reports = sender_reports
        self.stats.update(videoHz=video_hz, videoClockHz=24000 if sender_reports else 90000)
        if sender_reports:
            self.stats.update(audioSenderReports=0, videoSenderReports=0)
        if hevc:
            self.payload_type = 100
            self.pack = hevc_payloads
        self.started = False
        self.stop = threading.Event()
        self.worker = None
        # Match the host's presentation clock. Windows monotonic() on older
        # Python can advance in 15.625 ms steps, longer than an audio packet.
        self.session_start = time.perf_counter()
        self.pause_ms = pause_ms
        self.paused_at = None
        self.stats.update(offers=0, videoPackets=0, audioPackets=0, videoBytes=0, audioFeedback=0,
                          videoFeedback=0, rejectedFeedback=0, acks=0, rateReports=0,
                          rejectedBeforeRestartMedia=0, rejectedAudioFeedback=0, rejectedVideoFeedback=0,
                          width=size[0], height=size[1], requestedStripes=[], offerEvents=[],
                          pauseMs=pause_ms, pauseCount=0, workerStopTimeouts=0)

    def elapsed_ms(self):
        return round((time.perf_counter() - self.session_start) * 1000)

    def pause_step(self):
        # Pause only the sender. Keep processing all reverse traffic each
        # pass, in order, even during the delay and up to worker shutdown.
        if self.paused_at is None:
            if self.stats["pauseCount"]:
                return 0
            self.paused_at = time.perf_counter()
            self.stats.update(pauseCount=1, pauseAtMs=self.elapsed_ms(), pauseAtOffer=self.stats["offers"],
                              pauseAtFrame=self.stats["frames"])
        remaining = self.paused_at + self.pause_ms / 1000 - time.perf_counter()
        if remaining > 0:
            self.stop.wait(min(.01, remaining))
            return None
        return self.finish_pause(False)

    def finish_pause(self, interrupted):
        elapsed = time.perf_counter() - self.paused_at
        self.paused_at = None
        self.stats.update(pauseElapsedMs=round(elapsed * 1000), pauseInterrupted=interrupted)
        return elapsed

    def sent_at(self, key, previous):
        # Largest interval between completed sends within a single worker.
        # Count an intentional short pause, never the gap between offers.
        now = time.perf_counter_ns()
        if previous is not None:
            self.stats[key] = max(self.stats.get(key, 0), (now - previous) // 1000)
        return now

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
        arrived = self.elapsed_ms()
        if not self.stop_worker():
            raise ProtocolError("media-worker-timeout")
        audio, video, requested = offer(message, self.payload_type)
        base = self.stats["offers"] * 16
        self.stats["offers"] += 1
        self.stats["requestedStripes"].append(requested)
        accepted = self.stripes or requested
        self.stats["offerEvents"].append(dict(atMs=arrived, offer=self.stats["offers"],
            requested=requested, stripes=accepted, startsMedia=accepted <= requested,
            **{k: self.stats[k] for k in ("frames", "videoPackets", "audioPackets", "videoFeedback",
                                          "audioFeedback", "rejectedFeedback")}))
        self.before_answer()
        self.send(answer(self.size, accepted, base))
        if accepted > requested:
            # A Mac requiring four stripes cannot honour a one-stream offer.
            # The client rejects this answer and generates fresh media keys.
            self.stats["phase"] = "waiting-four-stripes"
            return
        sender = ClockedSender if self.sender_reports else Sender
        channels = [sender(audio), sender(video)]
        self.stats.update(stripes=accepted, phase="media")
        self.stop.clear()
        self.worker = threading.Thread(target=self.feed, args=(channels, accepted, base), daemon=True)
        self.worker.start()

    def before_answer(self):
        """An optional resize peer can service an old queue before answering."""

    def rejected_feedback(self, channel, packet, before_media):
        """Diagnostic hook only. A rejected packet is never processed as feedback."""

    def feed(self, channels, stripes, base):
        try:
            stream = self.streams[stripes]
            # Preserve the historical fixture's 90 kHz RTP clock unless the
            # caller asks to exercise the Mac's SR-correlated 24 kHz clock.
            # Derive each timestamp from the frame number. Rounding a fixed
            # step would lose time at 90/144 Hz on the 24 kHz clock.
            clock = 24000 if self.sender_reports else 90000
            rate = self.video_hz
            origin = time.perf_counter() + .12
            a, v = 0, 0
            last_audio = last_frame = None
            # An opt-in, single-stream diagnostic only. Emit the last packet
            # at the old deadline, and check audio and feedback between groups.
            lead = self.video_burst_us / 1_000_000
            video_due = -lead
            pending = None
            while not self.stop.is_set():
                for ch, packet in self.link.feedback():
                    if channels[ch].valid_feedback(packet):
                        self.stats["videoFeedback" if ch else "audioFeedback"] += 1
                        if ch == 1 and packet[:4] == b"\x80\xcc\0\x03":
                            self.stats["acks"] += 1
                        elif ch == 1 and packet[:4] == b"\x80\xcc\0\x07":
                            self.stats["rateReports"] += 1
                    else:
                        # Count every rejection first. Neither diagnostic
                        # attribution nor a subsequent offer can undo it.
                        self.stats["rejectedFeedback"] += 1
                        self.stats["rejectedVideoFeedback" if ch else "rejectedAudioFeedback"] += 1
                        before_media = bool(base and not a and not v)
                        if before_media:
                            self.stats["rejectedBeforeRestartMedia"] += 1
                        self.rejected_feedback(ch, packet, before_media)
                if self.pause_ms and v == 180:
                    # Shift both deadlines together without bursting a backlog.
                    delay = self.pause_step()
                    if delay is None:
                        continue
                    origin += delay
                elapsed = time.perf_counter() - origin
                if elapsed >= self.seconds:
                    self.stats["phase"] = "media-complete"
                    break
                if elapsed >= a / 100:
                    if self.sender_reports and a % 100 == 0:
                        self.link.send(0, [channels[0].sender_report(AUDIO + base, a // 100, 48000)])
                        self.stats["audioSenderReports"] += 1
                    self.link.send(0, [channels[0].packet(AUDIO+base, a*480, 96, SILENCE)])
                    last_audio = self.sent_at("peakAudioSendGapUs", last_audio)
                    a += 1
                    self.stats["audioPackets"] += 1
                if elapsed >= video_due:
                    if not pending:
                        for stripe in range(stripes):
                            if self.sender_reports and v % rate == 0:
                                sr = channels[1].sender_report(VIDEO + base + stripe, v // rate, clock)
                                self.link.send(1, [sr])
                                self.stats["videoSenderReports"] += 1
                            don = v * stripes + stripe
                            parts = list(self.pack(stream[don % len(stream)], don & 65535))
                            ext = struct.pack(">HHHH", 0x9311, 1, len(parts), v & 65535)
                            packets = [channels[1].packet(VIDEO+base+stripe, v * clock // rate,
                                                           self.payload_type | (128 if i == len(parts)-1 else 0), part, ext)
                                       for i, part in enumerate(parts)]
                            if lead:
                                pending = video_batches(packets, v / rate, self.video_burst_us)
                                break
                            self.link.send(1, packets)
                            if stripe + 1 == stripes:
                                last_frame = self.sent_at("peakFrameSendGapUs", last_frame)
                            self.stats["videoPackets"] += len(packets)
                            self.stats["videoBytes"] += sum(map(len, packets))
                    if pending and elapsed >= pending[0][0]:
                        _, group = pending.popleft()
                        self.link.send(1, group)
                        if not pending:
                            last_frame = self.sent_at("peakFrameSendGapUs", last_frame)
                        self.stats["videoPackets"] += len(group)
                        self.stats["videoBytes"] += sum(map(len, group))
                        self.stats["videoBurstGroups"] += 1
                    if pending:
                        video_due = pending[0][0]
                    else:
                        v += 1
                        video_due = v / rate
                        if video_due < self.seconds:
                            video_due -= lead
                        self.stats["frames"] += 1
                        if v % rate == 0:
                            self.report()
                due = origin + min(a / 100, video_due)
                # On Windows a timed Event.wait can turn a 60 Hz fixture into
                # pairs of frames ~31 ms apart. Bound stop latency to one
                # audio interval while using the same timer as the RAW peer.
                delay = due - time.perf_counter()
                if delay > 0 and not self.stop.is_set():
                    time.sleep(min(.01, delay))
        except (OSError, EOFError, ProtocolError):
            if not self.stop.is_set():
                self.stats["mediaClosed"] = True
        finally:
            if self.paused_at is not None:
                self.finish_pause(True)

    def stop_worker(self):
        self.stop.set()
        if self.stats.get("workerStopTimeouts"):
            return False
        if self.worker is not None:
            self.worker.join(timeout=5)
            if self.worker.is_alive():
                # Never clear this stop event for a replacement worker.
                self.stats["workerStopTimeouts"] = 1
                self.link.close()
                return False
            self.worker = None
        return True

    def run(self):
        try:
            super().run()
        finally:
            self.stats["workerStopped"] = self.stop_worker()
            self.stats["sessionElapsedMs"] = self.elapsed_ms()
            self.report()


def listen(port):
    sock = socket.socket()
    sock.bind((LOCAL, port))
    sock.listen(2)
    return sock


def serve(options):
    size = tuple(map(int, options.size.split("x")))
    counts = [options.stripes] if options.stripes else [1, 4]
    streams = {n: stream_units(size, n, options.numbered) for n in counts}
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
                                                      options.seconds, options.stripes, options.pause_ms,
                                                      sender_reports=options.sender_reports, video_hz=options.hz,
                                                      video_burst_us=options.video_burst_us)
                            session.stats["session"] = len(results["sessions"]) + 1
                            if options.numbered:
                                session.stats["numbered"] = True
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--direct", action="store_true", help="Host loopback tests only")
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--ephemeral", action="store_true")
    parser.add_argument("--seconds", type=int, default=30, choices=range(2, 121), metavar="2..120")
    parser.add_argument("--size", choices=("1920x1080", "2728x1818", "3408x2272", "3840x2160"),
                        default="1920x1080")
    parser.add_argument("--stripes", type=int, choices=(1, 4), help="Require this H.264 stream count")
    parser.add_argument("--hz", type=int, choices=VIDEO_RATES, default=60,
                        help="Encoded picture rate on the loopback transport")
    parser.add_argument("--video-burst-us", type=int, default=0,
                        help="Split large single-stream pictures across this interval before their deadline")
    parser.add_argument("--sender-reports", action="store_true",
                        help="Use correlated 48/24 kHz media clocks and SRTCP Sender Reports")
    parser.add_argument("--numbered", action="store_true", help="Use the numbered 1080p single stream")
    parser.add_argument("--pause-ms", type=int, default=0, metavar="0|50..5000",
                        help="Pause once after 180 pictures per session. The default is uninterrupted.")
    args = parser.parse_args()
    if args.numbered:
        if args.size != "1920x1080" or args.stripes == 4:
            parser.error("--numbered requires --size 1920x1080 and --stripes 1")
        args.stripes = 1
    if args.video_burst_us and (args.direct or args.stripes != 1 or
            not 0 < args.video_burst_us <= 12_000 or args.video_burst_us * args.hz >= 1_000_000):
        parser.error("--video-burst-us requires --stripes 1, bridge mode and 1..12000 below one frame")
    if args.pause_ms and not 50 <= args.pause_ms <= 5000:
        parser.error("--pause-ms expects 0 or a value from 50 to 5000")
    try:
        serve(args)
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
