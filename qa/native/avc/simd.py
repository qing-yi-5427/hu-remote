"""A/B the same generated software decode fixture with x64 assembly off and on."""
import argparse
import os
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

from run import ROOT, build, fixture, private_run

sys.path.insert(0, str(ROOT / "tools"))
from native_build import (
    verify_windows_openh264,
    windows_nasm_environment,
    windows_openh264_output,
)


def compile_test(root, simd, archive):
    target = root / ("simd" if simd else "build")
    env = os.environ.copy()
    env.pop("OPENH264_NO_ASM", None)
    if simd:
        env = windows_nasm_environment(env, root / "nasm", archive)
    else:
        env["OPENH264_NO_ASM"] = "1"
    outputs = set()

    def observe(message):
        if output := windows_openh264_output(message):
            outputs.add(output)

    binary = build(SimpleNamespace(target_dir=target, release=True), env=env, observe=observe)
    # Only the active Cargo target is authoritative. Stale directories from
    # alternate feature combinations must not affect either half of this test.
    if len(outputs) != 1:
        raise RuntimeError("Expected one OpenH264 build for the selected target")
    out = outputs.pop()
    verify_windows_openh264(out, enabled=simd)
    if not simd:
        log = (out.parent / "output").read_text(encoding="utf-8", errors="replace")
        failures = log.count("not using any assembly") + log.count("NASM compilation disabled")
        if failures < 4:
            raise RuntimeError("Baseline contains assembly or an unknown build configuration")
    return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target/qa-avc-simd")
    parser.add_argument("--archive", type=Path, help="offline pinned NASM win64 zip")
    parser.add_argument("--adapter", default="")
    parser.add_argument("--frames", type=int, default=120)
    parser.add_argument("--all-pixels", action="store_true")
    parser.add_argument("--apple", action="store_true")
    parser.add_argument("--small", action="store_true")
    parser.add_argument("--split", action="store_true", help="split each 4K source across distinct stripes")
    parser.add_argument("--rounds", type=int, default=1)
    args = parser.parse_args()
    if not 5 <= args.frames <= 240 or (args.all_pixels and args.frames > 24):
        parser.error("use 5..240 captures or 5..24 for full readback")
    if args.small and (args.apple or args.split):
        parser.error("--apple and --split require four stripes")
    if not 1 <= args.rounds <= 8:
        parser.error("--rounds must be in [1, 8]")
    binaries = [compile_test(args.target_dir, enabled, args.archive) for enabled in (False, True)]
    args.mode, args.hevc, args.ordered = "software", False, False
    with tempfile.TemporaryDirectory(prefix="hu-simd-") as directory:
        work = Path(directory)
        if args.small:
            fixture(work, "cropped", 1366, 768, 1, 768, args.frames, False, verify=args.all_pixels)
        else:
            fixture(work, "uhd", 3840, 544, 4, 2160, args.frames, True,
                    apple=args.apple, verify=args.all_pixels, split=args.split)
        for index in range(args.rounds):
            for simd in ([1, 0] if index % 2 else [0, 1]):
                print(f"round={index + 1} x86_asm={simd}", flush=True)
                private_run(binaries[simd], work, args)


if __name__ == "__main__":
    main()
