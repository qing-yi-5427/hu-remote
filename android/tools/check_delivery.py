"""Offline recheck of a Hu Remote Android preview copied out of the build tree.

Verify SHA256SUMS against the separately supplied digest before trusting the
files in this folder. This tool opens neither the keystore nor an Android device.
"""
import argparse
import hashlib
import json
import os
import re
import subprocess
from pathlib import Path
from zipfile import ZipFile

import apk_signatures

APPLICATION = "top.qyvega.hu.nativeqa.preview"
ABIS = ("arm64-v8a", "armeabi-v7a", "x86_64")
APK = "Hu-Remote-native.apk"
SOURCE = "hu-android-aac-source.zip"
FILES = (APK, SOURCE, "README.md", "manifest.json", "verify/check_delivery.py", "verify/apk_signatures.py")
LIBS = sorted(f"lib/{abi}/{lib}" for abi in ABIS for lib in ("libhurelay.so", "libhuaac.so"))
UPSTREAM = "ffmpeg-9.0.tar.xz"
FFMPEG = "7f607a00dd0d28a729d5a4811205812eef01cf6ef6155025febb6f36a9062d52"


def check(condition, message):
    if not condition:
        raise ValueError(message)


def sha(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def item(path):
    return dict(bytes=path.stat().st_size, sha256=sha(path))


def inventory(root):
    return "".join(f"{sha(root / name)}  {name}\n" for name in FILES).encode("ascii")


def zip_digest(package, name):
    with package.open(name) as src:
        return hashlib.file_digest(src, "sha256").hexdigest()


def binaries(path):
    with ZipFile(path) as package:
        names = package.namelist()
        check(len(names) == len(set(names)), "duplicate APK entry")
        check(sorted(n for n in names if n.startswith("lib/")) == LIBS, "wrong JNI libraries or ABIs")
        assets = {n for n in names if n.startswith("assets/")}
        required = {"assets/strings.tsv", "assets/notices.txt"}
        optional = {"assets/dexopt/baseline.prof", "assets/dexopt/baseline.profm"}
        check(required <= assets <= required | optional, "unexpected runtime assets")
        dex = [n for n in names if n.endswith(".dex")]
        check(dex and all(not n.lower().endswith((".js", ".html", ".wasm")) for n in names),
              "missing native app or unexpected browser assets")
        for name in dex:
            contents = package.read(name)
            check(not any(word in contents for word in (
                b"Landroid/webkit/WebView;", b"Landroid/webkit/JavascriptInterface;",
                b"Landroidx/webkit/", b"evaluateJavascript", b"addJavascriptInterface", b"noVNC",
            )), "unexpected browser dependency in DEX")
        return {name: zip_digest(package, name) for name in LIBS}


def sources(path):
    with ZipFile(path) as archive:
        required = {UPSTREAM, "decoder.c", "hevc.c", "build_aac.py", "build_native_audio.py",
                    "native_build.py", "COPYING.LGPLv2.1", "LICENSE.md", "AAC-NOTICE.txt"}
        check(sorted(archive.namelist()) == sorted(required), "incomplete decoder sources")
        check(zip_digest(archive, UPSTREAM) == FFMPEG, "unexpected upstream source archive")


def badging(text):
    def one(pattern):
        found = re.findall(pattern, text, re.M)
        check(len(found) == 1, "missing or ambiguous package metadata")
        return found[0]
    app, code, version = one(r"^package: name='([^']+)' versionCode='([0-9]+)' versionName='([0-9.]+)'")
    launcher = one(r"^launchable-activity: name='([^']+)'")
    minimum = int(one(r"^(?:minSdkVersion|sdkVersion):'([0-9]+)'"))
    target = int(one(r"^targetSdkVersion:'([0-9]+)'"))
    abis = re.findall(r"'([a-zA-Z0-9_-]+)'", one(r"^native-code: (.*)$"))
    check(app == APPLICATION and launcher == "top.qyvega.hu.MainActivity", "wrong app or entry activity")
    check("application-debuggable" not in text and "application-testOnly" not in text,
          "debug or test-only application")
    check(minimum == 30 and target == 35 and sorted(abis) == sorted(ABIS), "wrong SDK levels or ABIs")
    return dict(applicationId=app, versionName=version, versionCode=int(code), debuggable=False,
                minSdk=minimum, targetSdk=target, abis=list(ABIS))


def sdk_metadata(path):
    sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    check(sdk, "set ANDROID_HOME or ANDROID_SDK_ROOT to a local Android SDK")
    apk_signatures.verify([path])
    tools = apk_signatures.apksigner(Path(sdk)).parents[1]
    aapt = tools / ("aapt2.exe" if os.name == "nt" else "aapt2")
    metadata = subprocess.check_output(
        [aapt, "dump", "badging", path], timeout=45, encoding="utf8", errors="replace",
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    return badging(metadata)


def verify(root, expected=None, *, sdk=True):
    listing = root / "SHA256SUMS"
    if expected is not None:
        check(re.fullmatch(r"[0-9a-fA-F]{64}", expected) and sha(listing) == expected.lower(),
              "wrong SHA256SUMS digest")
    check(sorted(p.name for p in root.iterdir()) ==
          sorted([APK, SOURCE, "README.md", "manifest.json", "verify", "SHA256SUMS"]),
          "unexpected files in delivery")
    scripts = root / "verify"
    check(sorted(p.name for p in scripts.iterdir() if p.name != "__pycache__") ==
          ["apk_signatures.py", "check_delivery.py"], "unexpected verification files")
    for path in [scripts, listing, *(root / name for name in FILES)]:
        check(not path.is_symlink() and path.resolve().is_relative_to(root.resolve()), "untrusted path")
    check(listing.read_bytes() == inventory(root), "file checksum or inventory mismatch")
    data = json.loads((root / "manifest.json").read_bytes())
    check(data["schema"] == 1 and data["release"] is False, "unknown package type")
    check(re.fullmatch(r"q[1-9][0-9]*", data["candidate"]), "unexpected candidate")
    for field in ("coreCommit", "buildCommit"):
        check(re.fullmatch(r"[0-9a-f]{40}", data[field]), "invalid source revision")
    check(data["android"]["applicationId"] == APPLICATION and data["android"]["debuggable"] is False
          and data["android"]["abis"] == list(ABIS), "wrong delivery metadata")
    check(data["checks"]["coldUpgradeOnOfflineEmulator"] is True
          and data["checks"]["physicalDeviceAcceptance"] is False
          and data["checks"]["performanceAcceptance"] is False, "wrong evidence scope")
    for name in (APK, SOURCE):
        check(data["files"][name] == item(root / name), "wrong manifest digest")
    check(binaries(root / APK) == data["jniSha256"], "library checksum mismatch")
    sources(root / SOURCE)
    if sdk:
        check(sdk_metadata(root / APK) == data["android"], "package metadata changed")
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--expected", help="trusted SHA-256 digest of SHA256SUMS")
    parser.add_argument("--archives-only", action="store_true", help="skip SDK signature and badging checks")
    args = parser.parse_args()
    data = verify(Path(__file__).resolve().parents[1], args.expected, sdk=not args.archives_only)
    print("File inventory, APK contents, decoder sources and 3 ABI digests verified.")
    if args.archives_only:
        print("SDK signature and metadata checks skipped.")
    else:
        print("SDK signature, application ID, launcher, SDK levels and non-debug status verified.")
    print("Candidate", data["candidate"], "build", data["buildCommit"])


if __name__ == "__main__":
    main()
