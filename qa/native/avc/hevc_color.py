"""Replay synthetic HEVC 444 with missing or explicit color tags on a private desktop."""
import argparse
import hashlib
import re
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path

from hevc_cpu import inputs, reference_color
from run import build, private_run, reference


def retag(units):
    # Only the SPS may change. Keep all original compressed slices.
    split = re.compile(rb"\x00\x00(?:\x00)?\x01")
    start = b"\0\0\0\1"
    first = units[0]
    updated = subprocess.check_output([
        "ffmpeg", "-v", "error", "-f", "hevc", "-i", "pipe:0",
        "-c:v", "copy", "-bsf:v",
        "hevc_metadata=colour_primaries=1:transfer_characteristics=13",
        "-f", "hevc", "pipe:1",
    ], input=first)
    before = [n for n in split.split(first) if n]
    after = [n for n in split.split(updated) if n]
    changes = [n for n, m in zip(before, after, strict=True) if n != m]
    if len(changes) != 1 or ((changes[0][0] >> 1) & 63) != 33:
        raise ValueError("expected only one changed SPS")
    return [b"".join(start + n for n in after), *units[1:]]


def run_case(root, binary, args, tag, units):
    with tempfile.TemporaryDirectory(prefix="hu-color-", dir=root) as tmp:
        work = Path(tmp)
        if args.dll:
            shutil.copyfile(binary, work / "test.exe")
            shutil.copyfile(args.dll, work / "hu-avcodec-aac.dll")
            binary = str(work / "test.exe")
        source = work / "uhd.hevc"
        source.write_bytes(b"".join(units))
        (work / "expected.cicp").write_bytes(bytes(tag))
        packed = reference(source, 3840, 544, False, len(units), True, hevc=True)
        with (work / "uhd.bin").open("wb") as f:
            f.write(struct.pack(">5H", 3840, 544, 4, 2160, len(units) // 4))
            f.write(packed)
            for unit in units:
                f.write(struct.pack(">I", len(unit)))
                f.write(unit)
        private_run(binary, work, args)
        return {name: hashlib.sha256((work / (name + ".sample")).read_bytes()).hexdigest()
                for name in ["sdr", "wcg", "hdr"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--dll", type=Path, help="select trusted software HEVC DLL instead of NVDEC")
    parser.add_argument("--adapter", default="")
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--frames", type=int, choices=range(2, 25), default=6)
    args = parser.parse_args()
    if args.adapter and not args.dll:
        parser.error("only the software path accepts --adapter")
    frames, digest = inputs(args.fixture)
    if reference_color(frames[0]) != (2, 2, 1, 0):
        raise ValueError("need unmodified limited-range Android 444 fixture")
    args.hevc = args.display_switch = True
    args.apple = args.ordered = False
    args.mode = "hevc-cpu" if args.dll else "nvdec"
    print("fixture", digest)
    units = [unit.raw[:size] for unit, size in frames[:4 * args.frames]]
    binary = build(args)
    with tempfile.TemporaryDirectory(prefix="hu-color-") as root:
        actual = run_case(root, binary, args, [2, 2, 1, 0], units)
        expected = run_case(root, binary, args, [1, 13, 1, 0], retag(units))
        if actual != expected:
            raise ValueError(f"color mismatch {actual} vs {expected}")
        print("Equal sRGB, WCG, HDR samples", actual)


if __name__ == "__main__":
    main()
