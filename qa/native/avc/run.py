"""Exercise native AVC and D3D composition on a private Windows desktop.

Only generated color bars/testsrc2 are used. No remote host or session data.
"""
import argparse
import json
import msvcrt
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import uuid

import win32event
import win32process
import win32service

ROOT = Path(__file__).resolve().parents[3]
TEST = "avc_native::tests::private_desktop"


def build(args):
    flags = ["cargo", "test", "--offline", "--locked", "--no-default-features",
             "--features", "qa", "-p", "macdesk-studio", "--lib", "--no-run", "--message-format=json"]
    if args.target_dir:
        flags += ["--target-dir", str(args.target_dir.resolve())]
    if args.release:
        flags += ["--release"]
    path = None
    with subprocess.Popen(flags, cwd=ROOT, stdout=subprocess.PIPE) as job:
        for line in job.stdout:
            m = json.loads(line)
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


def fixture(work, name, width, rows, stripes, desktop_height, frames, p3):
    source = work / (name + ".h264")
    rate = 60 * stripes
    count = frames * stripes
    tags = "colorprim=smpte432:transfer=iec61966-2-1:colormatrix=bt709:fullrange=on" if p3 else (
        "colorprim=bt709:transfer=bt709:colormatrix=bt709:fullrange=off")
    params = f"aud=1:repeat-headers=1:keyint={count}:scenecut=0:{tags}"
    subprocess.run([
        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", f"testsrc2=size={width}x{rows}:rate={rate}",
        "-frames:v", str(count), "-an", "-pix_fmt", "yuv420p", "-c:v", "libx264",
        "-threads", "4", "-preset", "ultrafast", "-tune", "zerolatency",
        "-x264-params", params, "-f", "h264", source,
    ], check=True)
    # Preserve first-picture Y and both chroma planes exactly. Repack only.
    decoded = subprocess.check_output([
        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-i", source,
        "-frames:v", "1", "-an", "-pix_fmt", "yuvj420p" if p3 else "yuv420p",
        "-f", "rawvideo", "-",
    ])
    luma = width * rows
    assert len(decoded) == luma * 3 // 2
    uv = bytearray(luma // 2)
    uv[::2] = decoded[luma:luma + luma // 4]
    uv[1::2] = decoded[luma + luma // 4:]
    with (work / (name + ".bin")).open("wb") as out:
        out.write(struct.pack(">5H", width, rows, stripes, desktop_height, frames))
        out.write(decoded[:luma])
        out.write(uv)
        access_units = []
        unit = bytearray()
        for nal in re.split(rb"\x00\x00(?:\x00)?\x01", source.read_bytes()):
            if not nal:
                continue
            if nal[0] & 31 == 9:
                if unit:
                    access_units.append(unit)
                unit = bytearray()
            else:
                unit += b"\0\0\0\1" + nal
        if unit:
            access_units.append(unit)
        if len(access_units) != count:
            raise ValueError("Missing AVC access units")
        for unit in access_units:
            out.write(struct.pack(">I", len(unit)))
            out.write(unit)


def private_run(binary, work, args):
    desktop = "HuAvcTest_" + uuid.uuid4().hex
    private = win32service.CreateDesktop(desktop, 0, 0x1ff, None)
    try:
        path = work / "result.log"
        env = dict(os.environ, HU_QA_AVC_DESKTOP=desktop, HU_QA_AVC_PATH=str(work),
                   HU_QA_AVC_MODE=args.mode, HU_QA_AVC_ADAPTER=args.adapter)
        argv = [binary, "--exact", TEST, "--ignored", "--nocapture", "--test-threads=1"]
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
    parser.add_argument("--mode", choices=["software", "hardware", "auto", "warp", "nvdec"],
                        default="auto")
    parser.add_argument("--frames", type=int, default=24)
    parser.add_argument("--small", action="store_true", help="test only the cropped 1366x768 surface")
    args = parser.parse_args()
    if not 2 <= args.frames <= 240:
        parser.error("frames must be in [2, 240]")
    binary = build(args)
    with tempfile.TemporaryDirectory(prefix="hu-avc-") as tmp:
        work = Path(tmp)
        if args.mode != "nvdec":
            fixture(work, "cropped", 1366, 768, 1, 768, args.frames, False)
            if not args.small:
                fixture(work, "fullhd", 1920, 1080, 1, 1080, args.frames, True)
        if not args.small or args.mode == "nvdec":
            fixture(work, "uhd", 3840, 544, 4, 2160, args.frames, True)
        private_run(binary, work, args)
