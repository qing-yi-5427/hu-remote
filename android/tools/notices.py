"""Regenerate Hu's offline Android notices from resolved release dependencies.

Run :app:noticeInputs with Gradle, then python -B android/tools/notices.py.
Use --check in CI. --apk additionally verifies the packaged notices and assets.
Requires the same Cargo cache and JDK as the Android build. No network access.
"""

import argparse
from collections import defaultdict
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import xml.etree.ElementTree as ET
from zipfile import ZipFile

ANDROID = Path(__file__).resolve().parents[1]
APP = ANDROID / "app"
OUT = APP / "src/main/assets/notices.txt"
MAVEN = APP / "build/generated/notices/maven.tsv"
PROJECT = "https://github.com/qing-yi-5427/hu-remote"
TARGETS = {
    "arm64-v8a": "aarch64-linux-android",
    "armeabi-v7a": "armv7-linux-androideabi",
    "x86_64": "x86_64-linux-android",
}

# Reuse the upstream texts and crate-file reader, never the Windows graph.
sys.path.insert(0, str(ANDROID.parent / "tools"))
from generate_license_catalog import LICENSES, VIEWER, crate_files, read

# Tie credits to specific assets copied by bundleViewer. The last section
# includes the AAC-only WebAssembly module and its generated loader.
VIEWER_GROUPS = {
    "noVNC": {"noVNC": "noVNC/core/rfb.js"},
    "noVNC-ARD · Mirra": {
        "noVNC-ARD": "ard/ard-patch.js",
        "Mirra H.264 RTP adaptation": "ard/hp/h264.js",
    },
    "noVNC · CSS · Orbitron · Lucide": {
        "noVNC HTML and CSS": "noVNC/app/styles/base.css",
        "Orbitron": "noVNC/app/styles/Orbitron700.ttf",
        "Lucide icons": "ard/images/cmd.svg",
    },
    "noVNC artwork": {"noVNC artwork": "noVNC/app/images/clipboard.svg"},
    "noVNC DES · pako · OpenScreens · rootshell-vnc": {
        "noVNC DES": "noVNC/core/crypto/des.js",
        "pako": "noVNC/vendor/pako/LICENSE",
        "OpenScreens": "ard/mirra-transfer.js",
        "rootshell-vnc": "ard/mirra-transfer.js",
    },
    "Independent JPEG Group": {"Independent JPEG Group IDCT": "ard/decoders/mvs-idct.js"},
    "libav.js · Emscripten · musl": {
        "libav.js": "ard/hp/vendor/libav/libav-6.10.9.0-ard-aac.mjs",
        "Emscripten and musl": "ard/hp/vendor/libav/libav-6.10.9.0-ard-aac.wasm.mjs",
    },
    "FFmpeg · AAC / AAC-ELD": {
        "FFmpeg AAC / AAC-ELD decoder": "ard/hp/vendor/libav/libav-6.10.9.0-ard-aac.wasm.wasm",
    },
}


def page(title, *blocks):
    return "\n\n".join((title, *blocks))


def clean(text):
    return "\n".join(line.rstrip() for line in text.replace("\r\n", "\n").split("\n")).strip("\n")


# The native implementation retains credits for the protocol ports. The
# browser, JavaScript libraries, fonts and artwork are not packaged.
NATIVE_GROUPS = {
    "ARD · Mirra · protocol sources": VIEWER_GROUPS["noVNC-ARD · Mirra"],
    "Independent JPEG Group": VIEWER_GROUPS["Independent JPEG Group"],
    "OpenScreens · rootshell-vnc": {
        key: VIEWER_GROUPS["noVNC DES · pako · OpenScreens · rootshell-vnc"][key]
        for key in ("OpenScreens", "rootshell-vnc")
    },
}


def viewer_pages(groups=VIEWER_GROUPS):
    records = {e["name"]: e for e in json.loads(read(LICENSES / "catalog.json"))}
    for name, path in (("noVNC", "noVNC/package.json"), ("noVNC-ARD", "package.json")):
        if records[name]["version"].split()[0] != json.loads(read(VIEWER / path))["version"]:
            raise ValueError(f"Stale shared credits for {name}")
    for title, components in groups.items():
        descriptions, texts = [], {}
        for name, asset in components.items():
            if not (VIEWER / asset).is_file():
                raise ValueError(f"Review viewer dependency {name}")
            record = records[name]
            # Distribution instructions in the desktop catalog describe
            # Windows release archives. Point to the Android source tree.
            note = record["notice"].split("Use the source archive distributed")[0]
            note = note.split("Matching FFmpeg and libav.js source archives")[0].strip()
            if name in ("Mirra H.264 RTP adaptation", "noVNC-ARD"):
                directories = ("crates/ard-core/ · android/relay/ · android/app/src/native/"
                               if groups is NATIVE_GROUPS else "vendor/viewer/ · android/viewer/")
                note += f"\nHu source and patches · {PROJECT}\n{directories}"
            if name in ("libav.js", "FFmpeg AAC / AAC-ELD decoder"):
                note += (f"\nHu source · {PROJECT}\nvendor/viewer/ard/hp/vendor/libav/sources/\n"
                         "vendor/viewer/tools/build-libav.sh")
            descriptions.append(f"{name} · {record['version']}\n{record['license']}\n"
                                f"{record['source']}\n{note.strip()}")
            texts.setdefault(clean(record["text"]), None)
        yield page(title, *descriptions, *texts)


def runtime_crates(native=False):
    packages = {}
    for target in TARGETS.values():
        def cargo(command, *args):
            return subprocess.check_output(
                ["cargo", command, "--locked", "--offline",
                 *(["--no-default-features"] if native else ["--features", "legacy"]), *args], cwd=ANDROID / "relay")

        # metadata includes build- and dev-only edges. Use the actual target
        # library graph to exclude tests, proc macros and host tools.
        metadata = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", target))
        tree = cargo("tree", "--target", target, "--edges", "normal,no-proc-macro", "--prefix", "none")
        found = {tuple(line.split()[:2]) for line in tree.decode("utf-8").splitlines()}
        for pkg in metadata["packages"]:
            name_version = (pkg["name"], "v" + pkg["version"])
            if name_version in found:
                found.remove(name_version)
                if pkg["source"]:
                    packages[pkg["id"]] = pkg
        if found:
            raise ValueError(f"Unresolved Cargo packages {found}")
    return sorted(packages.values(), key=lambda p: (p["name"], p["version"]))


def rust_pages(crates):
    upstream = json.loads(read(LICENSES / "upstream-texts.json"))
    for item in upstream.values():
        if sha256(item["text"].encode()).hexdigest() != item["sha256"]:
            raise ValueError("Invalid upstream license checksum")
    copies = defaultdict(list)
    apache = None
    for pkg in crates:
        label = f"{pkg['name']} {pkg['version']}"
        files = crate_files(pkg, upstream)
        if not files:
            raise ValueError(f"No notices for {label}")
        for filename, text in files:
            if not clean(text):
                raise ValueError(f"Empty notice for {label}")
            copies[clean(text)].append(f"{label} · {pkg['license'] or pkg['license_file']} · {filename}")
            if pkg["name"] == "aes" and filename == "LICENSE-APACHE":
                apache = clean(text)
    if not apache or "END OF TERMS AND CONDITIONS" not in apache:
        raise ValueError("Missing Apache License 2.0 text")
    # Retain each distinct copyright text and its source file. Short form-feed
    # sections let Android render individual pages without a giant TextView.
    blocks, chapters, first = [], [], 1
    for idx, (text, uses) in enumerate(copies.items(), 1):
        block = f"[{idx:02}]\n" + "\n".join(uses) + "\n\n" + text
        if blocks and len(page("", *blocks, block).encode()) > 28_000:
            chapters.append(page(f"Rust · {first:02}–{idx - 1:02}", *blocks))
            first, blocks = idx, []
        blocks.append(block)
    chapters.append(page(f"Rust · {first:02}–{len(copies):02}", *blocks))
    index = []
    for pkg in crates:
        label = f"{pkg['name']} {pkg['version']}"
        ids = ", ".join(f"{idx:02}" for idx, uses in enumerate(copies.values(), 1)
                        if any(line.startswith(label + " · ") for line in uses))
        index.append(f"{label} · [{ids}]\nhttps://crates.io/crates/{pkg['name']}/{pkg['version']}")
    return [page("Rust · libhurelay.so", *index), *chapters], apache


# These AndroidX, Kotlin, annotations and Guava artifacts do not contain
# LICENSE files. Pin reviewed coordinates and fail closed on a new version.
APACHE_MODULES = {
    "androidx.annotation:annotation-experimental:1.4.0",
    "androidx.annotation:annotation-jvm:1.6.0",
    "androidx.arch.core:core-common:2.2.0",
    "androidx.arch.core:core-runtime:2.2.0",
    "androidx.collection:collection:1.0.0",
    "androidx.concurrent:concurrent-futures:1.1.0",
    "androidx.core:core:1.13.1",
    "androidx.interpolator:interpolator:1.0.0",
    "androidx.lifecycle:lifecycle-common:2.6.2",
    "androidx.lifecycle:lifecycle-runtime:2.6.2",
    "androidx.profileinstaller:profileinstaller:1.3.0",
    "androidx.startup:startup-runtime:1.1.1",
    "androidx.tracing:tracing:1.0.0",
    "androidx.versionedparcelable:versionedparcelable:1.1.1",
    "androidx.webkit:webkit:1.11.0",
    "com.google.guava:listenablefuture:1.0",
    "org.jetbrains:annotations:13.0",
    "org.jetbrains.kotlin:kotlin-stdlib:2.0.21",
    "org.jetbrains.kotlinx:kotlinx-coroutines-android:1.6.4",
    "org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.6.4",
}
APACHE_SOURCES = {
    "androidx.": "https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/LICENSE.txt",
    "org.jetbrains:": "https://github.com/JetBrains/java-annotations/blob/master/LICENSE.txt",
    "org.jetbrains.kotlin:": "https://github.com/JetBrains/kotlin/blob/v2.0.21/license/LICENSE.txt",
    "org.jetbrains.kotlinx:": "https://github.com/Kotlin/kotlinx.coroutines/blob/1.6.4/LICENSE.txt",
    "com.google.guava:": "https://github.com/google/guava/blob/master/LICENSE",
}


def bouncy_castle(jar):
    # This JAR distributes its license as a class. Inspect constants without
    # executing any code from the resolved artifact.
    bytecode = subprocess.check_output(
        ["javap", "-c", "-classpath", str(jar), "org.bouncycastle.LICENSE"])
    lines = bytecode.decode().splitlines()
    text = "".join("\n" if "lineSeparator:" in line else line.split("// String ", 1)[1]
                   for line in lines if "lineSeparator:" in line or "// String " in line)
    text = text.replace(r'\"', '"')
    if not text.startswith("Copyright") or not text.endswith("DEALINGS IN THE SOFTWARE."):
        raise ValueError("Review Bouncy Castle licenseText extraction")
    return text


def java_pages(apache, native=False):
    maven = (APP / "build/native/generated/notices/maven.tsv") if native else MAVEN
    if not maven.is_file():
        raise ValueError("Run Gradle :app:noticeInputs first.")
    apache_ids, ssh, crypto = [], [], []
    resolved = set()
    for row in sorted(read(maven).splitlines()):
        group, name, version, file = row.split("\t")
        jar = Path(file)
        key = f"{group}:{name}:{version}"
        if key in resolved or not jar.is_file() or jar.stem != f"{name}-{version}":
            raise ValueError(f"Invalid Gradle artifact for {key}")
        resolved.add(key)
        if key in APACHE_MODULES:
            apache_ids.append(key)
        elif key == "com.github.mwiede:jsch:2.28.9":
            ssh += [key, "https://github.com/mwiede/jsch"]
            with ZipFile(jar) as archive:
                for license_name, filename in (
                    ("JSch · Revised BSD", "LICENSE.txt"),
                    ("JZlib · Revised BSD", "LICENSE.JZlib.txt"),
                    ("jBCrypt · ISC", "LICENSE.jBCrypt.txt"),
                ):
                    text = archive.read("META-INF/" + filename).decode()
                    ssh.append(f"{license_name}\n{filename}\n\n{clean(text)}")
        elif key == "org.bouncycastle:bcprov-jdk18on:1.84":
            crypto += [key, "https://www.bouncycastle.org/licence.html", bouncy_castle(jar)]
        else:
            raise ValueError(f"Review new runtime dependency {key}")
    declared = set(re.findall(r"^\s*implementation\s+['\"]([^'\"]+)['\"]", read(APP / "build.gradle"), re.M))
    webkit = {key for key in resolved if key.startswith("androidx.webkit:")}
    if native:
        declared = {key for key in declared if not key.startswith("androidx.webkit:")}
    if native == bool(webkit):
        raise ValueError("Unexpected WebKit classpath. Check the selected engine.")
    if not declared or not declared <= resolved:
        raise ValueError("Release classpath is stale. Run Gradle :app:noticeInputs.")
    pages = []
    if apache_ids:
        links = [url for prefix, url in APACHE_SOURCES.items() if any(i.startswith(prefix) for i in apache_ids)]
        pages.append(page("AndroidX · Kotlin · Guava", "Apache-2.0", "\n".join(apache_ids),
                          "\n".join(links), apache))
    if ssh:
        pages.append(page("JSch · JZlib · jBCrypt", *ssh))
    if crypto:
        pages.append(page("Bouncy Castle", *crypto))
    return pages, len(resolved)


def aac_pages():
    from build_aac import ARCHIVE, SOURCE_HASH, checked
    source = checked(VIEWER / "ard/hp/vendor/libav/sources" / ARCHIVE, SOURCE_HASH)
    with tarfile.open(source, "r:xz") as archive:
        def text(name):
            return archive.extractfile("ffmpeg-9.0/" + name).read().decode("utf-8")
        return [
            page("FFmpeg 9.0 · AAC-ELD / HEVC 4:4:4", read(ANDROID / "tools/AAC-NOTICE.txt"), text("LICENSE.md")),
            page("GNU LGPL 2.1 · FFmpeg · libhuaac.so", text("COPYING.LGPLv2.1")),
        ]


def build(native=False):
    name = ET.parse(APP / "src/main/res/values/styles.xml").findtext(".//string[@name='app_name']")
    if not name:
        raise ValueError("Missing Android application name")
    crates = runtime_crates(native)
    rust, apache = rust_pages(crates)
    android, count = java_pages(apache, native)
    groups = NATIVE_GROUPS if native else VIEWER_GROUPS
    chapters = [*android, *viewer_pages(groups), *(aac_pages() if native else []), *rust]
    titles = "\n".join(chapter.split("\n", 1)[0] for chapter in chapters)
    first = page(f"{name} · Android", "开源许可 · Open source notices", PROJECT, titles)
    pages = [clean(chapter) for chapter in [first, *chapters]]
    if any("\f" in p or len(p.encode()) > 32_768 for p in pages):
        raise ValueError("License chapter cannot be displayed as a single page")
    data = "\f".join(p + "\n" for p in pages)
    if "Windows release" in data or "ThirdParty.zip" in data:
        raise ValueError("Unexpected desktop release instructions")
    print(f"{count} Gradle artifacts, {len(crates)} Rust crates, "
          f"{sum(map(len, groups.values()))} viewer credits, {len(pages)} sections.")
    return data


def check_apk(apk, data, native=False):
    with ZipFile(apk) as archive:
        expected = {"assets/" + asset for group in VIEWER_GROUPS.values() for asset in group.values()}
        if native:
            expected = {"assets/strings.tsv", "assets/notices.txt"}
            # AGP adds compiled ART startup profiles to optimized APKs.
            for name, prefix in (("baseline.prof", b"pro\0"), ("baseline.profm", b"prm\0")):
                path = "assets/dexopt/" + name
                if path in archive.namelist() and archive.read(path).startswith(prefix):
                    expected.add(path)
            extra = {item for item in archive.namelist() if item.startswith("assets/")} - expected
            if extra:
                raise ValueError(f"Unexpected native assets: {sorted(extra)}")
            expected.update("lib/" + abi + "/libhuaac.so" for abi in TARGETS)
            for abi in TARGETS:
                decoder = archive.read(f"lib/{abi}/libhuaac.so")
                if any(f"hu_aac_{entry}_v1".encode() not in decoder for entry in ("open", "decode", "close")):
                    raise ValueError(f"Missing AAC ABI: {abi}")
                so = archive.read(f"lib/{abi}/libhurelay.so")
                if b"_SessionNative_run" not in so or b"_SessionNative_decodeEld" not in so or any(
                        route in so for route in (b"/media-stats", b"/route-info", b"/host-identity")):
                    raise ValueError(f"Unexpected session backend: {abi}")
        expected.update("lib/" + abi + "/libhurelay.so" for abi in TARGETS)
        missing = expected.difference(archive.namelist())
        if missing:
            raise ValueError(f"Review assets or ABI coverage. Missing {sorted(missing)}")
        if archive.read("assets/notices.txt").decode() != data:
            raise ValueError("Packaged license notices are stale")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check the tracked text instead of updating")
    parser.add_argument("--apk", type=Path, help="Check the packaged universal Android APK")
    parser.add_argument("--native", action="store_true", help="Use native runtime dependencies")
    args = parser.parse_args()
    out = APP / "src/native/assets/notices.txt" if args.native else OUT
    data = build(args.native)
    if args.apk:
        check_apk(args.apk, data, args.native)
    if args.check or args.apk:
        if not out.is_file() or read(out) != data:
            parser.exit(1, "Android notices are stale. Regenerate with android/tools/notices.py.\n")
    else:
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(data, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
