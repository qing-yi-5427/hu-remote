"""Loopback-only synthetic ARD peer for Android instrumented tests.

Run python -B android/tests/mac_fixture.py --report android/.qa/mac-fixture.json
then reverse TCP port 15900 into the emulator. Use only fixture / fixture-pass
and the original screen or a standard virtual screen. Reset the test endpoint's
trust when restarting this process. Each run creates a fresh in-memory RSA key.

The report stores counters, never arbitrary input, credentials, filenames or
clipboard contents. Transfers are in-memory and cannot access host files.
"""

import argparse
import hashlib
import hmac
import json
import math
import os
from pathlib import Path
import select
import socket
import struct
import time
import zlib

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

ADDRESS = ("127.0.0.1", 15900)
BANNER = b"RFB 003.889\n"
SIZE = (960, 600)
COLORS = ((239, 76, 89), (40, 184, 134), (64, 130, 234), (249, 192, 63))
PIXEL_FORMAT = struct.pack(">BBBB3H3B3x", 32, 24, 0, 1, 255, 255, 255, 0, 8, 16)
BGRX = struct.pack(">BBBB3H3B3x", 32, 24, 0, 1, 255, 255, 255, 16, 8, 0)
TEXT = "Hu·回环 📋".encode()
EXPECTED_TEXT = "Hu→Mac".encode()
COPY_SEED = "Hu·copy-seed".encode()
PASTE_SEED = "Hu·paste\n新副本 📋".encode()
PASTE_ACK = "Hu·paste-ok".encode()
FILE = b"Hu Android file round-trip\n"
SELECTION = b"/Users/fixture/Downloads/hu-loopback.txt"
MAX_FILE = 16 * 1024 * 1024
MAX_CLIP = 8 * 1024 * 1024 + 512  # 8 MiB of image data plus the UTI and framing
TEXT_UTI = b"public.utf8-plain-text"


class ProtocolError(Exception):
    """Only fixed, locally defined status labels may be reported."""


def check(condition, stage):
    if not condition:
        raise ProtocolError(stage)


def u32(n):
    return struct.pack(">I", n)


def u16(n):
    return struct.pack(">H", n)


def number(data):
    return int.from_bytes(data, "big")


def png():
    def chunk(kind, data):
        return u32(len(data)) + kind + data + u32(zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", 8, 8, 8, 2, 0, 0, 0)
    rows = (b"\0" + bytes(COLORS[1]) * 8) * 8
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) +
            chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def pasteboard(text, image=None):
    def item(name, data):
        return u32(len(name)) + name + bytes(8) + u32(len(data)) + data

    # Echo uploaded images on their own so the mobile receiver follows its
    # image path instead of prioritising any accompanying text.
    raw = (u32(1) + item(*image) if image else
           u32(2) + item(TEXT_UTI, text) + item(b"public.png", png()))
    packed = zlib.compress(raw)
    return struct.pack(">BBHIII", 31, 0, 0, 7, len(raw), len(packed)) + packed


def unpack_clipboard(body):
    # noVNC uses Z_FULL_FLUSH and does not finish the zlib stream.
    size, packed = struct.unpack_from(">II", body, 8)
    check(size <= MAX_CLIP and packed == len(body) - 16, "clipboard-size")
    plain = zlib.decompressobj().decompress(body[16:], size + 1)
    check(len(plain) == size and len(plain) >= 20, "clipboard-payload")
    check(number(plain[:4]) == 1, "clipboard-items")
    n = number(plain[4:8])
    check(n <= 256 and n + 20 <= size, "clipboard-type")
    check(number(plain[n+12:n+16]) == 0 and number(plain[n+16:n+20]) == size - n - 20,
          "clipboard-data")
    return plain[8:n+8], plain[n+20:]


def update(*rectangles):
    return struct.pack(">BBH", 0, 0, len(rectangles)) + b"".join(rectangles)


def raw(x, y, w, h, rgb, fmt=PIXEL_FORMAT):
    if fmt == BGRX:
        rgb = rgb[::-1]
    return struct.pack(">HHHHi", x, y, w, h, 0) + (bytes(rgb) + b"\xff") * (w * h)


def motion_tile(slot, grid, fmt=PIXEL_FORMAT):
    """Single RAW tile. Nine disjoint regions also exercise the lazy backfill limit."""
    cell = slot % 9 if grid else 4
    x, y = 32 + (cell % 3) * 320, 4 + (cell // 3) * 200
    # A 126-frame cycle visits all nine cells equally, including across the wrap.
    cycle = 126 if grid else 120
    half, third = cycle // 2, cycle // 3
    return update(raw(x, y, 256, 192, (
        80 + abs(half - slot) * 2, 60 + abs(half - ((slot + third) % cycle)) * 3,
        60 + abs(half - ((slot + 2 * third) % cycle)) * 3), fmt))


def numbered_motion(index, fmt=PIXEL_FORMAT):
    """One 256x192 RAW rectangle. The lower band inverts all 16 cells."""
    bits = [1, 0] + [(index >> i) & 1 for i in range(7)] + [1, 0, 1, 0, 1, 0, 1]
    rows = []
    t = index * 3
    for y in range(12):
        if y in (1, 2, 3, 8, 9, 10):
            row = b"".join((bytes([241 if bit ^ (y >= 8) else 16]) * 3 + b"\xff") * 16 for bit in bits)
        else:
            row = b"".join(bytes(((23*x+t) % 220 + 20, (55*y+t) % 200 + 40,
                                  (23*x+3*y+t) % 190 + 50, 255)) * 16 for x in range(16))
        if fmt == BGRX:
            swapped = bytearray(row)
            swapped[0::4], swapped[2::4] = row[2::4], row[0::4]
            row = bytes(swapped)
        rows.append(row * 16)
    return update(struct.pack(">HHHHi", 352, 204, 256, 192, 0) + b"".join(rows))


def picture(fmt=PIXEL_FORMAT, size=SIZE):
    w, h = (v // 2 for v in size)
    display = (struct.pack(">HHHHi4HIHHI", 0, 0, 0, 0, 1101, *size, 1, 0, 1, *size, 0)
               + fmt)
    return update(display, *(raw(i % 2 * w, i // 2 * h, w, h, color, fmt)
                             for i, color in enumerate(COLORS)))


def state(code):
    return struct.pack(">BBHHH", 20, 0, 4, 1, code)


def file_message(command, job, body=b""):
    return struct.pack(">BBIHHI", 34, 0, 8 + len(body), 1, command, job) + body


def picked_item(index, name, data):
    """The dedicated ordered batch has deterministic synthetic names and bytes."""
    return (0 <= index < 32 and len(data) == 4096 + index
            and name == f"part-{index}.dat".encode("ascii")
            and data == (bytes(range(256)) * 17)[index:4096 + 2 * index])


def download(job, name, data):
    summary = struct.pack(">6QI", 0, len(data), len(data), 1, 1, 0, 0)
    item = bytearray(104)
    item[0] = 1
    struct.pack_into(">Q", item, 42, len(data))
    struct.pack_into(">H", item, 94, 0o100644)
    struct.pack_into(">H", item, 100, len(name))
    yield file_message(100, job, summary)
    yield file_message(101, job, bytes(item) + name + b"\0")
    for offset in range(0, len(data), 32768):
        part = data[offset:offset + 32768]
        yield file_message(102, job, u32(len(part)) + part)
    yield file_message(104, job)


def client_message(read):
    """Read a complete ARD message even across encrypted record boundaries."""
    kind = read(1)
    fixed = {0: 20, 3: 10, 4: 8, 9: 16, 10: 4, 11: 8, 13: 8, 21: 8, 255: 12}
    tag = kind[0]
    if tag in fixed:
        return kind + read(fixed[tag] - 1)
    if tag == 5:
        body = read(5)
        return kind + body + (read(1) if body[0] & 128 else b"")
    if tag in (2, 23, 28, 29, 33):
        head = kind + read(3)
        size = number(head[2:]) * (4 if tag == 2 else 1)
    elif tag in (12, 34):
        head = kind + read(5)
        size = number(head[4:] if tag == 12 else head[2:])
    elif tag == 18:
        head = kind + read(7)
        size = number(head[6:]) * 4
    elif tag == 31:
        head = kind + read(15)
        size = number(head[12:])
    else:
        raise ProtocolError("unsupported-client-message")
    check(size <= MAX_CLIP, "message-size")
    return head + read(size)


class Session:
    size = SIZE
    high_performance = False
    public_format = serialization.PublicFormat.PKCS1
    preselected = False
    native_pinch = False

    def __init__(self, client, key, report):
        self.client = client
        self.key = key
        self.report = report
        self.stats = dict(authenticated=False, encrypted=False, virtual=False, frames=0,
                          keys=0, keyDown=0, keyUp=0, held=0, chords={}, unicode=0,
                          pointers=0, outOfBounds=0, left=0, right=0, middle=0, buttons=0,
                          gestures=0, horizontal=0, vertical=0, clipboardToMac=0,
                          clipboardFromMac=0, matchingText=0, imageToMac=0, imageFromMac=0,
                          finderCopies=0,
                          uploads=[], downloads=[], encryptedRecords=0, phase="opening")
        self.held = set()
        self.pinch_stage = None
        self.pinch_point = None
        self.text = TEXT
        self.image = None
        self.upload = None
        self.last_file = None
        self.auto_sync = False
        self.auto_notified = False
        self.encoder = None
        self.decoder = None
        self.in_seq = self.out_seq = 0
        self.data = bytearray()
        self.last_input = time.monotonic()
        self.last_picture = 0
        self.pixel_format = PIXEL_FORMAT

    def receive(self, size):
        out = bytearray()
        while len(out) < size:
            try:
                part = self.client.recv(size - len(out))
            except TimeoutError:
                if (self.encoder is None or self.stats["phase"] == "encrypted-virtual-request"
                        or time.monotonic() - self.last_input > 180):
                    raise
                self.send(state(4))
                continue
            if not part:
                raise EOFError
            self.last_input = time.monotonic()
            out.extend(part)
        return bytes(out)

    def send(self, message):
        for start in range(0, len(message), 16384):
            part = message[start:start+16384]
            plain = u16(len(part)) + part + bytes(-(len(part)+22) % 16)
            tag = hashlib.sha1(u32(self.out_seq) + plain).digest()
            encrypted = self.encoder.update(plain + tag)
            self.client.sendall(u16(len(encrypted)) + encrypted)
            self.out_seq += 1

    def read(self, size):
        while len(self.data) < size:
            length = number(self.receive(2))
            check(length >= 32 and length % 16 == 0, "record-size")
            plain = self.decoder.update(self.receive(length))
            tag = hashlib.sha1(u32(self.in_seq) + plain[:-20]).digest()
            check(hmac.compare_digest(tag, plain[-20:]), "record-integrity")
            payload = number(plain[:2])
            check(0 < payload <= length - 22, "record-payload")
            self.data.extend(plain[2:2+payload])
            self.in_seq += 1
            self.stats["encryptedRecords"] = self.in_seq
        result = bytes(self.data[:size])
        del self.data[:size]
        return result

    def login(self):
        self.client.settimeout(30)
        self.client.sendall(BANNER)
        check(self.receive(12) == BANNER, "banner")
        self.client.sendall(b"\x01\x21")
        check(self.receive(15) == b"\x21\0\0\0\x0a\x01\0RSA1\0\0\0\0", "rsa-request")
        public = self.key.public_key().public_bytes(serialization.Encoding.DER,
                                                     self.public_format)
        self.client.sendall(u32(len(public)+6) + b"\x01\0\0\0" + u16(len(public)) + public)
        self.stats["phase"] = "checking-identity"
        self.report()
        length = number(self.receive(4))
        check(138 < length <= 8192, "rsa-length")
        blob = self.receive(length)
        check(blob[:8] == b"\x01\0RSA1\0\x01" and
              int.from_bytes(blob[136:138], "little") == length - 138, "rsa-record")
        auth_key = self.key.decrypt(blob[138:], padding.PKCS1v15())
        check(len(auth_key) == 16, "account-envelope")
        auth = Cipher(algorithms.AES(auth_key), modes.ECB())
        fields = auth.decryptor().update(blob[8:136])
        if not (fields.startswith(b"fixture\0") and fields[64:].startswith(b"fixture-pass\0")):
            # ARD sends the status without a VNC 3.8 SecurityReason string.
            self.client.sendall(bytes(4) + u32(1))
            raise ProtocolError("wrong-test-account")
        self.client.sendall(bytes(8))
        self.begin_session(auth)

    def begin_session(self, auth):
        """Continue after the synthetic account or guest was approved."""
        self.stats.update(authenticated=True, phase="session-select")
        self.report()
        check(self.receive(1) == b"\xc1", "client-init")
        capabilities = bytearray(16)
        for bit in (14, 30, 32, 34):
            capabilities[bit >> 3] |= 128 >> (bit & 7)
        if self.native_pinch:
            capabilities[2] |= 1  # Apple command 23
        if self.high_performance:
            capabilities[3] |= 0x0c
        name = bytes(2) + u32(2 if self.preselected else 6) + capabilities + b"Hu Loopback"
        selection = b"" if self.preselected else struct.pack(">HHII", 10, 1, 7, 0)
        self.client.sendall(struct.pack(">HH", *self.size) + PIXEL_FORMAT + u32(len(name)) + name
                            + selection)
        if not self.preselected:
            select = self.receive(74)
            check(select[:4] == b"\0H\0\x01" and select[8] in (0, 1, 2), "session-command")
            self.stats.update(virtual=select[8] == 2)
            self.client.sendall(struct.pack(">HHI", 6, 1, 0))
        self.stats["phase"] = "encryption-request"
        offered = requested = False
        while not (offered and requested):
            message = client_message(self.receive)
            tag = message[0]
            if tag == 18:
                check(message == b"\x12\0\0\x01\0\x01\0\x01\0\0\0\x01", "request")
                check(not requested, "duplicate-request")
                requested = True
                if not self.preselected:
                    break
                continue
            check(tag in (0, 2, 10, 13, 21, 29, 33), "unexpected-setup")
            if tag == 2:
                encodings = {v for v, in struct.iter_unpack(">i", message[4:])}
                # Some ARD clients request the tunnel explicitly before listing
                # video encodings and do not repeat 1103 in that list. Still
                # require the full request and acknowledgement in both modes.
                hp_encodings = self.high_performance and {1010, 1110} <= encodings
                if self.high_performance:
                    self.stats["hpEncodings"] = hp_encodings
                offered = 1103 in encodings or (self.preselected and requested and hp_encodings)
                check(not (self.preselected and requested) or offered, "encryption-not-offered")
            elif tag == 29:
                self.virtual_request(message)
                self.stats["virtualRequest"] = True
                if self.preselected:
                    self.stats["virtual"] = True
            elif tag == 10:
                self.control_mode(message[3])
            elif tag == 0:
                # Only the two supported 32-bit little-endian true-color formats.
                # Preserve the logical colors, including numbered motion markers.
                check(message[4:] in (PIXEL_FORMAT, BGRX), "pixel-format")
                self.pixel_format = message[4:]
                self.stats["pixelOrder"] = "BGRX" if self.pixel_format == BGRX else "RGBX"
        check(offered, "encryption-not-offered")
        key, iv = os.urandom(16), os.urandom(16)
        rekey = auth.encryptor().update(key + iv)
        self.client.sendall(update(struct.pack(">HHHHiI", 0, 0, 0, 0, 1103, 1) + rekey))
        while True:
            message = client_message(self.receive)
            if message[0] == 18:
                check(message == b"\x12\0\0\x02\0\x01\0\0", "acknowledgement")
                break
            check(message[0] in (3, 9, 10, 21), "unexpected-before-ack")
            if message[0] == 10:
                self.control_mode(message[3])
        stream = Cipher(algorithms.AES(key), modes.CBC(iv))
        self.encoder, self.decoder = stream.encryptor(), stream.decryptor()
        self.client.settimeout(3)
        self.stats.update(encrypted=True, phase="streaming")
        if self.preselected and self.high_performance and not self.stats.get("virtualRequest"):
            # A console login does not authorize an ordinary desktop. New
            # clients defer the display request until after the tunnel ACK.
            self.stats["phase"] = "encrypted-virtual-request"
            self.encrypted_virtual_request()
            self.stats["phase"] = "streaming"
        self.report()

    def control_mode(self, mode):
        self.stats["control"] = mode

    def virtual_request(self, message):
        """Optional observation of the initial 0x1d on either login path."""

    def encrypted_virtual_request(self):
        message = client_message(self.read)
        check(message[0] == 29 and len(message) >= 12 and message[4:6] == b"\0\1",
              "missing-encrypted-virtual-request")
        self.virtual_request(message)
        self.stats.update(virtualRequest=True, virtual=True, encryptedVirtual=1)

    def frame(self):
        self.send(picture(self.pixel_format, self.size))
        self.last_picture = time.monotonic()
        self.stats["frames"] += 1

    def key_event(self, message):
        down = message[1] if message[0] == 4 else message[3]
        symbol = number(message[4:8])
        self.stats["keys"] += 1
        self.stats["keyDown" if down else "keyUp"] += 1
        if down:
            if symbol > 0xffffff:
                self.stats["unicode"] += 1
            # A small allowlist verifies the intended chords without a keystroke log.
            modifiers = {"cmd": (0xffe7, 0xffe8, 0xffeb, 0xffec),
                         "ctrl": (0xffe3, 0xffe4), "opt": (0xffe9, 0xffea)}
            names = {32: "space", 0xff09: "tab", 97: "a", 99: "c", 118: "v", 122: "z"}
            if ("copyCommands" in self.stats and symbol == 99 and self.held and
                    self.held.issubset(modifiers["cmd"])):
                # Plain Cmd+C down edge only. Deliberately omit state(2) so the
                # client must pull the new value, even if focus has just moved.
                self.stats["copyCommands"] += 1
                self.text = f"Hu·copy-{self.stats['copyCommands']}".encode()
                self.image = None
            elif symbol == 118 and self.text == PASTE_SEED and self.held.intersection(modifiers["cmd"]):
                # Only a V down *after* the upload can request a refill.
                # Repeat the request to catch feedback loops.
                self.stats["pasteRequests"] = 2
                self.send(state(3) + state(3))
            elif (symbol == 99 and self.held.intersection(modifiers["cmd"]) and
                    self.held.intersection(modifiers["opt"])):
                # Finder's Copy as Pathname. Never inspect the real clipboard.
                self.text = SELECTION
                self.image = None
                self.stats["finderCopies"] += 1
                if self.auto_sync:
                    self.send(state(2))
            self.held.add(symbol)
            for label, keys in modifiers.items():
                if symbol in names and self.held.intersection(keys):
                    chord = label + "+" + names[symbol]
                    count = self.stats["chords"].get(chord, 0)
                    self.stats["chords"][chord] = count + 1
        else:
            self.held.discard(symbol)
        self.stats["held"] = len(self.held)

    def pointer(self, message):
        mask, x, y = struct.unpack_from(">BHH", message, 1)
        self.stats["pointers"] += 1
        if x >= self.size[0] or y >= self.size[1]:
            self.stats["outOfBounds"] += 1
        changed = mask & ~self.stats["buttons"]
        self.stats["buttons"] = mask
        for bit, name in enumerate(("left", "right", "middle")):
            if changed & (1 << bit):
                self.stats[name] += 1
        if changed and not self.high_performance:
            self.send(update(raw(min(x, self.size[0]-10), min(y, self.size[1]-10), 10, 10, (244, 244, 244), self.pixel_format)))
            self.stats["frames"] += 1

    def transfer(self, message):
        version, cmd, job = struct.unpack_from(">HHI", message, 6)
        check(version == 1, "file-version")
        body = message[14:]
        if cmd == 1:
            n = number(body[6:10])
            check(0 < n <= 1279 and len(body) == n + 11, "download-start")
            name = body[10:10+n].split(b"/")[-1]
            check(0 < len(name) <= 255, "download-filename")
            echoed = self.last_file is not None and self.last_file[0] == name
            data = self.last_file[1] if echoed else FILE
            for packet in download(job, name, data):
                self.send(packet)
            self.stats["downloads"].append({"bytes": len(data), "echoed": echoed})
        elif cmd == 2:
            if not self.stats["uploads"]:
                self.picked_start = time.perf_counter_ns()
            self.upload = dict(job=job, data=bytearray())
        elif cmd == 5:
            self.upload = None
        else:
            check(self.upload is not None and self.upload["job"] == job, "upload-id")
            if cmd == 100:
                self.upload["length"] = number(body[8:16])
                check(self.upload["length"] <= MAX_FILE, "upload-too-large")
            elif cmd == 101:
                check(len(body) >= 105 and body[0] == 1, "upload-item")
                n = number(body[100:102])
                check(0 < n <= 255 and len(body) == n + 105, "upload-name")
                check(number(body[42:50]) == self.upload.get("length"), "upload-total")
                self.upload["name"] = body[104:104+n]
            elif cmd == 102:
                check(number(body[:4]) == len(body)-4, "upload-chunk")
                self.upload["data"].extend(body[4:])
                check(len(self.upload["data"]) <= MAX_FILE, "upload-budget")
            elif cmd == 104:
                data = bytes(self.upload["data"])
                check(len(data) == self.upload.get("length") and "name" in self.upload,
                      "upload-incomplete")
                self.last_file = self.upload["name"], data
                self.upload = None
                self.send(file_message(200, job, bytes(4)))
                uploads = self.stats["uploads"]
                item = {"bytes": len(data), "matchesFixture": data == FILE}
                if picked_item(len(uploads), self.last_file[0], data):
                    item["matchesBatch"] = True
                uploads.append(item)
                if len(uploads) == 32 and all(row.get("matchesBatch") for row in uploads):
                    self.stats["batchUs"] = (time.perf_counter_ns() - self.picked_start) // 1000
            else:
                raise ProtocolError("unknown-file-operation")

    def magnify(self, message):
        """Validate Apple two-finger envelopes independently of the viewer."""
        check(self.native_pinch and len(message) >= 8, "unexpected-pinch")
        tag, flags, size, version, kind = struct.unpack_from(">BBHHH", message)
        check((tag, flags, size) == (23, 0, len(message) - 4), "pinch-header")
        metrics = self.stats.setdefault("pinch", dict(series=0, began=0, changed=0, ended=0,
                                                      cancelled=0, closed=0, factor=1.0, samples=0))
        if kind in (1, 2):
            check((version, size) == (1, 12), "pinch-marker")
            source, x, y = struct.unpack_from(">IHH", message, 8)
            check(source == 6 and x < self.size[0] and y < self.size[1], "pinch-source")
            if kind == 1:
                check(self.pinch_stage is None, "nested-pinch")
                self.pinch_point = (x, y)
                self.pinch_stage = "opening"
                metrics.update(series=metrics["series"] + 1, factor=1.0, samples=0)
            else:
                check(self.pinch_stage == "closing" and self.pinch_point == (x, y), "pinch-close")
                self.pinch_stage = self.pinch_point = None
                metrics["closed"] += 1
            return
        check((version, size, kind) == (2, 32, 3), "pinch-format")
        delta, x, y, phase, mask = struct.unpack_from(">dHHQQ", message, 8)
        check(mask == 4 and (x, y) == self.pinch_point, "pinch-anchor")
        check(math.isfinite(delta) and delta > -1 and (phase == 2 or not delta), "pinch-delta")
        if phase == 1:
            check(self.pinch_stage == "opening", "pinch-begin")
            self.pinch_stage = "active"
            metrics["began"] += 1
        else:
            check(self.pinch_stage == "active" and phase in (2, 4, 8), "pinch-phase")
            if phase == 2:
                metrics["changed"] += 1
                metrics["samples"] += 1
                metrics["factor"] *= 1 + delta
                check(math.isfinite(metrics["factor"]), "pinch-overflow")
            else:
                metrics["ended" if phase == 4 else "cancelled"] += 1
                self.pinch_stage = "closing"

    def dispatch(self, message):
        tag = message[0]
        if tag == 3 and not message[1] and time.monotonic() - self.last_picture > .25:
            self.frame()
        elif tag in (4, 255):
            self.key_event(message)
        elif tag == 5:
            self.pointer(message)
        elif tag == 10:
            self.control_mode(message[3])
        elif tag == 11:
            self.send(pasteboard(self.text, self.image))
            self.stats["clipboardFromMac"] += 1
            self.stats["imageFromMac"] += int(self.image is not None)
        elif tag == 21:
            self.auto_sync = number(message[2:4]) == 1
            if self.auto_sync and not self.auto_notified:
                self.auto_notified = True
                self.send(state(2))
        elif tag == 23:
            self.stats["gestures"] += 1
            if self.native_pinch and number(message[6:8]) in (1, 2, 3):
                self.magnify(message)
            elif len(message) == 36 and number(message[6:8]) == 8:
                dx, dy = struct.unpack_from(">ff", message, 8)
                self.stats["horizontal"] += int(dx != 0)
                self.stats["vertical"] += int(dy != 0)
        elif tag == 31:
            uti, value = unpack_clipboard(message)
            if uti == TEXT_UTI:
                self.image = None
                self.stats["clipboardToMac"] += 1
                check(value != "Hu·paste-private".encode(), "disabled-clipboard-write")
                if value == EXPECTED_TEXT:
                    self.stats["matchingText"] += 1
                    self.text = EXPECTED_TEXT
                elif value == PASTE_SEED:
                    if self.stats.get("pasteRequests"):
                        check("pasteRefilled" not in self.stats, "repeated-clipboard-refill")
                        self.stats["pasteRefilled"] = True
                        self.text = PASTE_ACK
                        self.send(state(2))
                    else:
                        self.text = PASTE_SEED
                elif value == COPY_SEED:
                    # Opt in per session. Re-sending the seed must not rewind
                    # the sequence and let a previous copy pass a later check.
                    self.stats["copySeeds"] = self.stats.get("copySeeds", 0) + 1
                    self.stats.setdefault("copyCommands", 0)
                    self.text = COPY_SEED
            elif uti in (b"public.png", b"public.jpeg"):
                self.stats["imageToMac"] += 1
                self.image = (uti, value)
        elif tag == 34:
            self.transfer(message)

    def motion(self, fps, numbered=False, timing=None, grid=False, echo_keys=False):
        """Animate a 256 x 192 region on the same desktop. No full-frame encoding."""
        # A fresh anonymous run tag lets paired samplers reject restarts.
        self.stats.update(motionId=os.urandom(8).hex(), motionRate=fps, motionNumbered=numbered,
                          motionGrid=grid, motionKeyEcho=echo_keys)
        # Keep the regular four-quadrant image visible as a reference behind it.
        if numbered or echo_keys:
            frames = [numbered_motion(n, self.pixel_format) for n in range(128)]
        else:
            frames = [motion_tile(n, grid, self.pixel_format) for n in range(126 if grid else 120)]
        start = time.perf_counter()
        if timing is not None:
            timing.update(fps=fps, startNs=round(start * 1e9), tape=[])
        count, slot, published = 0, 0, -1
        previous, over25, over50, slow, late = None, 0, 0, 0, 0
        while True:
            elapsed = time.perf_counter() - start
            if elapsed * fps >= slot:
                # Skip late slots so that a blocked socket never creates a burst.
                slot = int(elapsed * fps) + 1
                measure = timing is not None and len(timing["tape"]) < 7200
                # Echo the cumulative down count on the next regular update.
                # Never transmit key identities or insert extra frames on input.
                index = self.stats["keyDown"] if echo_keys else slot - 1
                before_ns = time.perf_counter_ns()
                self.send(frames[index % len(frames)])
                # The nominal rate alone hides host timer jitter. These are
                # send-completion intervals, not client presentation times.
                sent = time.perf_counter()
                # Includes fixture encoding and socket backpressure. A slow send
                # consumes at least half the frame budget even if spacing recovers.
                slow += (round(sent * 1e9) - before_ns) * 2 * fps >= 1_000_000_000
                if measure:
                    timing["tape"].append((slot - 1, before_ns, round(sent * 1e9)))
                if previous is not None:
                    late += (sent - previous) * fps >= 1.5
                    over25 += sent - previous >= .025
                    over50 += sent - previous > .050
                previous = sent
                count += 1
                if int(elapsed) != published:
                    self.stats.update(motionSent=count, motionSlots=slot, motionSeconds=round(elapsed, 4),
                                      motionGe25ms=over25, motionOver50ms=over50, motionSlowSends=slow,
                                      motionGe1_5T=late)
                    self.report()
                    published = int(elapsed)
            elif self.data or select.select([self.client], [], [], 0 if os.name == "nt" else slot / fps - elapsed)[0]:
                self.dispatch(client_message(self.read))
            elif os.name == "nt":
                # A Windows socket timeout can overshoot an entire refresh.
                # Keep servicing input, but let Python's sleep timer pace output.
                time.sleep(min(.002, slot / fps - elapsed))

    def run(self, motion_fps=0, motion_numbered=False, timing=None, grid=False, echo_keys=False):
        try:
            self.login()
            self.frame()
            self.report()
            if motion_fps:
                self.motion(motion_fps, motion_numbered, timing, grid, echo_keys)
            while True:
                self.dispatch(client_message(self.read))
                self.report()
        except (EOFError, ConnectionError):
            self.stats["closed"] = True
        except ProtocolError as exc:
            self.stats["error"] = str(exc)
        except (OSError, ValueError, zlib.error, struct.error) as exc:
            self.stats["error"] = type(exc).__name__
        finally:
            self.image = self.upload = self.last_file = None
            self.report()


def serve(report_path, once, ephemeral=False, motion_fps=0, motion_numbered=False, timing_path=None,
          grid=False, echo_keys=False, native_pinch=False):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    result = dict(loopbackOnly=True, size=SIZE, colors=COLORS, sessions=[])

    def publish():
        if report_path:
            temp = report_path.with_suffix(".json.tmp")
            temp.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
            for attempt in range(5):
                try:
                    temp.replace(report_path)
                    break
                except PermissionError:
                    # A Windows test reader may hold the previous report open.
                    if attempt == 4:
                        raise
                    time.sleep(.01)

    if report_path:
        report_path.parent.mkdir(parents=True, exist_ok=True)
    with socket.socket() as listener:
        listener.bind((ADDRESS[0], 0) if ephemeral else ADDRESS)
        listener.listen(4)
        publish()
        print(json.dumps(dict(ready=True, port=listener.getsockname()[1])), flush=True)
        while True:
            with listener.accept()[0] as client:
                client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                session = Session(client, key, publish)
                session.native_pinch = native_pinch
                result["sessions"].append(session.stats)
                publish()
                timing = {} if timing_path else None
                session.run(motion_fps, motion_numbered, timing, grid, echo_keys)
                if timing:
                    # Keep disk I/O out of individual sends. Never include peer metadata.
                    with timing_path.open("x", encoding="utf-8") as stream:
                        json.dump(timing, stream)
                print(json.dumps(session.stats), flush=True)
            if once:
                return


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--ephemeral", action="store_true", help="Choose a free loopback port for self-tests.")
    parser.add_argument("--native-pinch", action="store_true",
                        help="Advertise Apple gesture events and validate incoming magnification.")
    parser.add_argument("--motion-fps", type=int, choices=(0, 30, 59, 60, 90, 120, 144), default=0,
                        help="Continuously update a 256x192 region of the standard desktop.")
    parser.add_argument("--motion-numbered", action="store_true",
                        help="Encode the scheduled slot modulo 128 in complementary bands.")
    parser.add_argument("--motion-key-echo", action="store_true",
                        help="Show the key-down count modulo 128 on each scheduled update.")
    parser.add_argument("--motion-grid", action="store_true",
                        help="Cycle one 256x192 tile over nine non-overlapping regions.")
    parser.add_argument("--motion-timing", type=Path,
                        help="Record up to 7200 send intervals in a new JSON file on disconnect.")
    args = parser.parse_args()
    if args.motion_key_echo and (not args.motion_fps or args.motion_numbered or args.motion_grid or args.motion_timing):
        parser.error("--motion-key-echo needs --motion-fps and cannot be combined with other motion modes")
    if args.motion_grid and (args.motion_numbered or not args.motion_fps):
        parser.error("--motion-grid needs --motion-fps and cannot be combined with --motion-numbered")
    if args.motion_numbered and not args.motion_fps:
        parser.error("--motion-numbered needs a positive --motion-fps")
    if args.motion_timing:
        if not args.once or not args.motion_numbered:
            parser.error("--motion-timing requires --once and --motion-numbered")
        if args.motion_timing.exists() or (args.report and args.report.resolve() == args.motion_timing.resolve()):
            parser.error("--motion-timing requires a new path separate from --report")
        args.motion_timing.parent.mkdir(parents=True, exist_ok=True)
    try:
        serve(args.report, args.once, args.ephemeral, args.motion_fps, args.motion_numbered,
              args.motion_timing, args.motion_grid, args.motion_key_echo, args.native_pinch)
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
