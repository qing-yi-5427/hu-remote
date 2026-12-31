"""Generate a deterministic four-stripe desktop from synthetic test patterns.

Only used by the opt-in Rust assembly benchmark. Input is encoded once per
codec, packetized once, and shared between both implementations.
"""
import re
import struct
import subprocess
import sys


def units(avc):
    # The final 16 padded rows are cropped when presenting a 3840x2160 surface.
    params = "aud=1:repeat-headers=1:keyint=240:scenecut=0"
    encoder = ["-c:v", "libx264", "-threads", "4", "-x264-params", params] if avc else [
        "-c:v", "libx265", "-x265-params", params + ":pools=4:frame-threads=1:log-level=error"
    ]
    data = subprocess.check_output([
        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "lavfi",
        "-i", "testsrc2=size=3840x544:rate=240", "-frames:v", "240", "-an",
        "-pix_fmt", "yuv420p" if avc else "yuv444p", *encoder,
        "-preset", "ultrafast", "-tune", "zerolatency",
        "-f", "h264" if avc else "hevc", "-"
    ])
    unit = []
    for nal in re.split(rb"\x00\x00(?:\x00)?\x01", data):
        if not nal:
            continue
        kind = nal[0] & 31 if avc else (nal[0] >> 1) & 63
        if kind == (9 if avc else 35):
            if unit:
                yield unit
            unit = []
        else:
            unit.append(nal)
    if unit:
        yield unit


def packets(avc, unit, don):
    for nal in unit:
        if len(nal) <= 1200:
            if avc:
                yield struct.pack(">BHH", 0x79, don, len(nal)) + nal
            else:
                yield nal[:2] + struct.pack(">H", don) + nal[2:]
            continue
        start = 1 if avc else 2
        for pos in range(start, len(nal), 1200):
            part = nal[pos:pos + 1200]
            kind = nal[0] & 31 if avc else (nal[0] >> 1) & 63
            kind |= 0x80 if pos == start else 0
            kind |= 0x40 if pos + 1200 >= len(nal) else 0
            if avc:
                yield struct.pack(">BBH", (nal[0] & 0xe0) | 29, kind, don) + part
            else:
                yield struct.pack(">BBBH", (nal[0] & 0x81) | 98, nal[1], kind, don) + part


if __name__ == "__main__":
    avc = sys.argv[1] == "h264"
    seq = [65530] * 4
    with open(sys.argv[2], "wb") as out:
        count = 0
        for don, unit in enumerate(units(avc)):
            stripe = don % 4
            payloads = list(packets(avc, unit, don))
            for payload in payloads:
                out.write(struct.pack(">B6H", stripe, seq[stripe] & 65535,
                                      0x9311, 1, len(payloads), don // 4, len(payload)))
                out.write(payload)
                seq[stripe] += 1
            count += 1
    assert count == 240, f"expected 240 access units, got {count}"
