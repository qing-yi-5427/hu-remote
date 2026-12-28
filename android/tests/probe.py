"""Run Hu's permission-free offline codec probe on an idle tablet or QA emulator.

The single debug APK instruments itself. It cannot request network, display
capture, power or clipboard permissions. No Activity or playback is involved.
Input and output are synthetic. Commits and offscreen texture acquisitions are
not on-screen presentation times. Existing installations are always refused.
"""

import argparse
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from zipfile import BadZipFile

if __package__:
    from . import media_colors
else:
    import media_colors

ANDROID = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ANDROID / "tools"))
import native_libraries

BUILD = ANDROID / "app/build"
APK = BUILD / "native/outputs/hu-offline-probe-debug.apk"
if not APK.exists():
    APK = BUILD / "probe/outputs/apk/debug/app-debug.apk"
PACKAGE = "top.qyvega.hu.nativeqa.probe.debug"
CLASS = "top.qyvega.hu.media.CodecProbe"
RUNNER = PACKAGE + "/" + CLASS
SIZES = {
    "1080": (1920, 1080, 1),
    "p3": (1920, 1080, 1),
    "stripes": (1920, 1080, 4),
    "tablet": (3408, 2272, 1),
    "tablet4": (3408, 2272, 4),
    "uhd": (3840, 2160, 1),
    "uhd4": (3840, 2160, 4),
    "hevc420": (1920, 1080, 4),
    "hevc444": (1920, 1080, 4),
    "hevc-uhd": (3840, 2160, 4),
}
HEVC = {"hevc420": 420, "hevc444": 444, "hevc-uhd": 444}
AUDIO = {"audio": 1, "audio-clean": 0, "audio-bursts": 58, "audio-restart": 1}
CASES = [*AUDIO, *SIZES]
# Isolate the vendor decoder without allowing known platform limitations to
# be mistaken for a failure of the application's explicit HEVC path.
for variant in ("hardware444", "inline444", "parallel444", "planes444"):
    SIZES[variant] = (1920, 1080, 4)
    SIZES[variant + "-uhd"] = (3840, 2160, 4)
    HEVC[variant] = HEVC[variant + "-uhd"] = 444
for variant in ("inline444-p3", "parallel444-p3", "planes444-p3"):
    SIZES[variant] = (640, 384, 4)
    HEVC[variant] = 444
STAGES = {
    "start",
    "isolation",
    "jni",
    "select",
    "device-active-or-warm",
    "audio",
    "asset",
    "surface",
    "codec",
    "decode",
    "drain",
    "markers",
    "matrix",
    "release",
    "done",
}
BOOL = {
    "emulator",
    "is64Bit",
    "jni",
    "hardware",
    "lowLatency",
    "planarHevc",
    "parallelHevc",
    "planeSlots",
    "p3ToSrgb",
    "chroma444",
    "passed",
}
COUNTERS = {
    "api",
    "hevc",
    "decoded",
    "concealed",
    "pcmFrames",
    "audioErrors",
    "audioFailure",
    "audioRestarts",
    "dropped",
    "elapsedMs",
    "width",
    "height",
    "stripes",
    "ms",
    "submitted",
    "commits",
    "latched",
    "commitsHz",
    "drained",
    "p3Pictures",
    "matrixSets",
    "markerMask",
    "codecError",
    "releaseErrors",
}
TIMES = [key + "P" + str(p) + "Ms" for key in ("submitToCommit", "commitGap") for p in (50, 95, 99)]


class ProbeError(RuntimeError):
    pass


def check(condition, reason):
    if not condition:
        raise ProbeError(reason)


def run(*args, timeout=10):
    # Never echo adb serials, app listings, stderr or untrusted device text.
    try:
        process = subprocess.run(
            args,
            check=False,
            capture_output=True,
            timeout=timeout,
            encoding="utf-8",
            errors="replace",
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
    except (OSError, subprocess.SubprocessError):
        raise ProbeError("command unavailable or timed out") from None
    if process.returncode:
        if "INSTALL_FAILED_USER_RESTRICTED" in process.stdout + process.stderr:
            raise ProbeError("device requires user approval for test installs")
        raise ProbeError("command failed")
    return process.stdout.strip()


def aapt():
    name = "aapt2.exe" if os.name == "nt" else "aapt2"
    tools = []
    for key in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        if os.environ.get(key):
            tools.extend((Path(os.environ[key]) / "build-tools").glob("*/" + name))
    if tools:
        return max(tools)
    path = shutil.which(name)
    check(path, "set ANDROID_HOME or add aapt2 to PATH")
    return path


def verify_manifest(text):
    elements = re.findall(r"(?m)^\s*E: ([^ ]+)", text)
    check(
        sorted(elements) == ["application", "instrumentation", "manifest", "uses-sdk"],
        "unexpected permissions or components",
    )
    check(re.search(r'(?m)^\s*A: package="' + re.escape(PACKAGE) + '"', text), "wrong package")
    for field, value in (("name", CLASS), ("targetPackage", PACKAGE)):
        check(
            re.search(r":" + field + r'\(0x[0-9a-f]+\)="' + re.escape(value) + '"', text),
            "wrong instrumentation",
        )
    check(re.search(r":debuggable\(0x[0-9a-f]+\)=true", text), "debug only")


def apk_digest():
    check(APK.is_file(), "build with -IncludeProbe first")
    verify_manifest(run(aapt(), "dump", "xmltree", "--file", "AndroidManifest.xml", APK))
    try:
        reference = native_libraries.generated(BUILD / "native/generated/nativeJni")
        native_libraries.verify(APK, reference)
    except (ValueError, OSError, BadZipFile):
        raise ProbeError("stale or missing JNI libraries, rebuild with -IncludeProbe") from None
    with APK.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def selected_device(devices, emulator):
    serials = re.findall(r"(?m)^(\S+)\s+device\s*$", devices)
    if emulator:
        check(re.fullmatch(r"emulator-\d{4,5}", emulator) and emulator in serials, "QA emulator unavailable")
        return emulator
    physical = [s for s in serials if not s.startswith("emulator-")]
    check(len(physical) == 1, "expected a single authorized physical device")
    return physical[0]


def locked(power, policy):
    return bool(
        re.search(r"\bmWakefulness=Asleep\b", power)
        and re.search(r"\bshowing=true\b", policy)
        and re.search(r"\binputRestricted=true\b", policy)
    )


def number(n):
    return type(n) in (int, float) and math.isfinite(n) and 0 <= n <= 1e9


def sample(raw, case, emulator):
    lines = re.findall(r"(?m)^INSTRUMENTATION_RESULT: huProbe=(\{[^\r\n]+\})", raw)
    codes = re.findall(r"(?m)^INSTRUMENTATION_CODE: (-?\d+)\s*$", raw)
    check(len(lines) == len(codes) == 1 and len(lines[0]) <= 4096, "missing instrumentation result")
    try:
        row = json.loads(lines[0])
    except (ValueError, RecursionError):
        raise ProbeError("invalid instrumentation result") from None
    check(
        isinstance(row, dict) and isinstance(row.get("stage"), str) and row["stage"] in STAGES,
        "invalid probe stage",
    )
    for key, value in row.items():
        check(
            key == "stage"
            or key in BOOL
            and type(value) is bool
            or (key in COUNTERS or key in TIMES)
            and number(value)
            or case in media_colors.CASES
            and key in media_colors.KEYS
            and type(value) is int
            and 0 <= value <= 0xFFFFFF,
            "unexpected probe metric",
        )
    if row.get("passed") is not True:
        check(row.get("passed") is False and codes == ["0"], "missing failure result")
        return {**row, "case": case}
    check(
        codes == ["-1"]
        and row["stage"] == "done"
        and row.get("jni") is True
        and row.get("emulator") is emulator
        and "hardware" in row,
        "incomplete probe",
    )
    if case in media_colors.CASES:
        check(
            row.get("matrixSets") == 6
            and row.get("releaseErrors") == 0
            and row.get("codecError") == 0
            and row.get("planarHevc") is (case in ("matrix-hevc444", "matrix-planes"))
            and row.get("planeSlots", False) is (case == "matrix-planes")
            and (not row["planarHevc"] or row.get("hardware") is False)
            and media_colors.KEYS.issubset(row),
            "incomplete color readback",
        )
        details = media_colors.assess(row)
        return {**row, "case": case, "colors": details, "passed": all(v["matches"] for v in details.values())}
    if case in AUDIO:
        check(
            row.get("decoded", 0) == 150
            and row.get("concealed") == AUDIO[case]
            and row.get("dropped") == 0
            and row.get("audioErrors") == 0
            and row.get("pcmFrames") == row["decoded"] + AUDIO[case],
            "incomplete audio",
        )
        if case == "audio-restart":
            check(row["decoded"] == 150 and row.get("audioRestarts", 0) > 0, "no complete audio recovery")
    else:
        check(row.get("hevc") == HEVC.get(case), "wrong video stream")
        if HEVC.get(case) == 444:
            check(row.get("chroma444") is True, "lost full chroma resolution")
            check(not row.get("planarHevc") or row["hardware"] is False, "inconsistent HEVC decoder")
            check(not row.get("parallelHevc") or row.get("planarHevc") is True, "invalid HEVC worker")
            if case.startswith(("inline", "parallel", "planes")):
                check(
                    row.get("planarHevc") is True
                    and row.get("parallelHevc") is case.startswith(("parallel", "planes"))
                    and row.get("planeSlots", False) is case.startswith("planes"),
                    "wrong software HEVC decoder",
                )
            if case.endswith("-p3"):
                check(
                    row.get("p3ToSrgb") is True and row.get("p3Pictures") == 4 * row.get("drained", 0),
                    "missing P3 verification",
                )
            if case.startswith("hardware"):
                check(row["hardware"] is True and row.get("planarHevc") is False, "expected hardware HEVC")
        check(
            tuple(row.get(key) for key in ("width", "height", "stripes")) == SIZES[case], "wrong video mode"
        )
        check(
            row.get("markerMask") == (1 << row["stripes"]) - 1
            and row.get("codecError") == 0
            and row.get("releaseErrors") == 0
            and row.get("latched", 0) >= 1
            and row.get("ms", 0) >= 5000
            and row.get("submitted") == row.get("drained")
            and row.get("commits", 0) >= 30
            and row["commits"] <= row.get("submitted", 0)
            and row.get("decoded", 0) >= row["commits"] * row["stripes"],
            "incomplete video",
        )
        check(
            all(key in row for key in TIMES)
            and all(row[TIMES[i]] <= row[TIMES[i + 1]] <= row[TIMES[i + 2]] for i in (0, 3)),
            "missing percentiles",
        )
        check(abs(row.get("commitsHz", 0) - row["commits"] * 1000 / row["ms"]) <= 0.0011, "wrong commit rate")
    return {**row, "case": case}


class Device:
    def __init__(self, model, emulator):
        self.serial = selected_device(run("adb", "devices"), emulator)
        self.model, self.emulator = model, bool(emulator)

    def adb(self, *args, timeout=10):
        return run("adb", "-s", self.serial, *args, timeout=timeout)

    def shell(self, *args):
        return self.adb("shell", *args)

    def verify(self):
        check(self.shell("am", "get-current-user") == "0", "primary user only")
        qemu = self.shell("getprop", "ro.kernel.qemu") == "1"
        if self.emulator:
            check(
                qemu and self.adb("emu", "avd", "name").splitlines()[0] == "HuNativeQA",
                "expected dedicated HuNativeQA emulator",
            )
        else:
            check(
                not qemu and self.model and self.shell("getprop", "ro.product.model") == self.model,
                "device did not match the requested model",
            )
            check(
                locked(self.shell("dumpsys", "power"), self.shell("dumpsys", "window", "policy")),
                "device needs to be asleep and locked",
            )

    def absent(self):
        listing = self.shell("pm", "list", "packages", "-u", "--user", "0", PACKAGE)
        check(not listing, "probe already present or prior app data retained")

    def verify_digest(self, digest):
        line = self.shell("pm", "path", "--user", "0", PACKAGE)
        path = line.removeprefix("package:")
        check(
            re.fullmatch(r"/data/app/[A-Za-z0-9_+=~./-]+/base\.apk", path)
            and ".." not in path
            and "/" + PACKAGE + "-" in path,
            "unexpected installation path",
        )
        check(self.shell("sha256sum", path).startswith(digest + " "), "installed probe hash changed")

    def measure(self, cases, report):
        digest = report["apkSha256"]
        self.verify()
        self.absent()
        # -R explicitly rejects replacement, even on adb versions defaulting
        # to update. Streaming avoids a shared temporary file on the device.
        check(
            "Success" in self.adb("install", "--streaming", "--user", "0", "-R", "-t", APK, timeout=100),
            "installation did not complete",
        )
        report["installed"] = True
        try:
            self.verify_digest(digest)
            for case in cases:
                self.verify()
                raw = self.adb(
                    "shell", "am", "instrument", "-w", "-r", "-e", "case", case, RUNNER, timeout=35
                )
                row = sample(raw, case, self.emulator)
                report["samples"].append(row)
                print(case, row["stage"], row.get("commitsHz", row.get("pcmFrames", "-")), flush=True)
                if row["stage"] in ("device-active-or-warm", "isolation", "jni"):
                    break
                self.verify()
            report["complete"] = len(report["samples"]) == len(cases)
        finally:
            # Only this process's exact fresh APK is eligible for cleanup.
            self.verify()
            self.verify_digest(digest)
            check("Success" in self.adb("uninstall", "--user", "0", PACKAGE, timeout=30), "cleanup failed")
            self.absent()
            report["removed"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    select = parser.add_mutually_exclusive_group(required=True)
    select.add_argument("--idle-model", help="exact model of the sole authorized, locked and sleeping tablet")
    select.add_argument("--disposable-emulator", help="serial of the dedicated HuNativeQA emulator")
    parser.add_argument("--cases", nargs="+", choices=[*AUDIO, *SIZES, *media_colors.CASES], default=CASES)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if len(set(args.cases)) != len(args.cases):
        parser.error("duplicate probe case")
    report = {
        "utc": int(time.time()),
        "scope": "offscreen",
        "samples": [],
        "installed": False,
        "removed": False,
        "complete": False,
        "requested": args.cases,
    }
    with args.report.open("x", encoding="utf-8") as output:
        try:
            report["apkSha256"] = apk_digest()
            Device(args.idle_model, args.disposable_emulator).measure(args.cases, report)
        except ProbeError as error:
            print("Probe stopped,", error)
            report["error"] = str(error)
        finally:
            report["functionalPassed"] = (
                report["complete"] and report["removed"] and all(s["passed"] for s in report["samples"])
            )
            json.dump(report, output, indent=2)
    if not report["functionalPassed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
