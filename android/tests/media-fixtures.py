"""Create disposable, synthetic Annex B streams in the debug build tree.

Run with Python 3.11+ and ffmpeg with libx264 on PATH. Add --tablet to
also generate the two high-resolution Android tablet suites. No input media,
capture, external server, account, or network connection is used.
"""

import argparse
from pathlib import Path
import re
import struct
import subprocess


OUTPUT = Path(__file__).resolve().parents[1] / "app/build/generated/mediaFixtures"


def encode(filename, width, raster_height, stripes, *, p3=False):
    fps = 60 * stripes
    source = f"testsrc2=size={width}x{raster_height}:rate={fps}"
    # Each band gets a distinct left-edge marker for visual verification.
    filters = ",".join(
        f"drawbox=x=0:y=0:w=72:h=ih:color={color}:t=fill:enable='eq(mod(n,{stripes}),{i})'"
        for i, color in enumerate(["red", "yellow", "green", "blue"][:stripes])
    )
    result = subprocess.run([
        "ffmpeg", "-hide_banner", "-v", "error", "-f", "lavfi", "-i", source,
        "-vf", filters, "-frames:v", str(fps), "-an", "-c:v", "libx264",
        "-pix_fmt", "yuv420p", "-threads", "4", "-preset", "veryfast", "-tune", "zerolatency",
        "-profile:v", "high", "-crf", "23", "-colorspace", "bt709",
        "-color_primaries", "smpte432" if p3 else "bt709", "-color_trc", "iec61966-2-1",
        "-x264-params", f"aud=1:keyint={fps}:scenecut=0:repeat-headers=1",
        "-bsf:v", f"h264_metadata=colour_primaries={12 if p3 else 1}:transfer_characteristics=13:matrix_coefficients=1",
        "-f", "h264", "pipe:1",
    ], check=True, stdout=subprocess.PIPE)
    stream = result.stdout
    offsets = [match.start() for match in re.finditer(rb"\x00\x00(?:\x00)?\x01\x09", stream)]
    if len(offsets) != fps or offsets[0] != 0:
        raise RuntimeError("libx264 did not emit one delimiter per access unit")
    offsets.append(len(stream))
    dest = OUTPUT / filename
    with dest.open("wb") as out:
        for start, end in zip(offsets, offsets[1:]):
            out.write(struct.pack(">I", end - start))
            out.write(stream[start:end])
    print(f"{dest.name}  {fps} access units, {dest.stat().st_size} bytes")


def suite(width, height):
    suffix = "" if (width, height) == (1920, 1080) else f"-{width}x{height}"
    encode(f"media-full{suffix}.bin", width, height, 1)
    encode(f"media-p3{suffix}.bin", width, height, 1, p3=True)
    # Apple uses a single reference chain. Only the last stripe needs cropping.
    rows = ((height + 63) // 64) * 16
    encode(f"media-stripes{suffix}.bin", width, rows, 4, p3=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tablet", action="store_true", help="also generate 2728x1818 and 3408x2272")
    args = parser.parse_args()
    OUTPUT.mkdir(parents=True, exist_ok=True)
    suite(1920, 1080)
    if args.tablet:
        suite(2728, 1818)
        suite(3408, 2272)
