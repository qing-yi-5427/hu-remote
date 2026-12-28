"""Check the local Android preview and QA APKs without opening a keystore."""

import os
import re
import shutil
import subprocess
from argparse import ArgumentParser
from pathlib import Path


def signer(output):
    # apksigner prints additional public fields and possibly build paths.
    # Never echo or save them. Only compare the verified certificate digest.
    rows = re.findall(rb"(?m)^Signer #(\d+) certificate SHA-256 digest: ([0-9a-fA-F]{64})\r?$", output)
    if len(rows) != 1 or rows[0][0] != b"1":
        raise ValueError("Expected a single verified QA signer")
    return rows[0][1].lower()


def apksigner(sdk):
    archives = {}
    for jar in (sdk / "build-tools").glob("*/lib/apksigner.jar"):
        version = jar.parents[1].name
        if re.fullmatch(r"\d+\.\d+\.\d+", version) and jar.is_file():
            archives[tuple(map(int, version.split(".")))] = jar
    if not archives:
        raise FileNotFoundError("Install stable Android SDK Build Tools with apksigner")
    return archives[max(archives)]


def verify(apks):
    sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not sdk:
        raise ValueError("Set ANDROID_HOME to the Android SDK")
    java_home = os.environ.get("JAVA_HOME")
    java = Path(java_home) / "bin" / ("java.exe" if os.name == "nt" else "java") if java_home else shutil.which("java")
    if not java:
        raise ValueError("A JDK is required to run apksigner")
    jar = apksigner(Path(sdk))
    expected = None
    for path in apks:
        result = subprocess.run(
            [java, "-Duser.language=en", "-Duser.country=US", "-jar", jar,
             "verify", "--print-certs", path.resolve(strict=True)],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=45,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        if result.returncode:
            raise ValueError("APK signature verification failed")
        current = signer(result.stdout)
        if expected is not None and current != expected:
            raise ValueError("Preview and QA APKs use different signing certificates")
        expected = current
    if expected is None:
        raise ValueError("No preview supplied")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("apk", nargs="+", type=Path)
    inputs = parser.parse_args().apk
    verify(inputs)
    print(f"Verified {len(inputs)} signed APK(s) with a common local certificate.")
