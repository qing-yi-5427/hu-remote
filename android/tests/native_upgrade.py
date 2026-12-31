"""Upgrade one new QA-only package on the isolated, offline x86_64 AVD.

The reference source is a local archive of v0.3.6. Build with --build-only
before using --disposable-emulator. No production package or store is opened.
"""

import argparse
import hashlib
import json
import os
import re
import socket
import subprocess
import threading
import zipfile
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric import rsa

if __package__:
    from . import mac_fixture, probe, tablet
else:
    import mac_fixture
    import probe
    import tablet

HERE = Path(__file__).resolve().parent
CURRENT = HERE.parent
BASE = CURRENT / ".qa/baseline/android"
REFERENCE = "78186050ba9ba6073c9d7f92a2ed0d505c7b11d0"
APP = "top.qyvega.hu.nativeqa.upgrade.debug"
TEST = APP + ".test"
APK = {APP: "debug/app-debug.apk", TEST: "androidTest/debug/app-debug-androidTest.apk"}
RUNNER = TEST + "/androidx.test.runner.AndroidJUnitRunner"
check = probe.check


def digest(path):
    with path.open("rb") as fh:
        return hashlib.file_digest(fh, "sha256").hexdigest()


def verify_reference():
    """Require original application sources and build definitions, before and after Gradle."""
    prefix = "android/app/"
    paths = ("build.gradle", "src/main/java", "src/main/AndroidManifest.xml", "src/main/assets/strings.tsv")
    tree = probe.run(
        "git", "-C", str(CURRENT.parent), "ls-tree", "-r", REFERENCE, "--",
        "Cargo.toml", *(prefix + path for path in paths)
    )
    seen = set()
    for row in tree.splitlines():
        metadata, name = row.split("\t")
        check(name == "Cargo.toml" or (name.startswith(prefix) and ".." not in name), "unexpected reference path")
        data = (BASE.parent / name).read_bytes()
        git_blob = b"blob " + str(len(data)).encode() + b"\0" + data
        check(hashlib.sha1(git_blob).hexdigest() == metadata.split()[-1], "reference source changed")
        seen.add(name)
    check("Cargo.toml" in seen and len(seen) > 20, "missing archived v0.3.6 application")
    for item in (BASE / "app/src/main/java").rglob("*"):
        if item.suffix in (".kt", ".java"):
            check(item.relative_to(BASE.parent).as_posix() in seen, "unexpected application source")


def build():
    verify_reference()
    root = HERE / "upgrade"
    launcher = "gradlew.bat" if os.name == "nt" else "gradlew"
    for project in (BASE, CURRENT):
        env = {k: v for k, v in os.environ.items() if not k.startswith("HU_SIGN_") and k != "HU_KEY_PASSWORD"}
        options = [
            project / launcher,
            "--offline",
            "--no-daemon",
            "--console=plain",
            "--max-workers=2",
            # AGP also tracks output ownership in the project cache. A
            # separate buildDirectory alone can delete the ordinary debug
            # APK when :app:packageDebug first runs with this QA root.
            "--project-cache-dir",
            project / ".gradle/isolatedUpgrade",
            "-I",
            root / "isolated.gradle",
            f"-PhuUpgradeRoot={root}",
            "-PhuNative=" + str(project == CURRENT).lower(),
            ":app:assembleDebug",
            ":app:assembleDebugAndroidTest",
        ]
        subprocess.run(options, cwd=project, env=env, check=True, timeout=300, creationflags=tablet.HIDDEN)
        validate(project)
    verify_reference()


def package_name(manifest):
    match = re.search(r"(?m)^\s*A: package=\"([.a-zA-Z0-9_]+)\"", manifest)
    check(match and match[1] in APK, "unexpected QA package")
    return match[1]


def validate(project):
    root = project / "app/build"
    builds = root / "isolatedUpgrade/outputs/apk"
    reference = (root if project == BASE else root / "native") / "outputs/apk" / APK[APP]
    result = {}
    for name, path in APK.items():
        apk = builds / path
        manifest = probe.run(probe.aapt(), "dump", "xmltree", "--file", "AndroidManifest.xml", apk)
        check(package_name(manifest) == name, "wrong QA package role")
        if name == APP:
            check(re.search(r"android:debuggable[^=\n]*=true", manifest), "debug APK required")
            with zipfile.ZipFile(apk) as candidate, zipfile.ZipFile(reference) as original:
                jni = "lib/x86_64/libhurelay.so"
                check(candidate.read(jni) == original.read(jni), "JNI differs from corresponding build")
                for asset in ("assets/ard.html", "assets/viewer.js"):
                    if project == BASE:
                        check(candidate.read(asset) == original.read(asset), "legacy viewer changed")
                    else:
                        check(asset not in candidate.namelist(), "viewer variant mismatch")
        else:
            check(
                re.search(r'android:targetPackage[^=\n]*="' + re.escape(APP) + '"', manifest),
                "unexpected instrumentation target",
            )
        result[name] = (apk, digest(apk))
    return result


def login_result(stats):
    if stats["authenticated"] and stats["encrypted"] and stats["frames"] and "error" not in stats:
        return "ready"
    if (
        not stats["authenticated"]
        and not stats["encrypted"]
        and stats.get("closed")
        and stats["phase"] == "checking-identity"
        and "error" not in stats
    ):
        return "identity"
    return "failed"


@contextmanager
def fixture(stack, emulator, sessions):
    host = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    changed = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    listener = stack.enter_context(socket.socket())
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    listener.settimeout(0.1)
    emulator.map(stack, 15921, listener.getsockname()[1])
    closing = threading.Event()
    lock = threading.Lock()
    active = []

    def serve():
        for key in (host, changed, host):
            while not closing.is_set():
                try:
                    peer, _ = listener.accept()
                except TimeoutError:
                    continue
                with peer:
                    with lock:
                        if closing.is_set():
                            return
                        active.append(peer)
                    session = mac_fixture.Session(peer, key, lambda: None)
                    session.run()
                    sessions.append(login_result(session.stats))
                    with lock:
                        active.clear()
                break

    worker = threading.Thread(target=serve, name="hu-upgrade", daemon=True)
    worker.start()
    try:
        yield
    finally:
        closing.set()
        worker.join(0.4)
        with lock:
            for peer in active:
                with suppress(OSError):
                    peer.shutdown(socket.SHUT_RDWR)
        worker.join(3)
        check(not worker.is_alive(), "test listener did not exit")


def installed(device, name):
    listing = device.shell("pm", "path", "--user", "0", name)
    path = listing.removeprefix("package:")
    check(
        re.fullmatch(r"/data/app/[A-Za-z0-9_+=~./-]+/base\.apk", path)
        and ".." not in path
        and "/" + name + "-" in path,
        "unexpected package path",
    )
    return device.shell("sha256sum", path).split()[0]


def absent(device):
    listing = device.shell("pm", "list", "packages", "-u", "--user", "0", APP)
    return not any(line.removeprefix("package:") in APK for line in listing.splitlines())


@contextmanager
def isolated_apps(serial, record):
    device = probe.Device(None, serial)
    device.verify()
    emulator = tablet.Tablet(serial, native=True)
    check(device.shell("getprop", "ro.product.cpu.abi") == "x86_64", "x86_64 AVD only")
    check(not device.adb("reverse", "--list"), "another test owns a mapping")
    check(absent(device), "upgrade QA package already exists")
    emulator.package, emulator.runner = APP, RUNNER
    old, new = validate(BASE), validate(CURRENT)
    record["digests"] = [{name: pair[1] for name, pair in version.items()} for version in (old, new)]
    check(old[APP][1] != new[APP][1], "identical applications")
    owned = {}

    def install(variant):
        check(variant in ("A", "B"), "unknown comparison role")
        version = old if variant == "A" else new
        for name, (path, sha) in version.items():
            if name in owned:
                check(installed(device, name) == owned[name], "prior QA package changed")
            check(digest(path) == sha, "QA input changed")
            flags = ["-r"] if name in owned else []
            result = device.adb("install", "-t", "--user", "0", *flags, str(path), timeout=40)
            check("Success" in result, "QA installation failed")
            owned[name] = sha
            check(installed(device, name) == sha, "installed QA digest mismatch")

    try:
        yield emulator, install
    finally:
        for name in (TEST, APP):
            if name in owned:
                try:
                    check(installed(device, name) == owned[name], "refusing to remove unexpected APK")
                    device.adb("uninstall", name, timeout=20)
                except probe.ProbeError:
                    # Keep any unfamiliar item intact. Still verify and remove
                    # the other installation if its identity remains intact.
                    record["cleanupWarning"] = True
        record["removed"] = absent(device)
        record["unmapped"] = not device.adb("reverse", "--list")
    check(record["removed"] and record["unmapped"], "cleanup incomplete")


def exercise(serial, record):
    with isolated_apps(serial, record) as (emulator, install), ExitStack() as cleanup:
        with fixture(cleanup, emulator, record["sessions"]):
            for stage, variant in (("seed", "A"), ("check", "B")):
                record["stage"] = stage
                install(variant)
                emulator.test(
                    ["-e", "huUpgrade", stage, "-e", "class", "top.qyvega.hu.UpgradeAndroidTest"],
                    1,
                    timeout=60,
                )
        check(record["sessions"] == ["ready", "identity", "ready"], "unexpected login sequence")
    record.update(passed=True, stage="done")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--build-only", action="store_true")
    target.add_argument("--disposable-emulator")
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    if args.build_only:
        build()
        return
    if not args.report:
        parser.error("device tests require a new report file")
    record = {"reference": REFERENCE, "passed": False, "stage": "setup", "sessions": []}
    with args.report.open("x", encoding="utf-8") as fh:
        try:
            exercise(args.disposable_emulator, record)
        finally:
            json.dump(record, fh, indent=2)


if __name__ == "__main__":
    main()
