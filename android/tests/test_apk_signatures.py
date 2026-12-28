import importlib.util
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("apk_signatures", Path(__file__).parents[1] / "tools/apk_signatures.py")
signatures = importlib.util.module_from_spec(spec)
spec.loader.exec_module(signatures)


def signed(letter):
    return SimpleNamespace(returncode=0, stdout=b"Signer #1 certificate SHA-256 digest: " + letter * 64 + b"\r\n")


class Signatures(TestCase):
    def test_single_verified_digest_only(self):
        self.assertEqual(signatures.signer(signed(b"F").stdout), b"f" * 64)
        v2 = signed(b"9").stdout.replace(b"Signer #1", b"V2 Signer:")
        self.assertEqual(signatures.signer(v2), b"9" * 64)
        self.assertEqual(signatures.signer(v2 + v2.replace(b"V2", b"V3")), b"9" * 64)
        for invalid in (b"", v2 * 2, v2 + v2.replace(b"V2", b"V3").replace(b"9", b"a"), signed(b"x").stdout, signed(b"3").stdout * 2,
                        signed(b"4").stdout.replace(b"#1", b"#2")):
            with self.assertRaises(ValueError):
                signatures.signer(invalid)

    def test_stable_build_tools_and_signed_suite(self):
        with TemporaryDirectory() as tmp:
            for release in ("9.0.0", "35.0.0", "39.0.0-rc1"):
                jar = Path(tmp, "build-tools", release, "lib", "apksigner.jar")
                jar.parent.mkdir(parents=True)
                jar.touch()
            self.assertEqual(signatures.apksigner(Path(tmp)).parents[1].name, "35.0.0")
            paths = (Path(__file__), Path(__file__))
            with patch.dict(signatures.os.environ, ANDROID_HOME=tmp, JAVA_HOME=tmp), \
                    patch.object(signatures.subprocess, "run") as run:
                run.side_effect = (signed(b"a"), signed(b"A"))
                signatures.verify(paths)
                run.side_effect = (signed(b"b"), signed(b"c"))
                with self.assertRaisesRegex(ValueError, "different signing"):
                    signatures.verify(paths)
                failed = signed(b"b")
                failed.returncode = 1
                run.side_effect = (failed,)
                with self.assertRaisesRegex(ValueError, "verification failed"):
                    signatures.verify(paths)
