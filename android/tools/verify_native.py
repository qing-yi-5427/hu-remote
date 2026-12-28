"""Validate the self-contained Android preview and replaceable FFmpeg source package."""

import hashlib
import struct
import tarfile
from argparse import ArgumentParser
from pathlib import Path
from zipfile import ZIP_STORED, ZipFile

import build_aac as aac
import native_libraries
import notices
from native_libraries import MACHINES

FORBIDDEN = (b"Landroid/webkit/WebView;", b"Landroid/webkit/JavascriptInterface;",
             b"Landroidx/webkit/", b"evaluateJavascript", b"addJavascriptInterface",
             b"WebViewAssetLoader", b"noVNC")


def verify_sources(path):
    source = aac.checked(aac.ROOT / "vendor/viewer/ard/hp/vendor/libav/sources" / aac.ARCHIVE, aac.SOURCE_HASH)
    with ZipFile(path) as package, tarfile.open(source, "r:xz") as upstream:
        expected = {
            "build_aac.py": Path(aac.__file__),
            "build_native_audio.py": aac.HOST / "build_native_audio.py",
            "native_build.py": aac.HOST / "native_build.py",
            "decoder.c": aac.HOST / "build_native_audio/decoder.c",
            "hevc.c": aac.HERE / "hevc.c",
            "AAC-NOTICE.txt": aac.HERE / "AAC-NOTICE.txt",
            aac.ARCHIVE: source,
        }
        texts = {"COPYING.LGPLv2.1", "LICENSE.md"}
        if sorted(package.namelist()) != sorted(set(expected) | texts):
            raise ValueError("Unexpected source package members")
        for name, file in expected.items():
            if package.read(name) != file.read_bytes():
                raise ValueError(f"Stale source package member: {name}")
        for name in texts:
            if package.read(name) != upstream.extractfile(f"ffmpeg-9.0/{name}").read():
                raise ValueError(f"Unexpected license: {name}")


def verify_elf(data, abi):
    """Inspect every LOAD segment in the final APK for Android's 16 KiB page size."""
    bits, machine = MACHINES[abi]
    if (data[:6] != b"\x7fELF" + bytes([bits, 1]) or struct.unpack_from("<HH", data, 16) != (3, machine)):
        raise ValueError(f"Wrong ELF architecture or file type for {abi}")
    long = bits == 2
    start = struct.unpack_from("<Q" if long else "<I", data, 32 if long else 28)[0]
    length, count = struct.unpack_from("<HH", data, 54 if long else 42)
    if length != (56 if long else 32) or start + length * count > len(data):
        raise ValueError("Invalid program header table")
    found = False
    for i in range(count):
        offset = start + length * i
        if struct.unpack_from("<I", data, offset)[0] != 1:
            continue
        found = True
        file, address = struct.unpack_from("<QQ" if long else "<II", data, offset + (8 if long else 4))
        align = struct.unpack_from("<Q" if long else "<I", data, offset + (48 if long else 28))[0]
        if align < 16384 or (address - file) % 16384:
            raise ValueError(f"Incompatible {abi} LOAD segment alignment: {align}")
    if not found:
        raise ValueError("Expected at least one LOAD segment")


def verify_preview(path):
    with ZipFile(path) as apk, path.open("rb") as stream:
        expected = native_libraries.LIBRARIES
        if sorted(n for n in apk.namelist() if n.startswith("lib/")) != expected:
            raise ValueError("Unexpected native libraries")
        dex = [name for name in apk.namelist() if name.endswith(".dex")]
        if not dex:
            raise ValueError("No DEX files")
        for name in dex:
            data = apk.read(name)
            for word in FORBIDDEN:
                if word in data:
                    raise ValueError(f"Browser dependency {word!r} in {name}")
        for name in expected:
            info = apk.getinfo(name)
            stream.seek(info.header_offset + 26)
            filename_len, extra = struct.unpack("<HH", stream.read(4))
            if info.compress_type != ZIP_STORED or (info.header_offset + 30 + filename_len + extra) % 16384:
                raise ValueError(f"APK entry is not 16 KiB aligned: {name}")
            data = apk.read(name)
            verify_elf(data, name.split("/")[1])
            if name.endswith("/libhuaac.so"):
                for symbol in aac.EXPORTS:
                    if symbol.encode() + b"\0" not in data:
                        raise ValueError(f"Missing versioned adapter export {symbol} in {name}")
            print(f"{name}  {hashlib.sha256(data).hexdigest()}")


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("sources", type=Path)
    parser.add_argument("--libraries", type=Path, help="Check against the actual generated JNI objects")
    parser.add_argument("--also", type=Path, action="append", default=[], help="Verify additional QA APKs")
    args = parser.parse_args()
    if args.also and not args.libraries:
        parser.error("--also needs --libraries")
    data = notices.build(native=True)
    if notices.read(notices.APP / "src/native/assets/notices.txt") != data:
        raise ValueError("Native notices are stale")
    notices.check_apk(args.apk, data, native=True)
    verify_sources(args.sources)
    verify_preview(args.apk)
    if args.libraries:
        reference = native_libraries.generated(args.libraries)
        for apk in [args.apk, *args.also]:
            native_libraries.verify(apk, reference)
            print(f"Verified {apk.name} against generated JNI libraries.")
    print("Verified offline notices, FFmpeg sources, DEX, assets, 3 ABIs and 16 KiB alignment.")


if __name__ == "__main__":
    main()
