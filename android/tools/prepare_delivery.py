"""Build a local, independently checkable Android preview folder.

Never publish, install an application, inspect credentials or replace a
previous delivery. Source revisions and all input paths are explicit.
"""
import argparse
import json
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

import apk_signatures
import check_delivery as delivery
import native_libraries
import verify_native

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
BUILD = HERE.parent / "app/build/native"
OUTPUT = BUILD / "outputs"
INPUTS = (
    # The separately assembled AndroidTest instrumentation is never part of
    # the preview. It has its own SHA-256 in the native validation result.
    "Cargo.toml", "crates/ard-core", "android/app/src", ":(exclude)android/app/src/nativeAndroidTest",
    "android/relay",
    "android/app/build.gradle", "android/build.gradle", "android/build-native.ps1",
    "android/build-relay.ps1", "android/tools/hevc.c", "android/tools/build_aac.py", "tools/native_build.py",
)


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def revisions(base, build):
    for commit in (base, build):
        delivery.check(re.fullmatch("[a-f0-9]{40}", commit) and
                       git("rev-parse", "--verify", commit + "^{commit}") == commit, "invalid source revision")
    delivery.check(git("rev-parse", base + ":crates/ard-core") ==
                   git("rev-parse", build + ":crates/ard-core"), "core differs from the stated basis")
    delivery.check(not git("diff", "--name-only", build, "--", *INPUTS)
                   and not git("ls-files", "--others", "--exclude-standard", "--", *INPUTS),
                   "build inputs differ from the requested revision")


def stage(folder, args):
    src = OUTPUT / "hu-android-aac-source.zip"
    preview = OUTPUT / "apk/preview/app-preview.apk"
    reference = native_libraries.generated(BUILD / "generated/nativeJni")
    verify_native.verify_sources(src)
    verify_native.verify_preview(preview)
    verify_native.notices.check_apk(preview, verify_native.notices.build(native=True), native=True)
    native_libraries.verify(preview, reference)
    apk_signatures.verify([args.previous, preview])
    previous = delivery.sdk_metadata(args.previous)
    current = delivery.sdk_metadata(preview)
    delivery.check(previous == current and delivery.sha(args.previous) != delivery.sha(preview),
                   "expected a distinct, rollback-compatible preview of this version")
    observed = json.loads(args.observed.read_bytes())
    delivery.check(all(observed.get(flag) is True for flag in ("passed", "emulator", "cold", "retained"))
                   and observed.get("stage") == "complete"
                   and observed.get("apkSha256") == delivery.sha(preview)
                   and observed.get("priorSha256") == delivery.sha(args.previous),
                   "missing matching cold upgrade check on the dedicated emulator")
    shutil.copyfile(preview, folder / delivery.APK)
    shutil.copyfile(src, folder / delivery.SOURCE)
    (folder / "verify").mkdir()
    for tool in ("check_delivery.py", "apk_signatures.py"):
        shutil.copyfile(HERE / tool, folder / "verify" / tool)
    shutil.copyfile(ROOT / "docs/native/android-preview.md", folder / "README.md")
    manifest = dict(
        schema=1, candidate=args.candidate, release=False, android=current,
        coreCommit=args.core, buildCommit=args.build,
        files={name: delivery.item(folder / name) for name in (delivery.APK, delivery.SOURCE)},
        jniSha256={key: value.hex() for key, value in reference.items()},
        checks=dict(coldUpgradeOnOfflineEmulator=True, physicalDeviceAcceptance=False,
                    performanceAcceptance=False, previousApkSha256=delivery.sha(args.previous),
                    coldReportSha256=delivery.sha(args.observed)),
    )
    (folder / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf8", newline="\n")
    (folder / "SHA256SUMS").write_bytes(delivery.inventory(folder))
    expected = delivery.sha(folder / "SHA256SUMS")
    delivery.check(delivery.verify(folder, expected) == manifest, "independent recheck failed")
    delivery.check(delivery.sha(preview) == manifest["files"][delivery.APK]["sha256"]
                   and delivery.sha(src) == manifest["files"][delivery.SOURCE]["sha256"], "inputs changed")
    return expected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--core", required=True)
    parser.add_argument("--build", required=True)
    parser.add_argument("--previous", type=Path, required=True)
    parser.add_argument("--observed", type=Path, required=True)
    args = parser.parse_args()
    delivery.check(re.fullmatch(r"q[1-9][0-9]*", args.candidate), "invalid candidate")
    revisions(args.core, args.build)
    parent = ROOT / "dist/native"
    parent.mkdir(parents=True, exist_ok=True)
    delivery.check(parent.resolve() == parent, "refusing redirected output")
    target = parent / ("android-" + args.candidate)
    delivery.check(not target.exists() and not target.is_symlink(), "existing delivery")
    with tempfile.TemporaryDirectory(dir=parent, prefix=".prepare-") as temporary:
        folder = Path(temporary) / "bundle"
        folder.mkdir()
        expected = stage(folder, args)
        revisions(args.core, args.build)
        delivery.check(not target.exists(), "target appeared during verification")
        folder.rename(target)
    print(target.name, "SHA256SUMS", expected)


if __name__ == "__main__":
    main()
