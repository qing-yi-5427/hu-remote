"""Offline checks for the optional Windows x64 assembly benchmark build."""
import hashlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tools"))
import native_build as native


def archive_symbols(*names):
    symbols = b"".join(name + b"\0" for name in names)
    count = len(names).to_bytes(4, "big")
    data = count + b"\0\0\0\0" * len(names) + symbols
    # MSVC library linker member header and big-endian symbol table.
    return (b"!<arch>\n" + b"/".ljust(16) + b" " * 32
            + str(len(data)).encode().ljust(10) + bytes([96, 10]) + data)


class BuildTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        self.archive = self.directory / "local.zip"
        self.cache = self.directory / "cache"

    def test_reject_untrusted_package_before_execution(self):
        self.archive.write_bytes(b"bad archive")
        with mock.patch.object(native.subprocess, "check_output") as process:
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                native.windows_nasm_environment({}, self.cache, self.archive)
            with self.assertRaisesRegex(RuntimeError, "OPENH264_NO_ASM"):
                native.windows_nasm_environment({"OPENH264_NO_ASM": "0"}, self.cache, self.archive)
            process.assert_not_called()

    def test_verified_archive_and_cache(self):
        with zipfile.ZipFile(self.archive, "w") as z:
            z.writestr("nasm-3.02/nasm.exe", b"fixture")
            z.writestr("ignored", b"not extracted")
        sha = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        env = {"PATH": "unchanged"}
        with (mock.patch.object(native, "_NASM_SHA256", sha),
              mock.patch.object(native.subprocess, "check_output") as run):
            run.return_value = "NASM version 3.02\n"
            prepared = native.windows_nasm_environment(env, self.cache, self.archive)
            self.assertEqual({"PATH": "unchanged"}, env)
            exe = Path(prepared["NASM"])
            self.assertTrue(exe.is_absolute())
            self.assertEqual([exe], list(self.cache.iterdir()))
            self.assertEqual(b"fixture", exe.read_bytes())
            self.assertEqual(prepared, native.windows_nasm_environment(env, self.cache, self.archive))
            run.return_value = "NASM version 0.1\n"
            with self.assertRaisesRegex(RuntimeError, "version"):
                native.windows_nasm_environment(env, self.cache, self.archive)
            exe.write_bytes(b"unexpected")
            with self.assertRaisesRegex(ValueError, "cache entry"):
                native.windows_nasm_environment(env, self.cache, self.archive)
            self.assertEqual(3, run.call_count)
            self.assertEqual(b"unexpected", exe.read_bytes())

    def test_both_openh264_libraries_must_match(self):
        common = self.directory / "openh264_common.lib"
        decoder = self.directory / "openh264_decoder.lib"
        common.write_bytes(archive_symbols(b"scalar"))
        decoder.write_bytes(archive_symbols(b"scalar"))
        native.verify_windows_openh264(self.directory, enabled=False)
        with self.assertRaisesRegex(RuntimeError, "common"):
            native.verify_windows_openh264(self.directory)
        common.write_bytes(archive_symbols(b"WelsCPUId", b"DeblockLumaLt4V_ssse3"))
        with self.assertRaisesRegex(RuntimeError, "decoder"):
            native.verify_windows_openh264(self.directory)
        decoder.write_bytes(archive_symbols(b"WelsBlockZero16x16_sse2", b"WelsDecoderI4x4LumaPredH_sse2"))
        native.verify_windows_openh264(self.directory)
        with self.assertRaisesRegex(RuntimeError, "baseline"):
            native.verify_windows_openh264(self.directory, enabled=False)
        decoder.write_bytes(decoder.read_bytes()[:-1])
        with self.assertRaisesRegex(ValueError, "linker"):
            native.verify_windows_openh264(self.directory)

    def test_use_selected_cargo_output_only(self):
        messages = [
            {"reason": "compiler-artifact", "package_id": "registry#openh264-sys2@0.9"},
            {"reason": "build-script-executed", "package_id": "registry#openh264@0.9", "out_dir": "extra"},
            {"reason": "build-script-executed", "package_id": "registry#openh264-sys2@0.9", "out_dir": "active"},
            {"reason": "build-script-executed", "package_id": "openh264-sys2 0.9.10", "out_dir": "active"},
            {"reason": "build-finished", "success": True},
        ]

        def run():
            native.windows_cargo_build(["cargo", "build"], cwd=self.directory, env={})

        with (mock.patch.object(native.subprocess, "Popen") as start,
              mock.patch.object(native, "verify_windows_openh264") as check):
            proc = start.return_value.__enter__.return_value
            proc.returncode = 0
            proc.stdout = io.BytesIO(b"".join(json.dumps(m).encode() + b"\n" for m in messages))
            run()
            check.assert_called_once_with(Path("active"))
            proc.stdout = io.BytesIO()
            with self.assertRaisesRegex(RuntimeError, "did not report"):
                run()
            proc.returncode = 9
            with self.assertRaises(subprocess.CalledProcessError):
                run()
            check.assert_called_once_with(Path("active"))


if __name__ == "__main__":
    unittest.main()
