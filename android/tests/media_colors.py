"""Synthetic four-band AVC and HEVC color diagnostics for the offline test APK.

Each stream gets six sets of VUI labels, all applied to the same compressed
picture bytes. Verify the coded labels and decoded patches independently
before packaging. No desktop, screen capture, credentials or network.
"""

import itertools
import json
import re
import struct
import subprocess
from pathlib import Path

OUTPUT = Path(__file__).resolve().parents[1] / "app/build/generated/mediaFixtures"
WIDTH, ROWS = 1920, 272
MATRICES = {1: "bt709", 2: "unknown", 6: "smpte170m"}
LABELS = tuple(itertools.product(MATRICES, (0, 1)))
PATCHES = ((104, 90, 193), (160, 161, 55), (28, 128, 128), (218, 128, 128))
MARKERS = ((81, 90, 240), (210, 16, 146), (81, 91, 81), (41, 240, 110))
CASES = ("matrix-legacy", "matrix-avc", "matrix-hevc420", "matrix-hevc444", "matrix-planes")
KEYS = {f"rgb_{matrix}_{full}_{index}" for matrix, full in LABELS for index in range(4)}


def expected(matrix, full):
    """Compute reference RGB from the published luma coefficients."""
    kr, kb = {1: (0.2126, 0.0722), 6: (0.299, 0.114)}[matrix]
    channels = []
    for y, u, v in PATCHES:
        luma = y if full else (y - 16) * 255 / 219
        scale = 1 if full else 255 / 224
        red = (v - 128) * 2 * (1 - kr) * scale
        blue = (u - 128) * 2 * (1 - kb) * scale
        green = -(kr * red + kb * blue) / (1 - kr - kb)
        channels.extend(round(max(0, min(255, luma + c))) for c in (red, green, blue))
    return channels


def classify(values):
    """Report the closest matrix and range even on failing drivers."""
    if len(values) != 4 or any(type(rgb) is not int or not 0 <= rgb <= 0xFFFFFF for rgb in values):
        raise ValueError("Invalid color diagnostic samples")
    actual = [(value >> shift) & 255 for value in values for shift in (16, 8, 0)]
    choices = []
    for matrix, full in itertools.product((1, 6), (0, 1)):
        errors = [abs(a - b) for a, b in zip(actual, expected(matrix, full), strict=True)]
        choices.append((max(errors), sum(errors), matrix, full))
    maximum, _, matrix, full = min(choices)
    return {"matrix": matrix, "full": full, "maxError": maximum}


def assess(row):
    details = {}
    for matrix, full in LABELS:
        response = classify([row.get(f"rgb_{matrix}_{full}_{index}") for index in range(4)])
        # CICP 2 leaves matrix unspecified. Preserve the observed matrix
        # instead of claiming either reference is an explicitly signaled one.
        response["matches"] = (
            response["maxError"] <= 3
            and response["full"] == full
            and (matrix == 2 or response["matrix"] == matrix)
        )
        details[f"{matrix}_{full}"] = response
    return details


def raster(full_chroma):
    """Three full-resolution planes for I444. Both other inputs use I420."""
    stream = bytearray()
    for patch, marker in zip(PATCHES, MARKERS, strict=True):
        for channel, center in enumerate(patch):
            step = 1 if full_chroma or channel == 0 else 2
            line = bytearray((center,)) * (WIDTH // step)
            line[: 72 // step] = bytes((marker[channel],)) * (72 // step)
            if full_chroma:
                for x in range(96, 112):
                    line[x] = MARKERS[0 if x % 2 == 0 else 3][channel]
            stream.extend(line * (ROWS // step))
    return stream


def convert(source, *args, probe=False):
    tool = "ffprobe" if probe else "ffmpeg"
    return subprocess.run(
        [tool, "-v", "error", "-threads", "1", *args],
        input=source,
        stdout=subprocess.PIPE,
        check=True,
    ).stdout


def encode(mode):
    avc = mode == "avc"
    full_chroma = mode == "hevc444"
    kind = "h264" if avc else "hevc"
    pixel = "yuv444p" if full_chroma else "yuv420p"
    codec = [
        "-c:v",
        "libx264" if avc else "libx265",
        "-preset",
        "veryfast",
        "-tune",
        "zerolatency",
    ]
    options = "aud=1:repeat-headers=1:scenecut=0:keyint=60:bframes=0"
    if avc:
        codec.extend(["-profile:v", "high", "-qp", "1", "-x264-params", options + ":threads=1"])
    else:
        options += ":pools=none:frame-threads=1:log-level=error:info=0"
        options += ":lossless=1" if full_chroma else ":qp=1"
        codec.extend(["-x265-params", options])
    return convert(
        raster(full_chroma),
        "-f",
        "rawvideo",
        "-pixel_format",
        pixel,
        "-video_size",
        f"{WIDTH}x{ROWS}",
        "-framerate",
        "60",
        "-i",
        "pipe:0",
        *codec,
        "-f",
        kind,
        "pipe:1",
    )


def verify(stream, kind, full_chroma, matrix, full):
    metadata = convert(
        stream,
        "-f",
        kind,
        "-i",
        "pipe:0",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=pix_fmt,color_space,color_primaries,color_transfer,color_range",
        "-of",
        "json",
        probe=True,
    )
    info = json.loads(metadata)["streams"][0]
    if (
        info.get("color_space", "unknown") != MATRICES[matrix]
        or info.get("color_primaries") != "bt709"
        or info.get("color_transfer") != "iec61966-2-1"
        or info.get("color_range") != ("pc" if full else "tv")
        or info.get("pix_fmt", "").replace("yuvj", "yuv") != ("yuv444p" if full_chroma else "yuv420p")
    ):
        raise ValueError("Unexpected encoded color metadata")
    decoded = convert(
        stream,
        "-f",
        kind,
        "-i",
        "pipe:0",
        "-fps_mode",
        "passthrough",
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "pipe:1",
    )
    offset = 0
    for patch in PATCHES:
        for index, expected_sample in enumerate(patch):
            step = 1 if full_chroma or index == 0 else 2
            width = WIDTH // step
            height = ROWS // step
            if decoded[offset + (height // 2) * width + width // 2] != expected_sample:
                raise ValueError("Unexpected reference sample after encoding")
            offset += width * height
    if len(decoded) != offset:
        raise ValueError("Unexpected decoded size")


def suite(mode):
    base = encode(mode)
    kind = "h264" if mode == "avc" else "hevc"
    delimiter = rb"\x09" if mode == "avc" else rb"\x46\x01"
    for matrix, full in LABELS:
        metadata = (
            f"{kind}_metadata=colour_primaries=1:transfer_characteristics=13:"
            f"matrix_coefficients={matrix}:video_full_range_flag={full}"
        )
        stream = convert(
            base,
            "-f",
            kind,
            "-i",
            "pipe:0",
            "-c:v",
            "copy",
            "-bsf:v",
            metadata,
            "-f",
            kind,
            "pipe:1",
        )
        verify(stream, kind, mode == "hevc444", matrix, full)
        starts = [match.start() for match in re.finditer(rb"\x00\x00(?:\x00)?\x01" + delimiter, stream)]
        if len(starts) != 4 or starts[0] != 0:
            raise ValueError("Missing color stripe")
        dest = OUTPUT / f"media-color-{mode}-{matrix}-{full}.bin"
        with dest.open("wb") as target:
            for start, end in itertools.pairwise([*starts, len(stream)]):
                target.write(struct.pack(">I", end - start))
                target.write(stream[start:end])
        print(dest.name, dest.stat().st_size, "bytes")


if __name__ == "__main__":
    OUTPUT.mkdir(parents=True, exist_ok=True)
    for stream_type in ("avc", "hevc420", "hevc444"):
        suite(stream_type)
