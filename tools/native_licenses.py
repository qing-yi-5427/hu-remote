"""Offline notices for the locked x64 native Windows application.

Cargo metadata can unify features used only by workspace development targets.
Intersect it with the normal/build edges of the shipping executable. Browser
build notices stay in their own catalog for the v0.3.5 reference path.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess

import generate_license_catalog as legacy

ROOT = legacy.ROOT
OUTPUT = ROOT / "crates/ard-desktop/licenses"
TARGET = legacy.TARGET
FORBIDDEN = frozenset(
    {
        "wry",
        "webview2-com",
        "webview2-com-sys",
        "webview2-com-macros",
        "tao",
        "rust-embed",
        "rust-embed-impl",
        "rust-embed-utils",
        "quick-js",
        "deno_core",
        "v8",
        "boa_engine",
        "rquickjs",
        "libquickjs-sys",
        "wasmtime",
        "wasmer",
    }
)
CARGO = ["--locked", "--offline", "--no-default-features"]


def resolved():
    meta = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", *CARGO, "--format-version", "1", "--filter-platform", TARGET],
            cwd=ROOT,
        )
    )
    tree = subprocess.check_output(
        [
            "cargo",
            "tree",
            *CARGO,
            "-p",
            "ard-desktop",
            "--target",
            TARGET,
            "--format",
            "{p}",
            "--prefix",
            "none",
            "-e",
            "normal,build",
        ],
        cwd=ROOT,
        encoding="utf-8",
    )
    versions = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    packages = {}
    for package in meta["packages"]:
        key = (package["name"], "v" + package["version"])
        if key not in versions:
            continue
        if key in packages:
            raise ValueError(f"Ambiguous source for {key}")
        packages[key] = package
    if versions != set(packages):
        raise ValueError(f"Unresolved Cargo packages {versions - set(packages)}")
    names = {p["name"] for p in packages.values()}
    if names & FORBIDDEN:
        raise ValueError(f"Unexpected native dependencies {sorted(names & FORBIDDEN)}")
    if not {"ard-desktop", "ard-core", "macdesk-studio", "eframe", "openh264-sys2"} <= names:
        raise ValueError("Incomplete native graph")
    return [packages[k] for k in sorted(packages)]


def notices(crates):
    # Reuse the exact upstream notices, checksums, and author lists used to
    # build the reference catalog. Keep attribution for the derived Rust files.
    upstream = json.loads(legacy.read(legacy.LICENSES / "upstream-texts.json"))
    for url, item in upstream.items():
        if hashlib.sha256(item["text"].encode()).hexdigest() != item["sha256"]:
            raise ValueError(f"Original license text checksum mismatch for {url}")
    bundled = {entry["name"]: entry for entry in legacy.bundled_entries(crates, upstream)}
    required = [
        "libssh2",
        "zlib",
        "noVNC-ARD",
        "noVNC",
        "Mirra H.264 RTP adaptation",
        "OpenScreens",
        "rootshell-vnc",
        "Independent JPEG Group IDCT",
        "FFmpeg AAC / AAC-ELD decoder",
        "Cisco OpenH264",
        "Hack font",
        "Noto Emoji font",
        "Emoji Icon Font",
        "Ubuntu Light font",
    ]
    sources = (
        "MPL-2.0 sources for the Rust ports and the upstream references are in the "
        "corresponding source archive supplied alongside this native build."
    )
    bundled["noVNC-ARD"]["notice"] = (
        "Native Rust implementations derived from the Apple Screen Sharing extensions "
        "in noVNC-ARD. " + sources
    )
    bundled["noVNC"]["notice"] = (
        "Upstream attribution for the protocol ports. "
        + sources
        + "\n"
        + bundled["noVNC"]["notice"]
    )
    bundled["Mirra H.264 RTP adaptation"]["notice"] = (
        "The H.264 depacketization and parameter-set routines in crates/ard-core/src/hp_media/nal.rs "
        "descend from the public HpVideoAssembler.kt through the noVNC-ARD port. " + sources
    )
    decoder = bundled["FFmpeg AAC / AAC-ELD decoder"]
    decoder["name"] = "FFmpeg native decoder and Hu Remote adapter"
    decoder["notice"] = (
        "FFmpeg, Copyright (c) Fabrice Bellard and contributors. The replaceable "
        "hu-avcodec-aac.dll decodes AAC-ELD. Some builds also enable HEVC. The complete "
        "corresponding library source, exact configuration, adapter and changes are supplied "
        "in hu-avcodec-aac-source.zip on the corresponding GitHub release. To use a modified "
        "version, exit the app and set HU_REMOTE_CODEC_DLL to the absolute path of a compatible "
        "DLL (in development builds, replace the DLL beside the EXE). Reverse engineering to debug "
        "such changes is permitted."
    )
    return [bundled[name] for name in required] + legacy.cargo_entries(crates, upstream)


def overview():
    rows = json.loads(legacy.read(legacy.LICENSES / "overview.json"))
    for row in rows:
        if row["name"] == "noVNC / noVNC-ARD":
            row["usage"] = "屏幕共享协议与 RTP 组帧的 Rust 移植来源"
        elif row["name"] == "libav.js / FFmpeg":
            row.update(
                name="FFmpeg 9.0 · hu-avcodec-aac.dll",
                usage="AAC-ELD 音频解码及可选的 HEVC 视频解码",
                license="LGPL-2.1-or-later",
            )
    return rows


def verify_or_write(*, check: bool):
    packages = resolved()
    crates = [p for p in packages if p["source"]]
    records = notices(crates)
    tables = {"catalog.json": records, "overview.json": overview()}
    for name, items in tables.items():
        path = OUTPUT / name
        expected = json.dumps(items, ensure_ascii=False, indent=2) + "\n"
        if check:
            if not path.is_file() or legacy.read(path) != expected:
                raise ValueError(f"Stale {name}. Run python -B tools/native_licenses.py")
        else:
            path.parent.mkdir(exist_ok=True)
            path.write_text(expected, encoding="utf-8", newline="\n")
    print(
        f"{len(records)} entries cover {len(crates)} locked native Windows x64 third-party crates."
    )
    return packages


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    verify_or_write(check=parser.parse_args().check)
