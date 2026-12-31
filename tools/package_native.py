"""Build a local x64 native preview or stable EXE with matching sources.

Requires an x64 MSVC Windows host and pefile. The stable update manifest is
written to a fresh delivery directory. Publishing is a separate step.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import tempfile
import zipfile
from pathlib import Path, PurePosixPath
from types import SimpleNamespace

import build_native_audio as audio
import native_build as native
import native_licenses as licenses

ROOT = Path(__file__).resolve().parents[1]
EXE = "hu-remote.exe"
DLL = audio.NAME
SRC = "Hu-Remote-native-source.zip"
BIN = "Hu-Remote-native-Windows-x64.zip"
MODULE_SRC = "hu-avcodec-aac-source.zip"
MANIFEST = "native-source-files.txt"
NOTICES = "crates/ard-desktop/licenses"
RUNTIME = {
    EXE,
    DLL,
    MODULE_SRC,
    "README.md",
    "build-info.json",
    "licenses/catalog.json",
    "licenses/overview.json",
    "licenses/MPL-2.0.txt",
}
SOURCE_DIRS = {"crates", "vendor", "tools", "qa", "android", "docs", ".cargo"}
SOURCE_FILES = {
    ".gitignore",
    "Cargo.lock",
    "Cargo.toml",
    "README.md",
    "WINDOWS.md",
    "update.json",
    "build.ps1",
}
PRIVATE = {
    ".pyc", ".p12", ".pfx", ".key", ".pem", ".jks", ".keystore", ".dpapi", ".env",
    ".dmp", ".log", ".db", ".bak", ".tmp", ".apk", ".dll", ".exe", ".pdb",
}
EXCLUDE = {
    ".git",
    ".gradle",
    ".kotlin",
    ".idea",
    "build",
    ".qa",
    ".work",
    "target",
    "node_modules",
    "__pycache__",
    "local.properties",
    "key.properties",
}
FORBIDDEN_MODULES = (
    "webview2",
    "msedge",
    "node.dll",
    "libcef",
    "javascriptcore",
    "jscript",
    "v8.dll",
)
FORBIDDEN_BYTES = (
    b"CreateCoreWebView2Environment",
    b"WebView2Loader.dll",
    b"msedgewebview2.exe",
    b"libav-6.10.9.0-ard-aac.wasm.mjs",
    b"noVNC/core/rfb.js",
    b"<!DOCTYPE html>",
    b"HU_QA_",
    b"PERCHDESK_QA_",
)


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def digest(path: Path) -> str:
    with path.open("rb") as fp:
        return hashlib.file_digest(fp, "sha256").hexdigest()


def source_paths() -> list[str]:
    # Never recurse into arbitrary developer directories. A source bundle
    # carries its own explicit file list, allowing rebuilds without Git.
    if (ROOT / ".git").exists():
        raw = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT)
        names = raw.decode("utf-8").strip("\0").split("\0")
        new = subprocess.check_output(
            [
                "git",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                "crates",
                "tools",
                "vendor",
                "android",
            ],
            cwd=ROOT,
        )
        if new:
            raise ValueError("Untracked build inputs. Include them in Git before packaging.")
    else:
        names = (ROOT / MANIFEST).read_text(encoding="utf-8").splitlines()
    paths = source_names(names)
    for name in paths:
        file = ROOT.joinpath(*PurePosixPath(name).parts)
        if not file.is_file() or file.is_symlink() or file.resolve() != file:
            raise ValueError(f"Expected regular source file {name}")
    return paths


def source_names(names: list[str]) -> list[str]:
    if not SOURCE_FILES.issubset(names) or "tools/package_native.py" not in names:
        raise ValueError("Missing native source inputs")
    seen = set()
    for name in names:
        path = PurePosixPath(name)
        if (
            not path.parts
            or name != path.as_posix()
            or "\\" in name
            or ":" in name
            or any(ord(x) < 32 for x in name)
            or ".." in path.parts
            or (path.parts[0] not in SOURCE_DIRS and name not in SOURCE_FILES)
            or any(part.lower() in EXCLUDE or part.startswith(".env") for part in path.parts)
            or path.suffix.lower() in PRIVATE
            or name.casefold() in seen
        ):
            raise ValueError("Unsafe or unexpected file in the native source set")
        seen.add(name.casefold())
    return sorted(names)


def source_entries(paths: list[str]) -> dict[str, bytes | Path]:
    """Ship the same explicit, rebuildable source set for either Windows client."""
    entries: dict[str, bytes | Path] = {name: ROOT / name for name in paths}
    entries[MANIFEST] = ("\n".join(paths) + "\n").encode()
    return entries


def blob(value: bytes | Path) -> bytes:
    return value if isinstance(value, bytes) else value.read_bytes()


def archive(destination: Path, entries: dict[str, bytes | Path]) -> None:
    with zipfile.ZipFile(destination, "x") as output:
        for name, value in sorted(entries.items()):
            entry = zipfile.ZipInfo(name)
            entry.create_system = 3
            entry.external_attr = (
                0o100755 if name.endswith((".sh", "/gradlew")) else 0o100644
            ) << 16
            compressed = not name.endswith((".xz", ".png", ".zip", ".jar"))
            output.writestr(
                entry,
                blob(value),
                compress_type=zipfile.ZIP_DEFLATED if compressed else zipfile.ZIP_STORED,
                compresslevel=6 if compressed else None,
            )
    with zipfile.ZipFile(destination) as output:
        if set(output.namelist()) != set(entries) or output.testzip() is not None:
            raise ValueError("Invalid archive")
        for name, value in entries.items():
            if output.read(name) != blob(value):
                raise ValueError(f"Changed content in {name}")


def library_names(hevc: bool) -> set[str]:
    names = {
        "COPYING.LGPLv2.1",
        "LICENSE.md",
        "ffmpeg-changes.diff",
        audio.ARCHIVE,
        "build_native_audio/NOTICE.txt",
        "build_native_audio/decoder.c",
        "build_native_audio.py",
    }
    if hevc:
        names.update(
            {"build_native_audio/NOTICE-HEVC.txt", "build_native_audio/hevc.c", "native_build.py"}
        )
    return names


def adapters(hevc: bool) -> dict[str, str]:
    return {
        name: "android/tools/hevc.c" if name.endswith("/hevc.c") else "tools/" + name
        for name in library_names(hevc)
        if name.endswith((".py", ".c", "NOTICE.txt", "NOTICE-HEVC.txt"))
    }


def library_files(base: Path, hevc: bool) -> dict[str, Path]:
    files = {name: base / name for name in library_names(hevc)}
    if any(not f.is_file() or not f.stat().st_size or f.is_symlink() for f in files.values()):
        raise ValueError("Incomplete library source")
    if digest(files[audio.ARCHIVE]) != audio.SOURCE_HASH:
        raise ValueError("Unexpected library source archive")
    for name, source in adapters(hevc).items():
        if digest(files[name]) != digest(ROOT / source):
            raise ValueError(f"Adapter or build recipe mismatch for {name}")
    return files


def pe_report(binary: Path, hevc: bool) -> dict:
    import pefile

    native.check_paths(binary)
    data = binary.read_bytes()
    for token in FORBIDDEN_BYTES:
        if token in data or token.decode().encode("utf-16-le") in data:
            raise ValueError(f"Unexpected runtime marker in {binary.name}: {token!r}")
    with pefile.PE(data=data, fast_load=True) as pe:
        if pe.FILE_HEADER.Machine != 0x8664 or pe.OPTIONAL_HEADER.Magic != 0x20B:
            raise ValueError(f"{binary.name} is not AMD64 PE32+")
        pe.parse_data_directories(
            directories=[
                pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_" + k]
                for k in ("IMPORT", "DELAY_IMPORT", "EXPORT")
            ]
        )
        imports = sorted(
            {
                item.dll.decode("ascii").lower()
                for attr in ("DIRECTORY_ENTRY_IMPORT", "DIRECTORY_ENTRY_DELAY_IMPORT")
                for item in getattr(pe, attr, [])
            }
        )
        if not imports or any(x in name for x in FORBIDDEN_MODULES for name in imports):
            raise ValueError("Invalid runtime imports")
        if binary.name == DLL:
            expected = {f"hu_aac_{fn}_v1" for fn in ("open", "decode", "close")}
            if hevc:
                expected |= {f"hu_hevc_{fn}_v1" for fn in ("open", "decode", "close")}
            exports = {s.name.decode() for s in pe.DIRECTORY_ENTRY_EXPORT.symbols if s.name}
            if exports != expected:
                raise ValueError(f"Wrong decoder ABI {sorted(exports)}")
    return {"sha256": sha(data), "bytes": len(data), "imports": imports}


def update_manifest(exe: Path, version: str) -> bytes:
    data = {"version": version, "size": exe.stat().st_size, "sha256": digest(exe)}
    return (json.dumps(data, indent=2) + "\n").encode()


def rust_binary(args, nasm: Path, decoder: Path) -> Path:
    target = ROOT / "target/native-x64"
    env = native.release_environment(ROOT, f"--remap-path-prefix={target}=/build")
    env["CARGO_TARGET_DIR"] = str(target)
    for key in ("HU_NATIVE_PREVIEW_NUMBER", "HU_BUNDLED_CODEC", "HU_CODEC_DIGEST"):
        env.pop(key, None)
    if args.stable:
        env["HU_BUNDLED_CODEC"] = str(decoder)
        env["HU_CODEC_DIGEST"] = digest(decoder)
    if args.preview_number is not None:
        env["HU_NATIVE_PREVIEW_NUMBER"] = str(args.preview_number)
    env = native.windows_nasm_environment(env, target / "nasm", nasm)
    native.windows_cargo_build(
        [
            "cargo",
            "build",
            "--release",
            "--offline",
            "--locked",
            "-p",
            "ard-desktop",
            "--bin",
            "hu-remote",
            "--no-default-features",
            "--target",
            licenses.TARGET,
            "--jobs",
            str(args.jobs),
        ],
        cwd=ROOT,
        env=env,
    )
    return target / licenses.TARGET / "release" / EXE


def build(args):
    out = args.output_dir.resolve()
    if out.exists():
        raise FileExistsError("Choose a new output directory for this package")
    version = subprocess.check_output(["rustc", "-vV"], cwd=ROOT, text=True)
    if f"host: {licenses.TARGET}" not in version:
        raise RuntimeError("Use the x64 Windows MSVC toolchain")
    if not args.offline:
        subprocess.run(
            ["cargo", "fetch", "--locked", "--target", licenses.TARGET], cwd=ROOT, check=True
        )
    if args.offline and (not args.make_package or not args.nasm_package):
        raise ValueError("Offline builds require both --make-package and --nasm-package")
    packages = licenses.verify_or_write(check=True)
    app = next(p for p in packages if p["name"] == "ard-desktop")
    paths = source_paths()
    original = {name: digest(ROOT / name) for name in paths}
    nasm = args.nasm_package
    if nasm is None:
        cache = ROOT / "target/native-x64/nasm"
        native.windows_nasm_environment({}, cache)
        nasm = cache / native._NASM_ZIP
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".hu-native-", dir=out.parent) as staging:
        tmp = Path(staging).resolve()
        if tmp.parent != out.parent or not tmp.name.startswith(".hu-native-"):
            raise ValueError("Unexpected build staging directory")
        package = tmp / "package"
        package.mkdir()
        portable = package / "Windows-x64"
        portable.mkdir()
        audio.build(
            SimpleNamespace(
                output=tmp,
                source=None,
                hevc=args.hevc,
                make_package=args.make_package,
                nasm_package=nasm if args.hevc else None,
                jobs=args.jobs,
            )
        )
        executable = rust_binary(args, nasm, tmp / DLL)
        artifacts = {EXE: executable, DLL: tmp / DLL}
        for name, path in artifacts.items():
            (portable / name).write_bytes(path.read_bytes())
        info = {name: pe_report(portable / name, args.hevc) for name in artifacts}
        archive(portable / MODULE_SRC, library_files(tmp / "hu-avcodec-aac-source", args.hevc))
        if source_paths() != paths or any(
            digest(ROOT / name) != checksum for name, checksum in original.items()
        ):
            raise ValueError("Build inputs changed. Rebuild with a stable checkout.")
        entries = source_entries(paths)
        outputs = [package / BIN, package / SRC]
        if args.stable:
            update = package / "update.json"
            update.write_bytes(update_manifest(portable / EXE, app["version"]))
            entries["update.json"] = update
            original["update.json"] = digest(update)
            outputs.append(update)
        archive(package / SRC, entries)
        with zipfile.ZipFile(package / SRC) as zipped:
            if any(sha(zipped.read(name)) != d for name, d in original.items()):
                raise ValueError("Build source mismatch")
        (portable / "licenses").mkdir()
        for name in ("catalog.json", "overview.json"):
            (portable / "licenses" / name).write_bytes((ROOT / NOTICES / name).read_bytes())
        (portable / "licenses/MPL-2.0.txt").write_bytes(
            (ROOT / "vendor/viewer/LICENSE").read_bytes()
        )
        (portable / "README.md").write_bytes(
            (ROOT / "docs/native/windows-portable.md").read_bytes()
        )
        meta = {
            "application": "Hu Remote",
            "channel": "native-stable" if args.stable else "native-development",
            "version": app["version"],
            "preview_number": args.preview_number,
            "target": licenses.TARGET,
            "rustc": version.splitlines()[0],
            "profile": "release",
            "cargo_features": [],
            "native_aac": True,
            "hevc_compatibility_dll": args.hevc,
            "third_party_packages": [[p["name"], p["version"]] for p in packages if p["source"]],
            "files": info,
            "sha256": {
                SRC: digest(package / SRC),
                MODULE_SRC: digest(portable / MODULE_SRC),
                "Cargo.lock": original["Cargo.lock"],
                "licenses/catalog.json": original[NOTICES + "/catalog.json"],
            },
        }
        (portable / "build-info.json").write_text(
            json.dumps(meta, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n"
        )
        archive(package / BIN, {p: portable / p for p in RUNTIME})
        sums = "".join(
            f"{digest(p)}  {p.relative_to(package).as_posix()}\n"
            for p in sorted([*outputs, *[portable / x for x in RUNTIME]])
        )
        (package / "SHA256SUMS.txt").write_text(sums, encoding="utf-8", newline="\n")
        verify(package)
        if out.exists() or package.resolve().parent != tmp:
            raise FileExistsError("Cannot publish to the chosen local directory")
        package.rename(out)
    print(f"Verified Windows package in {out}")


def source_inventory(src: zipfile.ZipFile, dll: zipfile.ZipFile, hevc: bool):
    """Check both sets directly from an existing delivery, without a checkout."""
    if src.namelist().count(MANIFEST) != 1:
        raise ValueError("Missing or repeated source manifest")
    listed = source_names(src.read(MANIFEST).decode("utf-8").splitlines())
    if sorted(src.namelist()) != sorted([*listed, MANIFEST]):
        raise ValueError("Source entries differ from the rebuild manifest")
    if sorted(dll.namelist()) != sorted(library_names(hevc)) or any(
        entry.file_size == 0 for entry in dll.infolist()
    ):
        raise ValueError("Incomplete or unexpected decoder source entries")
    for name, other in adapters(hevc).items():
        if other not in listed or dll.read(name) != src.read(other):
            raise ValueError("Unmatched decoder adapter, notice or build recipe")


def verify(directory: Path):
    portable = directory / "Windows-x64"
    info = json.loads((portable / "build-info.json").read_text(encoding="utf-8"))
    number = info.get("preview_number")
    if number is not None and (type(number) is not int or not 1 <= number <= 999_999):
        raise ValueError("Invalid preview number")
    if (
        info["channel"] not in {"native-development", "native-stable"}
        or info["target"] != licenses.TARGET
        or info["profile"] != "release"
        or info["cargo_features"] != []
        or info["native_aac"] is not True
        or type(info["hevc_compatibility_dll"]) is not bool
    ):
        raise ValueError("Unexpected native build profile")
    sums = (directory / "SHA256SUMS.txt").read_text(encoding="utf-8").splitlines()
    expected = [directory / BIN, directory / SRC, *[portable / n for n in RUNTIME]]
    stable = info["channel"] == "native-stable"
    if stable:
        update = directory / "update.json"
        if number is not None or not info["hevc_compatibility_dll"]:
            raise ValueError("Invalid stable channel")
        if update.read_bytes() != update_manifest(portable / EXE, info["version"]):
            raise ValueError("Invalid single-file update")
        if (portable / DLL).read_bytes() not in (portable / EXE).read_bytes():
            raise ValueError("Single-file update missing its verified decoder")
        expected.append(update)
    if sums != [f"{digest(p)}  {p.relative_to(directory).as_posix()}" for p in sorted(expected)]:
        raise ValueError("Hash inventory mismatch")
    if {p.relative_to(portable).as_posix() for p in portable.rglob("*") if p.is_file()} != RUNTIME:
        raise ValueError("Unexpected files in the extracted runtime")
    for name in (EXE, DLL):
        if info["files"][name] != pe_report(portable / name, info["hevc_compatibility_dll"]):
            raise ValueError(f"PE report mismatch for {name}")
    if info["sha256"][SRC] != digest(directory / SRC) or info["sha256"][MODULE_SRC] != digest(
        portable / MODULE_SRC
    ):
        raise ValueError("Source archive hash mismatch")
    with zipfile.ZipFile(directory / BIN) as binary:
        if set(binary.namelist()) != RUNTIME or len(binary.namelist()) != len(RUNTIME):
            raise ValueError("Unexpected runtime archive entries")
        if any(binary.read(name) != (portable / name).read_bytes() for name in RUNTIME):
            raise ValueError("Runtime archive differs from the portable folder")
    with zipfile.ZipFile(directory / SRC) as src, zipfile.ZipFile(portable / MODULE_SRC) as dll:
        if src.testzip() or dll.testzip():
            raise ValueError("Invalid source package")
        source_inventory(src, dll, info["hevc_compatibility_dll"])
        if stable and src.read("update.json") != update.read_bytes():
            raise ValueError("Source update manifest does not describe the packaged executable")
        if sha(src.read("Cargo.lock")) != info["sha256"]["Cargo.lock"]:
            raise ValueError("Unmatched Cargo.lock")
        for relative, name in (
            ("licenses/catalog.json", NOTICES + "/catalog.json"),
            ("licenses/overview.json", NOTICES + "/overview.json"),
            ("licenses/MPL-2.0.txt", "vendor/viewer/LICENSE"),
            ("README.md", "docs/native/windows-portable.md"),
        ):
            if src.read(name) != (portable / relative).read_bytes():
                raise ValueError(f"Unmatched portable notice {relative}")
        if digest(portable / "licenses/catalog.json") != info["sha256"]["licenses/catalog.json"]:
            raise ValueError("Unmatched license catalog hash")
        if sha(dll.read(audio.ARCHIVE)) != audio.SOURCE_HASH or not dll.read("COPYING.LGPLv2.1"):
            raise ValueError("Invalid FFmpeg archive or license")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, default=ROOT / "dist/native/windows-x64")
    parser.add_argument(
        "--verify", type=Path, help="check an existing delivery without building"
    )
    parser.add_argument("--make-package", type=Path)
    parser.add_argument("--nasm-package", type=Path)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument(
        "--hevc", action="store_true", help="include the optional HEVC compatibility decoder"
    )
    parser.add_argument("--stable", action="store_true", help="bundle replaceable codecs for EXE updates")
    parser.add_argument("--preview-number", type=int, help="show a numbered development build in the app")
    parser.add_argument("-j", "--jobs", type=int, default=4)
    options = parser.parse_args()
    if options.stable:
        if options.preview_number is not None:
            parser.error("--stable and --preview-number are mutually exclusive")
        options.hevc = True
    if options.preview_number is not None and not 1 <= options.preview_number <= 999_999:
        parser.error("preview number must be in [1,999999]")
    if not 1 <= options.jobs <= 64:
        parser.error("jobs must be in [1,64]")
    if options.verify:
        verify(options.verify.resolve(strict=True))
        print("Verified native Windows x64 artifacts")
    else:
        build(options)
