import hashlib
import json
import tempfile
import unittest
from pathlib import Path

import preview


class PreviewTest(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name)
        self.exe = self.root / preview.EXE
        self.dll = self.root / preview.DLL
        self.exe.write_bytes(b"preview")
        self.dll.write_bytes(b"codecs")
        self.meta = {
            "channel": "native-development",
            "target": "x86_64-pc-windows-msvc",
            "profile": "release",
            "cargo_features": [],
            "native_aac": True,
            "hevc_compatibility_dll": True,
            "files": {
                f.name: {"sha256": hashlib.sha256(f.read_bytes()).hexdigest()}
                for f in [self.exe, self.dll]
            },
        }
        self.write_info()
        self.row = {"processes": 2, "module_pids": 2, "web_runtime": 0, "native_aac": 1, "nvdec": 1}

    def write_info(self):
        (self.root / "build-info.json").write_text(json.dumps(self.meta), encoding="utf8")

    def test_both_artifacts_belong_to_the_uninstrumented_build(self):
        info = preview.identity(self.exe)
        self.assertTrue(info["hevc_compatibility_dll"])
        for binary in [self.exe, self.dll]:
            self.assertEqual(info[binary.name], self.meta["files"][binary.name]["sha256"])
            data = binary.read_bytes()
            binary.write_bytes(data + b"x")
            with self.assertRaises(ValueError):
                preview.identity(self.exe)
            binary.write_bytes(data)
        for features in [["qa"], ["legacy"]]:
            self.meta["cargo_features"] = features
            self.write_info()
            with self.assertRaises(ValueError):
                preview.identity(self.exe)

    def test_qa_run_records_only_switches_and_module_checksum(self):
        opts = preview.probe(
            self.exe,
            {
                "HU_QA_AUDIO_WATER": "1",
                "HU_QA_AUDIO_TRIM": "1",
                "HU_QA_STRIPE_CLOCKS": "1",
                "HU_QA_STRIPE_ESTIMATE": "1",
                "HU_QA_VIDEO_CATCH_UP": "0",
                "HU_QA_FORCE_SDR": "unexpected value",
                "HU_QA_NATIVE_OUTPUT": "private",
                "HU_REMOTE_DISABLE_NVDEC": "hidden",
                "HOME": "private",
            },
        )
        self.assertEqual(
            opts["qa_environment"],
            {
                "AUDIO_WATER": "1",
                "AUDIO_TRIM": "1",
                "STRIPE_CLOCKS": "1",
                "STRIPE_ESTIMATE": "1",
                "VIDEO_CATCH_UP": "0",
                "FORCE_SDR": "other",
            },
        )
        self.assertEqual(opts["adjacent_decoder_sha256"], self.meta["files"][preview.DLL]["sha256"])
        self.assertTrue(opts["disable_nvdec_set"])
        self.assertNotIn("private", str(opts))
        self.assertNotIn("hidden", str(opts))

    def test_transient_probe_is_recorded_and_never_implies_a_full_sample(self):
        summary, errors = preview.observations([{}, self.row, self.row], self.root, hp=True)
        self.assertFalse(errors)
        self.assertEqual((summary["samples"], summary["complete"]), (3, 2))
        for rows in (
            [],
            [{}],
            [self.row],
            [dict(self.row, module_pids=1)] * 2,
            [dict(self.row, nvdec=None)] * 2,
            [dict(self.row, native_aac=None)] * 2,
        ):
            self.assertTrue(preview.observations(rows, self.root)[1])

    def test_modules_policy_and_accidental_qa_telemetry(self):
        self.assertTrue(preview.observations([self.row] * 2, self.root, no_nvdec=True)[1])
        for key, value in (("native_aac", 0), ("web_runtime", 1)):
            rows = [dict(self.row, **{key: value})] * 2
            self.assertTrue(preview.observations(rows, self.root, hp=True)[1])
        self.assertFalse(preview.observations([dict(self.row, native_aac=0)] * 2, self.root)[1])
        for name in ("window.json", "present.bin", "gpu.jsonl"):
            path = self.root / name
            path.touch()
            self.assertTrue(preview.observations([self.row] * 2, self.root)[1])
            path.unlink()


if __name__ == "__main__":
    unittest.main()
