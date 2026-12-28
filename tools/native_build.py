"""Compile redistributable Rust binaries without local source paths."""
from __future__ import annotations

import hashlib
import io
import json
import os
import subprocess
import sys
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def release_environment(workspace: Path, *extra: str) -> dict[str, str]:
    env = os.environ.copy()
    # Cargo uses unit separators so a checkout, user name or SDK path can
    # contain spaces. Preserve the caller's flags in Cargo's precedence order.
    if "CARGO_ENCODED_RUSTFLAGS" in env:
        flags = env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
    else:
        flags = env.get("RUSTFLAGS", "").split()
    flags = [item for item in flags if item] + list(extra)
    mappings = {
        Path.home(): "/local",
        workspace / (env.get("CARGO_HOME") or Path.home() / ".cargo"): "/cargo",
        ROOT: "/hu",
        workspace / (env.get("CARGO_TARGET_DIR") or "target"): "/build",
    }
    # rustc uses the last matching prefix. Prefer the most specific one.
    for path, name in sorted(mappings.items(), key=lambda pair: len(pair[0].parts)):
        if path.parent != path:
            flags.append(f"--remap-path-prefix={path.resolve()}={name}")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    return env


def check_paths(binary: Path) -> None:
    data = binary.read_bytes()
    for root in (Path.home(), ROOT):
        if root.parent == root:
            continue
        for name in {str(root), root.as_posix()}:
            if any(name.encode(encoding) in data for encoding in ("utf-8", "utf-16le")):
                raise RuntimeError(f"{binary.name} contains a local build path")


# Upstream portable archive, cross-checked against Scoop's win64 manifest.
# https://github.com/ScoopInstaller/Main/blob/master/bucket/nasm.json
_NASM_VERSION = "3.02"
_NASM_ZIP = f"nasm-{_NASM_VERSION}-win64.zip"
_NASM_URL = f"https://www.nasm.us/pub/nasm/releasebuilds/{_NASM_VERSION}/win64/{_NASM_ZIP}"
_NASM_SHA256 = "161d0bfaff53c2f9e9f3e69fd0672323ebabafd1268976a5cec11be92a19aee7"


def _cache_verified(path: Path, data: bytes) -> None:
    # Never overwrite an unrecognized file, even if the resource was
    # downloaded successfully. Simultaneous writers must agree byte-for-byte.
    try:
        with path.open("xb") as file:
            file.write(data)
    except FileExistsError:
        if path.is_symlink() or not path.is_file() or path.read_bytes() != data:
            raise ValueError(f"Unexpected NASM cache entry: {path.name}")


def windows_nasm_environment(
    env: dict[str, str], cache: Path, archive: Path | None = None,
) -> dict[str, str]:
    """Pin NASM for one Windows x64 build, without modifying the global PATH."""
    if "OPENH264_NO_ASM" in env:
        raise RuntimeError("OPENH264_NO_ASM disables the requested SIMD build")
    cache = cache.resolve()
    cache.mkdir(parents=True, exist_ok=True)
    package = archive or cache / _NASM_ZIP
    if archive is None and not package.is_file():
        with urllib.request.urlopen(_NASM_URL, timeout=30) as response:
            content = response.read(16 << 20)
    else:
        content = package.read_bytes()
    if hashlib.sha256(content).hexdigest() != _NASM_SHA256:
        raise ValueError(f"SHA-256 mismatch for {_NASM_ZIP}")
    # Read only the known executable from a verified archive. Never trust an
    # extracted cache entry independently of its corresponding archive.
    with zipfile.ZipFile(io.BytesIO(content)) as bundle:
        executable = bundle.read(f"nasm-{_NASM_VERSION}/nasm.exe")
    if archive is None:
        _cache_verified(package, content)
    binary = cache / f"nasm-{_NASM_VERSION}.exe"
    _cache_verified(binary, executable)
    version = subprocess.check_output([binary, "-v"], text=True).split()
    if version[:3] != ["NASM", "version", _NASM_VERSION]:
        raise RuntimeError("Unexpected NASM executable version")
    # nasm-rs accepts an absolute executable path directly.
    return {**env, "NASM": str(binary)}


def _coff_symbols(path: Path) -> set[bytes]:
    """Defined symbols from the first linker member of an MSVC library."""
    data = path.read_bytes()
    if data[:8] != b"!<arch>\n" or data[8:24].strip() != b"/" or data[66:68] != b"`\n":
        raise ValueError(f"Invalid MSVC archive: {path}")
    size = int(data[56:66])
    count = int.from_bytes(data[68:72], "big")
    start, end = 72 + count * 4, 68 + size
    if not count or not start < end <= len(data):
        raise ValueError(f"Invalid MSVC linker table: {path}")
    symbols = data[start:end].split(b"\0")
    if len(symbols) < count + 1:
        raise ValueError(f"Truncated MSVC linker table: {path}")
    return set(symbols[:count])


def verify_windows_openh264(out_dir: Path, *, enabled: bool = True) -> None:
    """Check Cargo's static libraries against the requested assembly mode."""
    for name, required in (
        ("common", {b"WelsCPUId", b"DeblockLumaLt4V_ssse3"}),
        ("decoder", {b"WelsBlockZero16x16_sse2", b"WelsDecoderI4x4LumaPredH_sse2"}),
    ):
        path = out_dir / f"openh264_{name}.lib"
        defined = _coff_symbols(path)
        if not enabled:
            if defined & required:
                raise RuntimeError(f"OpenH264 baseline contains assembly in {path}")
            continue
        missing = required - defined
        if missing:
            raise RuntimeError(
                f"OpenH264 SIMD is missing in {path} ({sorted(missing)}). "
                "Build with NASM in a fresh CARGO_TARGET_DIR."
            )


def windows_openh264_output(message: dict) -> Path | None:
    if message["reason"] == "build-script-executed":
        package = message["package_id"]
        if "#openh264-sys2@" in package or package.startswith("openh264-sys2 "):
            return Path(message["out_dir"])
    return None


def windows_cargo_build(command: list[str], *, cwd: Path, env: dict[str, str]) -> None:
    """Verify the exact OpenH264 artifacts Cargo selected, even on a cache hit."""
    outputs = set()
    args = [*command, "--message-format=json-render-diagnostics"]
    with subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE) as proc:
        for line in proc.stdout:
            output = windows_openh264_output(json.loads(line))
            if output is not None:
                outputs.add(output)
    if proc.returncode:
        raise subprocess.CalledProcessError(proc.returncode, args)
    if not outputs:
        raise RuntimeError("Cargo did not report an OpenH264 build output")
    for output in outputs:
        verify_windows_openh264(output)


if __name__ == "__main__":
    # The Android relay has its own Cargo workspace and needs platform flags
    # even if the caller already set CARGO_ENCODED_RUSTFLAGS.
    relay = ROOT / "android" / "relay"
    env = release_environment(relay, "--cfg", "aes_armv8", "-C", "link-arg=-Wl,-z,max-page-size=16384")
    subprocess.run(["cargo", "ndk", *sys.argv[1:]], cwd=relay, env=env, check=True)
    # cargo-ndk resolves relative output directories from the relay workspace.
    output = relay / sys.argv[sys.argv.index("-o") + 1]
    for index, arg in enumerate(sys.argv):
        if arg == "-t":
            check_paths(output / sys.argv[index + 1] / "libhurelay.so")
