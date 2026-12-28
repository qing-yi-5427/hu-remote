"""Build only the x86_64 debug feedback instrument outside the candidate trees."""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import zipfile
from dataclasses import dataclass
from pathlib import Path

if __package__:
    from . import native_upgrade as upgrade, native_validate as validation, probe, tablet
else:
    import native_upgrade as upgrade
    import native_validate as validation
    import probe
    import tablet

HERE = Path(__file__).resolve().parent
PROJECT = HERE.parent
REPO = PROJECT.parent


@dataclass(frozen=True)
class Slot:
    name: str

    def __post_init__(self):
        if self.name not in ("baseline", "candidate"):
            raise ValueError("Unknown feedback clock slot")

    @property
    def directory(self):
        return "isolatedResizeClock" + ("Candidate" if self.name == "candidate" else "")

    @property
    def output(self):
        return PROJECT / "app/build" / self.directory

    @property
    def jni(self):
        return self.output / "qaJni"

    @property
    def app(self):
        return tablet.CLOCK_TARGETS[self.name]

    @property
    def test(self):
        return self.app + ".test"

    @property
    def apks(self):
        return {self.app: "debug/app-debug.apk", self.test: "androidTest/debug/app-debug-androidTest.apk"}


BASELINE = Slot("baseline")
PREVIEW = "top.qyvega.hu.nativeqa.preview"
LIB = "lib/x86_64/libhuaac.so"
SYMBOL = b"Java_top_qyvega_hu_ResizeClock_"
check = probe.check
digest = upgrade.digest


def evidence(name):
    return json.loads((HERE / "results" / ("avd-" + name + ".json")).read_bytes())


def protect():
    """Verify all prior candidates independently of the dedicated APKs."""
    previous = PROJECT / ".qa/rollback-q35"
    native = validation.BUILD / "outputs"
    current = {Path(t).name: digest(native / t) for t in validation.ARTIFACTS}
    check(current == evidence("validation-q36b")["apkAndSourceSha256"], "q36 inputs changed")
    old = {filename: digest(previous / filename) for filename in current}
    check(old == evidence("validation-q35")["apkAndSourceSha256"], "q35 rollback changed")
    release = evidence("delivery-q36")
    root = REPO / "dist/native/android-q36"
    listing = root / "SHA256SUMS"
    check(digest(listing) == release["sha256Sums"], "q36 delivery inventory changed")
    for line in listing.read_text(encoding="utf-8").splitlines():
        sha, relative = line.split("  ", 1)
        check(digest(root / relative) == sha, "q36 delivery changed")
    return dict(q35=old, q36=current, delivery=release["sha256Sums"])


def command(args, env):
    subprocess.run(args, cwd=PROJECT, env=env, timeout=720, check=True, creationflags=tablet.HIDDEN)


def verify_baseline(slot):
    """A second experiment may not replace the original evidence or APKs."""
    if slot == BASELINE or not BASELINE.output.exists():
        return
    archive = evidence("resize-clock-c811c89")
    paths = [BASELINE.output / "outputs/apk" / apk for apk in BASELINE.apks.values()]
    paths.append(BASELINE.jni / "x86_64/libhurelay.so")
    for path in paths:
        check(digest(path) == archive["inputs"][path.name], "original clock APK or JNI changed")
    for index, group in enumerate(archive["groups"], 1):
        directory = PROJECT / ".qa" / f"qclock-{index:02d}"
        if directory.exists():
            check(digest(directory / "summary.json") == group["reportSha256"], "original summary changed")
            for number, row in enumerate(group["runs"], 1):
                check(digest(directory / f"{number}.json") == row["reportSha256"], "original run changed")


def build(slot):
    if slot == BASELINE:
        check(not any((slot.output / "outputs/apk" / apk).exists() for apk in slot.apks.values()),
              "baseline APKs retained, use --slot candidate")
    verify_baseline(slot)
    env = {k: v for k, v in os.environ.items() if not k.startswith("HU_SIGN_") and k != "HU_KEY_PASSWORD"}
    env.update(CARGO_TARGET_DIR=str(slot.output / "rust"), CARGO_BUILD_JOBS="4", RAYON_NUM_THREADS="4")
    env["JAVA_TOOL_OPTIONS"] = (env.get("JAVA_TOOL_OPTIONS", "") + " -XX:ActiveProcessorCount=4").strip()
    env["PATH"] = env["PATH"].replace('"', "")
    ndk = env.get("ANDROID_NDK_HOME") or env.get("ANDROID_NDK_ROOT")
    if not ndk:
        sdk = Path(env.get("ANDROID_HOME") or env["ANDROID_SDK_ROOT"])
        versions = {tuple(map(int, p.name.split("."))): p for p in (sdk / "ndk").iterdir()
                    if p.is_dir() and re.fullmatch(r"\d+\.\d+\.\d+", p.name)}
        ndk = str(versions[max(versions)])
    env["ANDROID_NDK_HOME"] = ndk
    launcher = PROJECT / ("gradlew.bat" if os.name == "nt" else "gradlew")
    before = protect()
    try:
        command([sys.executable, "-B", REPO / "tools/native_build.py", "-P", "30", "-o", slot.jni, "-t", "x86_64",
                 "build", "--release", "--offline", "--locked", "--no-default-features",
                 "--features", "resize-clock"], env)
        with zipfile.ZipFile(validation.BUILD / "outputs/apk/preview/app-preview.apk") as source:
            decoder = source.read(LIB)
        trusted = evidence("delivery-q36")["manifest"]["jniSha256"][LIB]
        check(hashlib.sha256(decoder).hexdigest() == trusted, "wrong decoder")
        (slot.jni / "x86_64/libhuaac.so").write_bytes(decoder)
        # Separate AGP ownership metadata as well as output roots. Reusing the
        # default project cache could delete another build's packageDebug APK.
        command([launcher, "--offline", "--no-daemon", "--console=plain", "--max-workers=4",
                 "--project-cache-dir", PROJECT / ".gradle" / slot.directory, f"-PhuClockSlot={slot.name}",
                 "-I", HERE / "resize_clock/isolated.gradle", "-PhuNative=true",
                 ":app:assembleDebug", ":app:assembleDebugAndroidTest"], env)
        packages = validate(slot)
        command([sys.executable, "-B", PROJECT / "tools/apk_signatures.py",
                 validation.BUILD / "outputs/apk/preview/app-preview.apk", *(v[0] for v in packages.values())], env)
    finally:
        verify_baseline(slot)
        check(protect() == before, "candidate integrity after build")
    print("Isolated clock debug target and test APK verified. Both candidates unchanged.")


def validate(slot):
    packages = {}
    for name, relative in slot.apks.items():
        apk = slot.output / "outputs/apk" / relative
        xml = probe.run(probe.aapt(), "dump", "xmltree", "--file", "AndroidManifest.xml", apk)
        check(re.search(r'(?m)^\s*A: package="' + re.escape(name) + '"', xml), "wrong clock package")
        if name == slot.test:
            check(re.search(r'android:targetPackage[^=\n]*="' + re.escape(slot.app) + '"', xml), "wrong test target")
        else:
            check(re.search(r"android:debuggable[^=\n]*=true", xml), "expected debuggable clock app")
            with zipfile.ZipFile(apk) as app:
                relay = "lib/x86_64/libhurelay.so"
                check({s for s in app.namelist() if s.startswith("lib/")} == {relay, LIB}, "unexpected JNI")
                check(hashlib.sha256(app.read(LIB)).hexdigest() == evidence("delivery-q36")["manifest"]["jniSha256"][LIB],
                      "unexpected decoder")
                data = app.read(relay)
                check(data == (slot.jni / "x86_64/libhurelay.so").read_bytes()
                      and all(SYMBOL + method in data for method in (b"begin", b"take")), "missing QA clock")
        packages[name] = apk, digest(apk)
    return packages


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--slot", choices=("baseline", "candidate"), default="baseline")
    build(Slot(parser.parse_args().slot))
