"""Run an explicitly ordered ABBA or BAAB probe on the offline HuNativeQA AVD.

A checks the old queue immediately before answering. B uses the historical
cutoff. Neither timing delays the sender or accepts late feedback.
"""

import argparse
import hashlib
import json
import re
import subprocess
import time
from contextlib import contextmanager
from pathlib import Path

if __package__:
    from . import clock_build as build, clock_summary, native_resize as resize
else:
    import clock_build as build
    import clock_summary
    import native_resize as resize

check = build.check
installed = build.upgrade.installed


def isolated(device):
    device.verify()
    check(not device.adb("reverse", "--list"), "foreign reverse mapping")
    check(device.shell("cmd", "connectivity", "airplane-mode") == "enabled"
          and device.shell("settings", "get", "global", "wifi_on") in ("0", "3"), "offline emulator required")
    check(device.shell("getprop", "ro.product.cpu.abi") == "x86_64", "x86_64 only")
    check(device.shell("getprop", "ro.build.version.sdk") == "35", "API 35 required")
    state = {name: installed(device, name) for name in (*build.validation.INSTALLED, build.PREVIEW)}
    # Compare these locally. Only the aggregate unchanged bit leaves the host.
    for key in ("immersive_mode_confirmations", "show_ime_with_hard_keyboard"):
        state[key] = device.shell("settings", "get", "secure", key)
    return state


def absent(device, slot):
    listing = device.shell("pm", "list", "packages", "-u", "--user", "0", slot.app)
    return not any(line.removeprefix("package:") in slot.apks for line in listing.splitlines())


@contextmanager
def install(serial, packages, artifacts, report, slot):
    check(re.fullmatch(r"emulator-\d{4,5}", serial), "offline emulator only")
    device = build.probe.Device(None, serial)
    before = isolated(device)
    for name, apk in {**build.validation.INSTALLED, build.PREVIEW: "app-preview.apk"}.items():
        check(before[name] == artifacts["q36"][apk], "q36 install differs")
    check(absent(device, slot), "clock package or retained data already present")
    owned = {}
    try:
        for name, (path, expected) in packages.items():
            check(build.digest(path) == expected, "unexpected QA APK")
            result = device.adb("install", "-t", "--user", "0", str(path), timeout=40)
            check("Success" in result, "isolated installation failed")
            owned[name] = expected
            check(installed(device, name) == expected, "installed digest mismatch")
        yield build.tablet.Tablet(serial, native=True, resize_clock=slot.name)
    finally:
        for name in (slot.test, slot.app):
            if name in owned:
                try:
                    device.verify()
                    check(installed(device, name) == owned[name], "refusing to remove unexpected APK")
                    device.adb("uninstall", name, timeout=20)
                except build.probe.ProbeError:
                    report["cleanupWarning"] = True
        report["removed"] = absent(device, slot)
        report["avdUnchanged"] = isolated(device) == before
        check(report["removed"] and report["avdUnchanged"], "incomplete cleanup")


def inputs(packages, slot):
    files = [build.HERE / name for name in (
        "native_resize.py", "resize_fixture.py", "hp_fixture.py", "mac_fixture.py", "clock_summary.py",
        "resize_summary.py", "tablet.py", "clock_build.py", "feedback_trial.py",
        "resize_clock/isolated.gradle", "resize_clock/debug/ResizeClock.kt",
    )]
    files += [build.REPO / path for path in (
        "crates/ard-core/src/hp_media/feedback_clock.rs", "crates/ard-core/src/hp_media/feedback_clock/guest.rs",
        "android/relay/src/native/resize_clock.rs",
        "android/app/src/nativeAndroidTest/java/top/qyvega/hu/NativeResizeAndroidTest.kt",
    )]
    files += [resize.hp.MEDIA / filename for filename in ("media-full.bin", "media-full-1280x720.bin")]
    files += [path for path, _ in packages.values()]
    files.append(slot.jni / "x86_64/libhurelay.so")
    return {**{f.name: build.digest(f) for f in files},
            "silenceSha256": hashlib.sha256(resize.hp.SILENCE).hexdigest()}


def trial(device, mode, path):
    clock = []
    try:
        with resize.fixture(device, path, drain_before_answer=mode == "A", trace=True, clock=clock) as marks:
            device.test(["-e", "huResizeFixture", "true", "-e", "huResizeTrace", "true",
                         "-e", "huResizeClock", "true", "-e", "class", resize.TEST],
                        1, timeout=80, resize_marks=marks, resize_clock=clock)
    except (RuntimeError, subprocess.SubprocessError):
        if not path.is_file():
            raise
    result = clock_summary.analyze(path.read_bytes(), mode)
    print(mode, "matched", result["matched"], "checks", result.get("observedChecksPassed"),
          "failure", result.get("error"), "rejected", result.get("peer", {}).get("rejectedFeedback"), flush=True)
    return result


def run(serial, order, root, slot):
    check(order in ("ABBA", "BAAB"), "use an explicit four-trial order")
    root.mkdir(parents=True, exist_ok=False)
    build.verify_baseline(slot)
    packages = build.validate(slot)
    before = build.protect()
    result = dict(schema=1, emulator=True, synthetic=True, diagnostic="guest-clock", eligible=False,
                  order=order, slot=slot.name, inputs=inputs(packages, slot), protected=before, runs=[])
    try:
        with install(serial, packages, before, result, slot) as device:
            for i, mode in enumerate(order, 1):
                if i > 1:
                    time.sleep(1)
                # No reinstall, activity changes or settings writes between runs.
                check(not device.run("reverse", "--list"), "another test owns a mapping")
                result["runs"].append(trial(device, mode, root / f"{i}.json"))
    finally:
        build.verify_baseline(slot)
        result["unchanged"] = build.protect() == before and inputs(packages, slot) == result["inputs"]
        result["complete"] = (len(result["runs"]) == len(order) and result["unchanged"]
                              and all(result.get(k) for k in ("removed", "avdUnchanged")))
        with (root / "summary.json").open("x", encoding="utf-8", newline="\n") as out:
            json.dump(result, out, indent=2, allow_nan=False)
            print(file=out)
    check(result["complete"] and all(row["matched"] for row in result["runs"]), "incomplete clock trial")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--order", choices=("ABBA", "BAAB"), required=True)
    parser.add_argument("--output", type=Path, required=True, help="unused directory")
    parser.add_argument("--slot", choices=("baseline", "candidate"), default="baseline")
    args = parser.parse_args()
    run(args.disposable_emulator, args.order, args.output, build.Slot(args.slot))


if __name__ == "__main__":
    main()
