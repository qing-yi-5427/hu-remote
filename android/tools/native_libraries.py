"""Match the exact packaged JNI objects in every Android build under test."""

import hashlib
from pathlib import Path
from zipfile import ZipFile

MACHINES = {"arm64-v8a": (2, 183), "armeabi-v7a": (1, 40), "x86_64": (2, 62)}
LIBRARIES = sorted(f"lib/{abi}/{name}" for abi in MACHINES for name in ("libhurelay.so", "libhuaac.so"))


def digest(stream):
    return hashlib.file_digest(stream, "sha256").digest()


def generated(root: Path):
    expected = {}
    for name in LIBRARIES:
        with (root / name.removeprefix("lib/")).open("rb") as stream:
            expected[name] = digest(stream)
    return expected


def verify(apk: Path, reference):
    """Fail closed even if the archive has two entries with the same name."""
    with ZipFile(apk) as package:
        if sorted(name for name in package.namelist() if name.startswith("lib/")) != LIBRARIES:
            raise ValueError(f"Unexpected native libraries in {apk.name}")
        for name in LIBRARIES:
            with package.open(name) as stream:
                if digest(stream) != reference[name]:
                    raise ValueError(f"Stale native library {name} in {apk.name}")
