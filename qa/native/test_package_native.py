"""Local portable packaging tests. No network, credential access or process launch."""

from __future__ import annotations

import hashlib
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tools"))
import package_native as package


class SourceBundle(unittest.TestCase):
    def setUp(self):
        sandbox = tempfile.TemporaryDirectory()
        self.addCleanup(sandbox.cleanup)
        self.root = Path(sandbox.name).resolve()
        temp = patch.object(package, "ROOT", self.root)
        temp.start()
        self.addCleanup(temp.stop)
        self.required = sorted({*package.SOURCE_FILES, "tools/package_native.py"})
        for name in self.required:
            file = self.root / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(b"example")
        self.manifest = self.root / package.MANIFEST
        self.manifest.write_text("\n".join(self.required) + "\n", encoding="utf-8")

    def test_uses_an_explicit_rebuild_manifest(self):
        (self.root / "local.properties").write_bytes(b"private")
        self.assertEqual(package.source_paths(), self.required)
        entries = package.source_entries(package.source_paths())
        self.assertEqual(set(entries), {*self.required, package.MANIFEST})
        self.assertEqual(entries[package.MANIFEST], self.manifest.read_bytes().replace(b"\r\n", b"\n"))
        for name in [
            "tools/package_native.py",
            "tools/../README.md",
            "/absolute",
            "tools/secret.pfx",
            "android/local.properties",
            "android/.qa/key",
            "android/app/build/generated/example.json",
            "android/.kotlin/sessions/local.bin",
            "tools/private.pem",
            "qa/temporary.exe",
            "tools\\key",
            "C:disk",
            "extra",
            "tools/.env.local",
            "tools/run:stream",
            "tools/a.log",
            "tools/untracked.rs",
            "tools/TARGET/debug.bin",
        ]:
            with self.subTest(name=name):
                self.manifest.write_text("\n".join([*self.required, name]), encoding="utf-8")
                with self.assertRaises(ValueError):
                    package.source_paths()

    def test_archive_is_reproducible_and_does_not_replace_prior_files(self):
        files = {"docs/test.md": b"portable", "src/main.rs": self.root / "README.md"}
        first, second = [self.root / f"{i}.zip" for i in (1, 2)]
        package.archive(first, files)
        package.archive(second, dict(reversed(files.items())))
        self.assertEqual(package.digest(first), package.digest(second))
        with zipfile.ZipFile(first) as zipped:
            self.assertEqual(zipped.read("src/main.rs"), b"example")
            self.assertEqual(zipped.namelist(), sorted(files))
        with self.assertRaises(FileExistsError):
            package.archive(first, {})
        self.assertEqual(hashlib.sha256(first.read_bytes()).hexdigest(), package.digest(first))

    def test_source_archive_requires_its_exact_manifest_matching_adapters_and_notices(self):
        for hevc in (True, False):
            names = sorted(set(self.required) | set(package.adapters(hevc).values()))
            src = dict.fromkeys(names, b"source")
            src[package.MANIFEST] = ("\n".join(names) + "\n").encode()
            dll = dict.fromkeys(package.library_names(hevc), b"source")
            self.assertIn("build_native_audio/NOTICE.txt", dll)
            self.assertEqual(hevc, "build_native_audio/NOTICE-HEVC.txt" in dll)
            for i, (bundle, library, error) in enumerate(
                [
                    (src, dll, None),
                    ({**src, "docs/unlisted.md": b"x"}, dll, "rebuild manifest"),
                    (
                        {**src, package.MANIFEST: src[package.MANIFEST] + b"tools/hidden.pfx\n"},
                        dll,
                        "Unsafe",
                    ),
                    (src, {**dll, "extra": b"x"}, "decoder source"),
                    (src, {**dll, "ffmpeg-changes.diff": b""}, "decoder source"),
                    (src, {**dll, "build_native_audio/NOTICE.txt": b"different"}, "Unmatched"),
                    (src, {**dll, "build_native_audio.py": b"different"}, "Unmatched"),
                ]
            ):
                with self.subTest(hevc=hevc, i=i):
                    one = self.root / f"src-{hevc}-{i}.zip"
                    two = self.root / f"lib-{hevc}-{i}.zip"
                    package.archive(one, bundle)
                    package.archive(two, library)
                    with zipfile.ZipFile(one) as source, zipfile.ZipFile(two) as decoder:
                        if error:
                            with self.assertRaisesRegex(ValueError, error):
                                package.source_inventory(source, decoder, hevc)
                        else:
                            package.source_inventory(source, decoder, hevc)

    def test_partial_codec_source_cannot_ship(self):
        for flag in (True, False):
            with self.assertRaises(ValueError):
                package.library_files(self.root, flag)
        binary = self.root / package.EXE
        for marker in package.FORBIDDEN_BYTES:
            for raw in (marker, marker.decode().encode("utf-16le")):
                binary.write_bytes(raw)
                with self.assertRaisesRegex(ValueError, "Unexpected runtime marker"):
                    package.pe_report(binary, False)
