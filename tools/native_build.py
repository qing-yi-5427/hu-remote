"""Compile redistributable Rust binaries without local source paths."""
from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys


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
