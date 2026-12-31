"""Create disposable, synthetic Annex B streams in the debug build tree.

Run with Python 3.11+ and ffmpeg with libx264 on PATH. Add --tablet to
also generate the two high-resolution Android tablet suites, --uhd for
only the 4K loopback pair, or --numbered for only the 1080p single-stream
marker fixture. HEVC exercises also need libx265 and ffprobe. No input
media, capture, account or network is used.
"""

import argparse
import itertools
import re
import struct
import subprocess
from pathlib import Path

OUTPUT = Path(__file__).resolve().parents[1] / "app/build/generated/mediaFixtures"


def numbered_filters():
    """32 px cells at the same normalized positions as the RAW markers."""
    boxes = []
    for y, background, ink in [(428, "black", "white"), (652, "white", "black")]:
        boxes.append(f"drawbox=x=704:y={y-16}:w=512:h=32:color={background}:t=fill")
        # Fixed 10 / 1010101 guards enclose seven least-significant-bit-first cells.
        for cell in (0, 2, 3, 4, 5, 6, 7, 8, 9, 11, 13, 15):
            box = f"drawbox=x={704 + 32*cell}:y={y-16}:w=32:h=32:color={ink}:t=fill"
            if 2 <= cell <= 8:
                box += f":enable='mod(floor(n/{1 << (cell-2)}),2)'"
            boxes.append(box)
    return boxes


def encode(filename, width, raster_height, stripes, *, p3=False, numbered=False):
    fps = 60 * stripes
    count = 128 if numbered else fps
    keyint = 64 if numbered else fps
    source = f"testsrc2=size={width}x{raster_height}:rate={fps}"
    # Each band gets a distinct left-edge marker for visual verification.
    filters = ",".join(
        f"drawbox=x=0:y=0:w=72:h=ih:color={color}:t=fill:enable='eq(mod(n,{stripes}),{i})'"
        for i, color in enumerate(["red", "yellow", "green", "blue"][:stripes])
    )
    if numbered:
        filters += "," + ",".join(numbered_filters())
    result = subprocess.run([
        "ffmpeg", "-hide_banner", "-v", "error", "-f", "lavfi", "-i", source,
        "-vf", filters, "-frames:v", str(count), "-an", "-c:v", "libx264",
        "-pix_fmt", "yuv420p", "-threads", "4", "-preset", "veryfast", "-tune", "zerolatency",
        "-profile:v", "high", "-crf", "23", "-colorspace", "bt709",
        "-color_primaries", "smpte432" if p3 else "bt709", "-color_trc", "iec61966-2-1",
        "-x264-params", f"aud=1:keyint={keyint}:scenecut=0:repeat-headers=1",
        "-bsf:v", f"h264_metadata=colour_primaries={12 if p3 else 1}:transfer_characteristics=13:matrix_coefficients=1",
        "-f", "h264", "pipe:1",
    ], check=True, stdout=subprocess.PIPE)
    stream = result.stdout
    offsets = [match.start() for match in re.finditer(rb"\x00\x00(?:\x00)?\x01\x09", stream)]
    if len(offsets) != count or offsets[0] != 0:
        raise RuntimeError("libx264 did not emit one delimiter per access unit")
    offsets.append(len(stream))
    dest = OUTPUT / filename
    with dest.open("wb") as out:
        for start, end in itertools.pairwise(offsets):
            out.write(struct.pack(">I", end - start))
            out.write(stream[start:end])
    print(f"{dest.name}  {count} access units, {dest.stat().st_size} bytes")


def hevc(width, height, chroma, *, display_p3=False):
    """Compare Android's advertised Main profile with Apple's 8-bit I444."""
    rows = ((height + 63) // 64) * 16
    fps = 240
    source = f"testsrc2=size={width}x{rows}:rate={fps}"
    filters = ",".join(
        f"drawbox=x=0:y=0:w=72:h=ih:color={color}:t=fill:enable='eq(mod(n,4),{i})'"
        for i, color in enumerate(["red", "yellow", "green", "blue"])
    )
    if chroma == 444:
        # Adjacent red and blue columns must survive the entire decoder and
        # compositor. Run the draws after upsampling the synthetic source.
        bars = ",".join(f"drawbox=x={x}:y=0:w=1:h=ih:color={'red' if x % 2 == 0 else 'blue'}:t=fill"
                        for x in range(96, 112))
        filters = f"format=yuv444p,{filters},{bars}"
    params = f"log-level=error:aud=1:keyint={fps}:scenecut=0:repeat-headers=1:info=0:pools=4:frame-threads=1"
    if display_p3:
        # Lossless CICP test. FFmpeg's global colorspace options alone can
        # leave primaries and transfer unspecified in an x265 SPS.
        source = (f"nullsrc=size={width}x{rows}:rate={fps},format=yuv444p,lutyuv=y=140:u=125:v=100,"
                  "setparams=range=limited:color_primaries=smpte432:color_trc=iec61966-2-1:colorspace=bt709")
        params += ":lossless=1:colorprim=smpte432:transfer=iec61966-2-1:colormatrix=bt709:range=limited"
    result = subprocess.run([
        "ffmpeg", "-hide_banner", "-v", "error", "-f", "lavfi", "-i", source,
        "-vf", filters, "-frames:v", str(fps), "-an", "-c:v", "libx265",
        "-pix_fmt", f"yuv{chroma}p", "-preset", "ultrafast", "-tune", "zerolatency",
        "-crf", "23", "-colorspace", "bt709", "-color_primaries", "smpte432",
        "-color_trc", "iec61966-2-1", "-x265-params",
        params, "-f", "hevc", "pipe:1",
    ], check=True, stdout=subprocess.PIPE)
    stream = result.stdout
    if display_p3:
        # Probe the coded bitstream itself. The Android verifier separately
        # checks every decoded frame and reads the final GLES pixels.
        vui = subprocess.run([
            "ffprobe", "-v", "error", "-f", "hevc", "-i", "pipe:0", "-select_streams", "v:0",
            "-show_entries", "stream=pix_fmt,color_space,color_primaries,color_transfer,color_range",
            "-of", "default=nw=1",
        ], check=True, input=stream, stdout=subprocess.PIPE)
        if set(vui.stdout.decode("ascii").splitlines()) != {
            "pix_fmt=yuv444p", "color_space=bt709", "color_primaries=smpte432",
            "color_transfer=iec61966-2-1", "color_range=tv",
        }:
            raise RuntimeError("HEVC sample missing explicit Display P3 metadata")
    offsets = [match.start() for match in re.finditer(rb"\x00\x00(?:\x00)?\x01\x46\x01", stream)]
    if len(offsets) != fps or offsets[0] != 0:
        raise RuntimeError("libx265 did not emit one delimiter per access unit")
    offsets.append(len(stream))
    if display_p3:
        # Do not let an implicit source-side 601 -> 709 conversion silently
        # change the reference patch before the P3 shader sees it.
        raster = subprocess.run([
            "ffmpeg", "-v", "error", "-threads", "1", "-f", "hevc", "-i", "pipe:0",
            "-frames:v", "4", "-fps_mode", "passthrough", "-pix_fmt", "yuv444p", "-f", "rawvideo", "pipe:1",
        ], check=True, input=stream[:offsets[4]], stdout=subprocess.PIPE).stdout
        plane = width * rows
        center = rows // 2 * width + width // 2
        if len(raster) != 12 * plane or raster[center::plane] != bytes((140, 125, 100)) * 4:
            raise RuntimeError("Unexpected Display P3 source pixel")
    dest = OUTPUT / f"media-hevc{chroma}-{width}x{height}.bin"
    with dest.open("wb") as out:
        for start, end in itertools.pairwise(offsets):
            out.write(struct.pack(">I", end - start))
            out.write(stream[start:end])
    print(f"{dest.name}  {fps} access units, {dest.stat().st_size} bytes")


def suite(width, height, *, single_p3=True):
    suffix = "" if (width, height) == (1920, 1080) else f"-{width}x{height}"
    encode(f"media-full{suffix}.bin", width, height, 1)
    if single_p3:
        encode(f"media-p3{suffix}.bin", width, height, 1, p3=True)
    # Apple uses a single reference chain. Only the last stripe needs cropping.
    rows = ((height + 63) // 64) * 16
    encode(f"media-stripes{suffix}.bin", width, rows, 4, p3=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--tablet", action="store_true", help="also generate 2728x1818 and 3408x2272")
    mode.add_argument("--uhd", action="store_true", help="only generate 3840x2160 single and four-stripe media")
    mode.add_argument("--resize", action="store_true", help="only generate the 1280x720 HP replacement stream")
    mode.add_argument("--resize-aligned", action="store_true", help="only generate the 1536x864 HP replacement stream")
    mode.add_argument("--numbered", action="store_true", help="only generate media-numbered.bin")
    mode.add_argument("--hevc-p3", action="store_true", help="only the 640x384 lossless 4:4:4 P3 sample")
    mode.add_argument("--hevc", action="store_true", help="only four-stripe Main and 4:4:4 8-bit HEVC")
    args = parser.parse_args()
    OUTPUT.mkdir(parents=True, exist_ok=True)
    if args.hevc_p3:
        hevc(640, 384, 444, display_p3=True)
        return
    if args.hevc:
        for chroma in (420, 444):
            hevc(1920, 1080, chroma)
        hevc(3840, 2160, 444)
        hevc(640, 384, 444, display_p3=True)
        return
    if args.resize_aligned:
        encode("media-full-1536x864.bin", 1536, 864, 1)
        return
    if args.resize:
        encode("media-full-1280x720.bin", 1280, 720, 1)
        return
    if args.numbered:
        encode("media-numbered.bin", 1920, 1080, 1, numbered=True)
        return
    if args.uhd:
        suite(3840, 2160, single_p3=False)
        return
    suite(1920, 1080)
    if args.tablet:
        suite(2728, 1818)
        suite(3408, 2272)


if __name__ == "__main__":
    main()
