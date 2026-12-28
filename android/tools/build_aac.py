"""Build replaceable Android AAC-ELD and HEVC 4:4:4 decoders from FFmpeg.

No upstream FFmpeg edits. The source archive is shared with the desktop
adapter and the exact inputs are copied into a source-only companion zip.
"""
import argparse
import hashlib
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
ARCHIVE = "ffmpeg-9.0.tar.xz"
SOURCE_HASH = "7f607a00dd0d28a729d5a4811205812eef01cf6ef6155025febb6f36a9062d52"
MAKE_PACKAGE = "make-4.4.1-3-x86_64.pkg.tar.zst"
MAKE_HASH = "af0bdba17f06fe037f0194069adaa31a8fe45f1a11381501896aea1fae37bd5d"
ABI = {
    "x86_64": ("x86_64", "x86_64"),
    "arm64-v8a": ("aarch64", "aarch64"),
    "armeabi-v7a": ("arm", "armv7a"),
}
NAME = "libhuaac.so"
HOST = HERE if (HERE / "build_native_audio.py").is_file() else ROOT / "tools"
FLAGS = (
    "--target-os=android", "--enable-cross-compile", "--enable-pic",
    "--disable-everything", "--disable-programs", "--disable-doc",
    "--disable-autodetect", "--disable-network", "--disable-avformat",
    "--disable-avdevice", "--disable-avfilter", "--disable-swscale",
    "--disable-swresample", "--disable-debug", "--disable-symver",
    "--disable-shared", "--enable-static", "--enable-decoder=aac", "--enable-decoder=hevc",
    "--disable-gpl", "--disable-nonfree", "--ar=llvm-ar", "--ranlib=llvm-ranlib",
    "--strip=llvm-strip", "--nm=llvm-nm", "--cc=clang", "--ld=clang",
)
EXPORTS = ("hu_aac_open_v1", "hu_aac_decode_v1", "hu_aac_close_v1",
           "hu_hevc_open_v1", "hu_hevc_decode_v1", "hu_hevc_close_v1")


def digest(file):
    with Path(file).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checked(path, expected):
    if digest(path) != expected:
        raise ValueError(f"Checksum mismatch for {path.name}")
    return path


def locate_ndk(directory):
    ndk = directory or os.environ.get("ANDROID_NDK_HOME") or os.environ.get("ANDROID_NDK_ROOT")
    if ndk:
        ndk = Path(ndk)
    else:
        sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
        base = Path(sdk) if sdk else Path(os.environ["LOCALAPPDATA"]) / "Android/Sdk"
        ndk = max((base / "ndk").iterdir(), key=lambda p: tuple(map(int, p.name.split("."))))
    host = {"Windows": "windows-x86_64", "Linux": "linux-x86_64", "Darwin": "darwin-x86_64"}
    tools = ndk.resolve() / "toolchains/llvm/prebuilt" / host[platform.system()] / "bin"
    if not tools.is_dir():
        raise SystemExit("Set ANDROID_NDK_HOME to an Android NDK r28+ directory")
    return tools


def toolchain(work, tools, package, offline, x86, nasm):
    if os.name == "nt":
        # The NDK clang runs FFmpeg's host-only C11 header checks against
        # the Windows SDK, separate from the actual Android target compiler.
        sys.path.insert(0, str(HOST))
        from build_native_audio import compiler
        env = compiler()
    else:
        env = os.environ.copy()
    env.update(LANG="C", LC_ALL="C", SOURCE_DATE_EPOCH="1767225600")
    parts = [str(tools)]
    bash = ["bash"]
    if os.name == "nt":
        git = shutil.which("git.exe")
        if not git:
            raise SystemExit("Install Git for Windows")
        usr = Path(git).resolve().parents[1] / "usr/bin"
        bash = [str(usr / "bash.exe"), "--noprofile", "--norc"]
        if not package:
            package = work / MAKE_PACKAGE
            if offline:
                raise SystemExit("Pass --make-package for an offline build on Windows")
            url = f"https://repo.msys2.org/msys/x86_64/{MAKE_PACKAGE}"
            with urllib.request.urlopen(url, timeout=60) as response:
                package.write_bytes(response.read(2 << 20))
        checked(package, MAKE_HASH)
        subprocess.run(["tar.exe", "-xf", package.resolve(), "-C", work, "usr/bin/make.exe"], check=True)
        env.update(MSYSTEM="MSYS", CHERE_INVOKING="1")
        if x86:
            # Reuse the same pinned, portable NASM as the Windows codec build.
            # Only this process gets a nasm.exe in the temporary tools folder.
            from native_build import windows_nasm_environment
            if nasm is None:
                cache = ROOT / "target/hp_media/nasm/nasm-3.02-win64.zip"
                if cache.is_file():
                    nasm = cache
                elif offline:
                    raise SystemExit("Pass --nasm-package for an offline x86_64 build on Windows")
            config = windows_nasm_environment(env, work / "nasm", nasm)
            shutil.copyfile(config["NASM"], work / "usr/bin/nasm.exe")
        parts.extend([str(work / "usr/bin"), str(usr)])
    env["PATH"] = os.pathsep.join(parts + [env["PATH"].replace('"', "")])
    return env, bash


def library(path, abi, decoder, output, env, bash, jobs):
    arch, triple = ABI[abi]
    target = f"--target={triple}-linux-android30" if arch != "arm" else "--target=armv7a-linux-androideabi30"
    cflags = f"{target} -ffunction-sections -fdata-sections -fvisibility=hidden -ffile-prefix-map=./=./"
    if arch == "arm":
        cflags += " -march=armv7-a -mfpu=neon -mfloat-abi=softfp"
    def run(*args):
        try:
            subprocess.run([*bash, *args], cwd=path, env=env, check=True)
        except subprocess.CalledProcessError:
            log = path / "ffbuild/config.log"
            if args[0] == "./configure" and log.is_file():
                print("\n".join(log.read_text("utf-8",errors="replace").splitlines()[-20:]))
            raise
    host = ["--host-cc=clang --target=x86_64-pc-windows-msvc"] if os.name == "nt" else []
    assembly = ["--enable-x86asm"] if arch == "x86_64" else []
    run("./configure", *host, *FLAGS, *assembly, f"--arch={arch}", f"--extra-cflags={cflags}",
        f"--extra-ldflags={target} -Wl,-z,max-page-size=16384", "--pkg-config=false")
    config = (path / "config.h").read_text(encoding="utf-8")
    if '#define FFMPEG_LICENSE "LGPL version 2.1 or later"' not in config:
        raise ValueError("Expected the LGPL 2.1+ configuration")
    if arch == "x86_64" and "#define HAVE_X86ASM 1" not in config:
        raise ValueError("Missing x86 SIMD routines")
    run("-c", f"make -r -j{jobs:d} libavcodec/libavcodec.a libavutil/libavutil.a")
    shutil.copyfile(decoder, path / "decoder.c")
    shutil.copyfile(HERE / "hevc.c", path / "hevc.c")
    subprocess.run([
        shutil.which("clang",path=env["PATH"]),target,"-shared","-O2","-fPIC","-fvisibility=hidden","-I.","decoder.c","hevc.c",
        "-Wl,--gc-sections,-z,max-page-size=16384,-z,relro,-z,now,--exclude-libs,ALL",
        f"-Wl,-soname,{NAME}","-Wl,--no-undefined","-Wl,--strip-all",
        "libavcodec/libavcodec.a","libavutil/libavutil.a","-lm","-o",NAME,
    ], cwd=path, env=env, check=True)
    symbols = subprocess.check_output([shutil.which("llvm-nm",path=env["PATH"]),"-D","--defined-only",NAME], cwd=path,
                                      env=env, text=True)
    if {row.split()[-1] for row in symbols.splitlines() if row.split()} != set(EXPORTS):
        raise ValueError("Unexpected symbols in the replacement library")
    dest = output / abi / NAME
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(path / NAME, dest)
    print(f"{abi} {NAME} SHA256={digest(dest)}", flush=True)


def package(output, source, decoder, path):
    output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for file, name in ((source, ARCHIVE), (decoder, "decoder.c"), (HERE / "hevc.c", "hevc.c"),
                           (HERE / "AAC-NOTICE.txt", "AAC-NOTICE.txt"),
                           (Path(__file__), "build_aac.py"), (HOST / "build_native_audio.py", "build_native_audio.py"),
                           (HOST / "native_build.py", "native_build.py"),
                           (path / "COPYING.LGPLv2.1", "COPYING.LGPLv2.1"),
                           (path / "LICENSE.md", "LICENSE.md")):
            archive.write(file, name, compress_type=zipfile.ZIP_STORED if file == source else zipfile.ZIP_DEFLATED)


def build(args):
    source = HERE / ARCHIVE
    if not source.is_file():
        source = ROOT / "vendor/viewer/ard/hp/vendor/libav/sources" / ARCHIVE
    source = args.source.resolve() if args.source else checked(source, SOURCE_HASH)
    decoder = HERE / "decoder.c"
    if not decoder.is_file():
        decoder = ROOT / "tools/build_native_audio/decoder.c"
    tools = locate_ndk(args.ndk)
    output = args.output.resolve()
    output.mkdir(exist_ok=True, parents=True)
    parent = args.work_parent or output.parent
    parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="hu-eld-", dir=parent) as tmp:
        work = Path(tmp).resolve()
        env, bash = toolchain(work, tools, args.make_package, args.offline,
                              "x86_64" in (args.abi or ABI), args.nasm_package)
        for index, abi in enumerate(args.abi or ABI):
            with tempfile.TemporaryDirectory(prefix=abi + "-",dir=work) as stage:
                with tarfile.open(source, "r:xz") as archive:
                    archive.extractall(stage, filter="data")
                path = Path(stage) / "ffmpeg-9.0"
                if args.sources_zip and not index:
                    package(args.sources_zip, source, decoder, path)
                library(path, abi, decoder, output, env, bash, args.jobs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--ndk", type=Path)
    parser.add_argument("--abi", choices=ABI, action="append")
    parser.add_argument("--make-package", type=Path)
    parser.add_argument("--nasm-package", type=Path, help="Pinned NASM 3.02 portable Windows archive")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--source", type=Path, help="Allow an explicitly supplied modified FFmpeg 9 archive")
    parser.add_argument("--sources-zip", type=Path)
    parser.add_argument("--work-parent", type=Path)
    parser.add_argument("--jobs", type=int, choices=range(1,33), default=min(8, os.cpu_count() or 4))
    build(parser.parse_args())


if __name__ == "__main__":
    main()
