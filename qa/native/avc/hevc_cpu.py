"""Measure Windows HEVC CPU decode only on Android's 240-unit 4K fixture."""

import argparse
import ctypes as c
import hashlib
import json
import math
import struct
import subprocess
import time
from pathlib import Path


class Planes(c.Structure):
    _fields_ = [
        ("data", c.c_void_p * 3),
        ("stride", c.c_int * 3),
        ("width", c.c_int),
        ("height", c.c_int),
        ("color", c.c_int * 4),
    ]


def inputs(path):
    raw = path.read_bytes()
    stream = memoryview(raw)
    frames = []
    while stream:
        (size,) = struct.unpack(">I", stream[:4])
        if (
            not 0 < size <= min(16 << 20, len(stream) - 4)
            or len(frames) >= 240
            or not bytes(stream[4:10]).startswith((b"\0\0\0\1F\1", b"\0\0\1F\1"))
        ):
            raise ValueError("expected an Android HEVC access unit")
        # The shared v1 decode ABI needs 64 bytes of writable padding.
        frames.append(
            (c.create_string_buffer(bytes(stream[4 : size + 4]), size + 64), size)
        )
        stream = stream[size + 4 :]
    if len(frames) != 240:
        raise ValueError("expected one second of 4K HEVC stripes")
    return frames, hashlib.sha256(raw).hexdigest()


def reference_color(unit):
    # Some libx265 builds receive the requested P3 tag but emit the
    # unspecified code points. Check the bitstream rather than assuming.
    info = subprocess.check_output(
        [
            "ffprobe",
            "-v",
            "error",
            "-f",
            "hevc",
            "-i",
            "pipe:0",
            "-show_entries",
            "stream=profile,width,height,pix_fmt,color_primaries,color_transfer,color_range,color_space",
            "-of",
            "json",
        ],
        input=unit[0].raw[: unit[1]],
    )
    (stream,) = json.loads(info)["streams"]
    if (
        stream["profile"] != "Rext"
        or stream["pix_fmt"] != "yuv444p"
        or stream["color_range"] != "tv"
        or stream["color_space"] != "bt709"
    ):
        raise ValueError("expected RExt 8-bit 4:4:4 TV-range BT.709 matrix")
    primaries = {None: 2, "unknown": 2, "smpte432": 12}[stream.get("color_primaries")]
    transfer = {None: 2, "unknown": 2, "iec61966-2-1": 13}[stream.get("color_transfer")]
    return primaries, transfer, 1, 0


def measure(lib, frames, color):
    handle = lib.hu_hevc_open_v1(3904, 604)
    if not handle:
        raise ValueError("cannot create HEVC session")
    try:
        planes = Planes()
        times = []
        cpu = time.process_time_ns()
        for index, (unit, size) in enumerate(frames, start=1):
            start = time.perf_counter_ns()
            token = lib.hu_hevc_decode_v1(
                handle, unit, size, size + 64, index, c.byref(planes)
            )
            times.append(time.perf_counter_ns() - start)
            if (
                token != index
                or (planes.width, planes.height) != (3840, 544)
                or tuple(planes.color) != color
                or any(stride < 3840 for stride in planes.stride)
            ):
                raise ValueError(
                    f"invalid output {index} token={token}, size={planes.width}x{planes.height}, "
                    f"color={tuple(planes.color)}, stride={tuple(planes.stride)}"
                )
        used = time.process_time_ns() - cpu
        captures = sorted(sum(times[i : i + 4]) for i in range(0, 240, 4))
        return {
            "calls": len(times),
            "first_ms": times[0] / 1e6,
            "wall_ms": sum(times) / 1e6,
            "process_cpu_ms": used / 1e6,
            "capture_per_s": 60e9 / sum(times),
            "capture_ms": {
                str(p): captures[math.ceil(len(captures) * p / 100) - 1] / 1e6
                for p in (50, 95, 99)
            },
        }
    finally:
        lib.hu_hevc_close_v1(handle)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dll", required=True, type=Path, help="trusted --hevc build")
    parser.add_argument(
        "--fixture",
        required=True,
        type=Path,
        help="media-hevc444-3840x2160.bin from android/tests/media-fixtures.py --hevc",
    )
    parser.add_argument("--rounds", type=int, choices=range(1, 11), default=4)
    args = parser.parse_args()
    frames, digest = inputs(args.fixture)
    color = reference_color(frames[0])
    # Absolute path, loaded only from the selected directory and System32.
    lib = c.CDLL(str(args.dll.resolve(strict=True)), winmode=0x0900)
    lib.hu_hevc_open_v1.argtypes = (c.c_int, c.c_int)
    lib.hu_hevc_open_v1.restype = c.c_void_p
    lib.hu_hevc_decode_v1.argtypes = (
        c.c_void_p,
        c.c_void_p,
        c.c_size_t,
        c.c_size_t,
        c.c_int,
        c.POINTER(Planes),
    )
    lib.hu_hevc_decode_v1.restype = c.c_int
    lib.hu_hevc_close_v1.argtypes = (c.c_void_p,)
    lib.hu_hevc_close_v1.restype = None
    print(
        json.dumps(
            {
                "fixture_sha256": digest,
                "dll_sha256": hashlib.sha256(args.dll.read_bytes()).hexdigest(),
                "reference_cicp": color,
                "rounds": [measure(lib, frames, color) for _ in range(args.rounds)],
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
