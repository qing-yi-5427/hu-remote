import json
import tempfile
import unittest
from pathlib import Path

import preview
from preview_suite import review, validate_case
from test_preview_decoders import evidence


class PreviewSuiteTests(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.base = Path(root.name)
        self.identity = {
            preview.EXE: "exe",
            preview.DLL: "dll",
            "hevc_compatibility_dll": True,
        }
        self.meta = {"build": "package", "sha256": "exe", "package": self.identity}
        self.runtime = {"samples": 5, "complete": 4, "web_runtime": 0, "nvdec": 3, "native_aac": 2}
        self.record = {"errors": [], "runtime": self.runtime, "case": "observe"}

    def write(self, name, data):
        (self.base / name).write_text(json.dumps(data), encoding="utf8")

    def test_require_explicit_match_of_packaged_files_and_scenarios(self):
        meta = {**self.meta, "cases": [self.record]}

        def verify(**changes):
            self.write("report.json", {**meta, **changes})
            return review(self.base, self.identity, "consent", ("observe",), 0, True)

        self.assertFalse(verify()["errors"])
        for key, value in (
            ("cases", []),
            ("cases", [self.record] * 2),
            ("package", dict(self.identity, other="unexpected")),
            ("build", "native"),
            ("sha256", "other"),
        ):
            with self.subTest(key=key):
                self.assertTrue(verify(**{key: value})["errors"])

    def test_missing_module_counts_and_hardware_preferences(self):
        def verify(row, **kwargs):
            return validate_case(dict(self.record, runtime=row), hp=True, **kwargs)["errors"]

        self.assertFalse(verify(self.runtime, expect_nvdec=True))
        self.assertTrue(verify(self.runtime, driver_off=True))
        self.assertFalse(verify(dict(self.runtime, nvdec=0), driver_off=True))
        self.assertTrue(verify(dict(self.runtime, nvdec=0), expect_nvdec=True))
        for key, value in (
            ("samples", 3),
            ("complete", 1),
            ("complete", True),
            ("web_runtime", 1),
            ("nvdec", -1),
            ("native_aac", 0),
        ):
            self.assertTrue(verify({**self.runtime, key: value}))
        self.assertTrue(verify({}))

    def test_validate_hardware_and_software_session_reports_without_qa_telemetry(self):
        data = {
            **self.meta,
            "mode": "h264",
            "source": "loopback",
            "driver_enabled": True,
            "media_only_route": False,
            "requested_size": "3840x2160",
            "monitors": None,
            "probe": {
                "adjacent_decoder_sha256": "dll",
                "qa_environment": {},
                "disable_nvdec_set": False,
            },
            "separate_sampler": True,
            "sender_reports": True,
            "video_hz": 60,
            "seconds": 8,
            "errors": [],
            "runtime": self.runtime,
        }
        peer = {
            "authenticated": True,
            "encrypted": True,
            "frames": 480,
            "acks": 1920,
            "audioPackets": 800,
        }

        def verify(name, packet=peer, expect_paths=False, **changes):
            self.write("result.json", {**data, **changes})
            self.write("peer.json", {"sessions": [packet], "stripes": 4, "media_sha256": "test"})
            return review(
                self.base, self.identity, name, (name,), 0, True, expect_paths=expect_paths
            )

        self.assertFalse(verify("avc-4k")["errors"])
        rows, modules = evidence("avc-4k")
        self.write("resources.json", rows)
        valid = verify("avc-4k", expect_paths=True, runtime=modules)
        self.assertFalse(valid["errors"] or valid["cases"][0]["errors"])
        self.assertEqual(valid["cases"][0]["decoder"]["video_decode_active"], 12)
        rows[6]["gpu_VideoDecode_pct"] = 0
        self.write("resources.json", rows)
        failed = verify("avc-4k", expect_paths=True, runtime=modules)
        self.assertTrue(failed["cases"][0]["errors"])
        self.assertTrue(verify("avc-4k", dict(peer, acks=1919))["errors"])
        self.assertTrue(verify("avc-4k", driver_enabled=False)["errors"])
        self.assertTrue(verify("avc-4k", source="LAN")["errors"])
        off = verify("avc-4k-driver-off", driver_enabled=False, runtime=dict(self.runtime, nvdec=0))
        self.assertFalse(off["errors"] or off["cases"][0]["errors"])
        for name, mode, monitors in (("monitors", "share", "auto"), ("virtual", "virtual", None)):
            standard = verify(
                name,
                mode=mode,
                monitors=monitors,
                sender_reports=None,
                separate_sampler=False,
                requested_size=None,
                video_hz=None,
            )
            self.assertFalse(standard["errors"] or standard["cases"][0]["errors"])


if __name__ == "__main__":
    unittest.main()
