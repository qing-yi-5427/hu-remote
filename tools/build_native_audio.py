# SPDX-License-Identifier: LGPL-2.1-or-later
"""Build Hu's replaceable AAC-ELD DLL from source with MSVC and Git for Windows."""
from __future__ import annotations

import argparse
import difflib
import hashlib
import os
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
SUPPORT = HERE / "build_native_audio"
ARCHIVE = "ffmpeg-9.0.tar.xz"
SOURCE_HASH = "7f607a00dd0d28a729d5a4811205812eef01cf6ef6155025febb6f36a9062d52"
MAKE_PACKAGE = "make-4.4.1-3-x86_64.pkg.tar.zst"
MAKE_HASH = "af0bdba17f06fe037f0194069adaa31a8fe45f1a11381501896aea1fae37bd5d"
NAME = "hu-avcodec-aac.dll"
FLAGS = [
    "--toolchain=msvc", "--arch=x86_64", "--target-os=win32",
    "--disable-everything", "--disable-programs", "--disable-doc",
    "--disable-autodetect", "--disable-network", "--disable-avformat",
    "--disable-avdevice", "--disable-avfilter", "--disable-swscale",
    "--disable-swresample", "--disable-x86asm", "--disable-debug",
    "--disable-shared", "--enable-static", "--enable-decoder=aac",
    "--extra-cflags=-MT -Brepro -Gy", "--disable-gpl", "--disable-nonfree",
]


def compiler():
    """Use an x64 developer shell and discard unrelated user PATH entries."""
    base = Path(os.environ["ProgramFiles(x86)"])
    where = base / "Microsoft Visual Studio/Installer/vswhere.exe"
    vs = subprocess.check_output([
        where, "-latest", "-products", "*", "-requires",
        "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
        "-property", "installationPath", "-utf8"
    ]).decode("utf-8-sig").strip()
    if not vs:
        raise SystemExit("MSVC x64 build tools with Windows 10+ SDK required")
    vcvars = Path(vs) / "VC/Auxiliary/Build/vcvars64.bat"
    system = Path(os.environ["SYSTEMROOT"])
    env = os.environ.copy()
    env["PATH"] = os.pathsep.join(map(str, [
        system / "System32", system, system / "System32/WindowsPowerShell/v1.0"
    ]))
    for variable in ("CL", "_CL_", "LINK", "LIB", "LIBPATH", "INCLUDE", "BASH_ENV"):
        env.pop(variable, None)
    env["VSLANG"] = "1033"
    shell = str(system / "System32/cmd.exe")
    result = subprocess.check_output(
        f'{shell} /d /u /c call "{vcvars}" >nul && set', env=env,
    ).decode("utf-16-le")
    variables = (line.partition("=") for line in result.splitlines())
    return {k.upper(): v for k, _, v in variables if k}


def verify(path, digest):
    with path.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
            raise ValueError(f"SHA-256 mismatch: {path}")


def toolchain(work: Path, package: Path):
    git_exe = shutil.which("git.exe")
    if not git_exe:
        raise SystemExit("Install Git for Windows and add git.exe to PATH")
    git = Path(git_exe).resolve().parents[1]
    bash = git / "usr/bin/bash.exe"
    if not bash.is_file():
        raise SystemExit("Install Git for Windows and add git.exe to PATH")
    verify(package, MAKE_HASH)
    subprocess.run(["tar.exe", "-xf", package, "-C", work, "usr/bin/make.exe"], check=True)
    env = compiler()
    env["PATH"] += os.pathsep + str(git / "usr/bin") + os.pathsep + str(work / "usr/bin")
    env.update(MSYSTEM="MSYS", LANG="C", LC_ALL="C", CHERE_INVOKING="1")
    return bash, env


def libraries(work: Path, package: Path, jobs: int):
    src = work / "ffmpeg-9.0"
    bash, env = toolchain(work, package)
    def run(*args):
        subprocess.run([bash, "--noprofile", "--norc", *args], cwd=src, env=env, check=True)
    # The Chinese-only MSVC toolset prints "Microsoft (R)" after the
    # target name. Match the product anywhere, retaining a pristine tarball.
    configure = src / "configure"
    original = configure.read_bytes()
    configure.write_bytes(original.replace(
        b"#!/bin/sh\n", b"#!/bin/sh\n# Hu Remote 2026-12-28: support localized MSVC banners.\n", 1
    ).replace(
        b"^Microsoft", b"Microsoft").replace(
        b"if $_cc -nologo- 2>&1 | grep -q Linker; then",
        b'if test "$_cc" = "./compat/windows/mslink" || $_cc -nologo- 2>&1 | grep -q Linker; then'))
    # MSVC expands __FILE__ in included source files into absolute paths.
    # Retain filenames and exact assertion line numbers without leaking the
    # operator's temporary directory into the distributed DLL.
    changes = {"configure": original}
    for name in ("libavcodec/bytestream.h", "libavcodec/aacsbr_template.c"):
        source = src / name
        changes[name] = source.read_bytes()
        prefix = f'/* Hu Remote 2026-12-28: relative diagnostics. */\n#line 1 "{name}"\n'
        source.write_bytes(prefix.encode() + changes[name])
    with (work / "ffmpeg-changes.diff").open("wb") as out:
        for name, before in changes.items():
            out.writelines(difflib.diff_bytes(
                difflib.unified_diff, before.splitlines(True), (src / name).read_bytes().splitlines(True),
                f"a/{name}".encode(), f"b/{name}".encode()))
    run("./configure", *FLAGS)
    run("-c", f"make -r -j{jobs} libavcodec/avcodec.lib libavutil/avutil.lib")
    return src, env


def link(src: Path, env: dict[str, str]):
    config = (src / "config.h").read_bytes()
    for token in (b'#define FFMPEG_LICENSE "LGPL version 2.1 or later"',
                  b"#define CONFIG_GPL 0", b"#define CONFIG_NONFREE 0",
                  b"#define CONFIG_VERSION3 0", b"#define CONFIG_NETWORK 0"):
        if token not in config:
            raise ValueError(f"Unexpected FFmpeg build, missing {token}")
    components = (src / "config_components.h").read_text(encoding="utf-8")
    enabled = [line.split()[1] for line in components.splitlines() if line.endswith("_DECODER 1")]
    if enabled != ["CONFIG_AAC_DECODER"]:
        raise ValueError(f"Unexpected FFmpeg decoders: {enabled}")
    cl = Path(env["VCTOOLSINSTALLDIR"]) / "bin/Hostx64/x64/cl.exe"
    shutil.copyfile(SUPPORT / "decoder.c", src / "decoder.c")
    subprocess.run([
        cl, "/nologo", "/utf-8", "/std:c17", "/LD", "/MT", "/O2", "/Gy", "/Brepro",
        "/I.", "/Icompat/stdbit", "/Icompat/atomics/win32", "decoder.c",
        "libavcodec/avcodec.lib", "libavutil/avutil.lib", "ole32.lib", "user32.lib",
        "bcrypt.lib", "/link", f"/OUT:{NAME}", "/INCREMENTAL:NO", "/Brepro",
        "/OPT:REF", "/OPT:ICF", "/DYNAMICBASE", "/NXCOMPAT"
    ], cwd=src, env=env, check=True)
    library = src / NAME
    if str(src.parent).encode() in library.read_bytes():
        raise ValueError("Native decoder embeds an absolute build path")
    return library


def package_sources(output: Path, archive: Path, src: Path):
    sources = output / "hu-avcodec-aac-source"
    files = {
        archive: ARCHIVE,
        src / "COPYING.LGPLv2.1": "COPYING.LGPLv2.1",
        src / "LICENSE.md": "LICENSE.md",
        src.parent / "ffmpeg-changes.diff": "ffmpeg-changes.diff",
        SUPPORT / "NOTICE.txt": "build_native_audio/NOTICE.txt",
        SUPPORT / "decoder.c": "build_native_audio/decoder.c",
        Path(__file__): "build_native_audio.py",
    }
    for source, relative in files.items():
        target = sources / relative
        target.parent.mkdir(exist_ok=True, parents=True)
        if source.resolve() != target.resolve():
            shutil.copyfile(source, target)


def build(args):
    archive = HERE / ARCHIVE
    if not archive.is_file():
        archive = ROOT / "vendor/viewer/ard/hp/vendor/libav/sources" / ARCHIVE
    archive = args.source.resolve() if args.source else archive
    if not args.source:
        verify(archive, SOURCE_HASH)
    output = args.output.resolve()
    with tempfile.TemporaryDirectory(prefix="hu-aac-") as tmp:
        work = Path(tmp)
        if args.make_package:
            package = args.make_package.resolve()
        else:
            package = work / MAKE_PACKAGE
            url = f"https://repo.msys2.org/msys/x86_64/{MAKE_PACKAGE}"
            print(f"Fetching pinned GNU Make build tool from {url}", flush=True)
            with urllib.request.urlopen(url, timeout=60) as response:
                package.write_bytes(response.read(2 << 20))
        with tarfile.open(archive, "r:xz") as tar:
            tar.extractall(work, filter="data")
        src, env = libraries(work, package, args.jobs)
        library = link(src, env)
        package_sources(output, archive, src)
        target = output / NAME
        shutil.copyfile(library, target)
        with target.open("rb") as stream:
            print(f"{target} SHA256={hashlib.file_digest(stream, 'sha256').hexdigest()}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True,
                        help="directory containing the x64 Hu Remote executable")
    parser.add_argument("--make-package", type=Path,
                        help=f"local copy of {MAKE_PACKAGE} for offline builds")
    parser.add_argument("--source", type=Path,
                        help="explicit replacement source tar.xz with an ffmpeg-9.0/ root")
    parser.add_argument("-j", "--jobs", type=int, default=4)
    options = parser.parse_args()
    if not 1 <= options.jobs <= 64:
        parser.error("jobs must be in [1, 64]")
    build(options)
