"""Exercise native AVC, HEVC and D3D composition on a private Windows desktop.

Only generated color bars/testsrc2 are used. No remote host or session data.
"""
import argparse
import json
import msvcrt
import os
import re
import shutil
import struct
import subprocess
import tempfile
import uuid
from pathlib import Path

import win32event
import win32process
import win32service

ROOT = Path(__file__).resolve().parents[3]
TEST = "avc_native::tests::private_desktop"


def build(args, *, env=None, observe=None):
    flags = ["cargo", "test", "--offline", "--locked", "--no-default-features",
             "--features", "qa", "-p", "macdesk-studio", "--lib", "--no-run", "--message-format=json"]
    if args.target_dir:
        flags += ["--target-dir", str(args.target_dir.resolve())]
    if args.release:
        flags += ["--release"]
    path = None
    with subprocess.Popen(flags, cwd=ROOT, env=env, stdout=subprocess.PIPE) as job:
        for line in job.stdout:
            m = json.loads(line)
            if observe:
                observe(m)
            if m["reason"] == "compiler-message" and m["message"]["level"] == "error":
                print(m["message"]["rendered"])
            if m["reason"] == "compiler-artifact" and m["target"]["name"] == "macdesk_studio":
                path = m.get("executable") or path
    if job.returncode or not path:
        raise SystemExit("Cannot build the native video library tests")
    listing = subprocess.check_output([path, "--list"], cwd=ROOT).decode()
    if TEST + ": test" not in listing:
        raise SystemExit("Missing AVC decoder tests")
    return path


def decoded_fingerprint(source):
    return subprocess.check_output([
        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-xerror",
        "-i", source, "-an", "-pix_fmt", "yuvj420p", "-fps_mode", "passthrough",
        "-f", "hash", "-hash", "sha256", "-",
    ]).strip()


def reference(source, width, height, p3, count, verify, *, hevc=False):
    """Store exact NV12 or planar 4:4:4 only for all-pixel mode."""
    size = width * height
    length = size * 3 if hevc else size * 3 // 2
    pix_fmt = ("yuvj444p" if p3 else "yuv444p") if hevc else ("yuvj420p" if p3 else "yuv420p")
    opts = ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-xerror",
            "-r", "240", "-i", source, "-frames:v", str(count if verify else 1), "-an",
            "-pix_fmt", pix_fmt, "-fps_mode", "passthrough",
            "-f", "rawvideo", "-"]
    with subprocess.Popen(opts, stdout=subprocess.PIPE) as proc:
        first = None
        with (source.with_suffix(".yuv") if verify else Path(os.devnull)).open("wb") as output:
            for _ in range(count if verify else 1):
                raw = proc.stdout.read(length)
                if len(raw) != length:
                    raise RuntimeError("Truncated ffmpeg reference")
                if hevc:
                    packed = raw
                else:
                    uv = bytearray(size // 2)
                    uv[::2] = raw[size:size + size // 4]
                    uv[1::2] = raw[size + size // 4:]
                    packed = raw[:size] + uv
                output.write(packed)
                first = first or packed
    if proc.returncode or not first:
        raise RuntimeError("Unable to decode FFmpeg reference")
    return first


def fixture(work, name, width, rows, stripes, desktop_height, frames, p3,
            *, apple=False, ordered=False, verify=False, hevc=False, split=False):
    source = work / (name + (".hevc" if hevc else ".h264"))
    rate = 60 * stripes
    # In split mode each set of stripes belongs to one full desktop.
    # Keep the other synthetic fixtures unchanged for historical comparisons.
    pattern = f"testsrc2=size={width}x{rows}:rate={rate}"
    if split:
        pattern = (f"testsrc2=size={width}x{rows * stripes}:rate=60,fps={rate},"
                   f"crop={width}:{rows}:0:'mod(n,{stripes})*{rows}'")
    count = frames * stripes
    tags = "colorprim=smpte432:transfer=iec61966-2-1:colormatrix=bt709:fullrange=on" if p3 else (
        "colorprim=bt709:transfer=bt709:colormatrix=bt709:fullrange=off")
    params = f"aud=1:repeat-headers=1:keyint={count}:scenecut=0:{tags}"
    extra = []
    if hevc:
        params = params.replace("fullrange=on", "range=full")
        params += ":bframes=0:log-level=error:pools=2:frame-threads=1"
    if apple:
        params += ":cabac=1:8x8dct=1:ref=1:bframes=0:weightp=0"
        extra = ["-crf", "26", "-force_key_frames", "expr:lt(n,4)"]
    subprocess.run([
        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", pattern,
        "-frames:v", str(count), "-an", "-pix_fmt", "yuv444p" if hevc else "yuv420p",
        "-c:v", "libx265" if hevc else "libx264",
        "-threads", "1" if apple else "4", "-preset", "ultrafast", "-tune", "zerolatency",
        "-x265-params" if hevc else "-x264-params", params, *extra, "-f",
        "hevc" if hevc else "h264", source,
    ], check=True)
    if apple:
        from striped import convert
        baseline = decoded_fingerprint(source) if verify else None
        source.write_bytes(convert(source.read_bytes(), restrict=ordered))
        if verify:
            if baseline != decoded_fingerprint(source):
                raise RuntimeError("Synthetic order fields changed decoded picture bytes")
            print("Verified unchanged x264 decoded payload", baseline.decode())
    packed = reference(source, width, rows, p3, count, verify, hevc=hevc)
    with (work / (name + ".bin")).open("wb") as out:
        out.write(struct.pack(">5H", width, rows, stripes, desktop_height, frames))
        out.write(packed)
        access_units = []
        unit = bytearray()
        for nal in re.split(rb"\x00\x00(?:\x00)?\x01", source.read_bytes()):
            if not nal:
                continue
            is_aud = (nal[0] >> 1) & 63 == 35 if hevc else nal[0] & 31 == 9
            if is_aud:
                if unit:
                    access_units.append(unit)
                unit = bytearray()
            else:
                unit += b"\0\0\0\1" + nal
        if unit:
            access_units.append(unit)
        if len(access_units) != count:
            raise ValueError("Missing video access units")
        for unit in access_units:
            out.write(struct.pack(">I", len(unit)))
            out.write(unit)


def private_run(binary, work, args, *, test=TEST):
    desktop = "HuAvcTest_" + uuid.uuid4().hex
    private = win32service.CreateDesktop(desktop, 0, 0x1ff, None)
    try:
        path = work / "result.log"
        env = dict(os.environ, HU_QA_AVC_DESKTOP=desktop, HU_QA_AVC_PATH=str(work),
                   HU_QA_AVC_MODE=args.mode, HU_QA_AVC_ADAPTER=args.adapter,
                   HU_QA_AVC_WORKERS=str(getattr(args, "workers", 0)),
                   HU_QA_DISPLAY_SWITCH="1" if getattr(args, "display_switch", False) else "0",
                   HU_QA_AVC_RECOVER=str(getattr(args, "recover", 0)),
                   HU_QA_MF_FALLBACK="1" if getattr(args, "mf_fallback", False) else "0",
                   HU_QA_AVC_HEVC="1" if args.hevc else "0",
                   HU_QA_AVC_APPLE="1" if args.apple else "0",
                   HU_QA_AVC_ORDERED="1" if args.ordered else "0")
        argv = [binary, "--exact", test, "--ignored", "--nocapture", "--test-threads=1"]
        with path.open("wb") as output, open(os.devnull, "rb") as empty:
            start = win32process.STARTUPINFO()
            start.lpDesktop = desktop
            start.dwFlags = 0x100
            start.hStdInput = msvcrt.get_osfhandle(empty.fileno())
            start.hStdOutput = start.hStdError = msvcrt.get_osfhandle(output.fileno())
            os.set_inheritable(output.fileno(), True)
            os.set_inheritable(empty.fileno(), True)
            proc, thread, _, _ = win32process.CreateProcess(
                binary, subprocess.list2cmdline(argv), None, None, True, 0x08000000,
                env, str(ROOT), start)
            thread.Close()
            try:
                if win32event.WaitForSingleObject(proc, 120_000) != win32event.WAIT_OBJECT_0:
                    win32process.TerminateProcess(proc, 124)
                    win32event.WaitForSingleObject(proc, 5000)
                    raise TimeoutError("private AVC test timed out")
                code = win32process.GetExitCodeProcess(proc)
            finally:
                proc.Close()
        text = path.read_text(encoding="utf-8", errors="replace")
        print(text)
        if code or "1 passed" not in text:
            raise SystemExit(code or 1)
    finally:
        private.CloseDesktop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--adapter", default="", help="case-insensitive adapter name fragment")
    parser.add_argument("--mode", choices=["software", "hardware", "auto", "warp", "nvdec", "hevc-cpu"],
                        default="auto")
    parser.add_argument("--frames", type=int, default=24)
    parser.add_argument("--profiles", action="store_true",
                        help="query D3D11 and in-box HEVC output profiles without clips")
    parser.add_argument("--display-switch", action="store_true",
                        help="test SDR/WCG/HDR swap-chain transitions without changing system settings")
    parser.add_argument("--recover", type=int, default=0,
                        help="repeat 1..8 synthetic IDR loss recovery and teardown cycles")
    parser.add_argument("--mf-fallback", action="store_true",
                        help="reject the fifth buffered MF input to check exact software startup replay")
    parser.add_argument("--workers", type=int, choices=[0, 2, 3], default=0,
                        help="test pre-initialization OpenH264 workers with a finite synthetic clip")
    parser.add_argument("--hevc", action="store_true", help="8-bit HEVC 4:4:4 synthetic stripes")
    parser.add_argument("--dll", type=Path,
                        help="test a trusted optional --hevc library in an isolated folder")
    parser.add_argument("--apple", action="store_true", help="generate 16-reference High 5.2 POC0 stripes")
    parser.add_argument("--ordered", action="store_true",
                        help="signal zero reorder on synthetic Apple-like sequence only")
    parser.add_argument("--all-pixels", action="store_true",
                        help="compare every YUV byte after GPU readback (up to 24 frames)")
    parser.add_argument("--small", action="store_true", help="test only the cropped 1366x768 surface")
    args = parser.parse_args()
    if not 2 <= args.frames <= 240:
        parser.error("frames must be in [2, 240]")
    if args.apple and (args.small or args.frames < 5):
        parser.error("--apple needs >=5 four-stripe captures and cannot be used with --small")
    if args.ordered and not args.apple:
        parser.error("--ordered requires --apple")
    if args.workers and (args.mode != "software" or not args.small or not args.all_pixels):
        parser.error("--workers needs --mode software --small --all-pixels")
    if args.hevc and (args.mode not in {"nvdec", "hevc-cpu"} or args.apple or args.small):
        parser.error("--hevc needs --mode nvdec or hevc-cpu and excludes --apple and --small")
    if args.mode == "hevc-cpu":
        if not args.hevc or not args.dll or not args.dll.is_file() or args.profiles:
            parser.error("--mode hevc-cpu needs --hevc --dll PATH and excludes --profiles")
    elif args.dll:
        parser.error("--dll needs --mode hevc-cpu")
    if args.all_pixels and args.frames > 24:
        parser.error("--all-pixels needs <=24 captures")
    if args.display_switch and (not args.all_pixels or args.profiles):
        parser.error("--display-switch requires full pixel verification and an input clip")
    if not 0 <= args.recover <= 8:
        parser.error("--recover must be in [0, 8]")
    if args.recover and (args.apple or args.workers or not args.all_pixels or args.profiles):
        parser.error("--recover needs ordinary low-delay clips and --all-pixels")
    if args.mf_fallback and (args.mode != "hardware" or not args.apple or not args.all_pixels
                             or args.ordered or args.profiles):
        parser.error("--mf-fallback needs --mode hardware --apple --all-pixels without --ordered")
    if args.mode in {"nvdec", "warp"} and args.adapter:
        parser.error("these modes do not select an adapter")
    binary = build(args)
    with tempfile.TemporaryDirectory(prefix="hu-avc-") as tmp:
        work = Path(tmp)
        if args.profiles:
            private_run(binary, work, args, test="avc_native::tests::profiles::private_profiles")
            raise SystemExit(0)
        if args.mode == "hevc-cpu":
            shutil.copyfile(binary, work / "test.exe")
            shutil.copyfile(args.dll, work / "hu-avcodec-aac.dll")
            binary = str(work / "test.exe")
        if args.mode not in {"nvdec", "hevc-cpu"} and not args.apple:
            fixture(work, "cropped", 1366, 768, 1, 768, args.frames, False, verify=args.all_pixels)
            if not args.small:
                fixture(work, "fullhd", 1920, 1080, 1, 1080, args.frames, True, verify=args.all_pixels)
        if not args.small or args.mode == "nvdec":
            fixture(work, "uhd", 3840, 544, 4, 2160, args.frames, True,
                    apple=args.apple, ordered=args.ordered, verify=args.all_pixels, hevc=args.hevc)
        private_run(binary, work, args)
