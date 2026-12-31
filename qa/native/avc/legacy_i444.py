"""Read back only synthetic I444 in the original viewer's WebView2 canvas path."""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

from run import ROOT, private_run

CS = Path(__file__).with_suffix(".cs").resolve()
NAME = "Microsoft.Web.WebView2."
MODULE = "vendor/viewer/ard/hp/native-hevc.js"


def compile_probe(work, sdk):
    framework = Path(os.environ["SystemRoot"]) / "Microsoft.NET/Framework64/v4.0.30319"
    deps = [sdk / "lib/net462" / f"{NAME}{n}.dll" for n in ("Core", "WinForms")]
    for dep in [*deps, sdk / "build/native/x64/WebView2Loader.dll"]:
        shutil.copyfile(dep, work / dep.name)
    exe = work / "probe.exe"
    subprocess.run([
        framework / "csc.exe", "/nologo", "/target:exe", "/platform:x64",
        "/reference:System.Windows.Forms.dll", "/reference:System.Drawing.dll",
        *(f"/reference:{dep}" for dep in deps), f"/out:{exe}", CS,
    ], check=True)
    site = work / "site"
    site.mkdir()
    # The pinned module also ships with the source archive, without Git history.
    legacy = (ROOT / MODULE).read_bytes().replace(b"\r\n", b"\n")
    if hashlib.sha256(legacy).hexdigest() != "57e15a8effb7006bf0c7d99f0cd24817fca2f8b9f2973fc7b9ad17c719389535":
        raise ValueError("Expected the v0.3.5 HEVC presentation module")
    (site / "test.js").write_bytes(legacy + b"\n" + CS.with_suffix(".mjs").read_bytes())
    (site / "index.html").write_text(
        '<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" '
        'content="default-src \'none\'; script-src \'self\'"><body>'
        '<script type="module" src="test.js"></script>', encoding="utf-8")
    return exe


def compare(data):
    if set(data) != {f"{g}-{w}" for g in ("srgb", "display-p3") for w in (256, 3840)}:
        raise ValueError("missing presentation case")
    for mode, cases in data.items():
        # Preserve differences between explicit P3 and sRGB, and between
        # full and limited range. A black or stale readback must fail.
        def same(left, right, mode=mode, cases=cases):
            if cases[left]["pixels"] != cases[right]["pixels"]:
                raise ValueError(f"{mode}: {left} differs from {right}")

        for left, right in [("12,13,1,1", "1,13,1,1"), ("1,13,1,0", "1,13,1,1"),
                            ("1,13,6,0", "1,13,1,0"), ("1,13,9,0", "1,13,1,0")]:
            if cases[left]["pixels"] == cases[right]["pixels"]:
                raise ValueError(f"{mode}: no color change for {left} vs {right}")

        same("2,13,1,0", "1,13,1,0")
        same("1,2,1,0", "1,13,1,0")
        same("2,2,9,0", "1,13,9,0")
        for full in (0, 1):
            actual = cases[f"2,2,1,{full}"]
            tags = actual["color"]
            if tags != {"matrix": "bt709", "fullRange": bool(full),
                        "primaries": None, "transfer": None}:
                raise ValueError(tags)
            same(f"2,2,1,{full}", f"1,13,1,{full}")
            same(f"2,2,6,{full}", f"1,13,6,{full}")
            # Capture the historical matrix-unspecified fallback explicitly.
            # It dropped the full-range flag. Production must preserve it.
            same(f"2,2,2,{full}", "1,13,6,0")
            p = bytes(actual["pixels"])
            if len(p) != 256 * 7 * 4 or set(p[3::4]) != {255} or len(set(p[:1024:4])) < 200:
                raise ValueError("invalid output")
            print(mode, "full", full, "Y=128", p[128*4], "color", tags)
            for trc in (1, 13):
                other = cases[f"1,{trc},1,{full}"]["pixels"]
                diffs = [abs(a - b) for a, b in zip(p, other, strict=True)]
                print("  transfer", trc, "different", sum(bool(x) for x in diffs), "max", max(diffs))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, default=Path.home() /
                        ".nuget/packages/microsoft.web.webview2/1.0.3719.77")
    parser.add_argument("--output", type=Path, help="optional new synthetic pixel dump")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="hu-i444-") as path:
        root = Path(path).resolve()
        exe = compile_probe(root, args.sdk.resolve())
        opts = SimpleNamespace(mode="auto", adapter="", hevc=True, apple=False, ordered=False)
        try:
            private_run(str(exe), root, opts)
            data = json.loads((root / "pixels.json").read_text(encoding="utf-8-sig"))
            compare(data)
            if args.output:
                with args.output.open("x", encoding="utf-8") as file:
                    json.dump(data, file, separators=(",", ":"))
        finally:
            # The WebView2 browser process owns profile locks for a short
            # time after its last view closes. Never touch an existing profile.
            for _ in range(40):
                try:
                    shutil.rmtree(root / "profile")
                    break
                except FileNotFoundError:
                    break
                except PermissionError:
                    time.sleep(0.1)


if __name__ == "__main__":
    main()
